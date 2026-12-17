//! Fish Audio realtime STT. Only the recording worker feeds the bounded PCM
//! channel. Network backpressure must never stall capture or the local archive.
use crate::{
    recording::{RecordingStatus, RecordingTranscriptionConfig},
    transcription::{TranscriptSpeaker, TranscriptionService},
    vad::SpeechSegment,
};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{Arc, RwLock},
    thread,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

pub const URL: &str = "wss://api.fish.audio/v1/asr/realtime";
pub const MODEL: &str = "transcribe-stream-2";
const FRAME: usize = 640; // 40 ms of 16 kHz mono
const NETWORK: &str = "Fish Audio connection interrupted. Local recording continues.";
const PROTOCOL: &str = "Fish Audio returned an invalid response.";
type Result<T> = std::result::Result<T, &'static str>;
type Status = Arc<RwLock<RecordingStatus>>;
struct Session {
    dir: PathBuf,
    id: String,
    config: Arc<RwLock<RecordingTranscriptionConfig>>,
    service: Arc<TranscriptionService>,
    speaker: TranscriptSpeaker,
    status: Status,
}

pub(crate) struct Stream {
    tx: Option<mpsc::Sender<Vec<f32>>>,
    thread: Option<thread::JoinHandle<()>>,
    stop: Option<oneshot::Sender<()>>,
    pending: Vec<f32>,
    status: Status,
}
impl Stream {
    #[allow(dead_code)]
    pub fn start(
        dir: PathBuf,
        id: String,
        config: Arc<RwLock<RecordingTranscriptionConfig>>,
        service: Arc<TranscriptionService>,
        status: Status,
    ) -> Self {
        Self::start_for_speaker(dir, id, config, service, status, TranscriptSpeaker::Unknown)
    }

    pub fn start_for_speaker(
        dir: PathBuf,
        id: String,
        config: Arc<RwLock<RecordingTranscriptionConfig>>,
        service: Arc<TranscriptionService>,
        status: Status,
        speaker: TranscriptSpeaker,
    ) -> Self {
        let (tx, rx) = mpsc::channel(250);
        let (stop, stopping) = oneshot::channel();
        let session = Session {
            dir,
            id,
            config,
            service,
            speaker,
            status: status.clone(),
        };
        let thread = thread::Builder::new()
            .name("fish-asr".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| NETWORK)
                    .and_then(|rt| rt.block_on(async {
                    let operation=session.connect(rx);
                    tokio::pin!(operation);
                    tokio::select!{
                        result = &mut operation=>result,
                        _ = stopping=>timeout(Duration::from_secs(10),operation).await.map_err(|_|NETWORK)?,
                    }
                }));
                let mut state = session.status.write().unwrap_or_else(|e| e.into_inner());
                match session.speaker {
                    TranscriptSpeaker::Interviewer => state.fish_draft_interviewer.clear(),
                    TranscriptSpeaker::Me => state.fish_draft_me.clear(),
                    TranscriptSpeaker::Unknown => state.fish_draft.clear(),
                }
                if state.fish_draft_interviewer.is_empty() && state.fish_draft_me.is_empty() {
                    state.fish_draft.clear();
                }
                if let Err(error) = result {
                    state.transcription_error = Some(error.into());
                }
            })
            .ok();
        Self {
            tx: Some(tx),
            stop: Some(stop),
            pending: Vec::with_capacity(FRAME),
            thread,
            status,
        }
    }

    pub fn push(&mut self, mut samples: &[f32]) {
        while self.tx.is_some() && !samples.is_empty() {
            let n = samples.len().min(FRAME - self.pending.len());
            self.pending.extend_from_slice(&samples[..n]);
            samples = &samples[n..];
            if self.pending.len() == FRAME {
                self.flush();
            }
        }
    }
    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        if let Some(tx) = &self.tx
            && tx.try_send(std::mem::take(&mut self.pending)).is_err()
        {
            self.tx = None;
            self.status
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .transcription_error
                .get_or_insert_with(|| {
                    "Fish Audio stream stopped. Local recording continues.".into()
                });
        }
    }
    pub fn finish(self) {
        drop(self)
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.flush();
        self.stop.take();
        self.tx.take();
        if self
            .thread
            .take()
            .is_none_or(|handle| handle.join().is_err())
        {
            self.status
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .transcription_error = Some(NETWORK.into());
        }
    }
}

