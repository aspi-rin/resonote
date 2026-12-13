# Resonote

Resonote is a local audio recorder and transcription app for macOS 13+, built with Tauri, Silero VAD, and a local [oMLX](https://github.com/jundot/omlx) speech service.

![Resonote — Record, History, and Settings](assets/preview.png)

## Key Features

- **Local Recording**: Captures system-default microphone audio, system audio, or a mix of both, with live source switching during recording.
- **Local Transcription**: Resonote uses sherpa-onnx to run the Silero voice activity detector. It saves speech segments as WAV files. For quiet recordings with sparse speech detection, it also queues windows of up to 10.24 seconds. A loopback-only oMLX endpoint transcribes every selected segment using the speech-to-text model selected from oMLX's advertised catalog (such as `Qwen3-ASR-1.7B-8bit`).
- **Translation**: Translates each completed sentence through a configurable provider (default `http://127.0.0.1:8000/v1` with `Hy-MT2-1.8B`), with on-demand model discovery that filters out non-chat oMLX models.
- **Meeting Notes** (optional): Cleans up a finished transcript and writes a structured summary through its own model provider, guided by reusable global context and per-meeting background notes.
- **Robust Storage**: Saves audio in streaming FLAC or recoverable WAV format, with auto-segmentation (1–1440 min) and auto-recovery after abnormal exits.
- **Privacy First**: Zero telemetry. Local transcription uses loopback only. Fish Audio streaming requires explicit selection and a key.
- **Mac Desktop**: Memphis Design light and dark themes, a compact fixed-width (`380px`) vertically resizable window with an auto-following single-card live transcript, menu bar controls, and launch at login.

## Translation and meeting notes

Choose a provider separately in each section of Settings. Enable translation to edit its settings. Local oMLX remains the default. DeepSeek and custom OpenAI-compatible endpoints are also available.

- **OpenAI** uses [Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) with `gpt-6.2-sol` as the preset.
- **Claude (Anthropic)** uses the native [Messages API](https://platform.claude.com/docs/en/api/messages/create) with `claude-opus-5-5` as the preset.

Enter the corresponding API key in each section. You can refresh the model list or type an ID supported by the selected API. Test the connection to send a short prompt. Model access and billing depend on your provider account. Each section stores one key. Switching to another cloud provider clears that section’s key on autosave.

Cloud translation sends transcript segments to the selected provider. Cloud meeting notes can send transcript text, meeting context and reference material. These settings are independent of audio transcription.

## Mac requirements

Resonote requires macOS 13 or later. Allow Microphone access to record your mic and Screen Recording access to capture system audio through ScreenCaptureKit. The app records audio only.

## Fish Audio streaming (optional)

In Settings choose Fish Audio for transcription, enter a key with `stt:write` access and wait for the settings to save. Start recording as usual. You can skip the oMLX and Silero setup below. Clear the key to switch back to local recognition.

While enabled, every recording (including menu bar and automatic starts) streams the selected audio, including silence, to Fish Audio. Usage can incur charges. Fish detects pauses (700 ms) and labels speakers within a session. Drafts can change. Final text retains speaker labels, with one audio clip per committed turn. A turn can contain several speakers. Labels do not identify people across recordings.

The [real-time API](https://docs.fish.audio/api-reference/endpoint/websocket/asr-realtime) limits session duration to three hours. A failed or interrupted stream leaves local recording running. Missed audio is not uploaded again. Start a new recording to reconnect.

## Quick Start (local transcription)

1. **Start oMLX**: Load a speech-to-text model in oMLX and enter its local API address in Settings (default `http://127.0.0.1:8000/v1`). Choose the transcription model from the IDs advertised by that service. If the model is renamed or removed, refresh the list and select its replacement.
2. **Configure**: Open **Settings** to choose the output directory, audio format, oMLX endpoint, transcription model, and translation settings.
3. **Prepare Voice Detection**: Download the pinned 644 KB Silero VAD asset from the **Transcription model** settings section.
4. **Record**: Go to **Record** and click **Start**. The audio source can be switched while recording; real-time transcripts and translations appear in the live panel.
5. **History**: View transcripts and translations, generate meeting notes for a finished recording, manage recordings, or open output folders in **History**.

## File Structure

Recordings are organized under `year/month/day/Session_ID`:

```text
2026/07/19/20260719T.../
├── session.json              # Recording metadata and segments
├── audio-0000.flac           # Main recording (or .wav)
├── transcript.json           # Transcribed text
├── translation.json          # Translated text and retry state
├── analysis.json             # Meeting context, notes and generation state
└── speech/
    ├── speech-000001.wav     # Segmented voice clips for ASR
    └── speech-000002.wav
```

## Development

### Prerequisites
- Node.js 22+
- Rust 1.87+
- [Tauri 2 Prerequisites](https://v2.tauri.app/start/prerequisites/)

### Commands
```bash
# Install dependencies
npm ci

# Run frontend preview only (with mock data)
npm run dev

# Run application in development mode
npm run tauri dev

# Build production bundle
npm run bundle
```

For architecture details, see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). For release checklists, see [docs/RELEASING.md](docs/RELEASING.md).

## Privacy & Security

- **Local by Default**: Recording files stay on disk. Local mode sends speech segments only to loopback oMLX. Fish mode streams live audio to Fish Audio. Translation and meeting-notes endpoints also default to loopback.
- **Endpoint Payloads**: ASR sends one speech-segment WAV per request. Translation sends one transcript sentence. Meeting notes send transcript text plus global and meeting context.
- **API Keys**: Translation and meeting-notes endpoints take optional API keys, stored locally in `settings.json` and bound to the endpoint they were saved for. Fish Audio uses its own key saved as plaintext in the private settings file. The UI receives only its configured flag. Local recognition expects an unauthenticated oMLX endpoint on loopback. Keys are never written into recording folders or logged.
- **Safe Downloads**: The local Silero VAD asset is pinned and checked against its SHA-256 hash.
- **Legacy ASR Cache**: Upgrades leave old model directories under `~/Library/Application Support/app.resonote.desktop/models/` on macOS. Each old directory also contains its own Silero VAD copy. Run the upgraded Resonote first, click **Prepare Voice Detection**, and wait for **Voice detection ready**; this creates `mlx-community--Qwen3-ASR-1.7B-8bit/omlx-qwen3-asr-1.7b-8bit-silero-vad-1/silero_vad.onnx`. Then quit Resonote and manually remove the legacy `parakeet-tdt-ctc-0.6b-ja-int8`, `qwen3-asr-0.6b-int8`, `qwen3-asr-1.7b-int8`, `funasr-nano-int8`, and `whisper-large-v3-int8` directories if you want to reclaim their disk space.
- **Sandboxed WebView**: Uses minimal Tauri capabilities to restrict unauthorized file system or network access.
