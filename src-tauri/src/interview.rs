use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::RwLock,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    openai_compatible::{
        ChatCompletionPort, ChatError, ChatMessage, ChatRequest, ChatRole,
        endpoint_supports_fast_mode,
    },
    settings::SettingsStore,
    transcription::TranscriptSpeaker,
};

pub const PREP_DOCUMENT_NAME: &str = "interview-prep.json";
const MAX_RESUME_CHARS: usize = 20_000;
const MAX_JD_CHARS: usize = 8_000;
const MAX_PROMPT_TRANSCRIPT_TURNS: usize = 16;
const MAX_MATCHED_QAS: usize = 3;
const INTERVIEW_MAX_OUTPUT_TOKENS: u32 = 1_200;

#[derive(Debug, Error)]
pub enum InterviewError {
    #[error("failed to access interview prep storage: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to serialize interview prep storage: {0}")]
    Json(#[from] serde_json::Error),
    #[error("failed to persist interview prep storage: {0}")]
    Persist(#[from] tempfile::PersistError),
    #[error("LLM chat provider is not configured yet. Set a model in Settings first.")]
    ProviderNotConfigured,
    #[error("LLM request failed: {0}")]
    Chat(#[from] ChatError),
    #[error("model returned an unexpected interview response format")]
    InvalidModelResponse,
    #[error("{0}")]
    Import(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InterviewAnswerStyle {
    #[default]
    Bullets,
    Spoken,
    Concise,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepQaItem {
    pub id: String,
    #[serde(default)]
    pub tag: String,
    pub question: String,
    #[serde(default)]
    pub question_zh: String,
    pub answer: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InterviewPrepDocument {
    pub schema_version: u32,
    pub qa_items: Vec<PrepQaItem>,
    pub resume_text: String,
    pub include_resume: bool,
    pub jd_title: String,
    pub jd_body: String,
    pub default_style: InterviewAnswerStyle,
    pub auto_extract: bool,
    pub updated_at: DateTime<Utc>,
}

impl Default for InterviewPrepDocument {
    fn default() -> Self {
        Self {
            schema_version: 1,
            qa_items: Vec::new(),
            resume_text: String::new(),
            include_resume: true,
            jd_title: String::new(),
            jd_body: String::new(),
            default_style: InterviewAnswerStyle::Bullets,
            auto_extract: true,
            updated_at: Utc::now(),
        }
    }
}

pub struct InterviewPrepStore {
    path: PathBuf,
    document: RwLock<InterviewPrepDocument>,
}

impl InterviewPrepStore {
    pub fn open(path: PathBuf) -> Result<Self, InterviewError> {
        let document = if path.exists() {
            match fs::read(&path) {
                Ok(bytes) => serde_json::from_slice::<InterviewPrepDocument>(&bytes)
                    .unwrap_or_else(|error| {
                        tracing::warn!(?error, "corrupt interview-prep.json; resetting defaults");
                        InterviewPrepDocument::default()
                    }),
                Err(error) => return Err(InterviewError::Io(error)),
            }
        } else {
            InterviewPrepDocument::default()
        };
        Ok(Self {
            path,
            document: RwLock::new(document),
        })
    }

    pub fn snapshot(&self) -> InterviewPrepDocument {
        self.document
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn save(
        &self,
        mut incoming: InterviewPrepDocument,
    ) -> Result<InterviewPrepDocument, InterviewError> {
        incoming.schema_version = 1;
        incoming.resume_text = truncate_chars(incoming.resume_text.trim(), MAX_RESUME_CHARS);
        incoming.jd_title = incoming.jd_title.trim().to_owned();
        incoming.jd_body = truncate_chars(incoming.jd_body.trim(), MAX_JD_CHARS);
        for item in &mut incoming.qa_items {
            if item.id.trim().is_empty() {
                item.id = format!("qa-{}", &Uuid::new_v4().simple().to_string()[..8]);
            }
            item.tag = item.tag.trim().to_owned();
            item.question = item.question.trim().to_owned();
            item.question_zh = item.question_zh.trim().to_owned();
            item.answer = item.answer.trim().to_owned();
        }
        incoming
            .qa_items
            .retain(|item| !item.question.is_empty() || !item.answer.is_empty());
        incoming.updated_at = Utc::now();

        save_atomic(&self.path, &incoming)?;
        *self
            .document
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = incoming.clone();
        Ok(incoming)
    }
}

fn save_atomic(path: &Path, document: &InterviewPrepDocument) -> Result<(), InterviewError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, document)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    input.chars().take(max_chars).collect()
}

/// Parses pasted Q&A text (such as ChatGPT prep notes) into structured cards.
pub fn parse_qa_import_text(raw: &str) -> Vec<PrepQaItem> {
    let normalized = raw.replace("\r\n", "\n");
    let mut items = Vec::new();
    let mut cur_tag = String::new();
    let mut cur_q = String::new();
    let mut cur_zh = String::new();
    let mut cur_a = String::new();
    let mut section: Option<&str> = None;

    let flush = |items: &mut Vec<PrepQaItem>,
                 tag: &mut String,
                 q: &mut String,
                 zh: &mut String,
                 a: &mut String| {
        let q_trimmed = q.trim();
        let a_trimmed = a.trim();
        if !q_trimmed.is_empty() || !a_trimmed.is_empty() {
            items.push(PrepQaItem {
                id: format!("qa-{}", &Uuid::new_v4().simple().to_string()[..8]),
                tag: if tag.trim().is_empty() {
                    "Prep".to_owned()
                } else {
                    tag.trim().to_owned()
                },
                question: q_trimmed.to_owned(),
                question_zh: zh.trim().to_owned(),
                answer: a_trimmed.to_owned(),
            });
        }
        tag.clear();
        q.clear();
        zh.clear();
        a.clear();
    };

    for raw_line in normalized.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            if section == Some("a") && !cur_a.is_empty() {
                cur_a.push('\n');
            }
            continue;
        }
        if let Some(rest) = strip_prefix_label(line, &["Tag:", "标签:", "标签：", "Category:"])
        {
            if !cur_q.is_empty() && !cur_a.is_empty() {
                flush(
                    &mut items,
                    &mut cur_tag,
                    &mut cur_q,
                    &mut cur_zh,
                    &mut cur_a,
                );
            }
            cur_tag = rest.to_owned();
            continue;
        }
        if let Some(rest) = strip_question_prefix(line) {
            if !cur_q.is_empty() || !cur_a.is_empty() {
                flush(
                    &mut items,
                    &mut cur_tag,
                    &mut cur_q,
                    &mut cur_zh,
                    &mut cur_a,
                );
            }
            let (tag_opt, clean_q) = split_bracket_tag(rest);
            if let Some(t) = tag_opt {
                cur_tag = t;
            }
            cur_q.push_str(clean_q);
            section = Some("q");
            continue;
        }
        if let Some(rest) = strip_prefix_label(line, &["ZH:", "译:", "译：", "翻译:", "翻译："])
        {
            cur_zh = rest.to_owned();
            section = Some("zh");
            continue;
        }
        if let Some(rest) = strip_answer_prefix(line) {
            if !cur_a.is_empty() {
                cur_a.push('\n');
            }
            cur_a.push_str(rest);
            section = Some("a");
            continue;
        }
        match section {
            Some("q") => {
                if !cur_q.is_empty() {
                    cur_q.push(' ');
                }
                cur_q.push_str(line);
            }
            Some("zh") => {
                if !cur_zh.is_empty() {
                    cur_zh.push(' ');
                }
                cur_zh.push_str(line);
            }
            Some("a") => {
                if !cur_a.is_empty() && !cur_a.ends_with('\n') {
                    cur_a.push('\n');
                }
                cur_a.push_str(line);
            }
            _ => {
                cur_q.push_str(line);
                section = Some("q");
            }
        }
    }
    flush(
        &mut items,
        &mut cur_tag,
        &mut cur_q,
        &mut cur_zh,
        &mut cur_a,
    );
    items
}

fn strip_prefix_label<'a>(line: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    let lower = line.to_ascii_lowercase();
    for prefix in prefixes {
        let p_lower = prefix.to_ascii_lowercase();
        if lower.starts_with(&p_lower) {
            return Some(line[prefix.len()..].trim());
        }
    }
    None
}

fn strip_question_prefix(line: &str) -> Option<&str> {
    let cleaned = line.trim_start_matches(['#', '*', '-', ' ']).trim();
    // Handle "Q:", "Q1:", "Q1.", "Question:", "问:", "问："
    if let Some(rest) = strip_prefix_label(
        cleaned,
        &["Question:", "Question：", "问:", "问：", "问题:", "问题："],
    ) {
        return Some(rest);
    }
    let bytes = cleaned.as_bytes();
    if bytes.first().is_some_and(|b| matches!(b, b'Q' | b'q')) {
        let mut idx = 1;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        let rest = &cleaned[idx..];
        if let Some(after) = rest
            .strip_prefix(':')
            .or_else(|| rest.strip_prefix('：'))
            .or_else(|| rest.strip_prefix('.'))
        {
            return Some(after.trim());
        }
    }
    None
}

fn strip_answer_prefix(line: &str) -> Option<&str> {
    let cleaned = line.trim_start_matches(['*', '-', ' ']).trim();
    if let Some(rest) = strip_prefix_label(
        cleaned,
        &["Answer:", "Answer：", "答:", "答：", "回答:", "回答："],
    ) {
        return Some(rest);
    }
    let bytes = cleaned.as_bytes();
    if bytes.first().is_some_and(|b| matches!(b, b'A' | b'a')) {
        let mut idx = 1;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        let rest = &cleaned[idx..];
        if let Some(after) = rest
            .strip_prefix(':')
            .or_else(|| rest.strip_prefix('：'))
            .or_else(|| rest.strip_prefix('.'))
        {
            return Some(after.trim());
        }
    }
    None
}

fn split_bracket_tag(text: &str) -> (Option<String>, &str) {
    if let Some(rest) = text.strip_prefix('[')
        && let Some((tag, after)) = rest.split_once(']')
    {
        let tag = tag.trim();
        if !tag.is_empty() && tag.len() <= 24 {
            return (Some(tag.to_owned()), after.trim());
        }
    }
    (None, text)
}

/// Reads a local Markdown, plain text, or PDF resume file.
pub fn read_resume_file(path: &Path) -> Result<String, InterviewError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ext == "pdf" {
        return extract_pdf_text_macos(path);
    }
    let metadata = fs::metadata(path)?;
    if metadata.len() > 2 * 1024 * 1024 {
        return Err(InterviewError::Import(
            "Resume file is too large (max 2 MB for text/Markdown).".to_owned(),
        ));
    }
    let content = fs::read_to_string(path)?;
    Ok(truncate_chars(content.trim(), MAX_RESUME_CHARS))
}

fn extract_pdf_text_macos(path: &Path) -> Result<String, InterviewError> {
    let swift_script = r#"
import Foundation
import PDFKit
let args = CommandLine.arguments
guard args.count > 1, let doc = PDFDocument(url: URL(fileURLWithPath: args[1])) else {
    fputs("Cannot open PDF\n", stderr)
    exit(1)
}
var parts: [String] = []
for i in 0..<doc.pageCount {
    if let text = doc.page(at: i)?.string, !text.isEmpty {
        parts.append(text)
    }
}
print(parts.joined(separator: "\n\n"))
"#;
    let output = Command::new("swift")
        .arg("-e")
        .arg(swift_script)
        .arg(path)
        .output()
        .map_err(|error| {
            InterviewError::Import(format!(
                "Unable to invoke macOS PDFKit extractor: {error}. Please paste your resume as Markdown/text."
            ))
        })?;
    if !output.status.success() {
        return Err(InterviewError::Import(
            "Could not extract text from this PDF. Please export or paste your resume as Markdown/text."
                .to_owned(),
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() {
        return Err(InterviewError::Import(
            "This PDF appears to have no selectable text layer (scanned image). Please paste your resume text instead."
                .to_owned(),
        ));
    }
    Ok(truncate_chars(&text, MAX_RESUME_CHARS))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InterviewTrigger {
    Auto,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterviewTurn {
    pub id: u32,
    pub speaker: TranscriptSpeaker,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterviewAssistRequest {
    pub turns: Vec<InterviewTurn>,
    pub focus_turn_id: Option<u32>,
    pub trigger: InterviewTrigger,
    pub previous_question_en: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterviewAssistResponse {
    pub has_question: bool,
    pub question_en: String,
    pub question_zh: String,
    pub matched_qa_id: Option<String>,
    pub matched_qa_label: Option<String>,
    pub bullets: Vec<String>,
    pub short_bullets: Vec<String>,
    pub spoken: String,
    pub latency_ms: u64,
    pub fast_mode_used: bool,
    pub model: String,
    pub focus_turn_id: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawModelAssist {
    #[serde(default)]
    has_question: bool,
    #[serde(default)]
    question_en: String,
    #[serde(default)]
    question_zh: String,
    #[serde(default)]
    matched_qa_id: Option<String>,
    #[serde(default)]
    matched_qa_label: Option<String>,
    #[serde(default)]
    bullets: Vec<String>,
    #[serde(default)]
    short_bullets: Vec<String>,
    #[serde(default)]
    spoken: String,
}

pub fn generate_interview_assist(
    settings_store: &SettingsStore,
    prep_store: &InterviewPrepStore,
    chat: &dyn ChatCompletionPort,
    request: InterviewAssistRequest,
) -> Result<InterviewAssistResponse, InterviewError> {
    let settings = settings_store.snapshot();
    let notes = &settings.meeting_notes;
    let model = notes.model.trim();
    if model.is_empty() {
        return Err(InterviewError::ProviderNotConfigured);
    }

    let prep = prep_store.snapshot();
    let recent_turns: Vec<&InterviewTurn> = request
        .turns
        .iter()
        .filter(|t| !t.text.trim().is_empty())
        .rev()
        .take(MAX_PROMPT_TRANSCRIPT_TURNS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    if recent_turns.is_empty() {
        return Ok(empty_no_question(
            model,
            notes.fast_mode && endpoint_supports_fast_mode(&notes.endpoint),
            request.focus_turn_id,
        ));
    }

    let focus_turn = request
        .focus_turn_id
        .and_then(|id| recent_turns.iter().copied().find(|t| t.id == id))
        .or_else(|| {
            recent_turns
                .iter()
                .rev()
                .copied()
                .find(|t| t.speaker == TranscriptSpeaker::Interviewer)
        })
        .or_else(|| recent_turns.last().copied());

    // Fast local skip for tiny auto-trigger backchannels ("okay", "got it", "uh huh").
    if request.trigger == InterviewTrigger::Auto
        && let Some(turn) = focus_turn
        && is_trivial_backchannel(&turn.text)
    {
        return Ok(empty_no_question(
            model,
            notes.fast_mode && endpoint_supports_fast_mode(&notes.endpoint),
            Some(turn.id),
        ));
    }

    let query_text = focus_turn
        .map(|t| t.text.as_str())
        .unwrap_or_default()
        .to_owned();
    let top_qas = rank_relevant_qas(&prep.qa_items, &query_text, MAX_MATCHED_QAS);

    let system_prompt = build_system_prompt(request.trigger);
    let user_prompt = build_user_prompt(
        &recent_turns,
        focus_turn.map(|t| t.id),
        &prep,
        &top_qas,
        request.previous_question_en.as_deref(),
    );

    let fast_mode_used = notes.fast_mode && endpoint_supports_fast_mode(&notes.endpoint);
    let started = Instant::now();
    let raw = chat.complete(ChatRequest {
        api_key: notes.bound_key(),
        endpoint: &notes.endpoint,
        fast_mode: notes.fast_mode,
        max_tokens: Some(INTERVIEW_MAX_OUTPUT_TOKENS),
        messages: vec![
            ChatMessage {
                role: ChatRole::System,
                content: &system_prompt,
            },
            ChatMessage {
                role: ChatRole::User,
                content: &user_prompt,
            },
        ],
        model,
        timeout: Duration::from_secs(u64::from(notes.request_timeout_seconds.clamp(15, 180))),
    })?;
    let latency_ms = started.elapsed().as_millis() as u64;

    let parsed = parse_model_response(&raw)?;
    let matched_qa_id = parsed
        .matched_qa_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"));
    let matched_qa_label = parsed
        .matched_qa_label
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"));

    let bullets: Vec<String> = parsed
        .bullets
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let short_bullets: Vec<String> = parsed
        .short_bullets
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();

    Ok(InterviewAssistResponse {
        has_question: parsed.has_question && !parsed.question_en.trim().is_empty(),
        question_en: parsed.question_en.trim().to_owned(),
        question_zh: parsed.question_zh.trim().to_owned(),
        matched_qa_id,
        matched_qa_label,
        short_bullets: if short_bullets.is_empty() {
            bullets.clone()
        } else {
            short_bullets
        },
        bullets,
        spoken: parsed.spoken.trim().to_owned(),
        latency_ms,
        fast_mode_used,
        model: model.to_owned(),
        focus_turn_id: focus_turn.map(|t| t.id),
    })
}

fn empty_no_question(
    model: &str,
    fast_mode_used: bool,
    focus_turn_id: Option<u32>,
) -> InterviewAssistResponse {
    InterviewAssistResponse {
        has_question: false,
        question_en: String::new(),
        question_zh: String::new(),
        matched_qa_id: None,
        matched_qa_label: None,
        bullets: Vec::new(),
        short_bullets: Vec::new(),
        spoken: String::new(),
        latency_ms: 0,
        fast_mode_used,
        model: model.to_owned(),
        focus_turn_id,
    }
}

fn is_trivial_backchannel(text: &str) -> bool {
    let words: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return true;
    }
    if text.contains('?') {
        return false;
    }
    if words.len() <= 3 {
        let lower = words
            .iter()
            .map(|w| w.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        return matches!(
            lower.as_str(),
            "ok" | "okay"
                | "yeah"
                | "yes"
                | "yep"
                | "right"
                | "sure"
                | "got it"
                | "makes sense"
                | "uh huh"
                | "mm hmm"
                | "interesting"
                | "great"
                | "cool"
                | "nice"
                | "thanks"
                | "thank you"
                | "i see"
                | "alright"
                | "all right"
                | "sounds good"
                | "good"
        );
    }
    false
}

fn rank_relevant_qas<'a>(
    items: &'a [PrepQaItem],
    query: &str,
    limit: usize,
) -> Vec<(usize, &'a PrepQaItem)> {
    if items.is_empty() || limit == 0 {
        return Vec::new();
    }
    let query_tokens = english_tokens(query);
    let mut scored: Vec<(usize, usize, &PrepQaItem)> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let qa_tokens =
                english_tokens(&format!("{} {} {}", item.tag, item.question, item.answer));
            let overlap = query_tokens.intersection(&qa_tokens).count();
            (overlap, idx, item)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    // Always include up to `limit` items if library is small (<= 6), or only matched items if larger.
    if items.len() <= 6 {
        scored
            .into_iter()
            .take(limit)
            .map(|(_, idx, item)| (idx + 1, item))
            .collect()
    } else {
        scored
            .into_iter()
            .filter(|(score, _, _)| *score > 0)
            .take(limit)
            .map(|(_, idx, item)| (idx + 1, item))
            .collect()
    }
}

fn english_tokens(text: &str) -> HashSet<String> {
    const STOPWORDS: &[&str] = &[
        "the", "and", "for", "that", "this", "with", "you", "your", "are", "was", "were", "have",
        "has", "had", "can", "could", "would", "about", "from", "into", "what", "when", "where",
        "how", "why", "tell", "walk", "through", "some", "just", "like", "really", "very",
    ];
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() >= 3 && !STOPWORDS.contains(&w.as_str()))
        .collect()
}

fn build_system_prompt(trigger: InterviewTrigger) -> String {
    let auto_rule = match trigger {
        InterviewTrigger::Auto => {
            "Trigger is AUTO: if the latest [Interviewer] turn is only small talk, acknowledgment, or an incomplete fragment with no actionable question or prompt, return {\"hasQuestion\":false,\"questionEn\":\"\",\"questionZh\":\"\",\"matchedQaId\":null,\"matchedQaLabel\":null,\"bullets\":[],\"shortBullets\":[],\"spoken\":\"\"}. Also return hasQuestion:false if it merely repeats PREVIOUS_QUESTION without adding a new follow-up."
        }
        InterviewTrigger::Manual => {
            "Trigger is MANUAL: the candidate explicitly asked for help on the focused/latest interviewer turn. Extract the clearest implied question or interview prompt and provide an immediate English answer."
        }
    };

    format!(
        "You are a real-time English interview copilot for a software/AI engineer.\n\
         Your job:\n\
         1. Extract the interviewer's clean, standalone English question or prompt from the live dual-track transcript ([Interviewer] vs [Me]). Strip filler words and transcription glitches.\n\
         2. Translate that extracted English question into concise, idiomatic Simplified Chinese (`questionZh`).\n\
         3. Write the candidate's answer STRICTLY IN ENGLISH (never Chinese in bullets/spoken), grounded in the candidate's Resume, Target JD, and Prepared Q&As when relevant. Never fabricate metrics not supported by the candidate's background.\n\
         4. {auto_rule}\n\
         \n\
         Return STRICT valid JSON only (no markdown fences, no commentary) with exact keys:\n\
         {{\n\
           \"hasQuestion\": true,\n\
           \"questionEn\": \"Clean extracted English question\",\n\
           \"questionZh\": \"准确简洁的中文翻译\",\n\
           \"matchedQaId\": \"qa-xxxx or null\",\n\
           \"matchedQaLabel\": \"Q&A #1 · Tag or null\",\n\
           \"bullets\": [\"**Anchor:** concise English bullet 1\", \"**Anchor:** concise English bullet 2\", \"**Anchor:** concise English bullet 3\"],\n\
           \"shortBullets\": [\"**Key:** ultra-short <=12-word English cue 1\", \"**Key:** cue 2\", \"**Key:** cue 3\"],\n\
           \"spoken\": \"Natural, confident spoken English answer (3-5 crisp sentences, ready to paraphrase aloud).\"\n\
         }}"
    )
}

fn build_user_prompt(
    turns: &[&InterviewTurn],
    focus_turn_id: Option<u32>,
    prep: &InterviewPrepDocument,
    top_qas: &[(usize, &PrepQaItem)],
    previous_question_en: Option<&str>,
) -> String {
    let mut out = String::new();
    if !prep.jd_title.is_empty() || !prep.jd_body.is_empty() {
        out.push_str("=== TARGET ROLE / JD ===\n");
        if !prep.jd_title.is_empty() {
            out.push_str(&format!("Role: {}\n", prep.jd_title));
        }
        if !prep.jd_body.is_empty() {
            out.push_str(&prep.jd_body);
            out.push('\n');
        }
        out.push('\n');
    }

    if prep.include_resume && !prep.resume_text.trim().is_empty() {
        out.push_str("=== CANDIDATE RESUME ===\n");
        out.push_str(prep.resume_text.trim());
        out.push_str("\n\n");
    }

    if !top_qas.is_empty() {
        out.push_str("=== PREPARED Q&A LIBRARY (cite matchedQaId if relevant) ===\n");
        for (display_num, qa) in top_qas {
            let tag = if qa.tag.is_empty() {
                "Prep"
            } else {
                qa.tag.as_str()
            };
            out.push_str(&format!(
                "- id=\"{}\" label=\"Q&A #{} · {}\"\n  Q: {}\n  A: {}\n",
                qa.id, display_num, tag, qa.question, qa.answer
            ));
        }
        out.push('\n');
    }

    if let Some(prev) = previous_question_en.filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("=== PREVIOUS_QUESTION ===\n{}\n\n", prev.trim()));
    }

    out.push_str("=== LIVE DUAL-TRACK TRANSCRIPT ===\n");
    for turn in turns {
        let speaker = match turn.speaker {
            TranscriptSpeaker::Interviewer => "Interviewer",
            TranscriptSpeaker::Me => "Me",
            TranscriptSpeaker::Unknown => "Speaker",
        };
        let marker = if focus_turn_id == Some(turn.id) {
            " << FOCUS"
        } else {
            ""
        };
        out.push_str(&format!("[{speaker}]{marker}: {}\n", turn.text.trim()));
    }
    out
}

fn parse_model_response(raw: &str) -> Result<RawModelAssist, InterviewError> {
    let stripped = strip_think_tags(raw);
    let candidate = extract_json_object(&stripped).ok_or(InterviewError::InvalidModelResponse)?;
    serde_json::from_str::<RawModelAssist>(candidate)
        .map_err(|_| InterviewError::InvalidModelResponse)
}

fn strip_think_tags(raw: &str) -> String {
    let mut text = raw.to_owned();
    while let Some(start) = text.find("<think>") {
        if let Some(end) = text[start..].find("</think>") {
            text.replace_range(start..start + end + "</think>".len(), "");
        } else {
            text.truncate(start);
            break;
        }
    }
    text.trim().to_owned()
}

fn extract_json_object(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (end >= start).then_some(&trimmed[start..=end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        openai_compatible::test_support::ScriptedChatClient,
        settings::{
            AppSettings, AppSettingsWithoutSecrets, MeetingNotesSettingsWithoutSecrets,
            SecretUpdate, SettingsSecretUpdates, TranslationSettingsWithoutSecrets,
        },
    };

    #[test]
    fn parses_mixed_qa_import_formats() {
        let raw = r#"
Tag: STAR · System
Q: Walk me through a production bottleneck you resolved.
译：排查并解决线上瓶颈的经历
A: Peak P99 hit 1.8s due to hot-key stampede.
Added L1 cache + singleflight and dropped P99 to 120ms.

Q2: [Motivation] Why are you interested in this role?
A2: Excited by low-latency AI workflows and desktop tooling.
"#;
        let items = parse_qa_import_text(raw);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].tag, "STAR · System");
        assert_eq!(
            items[0].question,
            "Walk me through a production bottleneck you resolved."
        );
        assert_eq!(items[0].question_zh, "排查并解决线上瓶颈的经历");
        assert!(items[0].answer.contains("120ms"));
        assert_eq!(items[1].tag, "Motivation");
        assert_eq!(items[1].question, "Why are you interested in this role?");
    }

    #[test]
    fn persists_and_reloads_interview_prep_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PREP_DOCUMENT_NAME);
        let store = InterviewPrepStore::open(path.clone()).unwrap();
        let saved = store
            .save(InterviewPrepDocument {
                jd_title: "Senior AI Engineer".to_owned(),
                resume_text: "Rust and TypeScript systems engineer".to_owned(),
                qa_items: vec![PrepQaItem {
                    id: String::new(),
                    tag: "STAR".to_owned(),
                    question: "Tell me about a bottleneck".to_owned(),
                    question_zh: "讲一个瓶颈案例".to_owned(),
                    answer: "P99 dropped from 1.8s to 120ms".to_owned(),
                }],
                ..InterviewPrepDocument::default()
            })
            .unwrap();
        assert!(!saved.qa_items[0].id.is_empty());

        let reopened = InterviewPrepStore::open(path).unwrap();
        let loaded = reopened.snapshot();
        assert_eq!(loaded.jd_title, "Senior AI Engineer");
        assert_eq!(loaded.qa_items.len(), 1);
        assert_eq!(loaded.qa_items[0].id, saved.qa_items[0].id);
    }

    #[test]
    fn generates_english_assist_with_fast_mode_and_matched_qa() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::open(dir.path().join("settings.json")).unwrap();
        let defaults = AppSettings::default();
        settings
            .save(
                AppSettingsWithoutSecrets {
                    audio: defaults.audio,
                    desktop: defaults.desktop,
                    meeting_notes: MeetingNotesSettingsWithoutSecrets {
                        endpoint: "https://api.openai.com/v1".to_owned(),
                        fast_mode: true,
                        max_input_characters: 100_000,
                        model: "gpt-6.2-sol".to_owned(),
                        request_timeout_seconds: 60,
                    },
                    transcription: defaults.transcription,
                    translation: TranslationSettingsWithoutSecrets {
                        enabled: false,
                        endpoint: defaults.translation.endpoint,
                        model: defaults.translation.model,
                        target_language: defaults.translation.target_language,
                    },
                },
                SettingsSecretUpdates {
                    meeting_notes_api_key: SecretUpdate::Set {
                        value: "sk-test".to_owned(),
                    },
                    ..SettingsSecretUpdates::default()
                },
            )
            .unwrap();

        let prep = InterviewPrepStore::open(dir.path().join(PREP_DOCUMENT_NAME)).unwrap();
        prep.save(InterviewPrepDocument {
            resume_text: "Cut gateway P99 from 1.8s to 120ms.".to_owned(),
            include_resume: true,
            jd_title: "Staff Systems Engineer".to_owned(),
            qa_items: vec![PrepQaItem {
                id: "qa-1".to_owned(),
                tag: "STAR".to_owned(),
                question: "Walk me through a tough production bottleneck".to_owned(),
                question_zh: "讲一个线上瓶颈".to_owned(),
                answer: "L1 cache + singleflight reduced P99 from 1.8s to 120ms".to_owned(),
            }],
            ..InterviewPrepDocument::default()
        })
        .unwrap();

        let model_reply = r#"<think>checking prep library</think>
```json
{
  "hasQuestion": true,
  "questionEn": "Can you walk me through a tough production bottleneck you resolved?",
  "questionZh": "能讲一个你排查并解决过的棘手线上瓶颈案例吗？",
  "matchedQaId": "qa-1",
  "matchedQaLabel": "Q&A #1 · STAR",
  "bullets": ["**Context:** Peak P99 hit 1.8s.", "**Action:** Added L1 cache + singleflight.", "**Result:** Dropped P99 to 120ms."],
  "shortBullets": ["**Spike:** P99 1.8s", "**Fix:** L1 + singleflight", "**Impact:** 120ms"],
  "spoken": "During a traffic spike, P99 hit 1.8 seconds, so I introduced local L1 caching with singleflight and cut P99 to 120ms."
}
```"#;
        let client = ScriptedChatClient::new(vec![Ok(model_reply.to_owned())]);

        let response = generate_interview_assist(
            &settings,
            &prep,
            &client,
            InterviewAssistRequest {
                turns: vec![InterviewTurn {
                    id: 7,
                    speaker: TranscriptSpeaker::Interviewer,
                    text: "So could you walk me through a tough production bottleneck?".to_owned(),
                }],
                focus_turn_id: Some(7),
                trigger: InterviewTrigger::Manual,
                previous_question_en: None,
            },
        )
        .unwrap();

        assert!(response.has_question);
        assert!(response.fast_mode_used);
        assert_eq!(response.matched_qa_id.as_deref(), Some("qa-1"));
        assert_eq!(response.bullets.len(), 3);
        assert_eq!(response.short_bullets.len(), 3);
        assert!(response.question_zh.contains("瓶颈"));
        let sent = client.requests();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].messages[1].1.contains("CANDIDATE RESUME"));
        assert!(sent[0].messages[1].1.contains("qa-1"));
    }

    #[test]
    fn auto_trigger_skips_trivial_backchannel_without_calling_llm() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::open(dir.path().join("settings.json")).unwrap();
        let defaults = AppSettings::default();
        settings
            .save(
                AppSettingsWithoutSecrets {
                    audio: defaults.audio,
                    desktop: defaults.desktop,
                    meeting_notes: MeetingNotesSettingsWithoutSecrets {
                        endpoint: "https://api.openai.com/v1".to_owned(),
                        fast_mode: true,
                        max_input_characters: 100_000,
                        model: "gpt-6.2-sol".to_owned(),
                        request_timeout_seconds: 60,
                    },
                    transcription: defaults.transcription,
                    translation: TranslationSettingsWithoutSecrets {
                        enabled: false,
                        endpoint: defaults.translation.endpoint,
                        model: defaults.translation.model,
                        target_language: defaults.translation.target_language,
                    },
                },
                SettingsSecretUpdates::default(),
            )
            .unwrap();
        let prep = InterviewPrepStore::open(dir.path().join(PREP_DOCUMENT_NAME)).unwrap();
        let client = ScriptedChatClient::new(vec![]);

        let response = generate_interview_assist(
            &settings,
            &prep,
            &client,
            InterviewAssistRequest {
                turns: vec![InterviewTurn {
                    id: 2,
                    speaker: TranscriptSpeaker::Interviewer,
                    text: "Makes sense.".to_owned(),
                }],
                focus_turn_id: None,
                trigger: InterviewTrigger::Auto,
                previous_question_en: None,
            },
        )
        .unwrap();

        assert!(!response.has_question);
        assert!(client.requests().is_empty());
    }
}
