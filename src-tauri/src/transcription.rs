use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use chrono::Utc;
use thiserror::Error;

use crate::{
    asr::{AsrError, OmlxAsrRecognizer},
    audio::{RecoverableWavWriter, TARGET_SAMPLE_RATE, WavError},
    models::{DEFAULT_MODEL_ID, ModelError, ModelManager, is_supported_model},
    session_lifecycle::SessionLifecycle,
    settings::{TranscriptionSettings, TranslationSnapshot},
    vad::SpeechSegment,
};

const DOCUMENT_NAME: &str = "transcript.json";
const WORKER_POLL_INTERVAL: Duration = Duration::from_secs(1);

pub type TranscriptionObserver = Arc<dyn Fn(TranscriptionStatus) + Send + Sync + 'static>;
pub type SegmentObserver = Arc<dyn Fn(TranscriptSegmentUpdate) + Send + Sync + 'static>;
pub type CompletionObserver =
    Arc<dyn Fn(PathBuf, String, TranslationSnapshot, TranscriptSegment) + Send + Sync + 'static>;

#[path = "transcription_delete.rs"]
mod deletion;
#[path = "transcript_document.rs"]
mod document;

pub use document::{
    TranscriptDocument, TranscriptDocumentStatus, TranscriptSegment, TranscriptSegmentStatus,
    TranscriptSegmentUpdate, TranscriptSpeaker, TranscriptionPhase, TranscriptionStatus,
};
use document::{
    asr_language, collect_documents, is_retryable, load_document, sample_to_ms, save_document,
};

pub struct TranscriptionService {
    inner: Arc<TranscriptionInner>,
    wake: crossbeam_channel::Sender<()>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

struct TranscriptionInner {
    known_sessions: Mutex<HashSet<PathBuf>>,
    lifecycle: Arc<SessionLifecycle>,
    manager: Arc<ModelManager>,
    completion_observer: CompletionObserver,
    observer: TranscriptionObserver,
    segment_observer: SegmentObserver,
    status: RwLock<TranscriptionStatus>,
    stop: AtomicBool,
}

impl TranscriptionService {
    pub fn new(manager: Arc<ModelManager>) -> Self {
        Self::with_observers(manager, Arc::new(|_| {}), Arc::new(|_| {}))
    }

    pub fn with_observer(manager: Arc<ModelManager>, observer: TranscriptionObserver) -> Self {
        Self::with_observers(manager, observer, Arc::new(|_| {}))
    }

    pub fn with_observers(
        manager: Arc<ModelManager>,
        observer: TranscriptionObserver,
        segment_observer: SegmentObserver,
    ) -> Self {
        Self::with_completion_observer(
            manager,
            observer,
            segment_observer,
            Arc::new(|_, _, _, _| {}),
            SessionLifecycle::new(),
        )
    }

    pub fn with_completion_observer(
        manager: Arc<ModelManager>,
        observer: TranscriptionObserver,
        segment_observer: SegmentObserver,
        completion_observer: CompletionObserver,
        lifecycle: Arc<SessionLifecycle>,
    ) -> Self {
        let inner = Arc::new(TranscriptionInner {
            completion_observer,
            known_sessions: Mutex::new(HashSet::new()),
            lifecycle,
            manager,
            observer,
            segment_observer,
            status: RwLock::new(TranscriptionStatus::default()),
            stop: AtomicBool::new(false),
        });
        let (wake, receiver) = crossbeam_channel::bounded(1);
        let worker_inner = inner.clone();
        let worker = thread::Builder::new()
            .name("resonote-transcription".to_owned())
            .spawn(move || worker_loop(worker_inner, receiver))
            .expect("failed to start transcription worker");
        Self {
            inner,
            wake,
            worker: Mutex::new(Some(worker)),
        }
    }

