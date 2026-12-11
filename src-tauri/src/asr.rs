use std::{
    io::Read,
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use reqwest::{
    StatusCode, Url,
    blocking::{Client, multipart},
    redirect,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AsrTranscription {
    pub language: String,
    pub text: String,
}

/// Small synchronous client for oMLX's OpenAI-compatible transcription API.
/// The surrounding worker already owns retry and persistence, so this type only
/// translates one speech-segment WAV into one response.
pub struct OmlxAsrRecognizer {
    client: Client,
    endpoint: Url,
    language: Option<String>,
    model_id: String,
}

impl OmlxAsrRecognizer {
    pub fn load(
        endpoint: &str,
        model_id: &str,
        forced_language: Option<&str>,
    ) -> Result<Self, AsrError> {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return Err(AsrError::MissingModel);
        }
        let endpoint = audio_transcriptions_url(endpoint)?;
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(redirect::Policy::none())
            .build()
            .map_err(|_| AsrError::RequestFailed)?;
        Ok(Self {
            client,
            endpoint,
            language: forced_language.map(str::to_owned),
            model_id: model_id.to_owned(),
        })
    }

    pub fn transcribe_wav(&self, wav_path: &Path) -> Result<AsrTranscription, AsrError> {
        let file = std::fs::read(wav_path).map_err(|source| AsrError::ReadAudio {
            path: wav_path.to_path_buf(),
            source,
        })?;
        let file_name = wav_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("speech.wav")
            .to_owned();
        let mut form = multipart::Form::new()
            .text("model", self.model_id.clone())
            .text("response_format", "json")
            .part(
                "file",
                multipart::Part::bytes(file)
                    .file_name(file_name)
                    .mime_str("audio/wav")
                    .map_err(|_| AsrError::RequestFailed)?,
            );
        if let Some(language) = &self.language {
            form = form.text("language", language.clone());
        }
        let response = self
            .client
            .post(self.endpoint.clone())
            .timeout(REQUEST_TIMEOUT)
            .multipart(form)
            .send()
            .map_err(classify_transport_error)?;
        let status = response.status();
        if status.is_redirection() {
            return Err(AsrError::InvalidEndpoint);
        }
        if !status.is_success() {
            return Err(classify_status(status));
        }
        let body = read_body(response)?;
        let payload: OmlxTranscriptionResponse =
            serde_json::from_slice(&body).map_err(|_| AsrError::InvalidResponse)?;
        Ok(AsrTranscription {
            language: payload.language.unwrap_or_default(),
            text: meaningful_text(&payload.text),
        })
    }
}

#[derive(Deserialize)]
struct OmlxTranscriptionResponse {
    language: Option<String>,
    text: String,
}

/// oMLX lists ASR alongside chat, embedding and speech-synthesis models.
pub fn list_transcription_models(endpoint: &str) -> Result<Vec<String>, AsrError> {
    #[derive(Deserialize)]
    struct Catalog {
        data: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
        model_type: Option<String>,
    }

    let mut url = audio_transcriptions_url(endpoint)?;
    let path = format!(
        "{}/models",
        url.path().trim_end_matches("/audio/transcriptions")
    );
    url.set_path(&path);
    let response = Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|_| AsrError::RequestFailed)?
        .get(url)
        .send()
        .map_err(classify_transport_error)?;
    if !response.status().is_success() {
        return Err(classify_status(response.status()));
    }
    let catalog: Catalog =
        serde_json::from_slice(&read_body(response)?).map_err(|_| AsrError::InvalidResponse)?;
    let mut ids: Vec<_> = catalog
        .data
        .into_iter()
        .filter(|entry| {
            entry.model_type.as_deref() == Some("audio_stt") && !entry.id.trim().is_empty()
        })
        .map(|entry| entry.id)
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

pub fn audio_transcriptions_url(endpoint: &str) -> Result<Url, AsrError> {
    let mut url = Url::parse(endpoint.trim()).map_err(|_| AsrError::InvalidEndpoint)?;
    let host = url.host_str().ok_or(AsrError::InvalidEndpoint)?;
    let usable = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && is_loopback_host(host);
    if !usable {
        return Err(AsrError::InvalidEndpoint);
    }
    let base_path = url.path().trim_end_matches('/');
    let path = if base_path.ends_with("/audio/transcriptions") {
        base_path.to_owned()
    } else if base_path.is_empty() {
        "/audio/transcriptions".to_owned()
    } else {
        format!("{base_path}/audio/transcriptions")
    };
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn read_body(response: reqwest::blocking::Response) -> Result<Vec<u8>, AsrError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(AsrError::ResponseTooLarge);
    }
    let mut body = Vec::new();
    response
        .take((MAX_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|_| AsrError::RequestFailed)?;
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(AsrError::ResponseTooLarge);
    }
    Ok(body)
}

fn classify_transport_error(error: reqwest::Error) -> AsrError {
    if error.is_timeout() {
        AsrError::Timeout
    } else {
        AsrError::RequestFailed
    }
}

fn classify_status(status: StatusCode) -> AsrError {
    match status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => AsrError::Rejected,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => AsrError::Unauthorized,
        StatusCode::NOT_FOUND => AsrError::ModelNotFound,
        StatusCode::TOO_MANY_REQUESTS => AsrError::RateLimited,
        _ if status.is_server_error() => AsrError::Unavailable,
        _ => AsrError::Http(status.as_u16()),
    }
}

