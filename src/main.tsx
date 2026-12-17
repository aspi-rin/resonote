import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { render } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { resolveLanguage, translator } from "./i18n";
import packageMetadata from "../package.json";
import { InterviewLiveView, InterviewPrepView } from "./interview_ui";
import {
  Icon,
  NumberField,
  RangeField,
  SelectField,
  SettingsSection,
  TextField,
  Toggle,
  formatBytes,
  isTauri,
} from "./ui";
import {
  MeetingNotesProviderSection,
  PROVIDER_PRESETS,
  ProviderErrorNote,
  ProviderTestButton,
  apiKeySecret,
  describeError,
  endpointHost,
  providerDirty,
  providerTestState,
  secretBlocksSave,
  type ProviderFetchProps,
  type ProviderKeyProps,
  type ProviderPreset,
  type ProviderTestProps,
} from "./meeting_notes_ui";
import {
  DEFAULT_MODEL_STATUS,
  DEFAULT_RECORDING_STATUS,
  DEFAULT_SETTINGS,
  DEFAULT_TRANSCRIPTION_STATUS,
  EMPTY_INTERVIEW_PREP,
  type AppSettings,
  type AppSettingsWithoutSecrets,
  type AudioSourceMode,
  type InterviewAssistResponse,
  type InterviewPrepDocument,
  type InterviewTrigger,
  type InterviewTurn,
  type ModelDownloadStatus,
  type PrepQaItem,
  type ProviderKind,
  type RecordingStatus,
  type SecretUpdate,
  type SettingsSecretUpdates,
  type TranscriptDocument,
  type TranscriptSegment,
  type TranscriptSegmentUpdate,
  type TranscriptionStatus,
} from "./types";
import "./styles.css";

type Tab = "interview" | "prep" | "settings";

interface LiveTranscript {
  segments: TranscriptSegment[];
  sessionId: string | null;
}

const KEEP_SECRETS: SettingsSecretUpdates = {
  meetingNotesApiKey: { action: "keep" },
  translationApiKey: { action: "keep" },
};
const NO_TEST_ERRORS: Record<ProviderKind, string | null> = { meetingNotes: null, translation: null };
const NO_FETCHED_MODELS: Record<ProviderKind, string[]> = { meetingNotes: [], translation: [] };
const NO_KEY_DRAFTS: Record<ProviderKind, string | null> = { meetingNotes: null, translation: null };
export const AUTOSAVE_DELAY_MS = 800;
const AUTO_EXTRACT_DEBOUNCE_MS = 450;

function secretUpdates(secrets: Record<ProviderKind, SecretUpdate>): SettingsSecretUpdates {
  return { meetingNotesApiKey: secrets.meetingNotes, translationApiKey: secrets.translation };
}

function saveSettingsPayload(settings: AppSettings, secrets: SettingsSecretUpdates = KEEP_SECRETS) {
  const payload: AppSettingsWithoutSecrets = {
    audio: settings.audio,
    desktop: settings.desktop,
    meetingNotes: {
      endpoint: settings.meetingNotes.endpoint,
      fastMode: settings.meetingNotes.fastMode,
      maxInputCharacters: settings.meetingNotes.maxInputCharacters,
      model: settings.meetingNotes.model,
      requestTimeoutSeconds: settings.meetingNotes.requestTimeoutSeconds,
    },
    transcription: settings.transcription,
    translation: {
      enabled: false,
      endpoint: settings.translation.endpoint,
      model: settings.translation.model,
      targetLanguage: settings.translation.targetLanguage,
    },
  };
  if (settings.fishKeyDraft !== undefined) {
    const value = settings.fishKeyDraft.trim();
    secrets = { ...secrets, fishApiKey: value ? { action: "set", value } : { action: "clear" } };
  }
  return { secrets, settings: payload };
}