    pub fn enqueue(
        &self,
        session_dir: &Path,
        session_id: &str,
        segment: &SpeechSegment,
        settings: &TranscriptionSettings,
        translation: &TranslationSnapshot,
    ) -> Result<TranscriptSegment, TranscriptionError> {
        self.enqueue_for_speaker(
            session_dir,
            session_id,
            segment,
            settings,
            translation,
            TranscriptSpeaker::Unknown,
        )
    }

    pub fn enqueue_for_speaker(
        &self,
        session_dir: &Path,
        session_id: &str,
        segment: &SpeechSegment,
        settings: &TranscriptionSettings,
        translation: &TranslationSnapshot,
        speaker: TranscriptSpeaker,
    ) -> Result<TranscriptSegment, TranscriptionError> {
        self.store_segment_for_speaker(
            session_dir,
            session_id,
            segment,
            settings,
            translation,
            None,
            speaker,
        )
    }

    #[allow(dead_code)]
    pub(crate) fn store_segment(
        &self,
        session_dir: &Path,
        session_id: &str,
        segment: &SpeechSegment,
        settings: &TranscriptionSettings,
        translation: &TranslationSnapshot,
        committed: Option<(String, String)>,
    ) -> Result<TranscriptSegment, TranscriptionError> {
        self.store_segment_for_speaker(
            session_dir,
            session_id,
            segment,
            settings,
            translation,
            committed,
            TranscriptSpeaker::Unknown,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn store_segment_for_speaker(
        &self,
        session_dir: &Path,
        session_id: &str,
        segment: &SpeechSegment,
        settings: &TranscriptionSettings,
        translation: &TranslationSnapshot,
        committed: Option<(String, String)>,
        speaker: TranscriptSpeaker,
    ) -> Result<TranscriptSegment, TranscriptionError> {
        let lock = self.inner.document_lock(session_dir);
        let document_guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = session_dir.join(DOCUMENT_NAME);
        if self.inner.lifecycle.is_deleting(session_dir) || !session_dir.is_dir() {
            return Err(TranscriptionError::MissingSessionDirectory);
        }
        let mut document = if path.exists() {
            let mut document = load_document(&path)?;
            if document.schema_version == 1 && !is_supported_model(&document.model_id) {
                document.schema_version = 2;
                document.endpoint = settings.endpoint.clone();
                document.model_id = settings.model_id.clone();
                document.threads = settings.threads;
                document.unload_after_idle_minutes = settings.unload_after_idle_minutes;
            }
            document.forced_language = settings.language.clone();
            document.translation = translation.clone();
            document
        } else {
            TranscriptDocument {
                endpoint: settings.endpoint.clone(),
                forced_language: settings.language.clone(),
                model_id: settings.model_id.clone(),
                schema_version: 2,
                segments: Vec::new(),
                session_id: session_id.to_owned(),
                status: TranscriptDocumentStatus::Pending,
                threads: settings.threads,
                translation: translation.clone(),
                unload_after_idle_minutes: settings.unload_after_idle_minutes,
                updated_at: Utc::now(),
            }
        };
        if document.session_id != session_id {
            return Err(TranscriptionError::SessionMismatch);
        }
        let id = document
            .segments
            .iter()
            .map(|item| item.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(TranscriptionError::TooManySegments)?;
        let relative_audio = format!("speech/speech-{id:06}.wav");
        let audio_path = session_dir.join(&relative_audio);
        let mut writer = RecoverableWavWriter::create(audio_path, TARGET_SAMPLE_RATE)?;
        writer.append(&segment.samples)?;
        writer.finalize()?;
        let mut item = TranscriptSegment {
            attempts: 0,
            audio_file: relative_audio,
            detected_language: String::new(),
            end_ms: sample_to_ms(segment.end_sample),
            error: None,
            id,
            peak_probability: segment.peak_probability,
            speaker,
            start_ms: sample_to_ms(segment.start_sample),
            status: TranscriptSegmentStatus::Pending,
            text: String::new(),
        };
        if let Some((text, language)) = committed {
            item.text = text;
            item.detected_language = language;
            item.status = TranscriptSegmentStatus::Complete;
            document.status = TranscriptDocumentStatus::Complete;
            document.model_id = crate::fish::MODEL.into();
            document.endpoint = crate::fish::URL.into();
        } else {
            document.status = TranscriptDocumentStatus::Pending;
        }
        document.segments.push(item.clone());
        document.updated_at = Utc::now();
        save_document(&path, &document)?;
        drop(document_guard);
        if item.status == TranscriptSegmentStatus::Complete {
            self.inner.publish_segment(session_id, &item);
            (self.inner.completion_observer)(
                session_dir.to_owned(),
                session_id.to_owned(),
                translation.clone(),
                item.clone(),
            );
            return Ok(item);
        }

        self.inner
            .known_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(session_dir.to_path_buf());
        let _ = self.wake.try_send(());
        self.inner.publish(|status| {
            status.current_session_id = Some(session_id.to_owned());
            status.model_id = Some(settings.model_id.clone());
            status.pending_segments = status.pending_segments.saturating_add(1);
            if status.phase == TranscriptionPhase::Idle {
                status.phase = TranscriptionPhase::WaitingForModel;
            }
        });
        self.inner.publish_segment(session_id, &item);
        Ok(item)
    }

    pub fn update_session_languages(
        &self,
        session_dir: &Path,
        session_id: &str,
        settings: &TranscriptionSettings,
        translation: &TranslationSnapshot,
    ) -> Result<(), TranscriptionError> {
        let path = session_dir.join(DOCUMENT_NAME);
        if !path.exists() {
            return Ok(());
        }
        let lock = self.inner.document_lock(session_dir);
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut document = load_document(&path)?;
        if document.session_id != session_id {
            return Err(TranscriptionError::SessionMismatch);
        }
        document.forced_language = settings.language.clone();
        document.translation = translation.clone();
        document.updated_at = Utc::now();
        save_document(&path, &document)
    }

    pub fn recover_root(&self, root: &Path) -> Result<usize, TranscriptionError> {
        if !root.exists() {
            return Ok(0);
        }
        let mut paths = Vec::new();
        collect_documents(root, 0, &mut paths)?;
        let mut recovered = 0;
        for path in paths {
            let session_dir = path
                .parent()
                .ok_or(TranscriptionError::InvalidDocumentPath)?;
            let lock = self.inner.document_lock(session_dir);
            let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut document = load_document(&path)?;
            let mut changed = false;
            for segment in &mut document.segments {
                if segment.status == TranscriptSegmentStatus::Processing {
                    segment.status = TranscriptSegmentStatus::Pending;
                    changed = true;
                }
            }
            if document.segments.iter().any(is_retryable) {
                if document.schema_version == 1 && !is_supported_model(&document.model_id) {
                    document.schema_version = 2;
                    document.endpoint = crate::settings::DEFAULT_OMLX_ENDPOINT.to_owned();
                    document.model_id = DEFAULT_MODEL_ID.to_owned();
                    changed = true;
                }
                document.status = TranscriptDocumentStatus::Pending;
                self.inner
                    .known_sessions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(session_dir.to_path_buf());
                recovered += 1;
            }
            if changed {
                document.updated_at = Utc::now();
                save_document(&path, &document)?;
            }
        }
        if recovered > 0 {
            let _ = self.wake.try_send(());
        }
        Ok(recovered)
    }

    pub fn status(&self) -> TranscriptionStatus {
        self.inner
            .status
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for TranscriptionService {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = worker.join();
        }
    }
}

impl TranscriptionInner {
    fn document_lock(&self, session_dir: &Path) -> Arc<Mutex<()>> {
        self.lifecycle.session_lock(session_dir)
    }

    fn publish(&self, mutate: impl FnOnce(&mut TranscriptionStatus)) {
        let updated = {
            let mut status = self
                .status
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            mutate(&mut status);
            status.clone()
        };
        (self.observer)(updated);
    }

    fn publish_segment(&self, session_id: &str, segment: &TranscriptSegment) {
        (self.segment_observer)(TranscriptSegmentUpdate {
            segment: segment.clone(),
            session_id: session_id.to_owned(),
        });
    }
}

struct CachedRecognizer {
    endpoint: String,
    language: Option<String>,
    model_id: String,
    recognizer: OmlxAsrRecognizer,
}

fn worker_loop(inner: Arc<TranscriptionInner>, receiver: crossbeam_channel::Receiver<()>) {
    let mut cached: Option<CachedRecognizer> = None;
    while !inner.stop.load(Ordering::Acquire) {
        let _ = receiver.recv_timeout(WORKER_POLL_INTERVAL);
        if inner.stop.load(Ordering::Acquire) {
            break;
        }
        let sessions = inner
            .known_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        for session_dir in sessions {
            if inner.stop.load(Ordering::Acquire) {
                break;
            }
            match process_session(&inner, &session_dir, &mut cached) {
                Ok(false) => {
                    inner
                        .known_sessions
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&session_dir);
                }
                Ok(true) => {}
                Err(error) => inner.publish(|status| {
                    status.error = Some(error.to_string());
                    status.phase = TranscriptionPhase::Failed;
                }),
            }
        }
    }
    drop(cached);
}

/// Returns true while this session still has retryable work.
fn process_session(
    inner: &TranscriptionInner,
    session_dir: &Path,
    cached: &mut Option<CachedRecognizer>,
) -> Result<bool, TranscriptionError> {
    let path = session_dir.join(DOCUMENT_NAME);
    if !path.exists() || inner.lifecycle.is_deleting(session_dir) {
        return Ok(false);
    }
    let lock = inner.document_lock(session_dir);
    let (document, next_id) = {
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let document = load_document(&path)?;
        let next_id = document
            .segments
            .iter()
            .find(|item| is_retryable(item))
            .map(|item| item.id);
        (document, next_id)
    };
    let Some(segment_id) = next_id else {
        return Ok(false);
    };

    match inner.manager.installed_vad_path() {
        Ok(_) => {}
        Err(ModelError::NotInstalled(_)) => {
            inner.publish(|status| {
                status.current_session_id = Some(document.session_id.clone());
                status.model_id = Some(document.model_id.clone());
                status.model_loaded = false;
                status.phase = TranscriptionPhase::WaitingForModel;
            });
            return Ok(true);
        }
        Err(error) => return Err(error.into()),
    }
    ensure_recognizer(inner, &document, cached)?;
    let (audio_path, processing_snapshot) = {
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut latest = load_document(&path)?;
        let item = latest
            .segments
            .iter_mut()
            .find(|item| item.id == segment_id)
            .ok_or(TranscriptionError::SegmentMissing(segment_id))?;
        item.status = TranscriptSegmentStatus::Processing;
        item.attempts += 1;
        item.error = None;
        let audio_path = session_dir.join(&item.audio_file);
        let snapshot = item.clone();
        latest.status = TranscriptDocumentStatus::Processing;
        latest.updated_at = Utc::now();
        save_document(&path, &latest)?;
        (audio_path, snapshot)
    };
    inner.publish_segment(&document.session_id, &processing_snapshot);
    inner.publish(|status| {
        status.current_session_id = Some(document.session_id.clone());
        status.error = None;
        status.model_id = Some(document.model_id.clone());
        status.model_loaded = true;
        status.phase = TranscriptionPhase::Transcribing;
    });
    let result = cached
        .as_mut()
        .expect("recognizer was initialized")
        .recognizer
        .transcribe_wav(&audio_path);

    let (session_id, translation_settings, resolved_snapshot, retryable) = {
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // A session deleted while this segment was transcribing must not be
        // written back to disk. `save_document` also refuses to recreate the
        // session directory; this check drops the result before that error.
        if inner.lifecycle.is_deleting(session_dir) {
            tracing::debug!(
                segment_id,
                "dropped a transcript result for a deleted session"
            );
            return Ok(false);
        }
        let mut latest = load_document(&path)?;
        let item = latest
            .segments
            .iter_mut()
            .find(|item| item.id == segment_id)
            .ok_or(TranscriptionError::SegmentMissing(segment_id))?;
        match result {
            Ok(transcription) => {
                item.detected_language = transcription.language;
                item.error = None;
                item.status = TranscriptSegmentStatus::Complete;
                item.text = transcription.text;
            }
            Err(error) => {
                item.error = Some(error.to_string());
                item.status = TranscriptSegmentStatus::Failed;
            }
        }
        let resolved_snapshot = item.clone();
        let retryable = latest
            .segments
            .iter()
            .filter(|item| is_retryable(item))
            .count();
        let failed = latest
            .segments
            .iter()
            .any(|item| item.status == TranscriptSegmentStatus::Failed);
        latest.status = if retryable > 0 {
            TranscriptDocumentStatus::Pending
        } else if failed {
            TranscriptDocumentStatus::Partial
        } else {
            TranscriptDocumentStatus::Complete
        };
        latest.updated_at = Utc::now();
        save_document(&path, &latest)?;
        (
            latest.session_id,
            latest.translation,
            resolved_snapshot,
            retryable,
        )
    };
    inner.publish_segment(&session_id, &resolved_snapshot);
    if resolved_snapshot.status == TranscriptSegmentStatus::Complete {
        (inner.completion_observer)(
            session_dir.to_path_buf(),
            session_id,
            translation_settings,
            resolved_snapshot.clone(),
        );
    }
    inner.publish(|status| {
        status.pending_segments = retryable;
        if retryable == 0 {
            status.phase = TranscriptionPhase::Idle;
        }
    });
    Ok(retryable > 0)
}

fn ensure_recognizer(
    inner: &TranscriptionInner,
    document: &TranscriptDocument,
    cached: &mut Option<CachedRecognizer>,
) -> Result<(), TranscriptionError> {
    let language = asr_language(&document.forced_language).map(str::to_owned);
    let reusable = cached.as_ref().is_some_and(|recognizer| {
        recognizer.endpoint == document.endpoint
            && recognizer.model_id == document.model_id
            && recognizer.language == language
    });
    if reusable {
        return Ok(());
    }
    *cached = None;
    inner.publish(|status| {
        status.current_session_id = Some(document.session_id.clone());
        status.model_id = Some(document.model_id.clone());
        status.model_loaded = false;
        status.phase = TranscriptionPhase::LoadingModel;
    });
    let recognizer =
        OmlxAsrRecognizer::load(&document.endpoint, &document.model_id, language.as_deref())?;
    *cached = Some(CachedRecognizer {
        endpoint: document.endpoint.clone(),
        language,
        model_id: document.model_id.clone(),
        recognizer,
    });
    inner.publish(|status| status.model_loaded = true);
    Ok(())
}

#[derive(Debug, Error)]
pub enum TranscriptionError {
    #[error(transparent)]
    Asr(#[from] AsrError),
    #[error("transcript document path is invalid")]
    InvalidDocumentPath,
    #[error("failed to access transcript: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse transcript: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error("transcript session directory no longer exists")]
    MissingSessionDirectory,
    #[error("failed to persist transcript: {0}")]
    Persist(#[from] tempfile::PersistError),
    #[error("transcript segment {0} is missing")]
    SegmentMissing(u32),
    #[error("transcript belongs to a different recording session")]
    SessionMismatch,
    #[error("recording contains too many transcript segments")]
    TooManySegments,
    #[error(transparent)]
    Wav(#[from] WavError),
}

#[cfg(test)]
#[path = "transcription_tests.rs"]
mod tests;