/// A VAD false positive or a contentless clip can come back as bare
/// punctuation. Normalizing it lets downstream code use one empty-text check.
fn meaningful_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().any(char::is_alphanumeric) {
        trimmed.to_owned()
    } else {
        String::new()
    }
}

#[derive(Debug, Error)]
pub enum AsrError {
    #[error("oMLX endpoint must be an HTTP URL on localhost or a loopback address")]
    InvalidEndpoint,
    #[error("oMLX returned an unusable transcription payload")]
    InvalidResponse,
    #[error("oMLX transcription model cannot be empty")]
    MissingModel,
    #[error("oMLX does not expose the selected transcription model")]
    ModelNotFound,
    #[error("oMLX transcription request was rate limited")]
    RateLimited,
    #[error("failed to read speech audio {path}: {source}")]
    ReadAudio {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("oMLX rejected the transcription request")]
    Rejected,
    #[error("oMLX transcription request did not reach the local service")]
    RequestFailed,
    #[error("oMLX transcription response exceeded the safety limit")]
    ResponseTooLarge,
    #[error("oMLX transcription request timed out")]
    Timeout,
    #[error("oMLX transcription request was not authorized")]
    Unauthorized,
    #[error("oMLX transcription service is unavailable")]
    Unavailable,
    #[error("oMLX transcription endpoint returned HTTP {0}")]
    Http(u16),
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    use super::*;

    #[test]
    fn builds_the_openai_audio_path_from_an_omlx_base_url() {
        assert_eq!(
            audio_transcriptions_url("http://127.0.0.1:8000/v1")
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8000/v1/audio/transcriptions"
        );
        assert!(audio_transcriptions_url("https://example.com/v1").is_err());
        assert!(audio_transcriptions_url("http://user@localhost:8000/v1").is_err());
    }

    #[test]
    fn posts_the_wav_model_and_language_as_multipart() {
        let (endpoint, request) = serve_once(
            StatusCode::OK,
            r#"{"text":"  测试完成。  ","language":"Chinese"}"#.as_bytes(),
        );
        let directory = tempfile::tempdir().unwrap();
        let audio = directory.path().join("speech.wav");
        std::fs::write(&audio, b"RIFF-test-audio").unwrap();
        let (catalog, list_request) = serve_once(
            StatusCode::OK,
            br#"{"data":[
            {"id":"custom/renamed","model_type":"audio_stt"},
            {"id":"qwen-asr-chat","model_type":"llm"},
            {"id":"voice","model_type":"audio_tts"}
        ]}"#,
        );
        let ids = list_transcription_models(&format!("{catalog}/audio/transcriptions")).unwrap();
        assert_eq!(ids, ["custom/renamed"]);
        assert!(
            list_request
                .recv()
                .unwrap()
                .contains("GET /v1/models HTTP/1.1")
        );
        let recognizer = OmlxAsrRecognizer::load(&endpoint, &ids[0], Some("Chinese")).unwrap();

        let result = recognizer.transcribe_wav(&audio).unwrap();
        let request = request.recv().unwrap();

        assert_eq!(result.text, "测试完成。");
        assert_eq!(result.language, "Chinese");
        assert!(request.contains("POST /v1/audio/transcriptions HTTP/1.1"));
        assert!(request.contains("name=\"model\""));
        assert!(request.contains("custom/renamed"));
        assert!(request.contains("name=\"language\""));
        assert!(request.contains("Chinese"));
        assert!(request.contains("name=\"file\"; filename=\"speech.wav\""));
        assert!(request.contains("RIFF-test-audio"));
    }

    #[test]
    fn never_includes_an_omlx_error_body_in_the_error() {
        let (endpoint, request) = serve_once(
            StatusCode::INTERNAL_SERVER_ERROR,
            br#"{"detail":"private provider traceback"}"#,
        );
        let directory = tempfile::tempdir().unwrap();
        let audio = directory.path().join("speech.wav");
        std::fs::write(&audio, b"RIFF-test-audio").unwrap();
        let recognizer = OmlxAsrRecognizer::load(&endpoint, "asr-model", None).unwrap();

        let error = recognizer.transcribe_wav(&audio).unwrap_err();
        request.recv().unwrap();

        assert!(matches!(error, AsrError::Unavailable));
        assert!(!error.to_string().contains("private provider traceback"));
    }

    #[test]
    fn meaningful_text_empties_punctuation_only_output() {
        assert_eq!(meaningful_text("..."), "");
        assert_eq!(meaningful_text("。。。"), "");
        assert_eq!(meaningful_text("…"), "");
        assert_eq!(meaningful_text(" . , ! "), "");
        assert_eq!(meaningful_text(""), "");
    }

    #[test]
    fn meaningful_text_keeps_any_output_with_a_letter_or_digit() {
        assert_eq!(meaningful_text("こんにちは"), "こんにちは");
        assert_eq!(meaningful_text("OK."), "OK.");
        assert_eq!(meaningful_text("3"), "3");
    }

    fn serve_once(status: StatusCode, body: &'static [u8]) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let mut content_length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap();
                }
                request.push_str(&line);
            }
            let mut payload = vec![0; content_length];
            reader.read_exact(&mut payload).unwrap();
            request.push_str(&String::from_utf8_lossy(&payload));
            sender.send(request).unwrap();
            write!(
                stream,
                "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                status.as_u16(),
                status.canonical_reason().unwrap_or("Error"),
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        });
        (format!("http://{address}/v1"), receiver)
    }
}