export function App() {
  const [tab, setTab] = useState<Tab>("interview");
  const [settings, setSettings] = useState<AppSettings>(DEFAULT_SETTINGS);
  const [confirmed, setConfirmed] = useState<AppSettings>(DEFAULT_SETTINGS);
  const [recording, setRecording] = useState<RecordingStatus>(DEFAULT_RECORDING_STATUS);
  const [model, setModel] = useState<ModelDownloadStatus>(DEFAULT_MODEL_STATUS);
  const [, setTranscription] = useState<TranscriptionStatus>(DEFAULT_TRANSCRIPTION_STATUS);
  const [liveTranscript, setLiveTranscript] = useState<LiveTranscript>({ segments: [], sessionId: null });
  const liveTranscriptSession = useRef<string | null>(null);

  const [prep, setPrep] = useState<InterviewPrepDocument>(EMPTY_INTERVIEW_PREP);
  const [prepConfirmed, setPrepConfirmed] = useState<InterviewPrepDocument>(EMPTY_INTERVIEW_PREP);
  const [prepSaved, setPrepSaved] = useState(false);

  const [assist, setAssist] = useState<InterviewAssistResponse | null>(null);
  const [assistLoading, setAssistLoading] = useState(false);
  const [assistError, setAssistError] = useState<string | null>(null);
  const [selectedTurnId, setSelectedTurnId] = useState<number | null>(null);
  const assistInFlight = useRef(false);
  const lastAutoTurnId = useRef<number>(0);

  const [alwaysOnTop, setAlwaysOnTop] = useState(true);
  const [stealth, setStealth] = useState(true);

  const [version, setVersion] = useState(packageMetadata.version);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [modelTransitioning, setModelTransitioning] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [keyDrafts, setKeyDrafts] = useState<Record<ProviderKind, string | null>>(NO_KEY_DRAFTS);
  const [keyFocused, setKeyFocused] = useState(false);
  const autosaveTimer = useRef<number | null>(null);
  const rejectedSave = useRef<string | null>(null);
  const [testErrors, setTestErrors] = useState<Record<ProviderKind, string | null>>(NO_TEST_ERRORS);
  const [testing, setTesting] = useState<ProviderKind | null>(null);
  const testInFlight = useRef(false);
  const [fetchedModels, setFetchedModels] = useState<Record<ProviderKind, string[]>>(NO_FETCHED_MODELS);
  const [fetchErrors, setFetchErrors] = useState<Record<ProviderKind, string | null>>(NO_TEST_ERRORS);
  const [fetchingModels, setFetchingModels] = useState<ProviderKind | null>(null);
  const fetchInFlight = useRef(false);

  const t = useMemo(
    () => translator(settings.desktop.language === "en-US" ? "en-US" : "zh-CN"),
    [settings.desktop.language],
  );
  const locale = resolveLanguage(settings.desktop.language);

  const apiKeys: Record<ProviderKind, string> = {
    meetingNotes: keyDrafts.meetingNotes ?? settings.meetingNotes.apiKey,
    translation: keyDrafts.translation ?? settings.translation.apiKey,
  };
  const secrets: Record<ProviderKind, SecretUpdate> = {
    meetingNotes: apiKeySecret(apiKeys.meetingNotes, settings.meetingNotes.endpoint, confirmed.meetingNotes),
    translation: apiKeySecret(apiKeys.translation, settings.translation.endpoint, confirmed.translation),
  };
  const blocked: Record<ProviderKind, boolean> = {
    meetingNotes: secretBlocksSave(settings.meetingNotes.endpoint, apiKeys.meetingNotes),
    translation: false,
  };
  const pendingSave = saveSettingsPayload(settings, secretUpdates(secrets));
  const pendingSignature = JSON.stringify(pendingSave);
  const autosaveReady =
    isTauri &&
    pendingSignature !== JSON.stringify(saveSettingsPayload(confirmed)) &&
    rejectedSave.current !== pendingSignature &&
    (!settings.transcription.fishEnabled || !!(settings.fishKeyDraft?.trim() ?? settings.fishKeyConfigured)) &&
    !blocked.meetingNotes &&
    !busy &&
    testing === null &&
    fetchingModels === null;

  const cancelAutosave = () => {
    if (autosaveTimer.current === null) return;
    window.clearTimeout(autosaveTimer.current);
    autosaveTimer.current = null;
  };

  const applyPersisted = (persisted: AppSettings) => {
    rejectedSave.current = null;
    setSettings(persisted);
    setConfirmed(persisted);
  };

  const load = async () => {
    setLoading(true);
    setError(null);
    if (!isTauri) {
      setLoading(false);
      return;
    }
    try {
      const [loadedSettings, loadedRecording, loadedModel, loadedTranscription, loadedPrep, info] =
        await Promise.all([
          invoke<AppSettings>("get_settings"),
          invoke<RecordingStatus>("get_recording_status"),
          invoke<ModelDownloadStatus>("get_model_status"),
          invoke<TranscriptionStatus>("get_transcription_status"),
          invoke<InterviewPrepDocument>("get_interview_prep"),
          invoke<{ version: string }>("app_info"),
        ]);
      // Default English ASR if untouched on first launch of Resonote PP.
      if (loadedSettings.transcription.language === "auto") {
        loadedSettings.transcription.language = "en-US";
      }
      applyPersisted(loadedSettings);
      liveTranscriptSession.current = loadedRecording.sessionId;
      setRecording(loadedRecording);
      setModel(loadedModel);
      setTranscription(loadedTranscription);
      setPrep(loadedPrep);
      setPrepConfirmed(loadedPrep);
      setVersion(info.version);
      // Apply initial window pin + screen-share stealth safely.
      void invoke("set_window_always_on_top", { enabled: true }).catch(() => {});
      void invoke("set_window_stealth", { enabled: true }).catch(() => {});
    } catch (reason) {
      setError(String(reason));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  // Refs for latest state inside event listeners & global hotkey
  const liveSegmentsRef = useRef<TranscriptSegment[]>([]);
  liveSegmentsRef.current = liveTranscript.segments;
  const assistRef = useRef<InterviewAssistResponse | null>(null);
  assistRef.current = assist;
  const settingsRef = useRef<AppSettings>(settings);
  settingsRef.current = settings;

  const requestInterviewAssist = async (
    trigger: InterviewTrigger,
    focusTurnId: number | null,
  ) => {
    if (assistInFlight.current) return;
    if (!settingsRef.current.meetingNotes.model.trim()) {
      setAssistError("请先在「设置 → LLM 对话模型」中配置模型。");
      return;
    }
    const turns: InterviewTurn[] = liveSegmentsRef.current
      .filter((s) => s.status === "complete" && s.text.trim().length > 0)
      .map((s) => ({
        id: s.id,
        speaker: s.speaker ?? "interviewer",
        text: s.text.trim(),
      }));
    if (turns.length === 0) return;

    assistInFlight.current = true;
    setAssistLoading(true);
    if (trigger === "manual") {
      setAssistError(null);
      setSelectedTurnId(focusTurnId);
    }
    try {
      if (!isTauri) return;
      const response = await invoke<InterviewAssistResponse>("generate_interview_assist", {
        request: {
          focusTurnId,
          previousQuestionEn: trigger === "auto" ? (assistRef.current?.questionEn ?? null) : null,
          trigger,
          turns,
        },
      });
      if (response.hasQuestion) {
        setAssist(response);
        setAssistError(null);
        if (response.focusTurnId !== null) setSelectedTurnId(response.focusTurnId);
      } else if (trigger === "manual") {
        setAssistError("当前句未识别到明确面试提问，请点选包含面试官问题的对话句重试。");
      }
    } catch (reason) {
      setAssistError(String(reason));
    } finally {
      assistInFlight.current = false;
      setAssistLoading(false);
    }
  };

  useEffect(() => {
    if (!isTauri) return;
    let disposed = false;
    const subscriptions: UnlistenFn[] = [];
    void Promise.all([
      listen<RecordingStatus>("recording-status", (event) => {
        if (event.payload.sessionId) liveTranscriptSession.current = event.payload.sessionId;
        setRecording(event.payload);
      }),
      listen<ModelDownloadStatus>("model-download-status", (event) => setModel(event.payload)),
      listen<TranscriptionStatus>("transcription-status", (event) => setTranscription(event.payload)),
      listen<TranscriptSegmentUpdate>("transcript-segment", (event) => {
        setLiveTranscript((current) => {
          if (liveTranscriptSession.current !== event.payload.sessionId) return current;
          const segments = current.sessionId === event.payload.sessionId ? current.segments : [];
          return {
            segments: upsertSegment(segments, event.payload.segment),
            sessionId: event.payload.sessionId,
          };
        });
      }),
      listen("interview-hotkey-trigger", () => {
        setTab("interview");
        void requestInterviewAssist("manual", null);
      }),
    ]).then((unlisteners) => {
      if (disposed) unlisteners.forEach((unlisten) => unlisten());
      else subscriptions.push(...unlisteners);
    });
    return () => {
      disposed = true;
      subscriptions.forEach((unlisten) => unlisten());
    };
  }, []);

  // In-window Alt+Space shortcut fallback
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.altKey && event.code === "Space") {
        event.preventDefault();
        setTab("interview");
        void requestInterviewAssist("manual", null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  // Auto-extract interviewer questions as new completed Interviewer segments arrive
  useEffect(() => {
    if (!prep.autoExtract || !settings.meetingNotes.model.trim()) return;
    const completedInterviewer = liveTranscript.segments.filter(
      (s) =>
        s.status === "complete" &&
        s.text.trim().length > 0 &&
        (s.speaker === "interviewer" || s.speaker === "unknown" || s.speaker === undefined),
    );
    const latest = completedInterviewer[completedInterviewer.length - 1];
    if (!latest || latest.id <= lastAutoTurnId.current) return;
    const timer = window.setTimeout(() => {
      lastAutoTurnId.current = latest.id;
      void requestInterviewAssist("auto", latest.id);
    }, AUTO_EXTRACT_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [liveTranscript.segments, prep.autoExtract, settings.meetingNotes.model]);

  useEffect(() => {
    const sessionId = recording.sessionId;
    if (!sessionId) return;
    liveTranscriptSession.current = sessionId;
    lastAutoTurnId.current = 0;
    setLiveTranscript((current) =>
      current.sessionId === sessionId ? current : { segments: [], sessionId },
    );
    if (!isTauri) return;
    void invoke<TranscriptDocument | null>("get_session_transcript", { sessionId })
      .then((document) => {
        if (!document) return;
        setLiveTranscript((current) => {
          if (current.sessionId !== sessionId) return current;
          return { segments: mergeSegments(document.segments, current.segments), sessionId };
        });
      })
      .catch((reason) => console.warn("failed to seed live transcript", reason));
  }, [recording.sessionId]);

  useEffect(() => {
    const root = document.documentElement;
    if (settings.desktop.theme === "system") root.removeAttribute("data-theme");
    else root.dataset.theme = settings.desktop.theme;
    root.lang = locale;
  }, [settings.desktop.theme, locale]);

  // Autosave settings
  useEffect(() => {
    if (!autosaveReady || keyFocused) return;
    const timer = window.setTimeout(() => {
      autosaveTimer.current = null;
      void saveSettings();
    }, AUTOSAVE_DELAY_MS);
    autosaveTimer.current = timer;
    return () => {
      window.clearTimeout(timer);
      if (autosaveTimer.current === timer) autosaveTimer.current = null;
    };
  }, [autosaveReady, keyFocused, pendingSignature]);

  // Autosave prep library
  const prepSignature = JSON.stringify({ ...prep, updatedAt: "" });
  const prepConfirmedSignature = JSON.stringify({ ...prepConfirmed, updatedAt: "" });
  useEffect(() => {
    if (!isTauri || prepSignature === prepConfirmedSignature) return;
    const timer = window.setTimeout(() => {
      void invoke<InterviewPrepDocument>("save_interview_prep", { prep })
        .then((persisted) => {
          setPrep(persisted);
          setPrepConfirmed(persisted);
          setPrepSaved(true);
          window.setTimeout(() => setPrepSaved(false), 1800);
        })
        .catch((reason) => setError(String(reason)));
    }, 500);
    return () => window.clearTimeout(timer);
  }, [prepSignature, prepConfirmedSignature]);

  const update = (mutate: (next: AppSettings) => void) => {
    setSaved(false);
    setSettings((current) => {
      const next = structuredClone(current);
      mutate(next);
      return next;
    });
  };

  const updatePrep = (mutate: (next: InterviewPrepDocument) => void) => {
    setPrepSaved(false);
    setPrep((current) => {
      const next = structuredClone(current);
      mutate(next);
      return next;
    });
  };

  const updateApiKey = (provider: ProviderKind, value: string) => {
    setSaved(false);
    setKeyDrafts((current) => ({ ...current, [provider]: value }));
  };

  const changeEndpoint = (provider: ProviderKind, endpoint: string, preset?: ProviderPreset) => {
    const previous = settings[provider].endpoint;
    if (previous !== endpoint) {
      setFetchedModels((current) => ({ ...current, [provider]: [] }));
      setFetchErrors((current) => ({ ...current, [provider]: null }));
      setTestErrors((current) => ({ ...current, [provider]: null }));
      const from = endpointHost(previous);
      const to = endpointHost(endpoint);
      if (
        from !== to &&
        PROVIDER_PRESETS.some(
          (item) => item.endpoint.startsWith("https:") && [from, to].includes(endpointHost(item.endpoint)),
        )
      ) {
        updateApiKey(provider, "");
      }
    }
    update((next) => {
      next[provider].endpoint = endpoint;
      if (preset) next[provider].model = preset.defaultModel;
      if (provider === "meetingNotes" && preset?.maxInputCharacters !== undefined) {
        next.meetingNotes.maxInputCharacters = preset.maxInputCharacters;
      }
    });
  };

  const saveSettings = async () => {
    cancelAutosave();
    const attempted = pendingSignature;
    setBusy(true);
    setError(null);
    try {
      const persisted = isTauri ? await invoke<AppSettings>("save_settings", pendingSave) : settings;
      applyPersisted(persisted);
      setKeyDrafts(NO_KEY_DRAFTS);
      setSaved(true);
      window.setTimeout(() => setSaved(false), 1800);
    } catch (reason) {
      rejectedSave.current = attempted;
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const focusApiKey = (focused: boolean) => {
    setKeyFocused(focused);
    if (focused) cancelAutosave();
    else if (autosaveReady) void saveSettings();
  };

  const testProvider = async (provider: ProviderKind) => {
    if (testInFlight.current || !isTauri) return;
    cancelAutosave();
    testInFlight.current = true;
    setTesting(provider);
    setError(null);
    setTestErrors((current) => ({ ...current, [provider]: null }));
    try {
      const persisted = await invoke<AppSettings>("test_provider_settings", {
        request: { provider, ...pendingSave },
      });
      applyPersisted(persisted);
      setKeyDrafts(NO_KEY_DRAFTS);
      setSaved(true);
      window.setTimeout(() => setSaved(false), 1800);
    } catch (reason) {
      setTestErrors((current) => ({ ...current, [provider]: describeError(t, reason) }));
    } finally {
      testInFlight.current = false;
      setTesting(null);
    }
  };

  const fetchProviderModels = async (provider: ProviderKind) => {
    if (fetchInFlight.current || testInFlight.current || !isTauri) return;
    fetchInFlight.current = true;
    setFetchingModels(provider);
    setFetchErrors((current) => ({ ...current, [provider]: null }));
    try {
      const models = await invoke<string[]>("list_provider_models", {
        request: { provider, ...pendingSave },
      });
      setFetchedModels((current) => ({ ...current, [provider]: models }));
    } catch (reason) {
      setFetchErrors((current) => ({ ...current, [provider]: describeError(t, reason) }));
    } finally {
      fetchInFlight.current = false;
      setFetchingModels(null);
    }
  };

  const startRecording = async () => {
    setBusy(true);
    setError(null);
    try {
      if (!isTauri) {
        setRecording({ ...DEFAULT_RECORDING_STATUS, phase: "recording" });
        return;
      }
      const persisted = await invoke<AppSettings>("save_settings", pendingSave);
      applyPersisted(persisted);
      setKeyDrafts(NO_KEY_DRAFTS);
      const started = await invoke<RecordingStatus>("start_recording");
      liveTranscriptSession.current = started.sessionId;
      setRecording(started);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const stopRecording = async () => {
    setBusy(true);
    setError(null);
    setRecording((current) => ({ ...current, phase: "stopping" }));
    try {
      if (!isTauri) setRecording(DEFAULT_RECORDING_STATUS);
      else setRecording(await invoke<RecordingStatus>("stop_recording"));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const toggleAlwaysOnTop = () => {
    const next = !alwaysOnTop;
    setAlwaysOnTop(next);
    if (isTauri) {
      void invoke("set_window_always_on_top", { enabled: next }).catch((reason) =>
        setError(String(reason)),
      );
    }
  };

  const toggleStealth = () => {
    const next = !stealth;
    setStealth(next);
    if (isTauri) {
      void invoke("set_window_stealth", { enabled: next }).catch((reason) =>
        setError(String(reason)),
      );
    }
  };

  const importQaText = async (raw: string): Promise<number> => {
    const parsed: PrepQaItem[] = isTauri
      ? await invoke<PrepQaItem[]>("parse_interview_qa_text", { raw })
      : fallbackParseQa(raw);
    if (parsed.length === 0) return 0;
    updatePrep((next) => {
      next.qaItems = [...parsed, ...next.qaItems];
    });
    return parsed.length;
  };

  const importResumeFile = async () => {
    if (!isTauri) return;
    setError(null);
    try {
      const selected = await open({
        directory: false,
        filters: [{ extensions: ["md", "markdown", "txt", "pdf"], name: "Resume" }],
        multiple: false,
        title: "选择简历文件（Markdown / TXT / PDF）",
      });
      if (typeof selected === "string") {
        const text = await invoke<string>("import_resume_file", { path: selected });
        updatePrep((next) => {
          next.resumeText = text;
        });
      }
    } catch (reason) {
      setError(String(reason));
    }
  };

  const installModel = () => {
    if (!isTauri) {
      setModel({ ...model, phase: "downloaded", downloadedBytes: 1, totalBytes: 1 });
      return;
    }
    setError(null);
    void invoke<ModelDownloadStatus>("install_model")
      .then(setModel)
      .catch((reason) => setError(String(reason)));
  };

  const cancelModel = async () => {
    setError(null);
    setModelTransitioning(true);
    try {
      await invoke("cancel_model_install");
    } catch (reason) {
      setError(String(reason));
    } finally {
      setModelTransitioning(false);
    }
  };

  const isActive =
    recording.phase === "recording" ||
    recording.phase === "starting" ||
    recording.phase === "stopping";

  if (loading) {
    return (
      <main class="splash">
        <div class="brand-mark">
          <Icon name="wave" />
        </div>
        <p>正在启动 Resonote PP…</p>
      </main>
    );
  }

  return (
    <div class="app-layout pp-shell">
      <div class="pp-ribbon" aria-hidden="true" />
      <nav class="pp-nav" aria-label="主导航">
        <button
          class={`pp-nav-btn ${tab === "interview" ? "active" : ""}`}
          aria-current={tab === "interview" ? "page" : undefined}
          type="button"
          onClick={() => setTab("interview")}
        >
          面试
        </button>
        <button
          class={`pp-nav-btn ${tab === "prep" ? "active alt-yellow" : ""}`}
          aria-current={tab === "prep" ? "page" : undefined}
          type="button"
          onClick={() => setTab("prep")}
        >
          备战库
        </button>
        <button
          class={`pp-nav-btn ${tab === "settings" ? "active alt-teal" : ""}`}
          aria-current={tab === "settings" ? "page" : undefined}
          type="button"
          onClick={() => setTab("settings")}
        >
          设置
        </button>
      </nav>

      <main
        class={`pp-main ${tab === "interview" ? "fixed-split" : ""}`}
        tabIndex={0}
        aria-label={tab === "interview" ? "面试" : tab === "prep" ? "备战库" : "设置"}
      >
        {error && (
          <div class="pp-error-banner" role="alert">
            <span>{error}</span>
            <button type="button" aria-label="关闭错误" onClick={() => setError(null)}>
              ×
            </button>
          </div>
        )}

        {tab === "interview" && (
          <InterviewLiveView
            assist={assist}
            assistError={assistError}
            assistLoading={assistLoading}
            alwaysOnTop={alwaysOnTop}
            autoExtract={prep.autoExtract}
            busy={busy}
            isActive={isActive}
            liveSegments={liveTranscript.segments}
            modelConfigured={settings.meetingNotes.model.trim().length > 0}
            recording={recording}
            selectedTurnId={selectedTurnId}
            settings={settings}
            stealth={stealth}
            onAskAi={(focusId) => void requestInterviewAssist("manual", focusId ?? null)}
            onOpenSettings={() => setTab("settings")}
            onStart={() => void startRecording()}
            onStop={() => void stopRecording()}
            onToggleAlwaysOnTop={toggleAlwaysOnTop}
            onToggleAutoExtract={() =>
              updatePrep((next) => {
                next.autoExtract = !next.autoExtract;
              })
            }
            onToggleStealth={toggleStealth}
          />
        )}

        {tab === "prep" && (
          <InterviewPrepView
            prep={prep}
            saved={prepSaved}
            onImportQaText={importQaText}
            onImportResumeFile={importResumeFile}
            onUpdatePrep={updatePrep}
          />
        )}

        {tab === "settings" && (
          <InterviewSettingsView
            t={t}
            settings={settings}
            prep={prep}
            recording={recording}
            version={version}
            busy={busy || isActive}
            modelTransitioning={modelTransitioning}
            saved={saved}
            model={model}
            installModel={installModel}
            cancelModel={() => void cancelModel()}
            update={update}
            updatePrep={updatePrep}
            providerFetch={{
              errors: fetchErrors,
              fetch: (provider) => void fetchProviderModels(provider),
              models: fetchedModels,
              running: fetchingModels,
            }}
            providerKeys={{
              blocked,
              changeEndpoint,
              locked: busy || testing !== null || fetchingModels !== null,
              focus: focusApiKey,
              secrets,
              update: updateApiKey,
              values: apiKeys,
            }}
            providerTest={{
              confirmed,
              errors: testErrors,
              running: testing,
              test: (provider) => void testProvider(provider),
            }}
          />
        )}
      </main>
    </div>
  );
}

function InterviewSettingsView({
  t,
  settings,
  prep,
  recording,
  version,
  busy,
  modelTransitioning,
  saved,
  model,
  installModel,
  cancelModel,
  update,
  updatePrep,
  providerFetch,
  providerKeys,
  providerTest,
}: {
  t: ReturnType<typeof translator>;
  settings: AppSettings;
  prep: InterviewPrepDocument;
  recording: RecordingStatus;
  version: string;
  busy: boolean;
  modelTransitioning: boolean;
  saved: boolean;
  model: ModelDownloadStatus;
  installModel: () => void;
  cancelModel: () => void;
  update: (mutate: (next: AppSettings) => void) => void;
  updatePrep: (mutate: (next: InterviewPrepDocument) => void) => void;
  providerFetch: ProviderFetchProps;
  providerKeys: ProviderKeyProps;
  providerTest: ProviderTestProps;
}) {
  const providerState = providerTestState({
    dirty: providerDirty(settings, providerTest.confirmed, "meetingNotes", providerKeys.secrets.meetingNotes),
    failed: providerTest.errors.meetingNotes !== null,
    testing: providerTest.running === "meetingNotes",
    verified: settings.meetingNotes.verified,
  });
  const providerAction = (
    <ProviderTestButton
      disabled={busy || providerKeys.blocked.meetingNotes || providerTest.running !== null}
      error={providerTest.errors.meetingNotes}
      state={providerState}
      t={t}
      test={() => providerTest.test("meetingNotes")}
    />
  );
  const providerStatus = (
    <ProviderErrorNote error={providerTest.errors.meetingNotes} state={providerState} />
  );
  const fetchBlocked = busy || providerKeys.blocked.meetingNotes || providerTest.running !== null;

  return (
    <div class="settings-stack pp-settings-stack">
      <MeetingNotesProviderSection
        action={providerAction}
        blocked={providerKeys.blocked.meetingNotes}
        fetch={providerFetch}
        fetchBlocked={fetchBlocked}
        keys={providerKeys}
        settings={settings}
        status={providerStatus}
        t={t}
        update={update}
      />

      <SettingsSection icon="mic" title="面试提取与独立运行">
        <div class="pp-iso-banner">
          独立应用：<strong>Resonote PP.app</strong>（v{version} · Bundle ID <code>app.resonote.pp</code>，数据与日常 Resonote 完全隔离）。
        </div>
        <Toggle
          label="自动从面试官语流提取提问"
          checked={prep.autoExtract}
          onChange={(checked) =>
            updatePrep((next) => {
              next.autoExtract = checked;
            })
          }
        />
        <div class="form-grid">
          <SelectField
            label="双轨音频模式"
            disabled={busy}
            value={settings.audio.source}
            options={[
              { value: "mixed", label: "双轨分离（系统=Interviewer / 麦克风=Me，推荐）" },
              { value: "system", label: "仅系统音频（纯 Interviewer）" },
              { value: "microphone", label: "仅麦克风（测试自说）" },
            ]}
            onChange={(value) =>
              update((next) => {
                next.audio.source = value as AudioSourceMode;
              })
            }
          />
          <TextField label="全局手动提取热键" readonly value="⌥ + Space（全局可用）" onChange={() => {}} />
          <RangeField
            label="系统音频增益（Interviewer）"
            value={settings.audio.systemGain}
            min={0}
            max={4}
            step={0.1}
            suffix="×"
            onChange={(value) =>
              update((next) => {
                next.audio.systemGain = value;
              })
            }
          />
          <RangeField
            label="麦克风增益（Me）"
            value={settings.audio.microphoneGain}
            min={0}
            max={4}
            step={0.1}
            suffix="×"
            onChange={(value) =>
              update((next) => {
                next.audio.microphoneGain = value;
              })
            }
          />
        </div>
        <div class="pp-meter-mini">
          <span>Interviewer: {Math.round(recording.systemDb)} dB</span>
          <span>Me: {Math.round(recording.microphoneDb)} dB</span>
        </div>
      </SettingsSection>

      <SettingsSection
        icon="archive"
        title="实时语音转写（ASR）"
        action={
          !settings.transcription.fishEnabled && (
            <ModelActionButton
              t={t}
              model={model}
              busy={modelTransitioning}
              install={installModel}
              cancel={cancelModel}
            />
          )
        }
      >
        <div class="form-grid">
          <SelectField
            label="转写引擎"
            disabled={busy}
            value={settings.transcription.fishEnabled ? "fish" : "local"}
            options={[
              { value: "local", label: "本地 oMLX 语音识别" },
              { value: "fish", label: "Fish Audio 实时流式识别" },
            ]}
            onChange={(value) =>
              update((next) => {
                next.transcription.fishEnabled = value === "fish";
              })
            }
          />
          {settings.transcription.fishEnabled && (
            <label class="field">
              <span>Fish Audio API Key</span>
              <input
                type="password"
                autoComplete="off"
                disabled={busy}
                value={settings.fishKeyDraft ?? ""}
                placeholder={settings.fishKeyConfigured ? "已保存密钥（留空保持不变）" : "必填：填写 Fish Audio Key"}
                onInput={(event) => {
                  const value = event.currentTarget.value;
                  update((next) => {
                    next.fishKeyDraft = value || undefined;
                  });
                }}
              />
            </label>
          )}
          {!settings.transcription.fishEnabled && (
            <>
              <TextField
                label="本地 oMLX 端点"
                type="url"
                value={settings.transcription.endpoint}
                onChange={(value) =>
                  update((next) => {
                    next.transcription.endpoint = value;
                  })
                }
              />
              <AsrModelField
                key={settings.transcription.endpoint.trim()}
                endpoint={settings.transcription.endpoint.trim()}
                value={settings.transcription.modelId}
                disabled={busy}
                onChange={(value) =>
                  update((next) => {
                    next.transcription.modelId = value;
                  })
                }
              />
            </>
          )}
          <SelectField
            label="面试识别语言"
            value={settings.transcription.language}
            options={[
              { value: "en-US", label: "English（英文面试推荐）" },
              { value: "auto", label: "自动检测 Auto" },
              { value: "zh-CN", label: "中文" },
            ]}
            onChange={(value) =>
              update((next) => {
                next.transcription.language = value;
              })
            }
          />
        </div>
        {settings.fishKeyConfigured && (
          <button
            type="button"
            class="secondary-button"
            disabled={busy}
            onClick={() =>
              update((next) => {
                next.fishKeyDraft = "";
                next.transcription.fishEnabled = false;
              })
            }
          >
            清除 Fish Audio 密钥
          </button>
        )}
      </SettingsSection>

      <SettingsSection icon="gear" title="外观">
        <div class="form-grid">
          <SelectField
            label="主题模式"
            value={settings.desktop.theme}
            options={[
              { value: "system", label: "跟随系统" },
              { value: "light", label: "浅色（孟菲斯纸白）" },
              { value: "dark", label: "深色（孟菲斯夜空）" },
            ]}
            onChange={(value) =>
              update((next) => {
                next.desktop.theme = value as AppSettings["desktop"]["theme"];
              })
            }
          />
        </div>
      </SettingsSection>

      <div class={`save-bar ${providerKeys.blocked.meetingNotes || saved ? "active" : ""}`}>
        {providerKeys.blocked.meetingNotes && (
          <p class="save-blocked">{t("insecureEndpointBlocked")}</p>
        )}
        <p aria-live="polite" class="save-state">
          {saved && (
            <>
              <Icon name="check" />
              已自动保存
            </>
          )}
        </p>
      </div>
    </div>
  );
}

function AsrModelField({
  endpoint,
  value,
  disabled,
  onChange,
}: {
  endpoint: string;
  value: string;
  disabled: boolean;
  onChange: (id: string) => void;
}) {
  const [ids, setIds] = useState<string[] | null>(null);
  const [failed, setFailed] = useState(false);
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    let disposed = false;
    let pending = false;
    const load = async () => {
      if (pending || !isTauri) return;
      pending = true;
      try {
        const available = await invoke<string[]>("list_transcription_models", { endpoint });
        if (!disposed) {
          setIds(available);
          setFailed(false);
        }
      } catch {
        if (!disposed) {
          setIds(null);
          setFailed(true);
        }
      } finally {
        pending = false;
      }
    };
    const initial = window.setTimeout(load, 250);
    return () => {
      disposed = true;
      window.clearTimeout(initial);
    };
  }, [endpoint, refresh]);

  const missing = ids !== null && !ids.includes(value);
  const options = ids?.includes(value) ? ids : [value, ...(ids ?? [])];
  return (
    <div class="field">
      <SelectField
        label="本地转写模型"
        value={value}
        disabled={disabled || !ids?.length}
        onChange={onChange}
        options={options.map((id) => ({ value: id, label: id, disabled: missing && id === value }))}
      />
      <div>
        <button
          type="button"
          class="icon-button"
          onClick={() => setRefresh((n) => n + 1)}
        >
          <Icon name="refresh" />
          刷新模型
        </button>
      </div>
      <small role="status">
        {failed ? "未连接到本地 oMLX 服务" : ids === null ? "正在读取本地模型…" : !ids.length ? "未发现可用转写模型" : ""}
      </small>
    </div>
  );
}

function ModelActionButton({
  t,
  model,
  busy,
  install,
  cancel,
}: {
  t: ReturnType<typeof translator>;
  model: ModelDownloadStatus;
  busy: boolean;
  install: () => void;
  cancel: () => void;
}) {
  const progress = model.totalBytes > 0 ? Math.min(100, (model.downloadedBytes / model.totalBytes) * 100) : 0;
  const downloaded = model.phase === "downloaded";
  const downloading = model.phase === "downloading";
  const label = downloaded
    ? "VAD 已就绪"
    : downloading
      ? `下载中 ${Math.round(progress)}% · 取消`
      : `下载 VAD · ${formatBytes(model.totalBytes)}`;
  return (
    <button
      type="button"
      class={`model-action-button ${model.phase}`}
      disabled={downloaded || busy}
      onClick={downloading ? cancel : install}
      title={label}
      aria-live="polite"
    >
      {downloading && <i class="model-action-progress" style={{ width: `${progress}%` }} />}
      <span class="model-action-content">
        <span class="model-action-icon" aria-hidden="true">
          <span class={`model-action-icon-state ${downloaded ? "" : "active"}`}>
            <Icon name="download" />
          </span>
          <span class={`model-action-icon-state ready ${downloaded ? "active" : ""}`}>
            <Icon name="check" />
          </span>
        </span>
        <span>{label || t("downloadModel")}</span>
      </span>
    </button>
  );
}

function fallbackParseQa(raw: string): PrepQaItem[] {
  const blocks = raw.split(/\n(?=Q\d*[:：.]|问[:：])/i).map((b) => b.trim()).filter(Boolean);
  return blocks.map((block, idx) => {
    const qMatch = block.match(/^(?:Q\d*[:：.]|问[:：])\s*(.+)/i);
    const aMatch = block.match(/(?:A\d*[:：.]|答[:：])\s*([\s\S]+)/i);
    return {
      id: `qa-local-${Date.now()}-${idx}`,
      tag: "Prep",
      question: (qMatch?.[1] ?? block.split("\n")[0] ?? "").trim(),
      questionZh: "",
      answer: (aMatch?.[1] ?? "").trim(),
    };
  });
}

const SEGMENT_STATUS_RANK: Record<TranscriptSegment["status"], number> = {
  pending: 0,
  processing: 1,
  complete: 2,
  failed: 2,
};
function isNewerSegment(candidate: TranscriptSegment, existing: TranscriptSegment) {
  if (candidate.attempts !== existing.attempts) return candidate.attempts > existing.attempts;
  return SEGMENT_STATUS_RANK[candidate.status] >= SEGMENT_STATUS_RANK[existing.status];
}
function upsertSegment(segments: TranscriptSegment[], incoming: TranscriptSegment) {
  const index = segments.findIndex((segment) => segment.id === incoming.id);
  if (index < 0) return [...segments, incoming].sort((a, b) => a.id - b.id);
  if (!isNewerSegment(incoming, segments[index])) return segments;
  const next = [...segments];
  next[index] = incoming;
  return next;
}
function mergeSegments(fetched: TranscriptSegment[], received: TranscriptSegment[]) {
  const base = [...fetched].sort((a, b) => a.id - b.id);
  return received.reduce(upsertSegment, base);
}

const root = document.getElementById("app");
if (root) render(<App />, root);
