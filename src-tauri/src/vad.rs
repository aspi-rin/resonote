use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sherpa_onnx::{SileroVadModelConfig, VadModelConfig, VoiceActivityDetector};
use thiserror::Error;

use crate::audio::{TARGET_SAMPLE_RATE, rms_db};

pub const VAD_FRAME_SAMPLES: usize = 512;
const FALLBACK_ACTIVE_DB: f32 = -50.0;
const FALLBACK_COVERAGE_RATIO: f32 = 0.6;
const FALLBACK_MAX_INPUT_DB: f32 = -35.0;
const FALLBACK_MIN_ACTIVE_SAMPLES: usize = TARGET_SAMPLE_RATE as usize / 4;
const FALLBACK_MIN_INPUT_DB: f32 = -55.0;
const FALLBACK_WINDOW_FRAMES: usize = 320;
const FALLBACK_WINDOW_SAMPLES: usize = VAD_FRAME_SAMPLES * FALLBACK_WINDOW_FRAMES;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VadConfig {
    pub activation_threshold: f32,
    pub max_segment_ms: u32,
    pub min_silence_ms: u32,
    pub min_speech_ms: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            activation_threshold: 0.5,
            max_segment_ms: 30_000,
            min_silence_ms: 500,
            min_speech_ms: 250,
        }
    }
}