fn encode(value: impl Serialize) -> Result<Message> {
    Ok(Message::Binary(
        rmp_serde::to_vec_named(&value)
            .map_err(|_| PROTOCOL)?
            .into(),
    ))
}
#[derive(Serialize)]
struct Audio<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(with = "serde_bytes")]
    data: &'a [u8],
}
fn pcm(samples: &[f32]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|v| ((v.clamp(-1., 1.) * 32767.).round() as i16).to_le_bytes())
        .collect()
}
fn hints(language: &str) -> Vec<&'static str> {
    match language {
        "zh-CN" | "Chinese" | "zh" => vec!["zh"],
        "Japanese" | "ja" => vec!["ja"],
        "en-US" | "English" | "en" => vec!["en"],
        _ => vec![],
    }
}
fn config(language: &str, diarize: bool) -> Value {
    json!({"type":"config","audio":{"format":"pcm_s16le","sample_rate":16000,"channels":1},
           "turn_detection":{"mode":"vad","silence_timeout_ms":700},
           "results":{"drafts":true,"diarize":diarize,"speaker_turns":diarize,"ignore_timestamps":false,"vad_events":true},
           "language_hints":hints(language)})
}
fn transcript(event: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(turns) = event["speaker_turns"].as_array() {
        for turn in turns {
            let Some(text) = turn["text"].as_str() else {
                lines.clear();
                break;
            };
            let speaker = turn["speaker"].as_str().unwrap_or("");
            lines.push(format!("[{speaker}] {}", text.trim()));
        }
    }
    if !lines.is_empty() {
        return lines.join("\n");
    }
    let raw = event["text"].as_str().unwrap_or_default();
    let mut rest = raw;
    let mut out = String::new();
    while let Some((before, tail)) = rest.split_once("<|speaker:") {
        let Some((n, after)) = tail.split_once("|>") else {
            break;
        };
        if n.parse::<u32>().is_err() {
            break;
        }
        out.push_str(before);
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("[speaker:{n}] "));
        rest = after.trim_start();
    }
    out.push_str(rest);
    out.trim().to_owned()
}
#[derive(Default)]
struct Progress {
    samples: VecDeque<f32>,
    total: u64,
    drafts: BTreeMap<u64, String>,
    last_commit: Option<u64>,
}
impl Progress {
    fn append(&mut self, block: &[f32]) {
        self.samples.extend(block);
        self.total += block.len() as u64;
        // A Fish turn lasts at most 60s. Keep another 30s for network delay.
        let excess = self.samples.len().saturating_sub(90 * 16_000);
        self.samples.drain(..excess);
    }
    fn segment(&self, event: &Value) -> Result<SpeechSegment> {
        let offset = self.total - self.samples.len() as u64;
        let start = event["audio_start_ms"]
            .as_u64()
            .ok_or(PROTOCOL)?
            .saturating_mul(16);
        let end = event["audio_end_ms"]
            .as_u64()
            .ok_or(PROTOCOL)?
            .saturating_mul(16)
            .min(self.total);
        if start < offset || end <= start {
            return Err(PROTOCOL);
        }
        Ok(SpeechSegment {
            start_sample: start,
            end_sample: end,
            peak_probability: 1.,
            samples: self
                .samples
                .range((start - offset) as usize..(end - offset) as usize)
                .copied()
                .collect(),
        })
    }
}
impl Session {
    async fn connect(&self, rx: mpsc::Receiver<Vec<f32>>) -> Result<()> {
        let mut request = URL.into_client_request().map_err(|_| PROTOCOL)?;
        {
            let cfg = self.config.read().unwrap_or_else(|e| e.into_inner());
            let key = cfg.transcription.fish_key.trimmed();
            if key.is_empty() {
                return Err("Fish Audio API key required.");
            }
            let mut auth = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&format!(
                "Bearer {key}"
            ))
            .map_err(|_| "Invalid Fish Audio API key.")?;
            auth.set_sensitive(true);
            request.headers_mut().insert("Authorization", auth);
            request
                .headers_mut()
                .insert("model", MODEL.parse().map_err(|_| PROTOCOL)?);
        }
        let (socket, _) = timeout(
            Duration::from_secs(8),
            tokio_tungstenite::connect_async(request),
        )
        .await
        .map_err(|_| NETWORK)?
        .map_err(|err| match err {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                match response.status().as_u16() {
                    401 | 403 => "Fish Audio rejected the API key. Check stt:write access.",
                    402 => "Fish Audio balance exhausted.",
                    429 => "Fish Audio rate limit reached.",
                    _ => NETWORK,
                }
            }
            _ => NETWORK,
        })?;
        self.run(socket, rx).await
    }
    fn language(&self) -> String {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .transcription
            .language
            .clone()
    }
    fn event(&self, p: &mut Progress, event: &Value) -> Result<()> {
        let kind = event["type"].as_str().ok_or(PROTOCOL)?;
        if kind == "vad" {
            self.status
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .vad_probability = event["score"].as_f64().unwrap_or_default().clamp(0., 1.) as f32;
        }
        if !matches!(kind, "draft" | "committed") {
            return Ok(());
        }
        let index = event["turn_index"].as_u64().ok_or(PROTOCOL)?;
        if p.last_commit.is_some_and(|last| index <= last) {
            return Ok(());
        }
        let text = transcript(event);
        if kind == "draft" {
            p.drafts.insert(index, text);
        } else {
            p.drafts.remove(&index);
            if !text.is_empty() {
                let segment = p.segment(event)?;
                let cfg = self
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let language = event["language"]
                    .as_str()
                    .or_else(|| event["language_code"].as_str())
                    .unwrap_or_default();
                self.service
                    .store_segment_for_speaker(
                        &self.dir,
                        &self.id,
                        &segment,
                        &cfg.transcription,
                        &cfg.translation,
                        Some((text, language.into())),
                        self.speaker,
                    )
                    .map_err(|_| "Could not save Fish Audio transcript.")?;
            }
            p.last_commit = Some(index);
        }
        let draft = p.drafts.values().cloned().collect::<Vec<_>>().join("\n");
        let mut state = self.status.write().unwrap_or_else(|e| e.into_inner());
        match self.speaker {
            TranscriptSpeaker::Interviewer => state.fish_draft_interviewer = draft.clone(),
            TranscriptSpeaker::Me => state.fish_draft_me = draft.clone(),
            TranscriptSpeaker::Unknown => {}
        }
        state.fish_draft = draft;
        Ok(())
    }
    async fn run<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
        &self,
        mut ws: WebSocketStream<S>,
        mut rx: mpsc::Receiver<Vec<f32>>,
    ) -> Result<()> {
        let mut language = self.language();
        let diarize = self.speaker == TranscriptSpeaker::Unknown;
        send(&mut ws, encode(config(&language, diarize))?).await?;
        let mut started = false;
        let mut draining = false;
        let mut deadline = Instant::now() + Duration::from_secs(8);
        let mut progress = Progress::default();
        loop {
            tokio::select! {
                _=tokio::time::sleep_until(deadline)=>return Err(NETWORK),
                frame=ws.next()=>{
                    let msg=frame.ok_or(NETWORK)?.map_err(|_|NETWORK)?;
                    match msg {
                        Message::Binary(data)=>{
                            let event:Value=rmp_serde::from_slice(&data).map_err(|_|PROTOCOL)?;
                            match event["type"].as_str() {
                                Some("session_started") if !started=>started=true,
                                Some("session_done") if draining=>return Ok(()),
                                Some("error")=>return Err("Fish Audio could not transcribe the stream."),
                                Some("configured") if event["ok"]==false=>return Err(PROTOCOL),
                                Some("session_done")=>return Err(NETWORK),
                                _=>self.event(&mut progress,&event)?,
                            }
                            if started && !draining {deadline=Instant::now()+Duration::from_secs(30);}
                        }
                        Message::Ping(_)=>timeout(Duration::from_secs(4),ws.flush()).await.map_err(|_|NETWORK)?.map_err(|_|NETWORK)?,
                        Message::Pong(_)=>(),
                        _=>return Err(NETWORK),
                    }
                }
                block=rx.recv(),if started && !draining=>{
                    if let Some(samples)=block{
                        let current=self.language();
                        if current!=language {
                            send(&mut ws,encode(json!({"type":"configure","language_hints":hints(&current)}))?).await?;
                            language=current;
                        }
                        send(&mut ws,encode(Audio{kind:"audio",data:&pcm(&samples)})?).await?;
                        progress.append(&samples);
                    }else{
                        send(&mut ws,encode(json!({"type":"audio_done"}))?).await?;
                        draining=true;
                        deadline=Instant::now()+Duration::from_secs(8);
                    }
                }
            }
        }
    }
}
async fn send<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    message: Message,
) -> Result<()> {
    timeout(Duration::from_secs(4), ws.send(message))
        .await
        .map_err(|_| NETWORK)?
        .map_err(|_| NETWORK)
}

#[cfg(test)]
#[path = "fish_tests.rs"]
mod tests;