impl VadConfig {
    pub fn validate(&self) -> Result<(), VadError> {
        if !self.activation_threshold.is_finite()
            || !(0.0..=1.0).contains(&self.activation_threshold)
        {
            return Err(VadError::InvalidConfig(
                "activationThreshold must be between 0 and 1".to_owned(),
            ));
        }
        if self.min_speech_ms == 0 || self.min_silence_ms == 0 {
            return Err(VadError::InvalidConfig(
                "minimum speech and silence durations must be positive".to_owned(),
            ));
        }
        if self.max_segment_ms < self.min_speech_ms {
            return Err(VadError::InvalidConfig(
                "maxSegmentMs cannot be shorter than minSpeechMs".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechSegment {
    pub end_sample: u64,
    pub peak_probability: f32,
    pub samples: Vec<f32>,
    pub start_sample: u64,
}

impl SpeechSegment {
    pub fn duration_ms(&self) -> u64 {
        (self.end_sample - self.start_sample).saturating_mul(1_000) / u64::from(TARGET_SAMPLE_RATE)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VadOutput {
    pub latest_probability: f32,
    pub segments: Vec<SpeechSegment>,
}

pub struct VoiceActivitySegmenter {
    detector: VoiceActivityDetector,
    detector_sample_offset: u64,
    latest_probability: f32,
    pending: VecDeque<f32>,
    processed_samples: u64,
    window_samples: Vec<f32>,
    window_silero_segments: Vec<SpeechSegment>,
    window_start_sample: u64,
}

impl VoiceActivitySegmenter {
    pub fn new(config: VadConfig, model_path: &Path, threads: u16) -> Result<Self, VadError> {
        config.validate()?;
        let model = model_path
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| VadError::NonUnicodePath(model_path.to_path_buf()))?;
        let detector_config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(model),
                threshold: config.activation_threshold,
                min_silence_duration: config.min_silence_ms as f32 / 1_000.0,
                min_speech_duration: config.min_speech_ms as f32 / 1_000.0,
                window_size: VAD_FRAME_SAMPLES as i32,
                max_speech_duration: config.max_segment_ms as f32 / 1_000.0,
            },
            sample_rate: TARGET_SAMPLE_RATE as i32,
            num_threads: i32::from(threads.clamp(1, 16)),
            provider: Some("cpu".to_owned()),
            ..VadModelConfig::default()
        };
        let buffer_seconds = (config.max_segment_ms as f32 / 1_000.0 + 5.0).max(10.0);
        let detector = VoiceActivityDetector::create(&detector_config, buffer_seconds)
            .ok_or(VadError::CreateDetector)?;
        Ok(Self {
            detector,
            detector_sample_offset: 0,
            latest_probability: 0.0,
            pending: VecDeque::with_capacity(VAD_FRAME_SAMPLES * 2),
            processed_samples: 0,
            window_samples: Vec::with_capacity(FALLBACK_WINDOW_SAMPLES),
            window_silero_segments: Vec::new(),
            window_start_sample: 0,
        })
    }

    pub fn push(&mut self, samples: &[f32]) -> VadOutput {
        self.pending.extend(samples.iter().copied().map(sanitize));
        let mut segments = Vec::new();
        while self.pending.len() >= VAD_FRAME_SAMPLES {
            let frame: Vec<f32> = self.pending.drain(..VAD_FRAME_SAMPLES).collect();
            self.window_samples.extend_from_slice(&frame);
            self.detector.accept_waveform(&frame);
            self.processed_samples = self.processed_samples.saturating_add(frame.len() as u64);
            self.latest_probability = if self.detector.detected() { 1.0 } else { 0.0 };
            self.window_silero_segments.extend(self.drain_segments());
            if self.window_samples.len() >= FALLBACK_WINDOW_SAMPLES {
                self.detector.flush();
                self.window_silero_segments.extend(self.drain_segments());
                segments.extend(self.finish_window());
                self.detector.reset();
                self.detector_sample_offset = self.processed_samples;
                self.latest_probability = 0.0;
            }
        }
        VadOutput {
            latest_probability: self.latest_probability,
            segments,
        }
    }

    pub fn finish(&mut self) -> VadOutput {
        if !self.pending.is_empty() {
            let valid = self.pending.len();
            let mut frame = vec![0.0; VAD_FRAME_SAMPLES];
            for item in frame.iter_mut().take(valid) {
                *item = self.pending.pop_front().unwrap_or_default();
            }
            self.window_samples.extend_from_slice(&frame[..valid]);
            self.detector.accept_waveform(&frame);
            self.processed_samples = self.processed_samples.saturating_add(valid as u64);
        }
        self.detector.flush();
        self.window_silero_segments.extend(self.drain_segments());
        self.latest_probability = 0.0;
        VadOutput {
            latest_probability: 0.0,
            segments: self.finish_window(),
        }
    }

    pub fn reset(&mut self) {
        self.detector.reset();
        self.detector_sample_offset = 0;
        self.latest_probability = 0.0;
        self.pending.clear();
        self.processed_samples = 0;
        self.window_samples.clear();
        self.window_silero_segments.clear();
        self.window_start_sample = 0;
    }

    pub fn processed_samples(&self) -> u64 {
        self.processed_samples
    }

    fn finish_window(&mut self) -> Vec<SpeechSegment> {
        let samples = std::mem::take(&mut self.window_samples);
        let silero_segments = std::mem::take(&mut self.window_silero_segments);
        let start_sample = self.window_start_sample;
        self.window_start_sample = self.processed_samples;
        self.window_samples = Vec::with_capacity(FALLBACK_WINDOW_SAMPLES);
        select_window_segments(start_sample, samples, silero_segments)
    }

    fn drain_segments(&self) -> Vec<SpeechSegment> {
        let mut output = Vec::new();
        while let Some(segment) = self.detector.front() {
            let start = self
                .detector_sample_offset
                .saturating_add(u64::try_from(segment.start()).unwrap_or_default());
            let available = self.processed_samples.saturating_sub(start) as usize;
            let samples = segment.samples()[..segment.samples().len().min(available)].to_vec();
            let end = start.saturating_add(samples.len() as u64);
            if !samples.is_empty() {
                output.push(SpeechSegment {
                    end_sample: end,
                    peak_probability: 1.0,
                    samples,
                    start_sample: start,
                });
            }
            drop(segment);
            self.detector.pop();
        }
        output
    }
}

fn select_window_segments(
    window_start_sample: u64,
    samples: Vec<f32>,
    silero_segments: Vec<SpeechSegment>,
) -> Vec<SpeechSegment> {
    if samples.is_empty() {
        return silero_segments;
    }
    let input_db = rms_db(&samples);
    let active_samples = samples
        .chunks(VAD_FRAME_SAMPLES)
        .filter(|frame| rms_db(frame) >= FALLBACK_ACTIVE_DB)
        .map(<[f32]>::len)
        .sum::<usize>();
    let window_end_sample = window_start_sample.saturating_add(samples.len() as u64);
    let covered_samples = silero_segments
        .iter()
        .map(|segment| {
            segment
                .end_sample
                .min(window_end_sample)
                .saturating_sub(segment.start_sample.max(window_start_sample))
        })
        .sum::<u64>() as usize;
    let coverage = if active_samples == 0 {
        1.0
    } else {
        covered_samples as f32 / active_samples as f32
    };
    let needs_fallback = (FALLBACK_MIN_INPUT_DB..=FALLBACK_MAX_INPUT_DB).contains(&input_db)
        && active_samples >= FALLBACK_MIN_ACTIVE_SAMPLES
        && coverage < FALLBACK_COVERAGE_RATIO;
    if needs_fallback {
        vec![SpeechSegment {
            end_sample: window_end_sample,
            peak_probability: 1.0,
            samples,
            start_sample: window_start_sample,
        }]
    } else {
        silero_segments
    }
}

fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VadError {
    #[error("sherpa-onnx could not create the Silero VAD detector")]
    CreateDetector,
    #[error("invalid VAD configuration: {0}")]
    InvalidConfig(String),
    #[error("VAD model path is not valid Unicode: {0}")]
    NonUnicodePath(PathBuf),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_threshold_and_durations() {
        let mut config = VadConfig {
            activation_threshold: 1.1,
            ..VadConfig::default()
        };
        assert!(config.validate().is_err());
        config = VadConfig {
            max_segment_ms: 100,
            min_speech_ms: 200,
            ..VadConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn reports_segment_duration_in_milliseconds() {
        let segment = SpeechSegment {
            start_sample: 8_000,
            end_sample: 16_000,
            peak_probability: 1.0,
            samples: vec![],
        };
        assert_eq!(segment.duration_ms(), 500);
    }

    #[test]
    fn quiet_window_falls_back_when_silero_misses_most_activity() {
        let samples = vec![0.006; FALLBACK_WINDOW_SAMPLES];
        let silero = vec![speech_segment(16_000, 32_000)];

        let selected = select_window_segments(0, samples, silero);

        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].start_sample, 0);
        assert_eq!(selected[0].end_sample, FALLBACK_WINDOW_SAMPLES as u64);
        assert_eq!(selected[0].samples.len(), FALLBACK_WINDOW_SAMPLES);
    }

    #[test]
    fn quiet_window_keeps_silero_when_it_covers_the_activity() {
        let samples = vec![0.006; FALLBACK_WINDOW_SAMPLES];
        let silero = vec![speech_segment(0, (FALLBACK_WINDOW_SAMPLES * 4 / 5) as u64)];

        let selected = select_window_segments(0, samples, silero.clone());

        assert_eq!(selected, silero);
    }

    #[test]
    fn loud_window_keeps_silero_segmentation() {
        let samples = vec![0.1; FALLBACK_WINDOW_SAMPLES];
        let silero = vec![speech_segment(16_000, 32_000)];

        let selected = select_window_segments(0, samples, silero.clone());

        assert_eq!(selected, silero);
    }

    #[test]
    fn silent_window_does_not_create_a_fallback_segment() {
        let selected = select_window_segments(0, vec![0.0; FALLBACK_WINDOW_SAMPLES], Vec::new());

        assert!(selected.is_empty());
    }

    #[test]
    fn fallback_segment_preserves_the_window_offset() {
        let start = FALLBACK_WINDOW_SAMPLES as u64;
        let samples = vec![0.006; TARGET_SAMPLE_RATE as usize * 3];

        let selected = select_window_segments(start, samples.clone(), Vec::new());

        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].start_sample, start);
        assert_eq!(selected[0].end_sample, start + samples.len() as u64);
    }

    fn speech_segment(start_sample: u64, end_sample: u64) -> SpeechSegment {
        SpeechSegment {
            end_sample,
            peak_probability: 1.0,
            samples: vec![0.1; (end_sample - start_sample) as usize],
            start_sample,
        }
    }
}
