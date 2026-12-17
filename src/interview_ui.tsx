import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { fastModeSpec, hasSpokenContent } from "./meeting_notes_ui";
import { Icon, SelectField, Toggle, formatClock } from "./ui";
import type {
  AppSettings,
  InterviewAnswerStyle,
  InterviewAssistResponse,
  InterviewPrepDocument,
  PrepQaItem,
  RecordingStatus,
  TranscriptSegment,
  TranscriptSpeaker,
} from "./types";

/** Renders `**bold**` segments safely as `<strong>` without HTML injection. */
function renderInlineBold(text: string) {
  const parts = text.split(/(\*\*[^*]+\*\*)/g);
  return parts.map((part, index) => {
    if (part.startsWith("**") && part.endsWith("**") && part.length > 4) {
      return <strong key={index}>{part.slice(2, -2)}</strong>;
    }
    return <span key={index}>{part}</span>;
  });
}

function speakerBadge(speaker: TranscriptSpeaker | undefined) {
  if (speaker === "me") return { className: "spk me", label: "Me" };
  return { className: "spk interviewer", label: "Interviewer" };
}

export interface InterviewLiveViewProps {
  assist: InterviewAssistResponse | null;
  assistError: string | null;
  assistLoading: boolean;
  alwaysOnTop: boolean;
  autoExtract: boolean;
  busy: boolean;
  isActive: boolean;
  liveSegments: TranscriptSegment[];
  modelConfigured: boolean;
  recording: RecordingStatus;
  selectedTurnId: number | null;
  settings: AppSettings;
  stealth: boolean;
  onAskAi: (focusTurnId?: number | null) => void;
  onOpenSettings: () => void;
  onStart: () => void;
  onStop: () => void;
  onToggleAlwaysOnTop: () => void;
  onToggleAutoExtract: () => void;
  onToggleStealth: () => void;
}

export function InterviewLiveView({
  assist,
  assistError,
  assistLoading,
  alwaysOnTop,
  autoExtract,
  busy,
  isActive,
  liveSegments,
  modelConfigured,
  recording,
  selectedTurnId,
  settings,
  stealth,
  onAskAi,
  onOpenSettings,
  onStart,
  onStop,
  onToggleAlwaysOnTop,
  onToggleAutoExtract,
  onToggleStealth,
}: InterviewLiveViewProps) {
  const [answerMode, setAnswerMode] = useState<InterviewAnswerStyle>("bullets");
  const scrollRef = useRef<HTMLDivElement>(null);
  const pinnedToBottom = useRef(true);

  const visibleSegments = liveSegments.filter(
    (segment) => segment.status !== "complete" || hasSpokenContent(segment.text),
  );

  const followLatest = () => {
    const scroller = scrollRef.current;
    if (scroller && pinnedToBottom.current) {
      scroller.scrollTop = scroller.scrollHeight;
    }
  };
  useLayoutEffect(followLatest, [
    visibleSegments.length,
    recording.fishDraftInterviewer,
    recording.fishDraftMe,
    recording.fishDraft,
  ]);
  useEffect(() => {
    const scroller = scrollRef.current;
    if (!scroller || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(followLatest);
    observer.observe(scroller);
    return () => observer.disconnect();
  }, []);

  const fastSpec = fastModeSpec(settings.meetingNotes.endpoint);
  const fastActive = fastSpec.supported && settings.meetingNotes.fastMode;
  const endpointIsLocal = /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])/i.test(
    settings.meetingNotes.endpoint.trim(),
  );
  const fastBadgeLabel = fastActive
    ? "⚡ FAST"
    : !fastSpec.supported && endpointIsLocal
      ? "LOCAL"
      : "STANDARD";

  const latencyLabel = assistLoading
    ? "分析中…"
    : assist && assist.latencyMs > 0
      ? `${(assist.latencyMs / 1000).toFixed(1)}s`
      : settings.meetingNotes.model || "未配置模型";

  const activeBullets = answerMode === "concise" ? assist?.shortBullets ?? [] : assist?.bullets ?? [];
  const hasAnswer = Boolean(assist && assist.hasQuestion);

  return (
    <div class="pp-live-view">
      {/* Top compact status & stealth toggles */}
      <div class="pp-window-bar">
        <span class={`pp-rec-chip ${isActive ? "live" : ""}`}>
          <span class="pp-rec-dot" />
          {isActive ? `REC ${formatClock(recording.elapsedMs)}` : "待机 Ready"}
        </span>
        <div class="pp-win-toggles">
          <button
            class={`pp-mini-chip ${alwaysOnTop ? "on" : ""}`}
            type="button"
            aria-pressed={alwaysOnTop}
            title="窗口始终置顶"
            onClick={onToggleAlwaysOnTop}
          >
            置顶
          </button>
          <button
            class={`pp-mini-chip ${stealth ? "stealth-on" : ""}`}
            type="button"
            aria-pressed={stealth}
            title="屏幕共享时隐藏此窗口"
            onClick={onToggleStealth}
          >
            共享隐身
          </button>
          <button
            class={`pp-mini-chip ${autoExtract ? "auto-on" : ""}`}
            type="button"
            aria-pressed={autoExtract}
            title="从面试官英文语流自动提取提问"
            onClick={onToggleAutoExtract}
          >
            自动提问题
          </button>
        </div>
      </div>

      {recording.transcriptionError && (
        <div class="pp-inline-alert" role="alert">
          {recording.transcriptionError}
        </div>
      )}

      {/* Hero Pinned Card: Extracted Question + ZH Translation + Pure English Answer */}
      <article class="pp-hint-card" aria-live="polite">
        <div class="pp-hint-head">
          <div class="pp-hint-head-left">
            <span class={`pp-badge-fast ${fastActive ? "" : "off"}`}>{fastBadgeLabel}</span>
            {assist?.matchedQaLabel && (
              <span class="pp-badge-match" title={assist.matchedQaLabel}>
                命中 {assist.matchedQaLabel}
              </span>
            )}
          </div>
          <span class="pp-latency-tag">{latencyLabel}</span>
        </div>

        {!modelConfigured ? (
          <div class="pp-empty-hint">
            <p>还没配置 LLM 对话模型，去设置里选 OpenAI / Claude（支持 Fast Mode）即可实时提问题和出英文答案。</p>
            <button class="pp-act-btn on" type="button" onClick={onOpenSettings}>
              去配置模型
            </button>
          </div>
        ) : assistError ? (
          <div class="pp-empty-hint error" role="alert">
            <p>{assistError}</p>
            <button class="pp-act-btn on" type="button" onClick={() => onAskAi(selectedTurnId)}>
              重试提取
            </button>
          </div>
        ) : hasAnswer && assist ? (
          <>
            <div class="pp-extracted-q-box">
              <div class="pp-eq-row">
                <span class="pp-eq-tag">提取问题</span>
                <div class="pp-eq-en">{assist.questionEn}</div>
              </div>
              {assist.questionZh && <div class="pp-eq-zh">译：{assist.questionZh}</div>}
            </div>

            <div class="pp-answer-area">
              <div class="pp-ans-label-row">
                <span class="pp-ans-label">
                  {answerMode === "spoken"
                    ? "English Answer · Natural Spoken"
                    : answerMode === "concise"
                      ? "English Answer · Ultra-Concise"
                      : "English Answer · Key Bullets"}
                </span>
              </div>
              {answerMode === "spoken" ? (
                <p class="pp-ans-spoken">{assist.spoken}</p>
              ) : (
                <ul class="pp-ans-bullets">
                  {activeBullets.map((item, idx) => (
                    <li key={idx}>{renderInlineBold(item)}</li>
                  ))}
                </ul>
              )}
            </div>

            <div class="pp-hint-actions">
              <button
                class={`pp-act-btn ${answerMode === "bullets" ? "on" : ""}`}
                type="button"
                onClick={() => setAnswerMode("bullets")}
              >
                要点 Bullets
              </button>
              <button
                class={`pp-act-btn ${answerMode === "spoken" ? "on" : ""}`}
                type="button"
                onClick={() => setAnswerMode("spoken")}
              >
                完整口语 Full
              </button>
              <button
                class={`pp-act-btn ${answerMode === "concise" ? "on" : ""}`}
                type="button"
                onClick={() => setAnswerMode(answerMode === "concise" ? "bullets" : "concise")}
              >
                更精简
              </button>
              <button
                class="pp-act-btn right"
                disabled={assistLoading}
                type="button"
                onClick={() => onAskAi(selectedTurnId ?? assist.focusTurnId)}
              >
                {assistLoading ? "生成中…" : "重生成"}
              </button>
            </div>
          </>
        ) : (
          <div class="pp-empty-hint">
            <p>
              {assistLoading
                ? "正在从实时英文对话流提取面试官问题并生成英文要点…"
                : isActive
                  ? "正在监听双轨英文对话流（系统音频=Interviewer，麦克风=Me）。检测到面试官提问会自动提取并翻译，或点下方任意对话句 / 按 ⌥Space 立刻作答。"
                  : "点下方按钮开始英文面试双轨录音（建议戴耳机），检测到面试官提问会自动提取、翻译并给出英文要点。"}
            </p>
          </div>
        )}
      </article>

      {/* Live Dual-Track English Transcript Stream */}
      <section class="pp-transcript-box">
        <div class="pp-t-head">
          <span>实时英文对话流（双轨）</span>
          <span class="pp-t-hint">点任意句手动提取</span>
        </div>
        <div
          class="pp-t-scroll"
          ref={scrollRef}
          tabIndex={0}
          aria-label="实时英文对话流"
          onScroll={() => {
            const scroller = scrollRef.current;
            if (scroller) {
              pinnedToBottom.current =
                scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= 2;
            }
          }}
        >
          {visibleSegments.length === 0 &&
          !recording.fishDraftInterviewer &&
          !recording.fishDraftMe &&
          !recording.fishDraft ? (
            <p class="pp-t-empty">
              {isActive ? "等待英文语音输入…" : "开始录音后，系统音频会自动标记为 Interviewer，麦克风自动标记为 Me。"}
            </p>
          ) : (
            <>
              {visibleSegments.map((segment) => {
                const badge = speakerBadge(segment.speaker);
                const isSelected =
                  selectedTurnId === segment.id ||
                  (selectedTurnId === null && assist?.focusTurnId === segment.id);
                const isExtracted = assist?.hasQuestion && assist.focusTurnId === segment.id;
                const displayText =
                  segment.status === "complete"
                    ? segment.text.trim()
                    : segment.status === "failed"
                      ? "转写失败"
                      : "转写中…";
                return (
                  <button
                    key={segment.id}
                    type="button"
                    class={`pp-t-row ${isSelected ? "selected" : ""}`}
                    onClick={() => onAskAi(segment.id)}
                  >
                    <span class="pp-t-meta">
                      <span class={badge.className}>{badge.label}</span>
                      {isExtracted && <span class="pp-q-pill">已提取 Q</span>}
                    </span>
                    <span class="pp-t-text">{displayText}</span>
                  </button>
                );
              })}
              {recording.fishDraftInterviewer && (
                <div class="pp-t-row draft">
                  <span class="pp-t-meta">
                    <span class="spk interviewer">Interviewer</span>
                    <span class="pp-draft-tag">实时</span>
                  </span>
                  <span class="pp-t-text">{recording.fishDraftInterviewer}</span>
                </div>
              )}
              {recording.fishDraftMe && (
                <div class="pp-t-row draft">
                  <span class="pp-t-meta">
                    <span class="spk me">Me</span>
                    <span class="pp-draft-tag">实时</span>
                  </span>
                  <span class="pp-t-text">{recording.fishDraftMe}</span>
                </div>
              )}
              {!recording.fishDraftInterviewer &&
                !recording.fishDraftMe &&
                recording.fishDraft && (
                  <div class="pp-t-row draft">
                    <span class="pp-t-meta">
                      <span class="spk interviewer">Interviewer</span>
                      <span class="pp-draft-tag">实时</span>
                    </span>
                    <span class="pp-t-text">{recording.fishDraft}</span>
                  </div>
                )}
            </>
          )}
        </div>
      </section>

      {/* Sticky Bottom Action Dock */}
      <div class="pp-dock">
        {isActive ? (
          <>
            <button
              class="pp-ask-btn"
              disabled={assistLoading || visibleSegments.length === 0}
              type="button"
              onClick={() => onAskAi(null)}
            >
              <svg
                width="14"
                height="14"
                viewBox="0 0 24 24"
                fill="#FFCE5C"
                stroke="#111111"
                stroke-width="2.4"
                stroke-linejoin="round"
                aria-hidden="true"
              >
                <polygon points="13 2 3 14 12 14 11 22 21 10 12 10 13 2" />
              </svg>
              <span>{assistLoading ? "正在提取并作答…" : "手动提取并作答"}</span>
              <span class="pp-kbd">⌥Space</span>
            </button>
            <button
              class="pp-stop-btn"
              disabled={busy}
              type="button"
              aria-label="停止面试录音"
              title="停止面试录音"
              onClick={onStop}
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                <rect x="5" y="5" width="14" height="14" rx="2" />
              </svg>
            </button>
          </>
        ) : (
          <button class="pp-start-btn" disabled={busy} type="button" onClick={onStart}>
            <span class="pp-start-dot" />
            开始英文面试录音（双轨）
          </button>
        )}
      </div>
    </div>
  );
}

export interface InterviewPrepViewProps {
  prep: InterviewPrepDocument;
  saved: boolean;
  onImportQaText: (raw: string) => Promise<number>;
  onImportResumeFile: () => Promise<void>;
  onUpdatePrep: (mutate: (next: InterviewPrepDocument) => void) => void;
}

export function InterviewPrepView({
  prep,
  saved,
  onImportQaText,
  onImportResumeFile,
  onUpdatePrep,
}: InterviewPrepViewProps) {
  const [subtab, setSubtab] = useState<"qa" | "resume" | "jd">("qa");
  const [query, setQuery] = useState("");
  const [importOpen, setImportOpen] = useState(false);
  const [importText, setImportText] = useState("");
  const [addingManual, setAddingManual] = useState(false);
  const [draftTag, setDraftTag] = useState("STAR");
  const [draftQ, setDraftQ] = useState("");
  const [draftZh, setDraftZh] = useState("");
  const [draftA, setDraftA] = useState("");
  const [notice, setNotice] = useState<string | null>(null);

  const filteredQas = prep.qaItems.filter((item) => {
    const q = query.trim().toLowerCase();
    if (!q) return true;
    return `${item.tag} ${item.question} ${item.questionZh} ${item.answer}`
      .toLowerCase()
      .includes(q);
  });

  const flashNotice = (msg: string) => {
    setNotice(msg);
    window.setTimeout(() => setNotice(null), 2200);
  };

  const handleBulkImport = async () => {
    const raw = importText.trim();
    if (!raw) return;
    const count = await onImportQaText(raw);
    setImportText("");
    setImportOpen(false);
    flashNotice(count > 0 ? `已解析并导入 ${count} 条问答` : "未识别到问答内容");
  };

  const handleManualAdd = () => {
    if (!draftQ.trim() && !draftA.trim()) return;
    const newItem: PrepQaItem = {
      id: `qa-${Date.now().toString(36)}`,
      tag: draftTag.trim() || "Prep",
      question: draftQ.trim(),
      questionZh: draftZh.trim(),
      answer: draftA.trim(),
    };
    onUpdatePrep((next) => {
      next.qaItems = [newItem, ...next.qaItems];
    });
    setDraftQ("");
    setDraftZh("");
    setDraftA("");
    setAddingManual(false);
    flashNotice("已添加预设问答");
  };

  return (
    <div class="pp-prep-view">
      <div class="pp-subtabs" role="tablist">
        <button
          class={`pp-subtab ${subtab === "qa" ? "active" : ""}`}
          role="tab"
          aria-selected={subtab === "qa"}
          type="button"
          onClick={() => setSubtab("qa")}
        >
          预设 Q&amp;A ({prep.qaItems.length})
        </button>
        <button
          class={`pp-subtab ${subtab === "resume" ? "active" : ""}`}
          role="tab"
          aria-selected={subtab === "resume"}
          type="button"
          onClick={() => setSubtab("resume")}
        >
          我的简历
        </button>
        <button
          class={`pp-subtab ${subtab === "jd" ? "active" : ""}`}
          role="tab"
          aria-selected={subtab === "jd"}
          type="button"
          onClick={() => setSubtab("jd")}
        >
          本场 JD
        </button>
      </div>

      {notice && (
        <div class="pp-notice-pill" role="status">
          {notice}
        </div>
      )}

      {subtab === "qa" && (
        <div class="pp-prep-stack">
          <section class="pp-card">
            <div class="pp-card-stripe teal" />
            <div class="pp-card-inner">
              <div class="pp-toolbar-row">
                <input
                  class="pp-search-input"
                  placeholder="搜索问题、关键词或项目名..."
                  value={query}
                  onInput={(event) => setQuery(event.currentTarget.value)}
                />
                <button
                  class="pp-add-btn"
                  type="button"
                  onClick={() => setImportOpen(true)}
                >
                  + 导入问答
                </button>
              </div>
              <div class="pp-toolbar-sub">
                <p class="pp-sec-note">
                  粘贴整理好的英文问答（Q:/A: 格式）批量拆卡；面试命中时优先引用你的数据与表达。
                </p>
                <button
                  class="pp-act-btn"
                  type="button"
                  onClick={() => setAddingManual((prev) => !prev)}
                >
                  {addingManual ? "收起" : "+ 单条新增"}
                </button>
              </div>

              {addingManual && (
                <div class="pp-inline-form">
                  <input
                    class="pp-field-input"
                    placeholder="标签（如 STAR · System / Motivation）"
                    value={draftTag}
                    onInput={(e) => setDraftTag(e.currentTarget.value)}
                  />
                  <input
                    class="pp-field-input"
                    placeholder="英文问题（如 Walk me through a bottleneck...）"
                    value={draftQ}
                    onInput={(e) => setDraftQ(e.currentTarget.value)}
                  />
                  <input
                    class="pp-field-input"
                    placeholder="中文备注（可选）"
                    value={draftZh}
                    onInput={(e) => setDraftZh(e.currentTarget.value)}
                  />
                  <textarea
                    class="pp-field-textarea"
                    rows={3}
                    placeholder="你的英文要点 / 数据 / 表达..."
                    value={draftA}
                    onInput={(e) => setDraftA(e.currentTarget.value)}
                  />
                  <div class="pp-inline-form-actions">
                    <button class="pp-add-btn" type="button" onClick={handleManualAdd}>
                      保存这条问答
                    </button>
                  </div>
                </div>
              )}
            </div>
          </section>

          {filteredQas.length === 0 ? (
            <section class="pp-card">
              <div class="pp-card-inner">
                <p class="pp-sec-note">
                  {prep.qaItems.length === 0
                    ? "备战库还是空的。点「+ 导入问答」直接粘贴你和 ChatGPT 准备好的 Q&A，或点「+ 单条新增」。"
                    : "没有匹配的预设问答。"}
                </p>
              </div>
            </section>
          ) : (
            <div class="pp-qa-list">
              {filteredQas.map((item, idx) => (
                <article class="pp-qa-card" key={item.id}>
                  <div class="pp-qa-top">
                    <span
                      class={`pp-qa-tag ${idx % 3 === 1 ? "teal" : idx % 3 === 2 ? "yellow" : ""}`}
                    >
                      {item.tag || "Prep"}
                    </span>
                    <div class="pp-qa-top-right">
                      <span class="pp-qa-num">Q&amp;A #{idx + 1}</span>
                      <button
                        class="pp-qa-del"
                        type="button"
                        aria-label={`删除 ${item.question}`}
                        title="删除"
                        onClick={() =>
                          onUpdatePrep((next) => {
                            next.qaItems = next.qaItems.filter((qa) => qa.id !== item.id);
                          })
                        }
                      >
                        <Icon name="trash" />
                      </button>
                    </div>
                  </div>
                  <div class="pp-qa-q">{item.question}</div>
                  {item.questionZh && <div class="pp-qa-zh">译：{item.questionZh}</div>}
                  <div class="pp-qa-a">{item.answer}</div>
                </article>
              ))}
            </div>
          )}
        </div>
      )}

      {subtab === "resume" && (
        <section class="pp-card">
          <div class="pp-card-stripe yellow" />
          <div class="pp-card-inner">
            <div class="pp-sec-head">
              <div class="pp-sec-title">
                <span class="pp-sec-icon yellow">
                  <Icon name="book" />
                </span>
                <h2>我的简历</h2>
              </div>
              <button
                class="pp-act-btn on"
                type="button"
                onClick={() => void onImportResumeFile()}
              >
                导入 MD / PDF
              </button>
            </div>
            <Toggle
              label="生成英文答案时自动参考简历"
              checked={prep.includeResume}
              onChange={(checked) =>
                onUpdatePrep((next) => {
                  next.includeResume = checked;
                })
              }
            />
            <label class="pp-field-group">
              <span class="pp-field-label">
                <span>简历内容（纯文本 / Markdown）</span>
                <span>{prep.resumeText.length} / 20,000 字</span>
              </span>
              <textarea
                class="pp-field-textarea"
                rows={13}
                placeholder="直接粘贴你的英文或中文简历，或点右上角导入 .md / .txt / .pdf 文件..."
                value={prep.resumeText}
                onInput={(event) => {
                  const value = event.currentTarget.value;
                  onUpdatePrep((next) => {
                    next.resumeText = value;
                  });
                }}
              />
            </label>
          </div>
        </section>
      )}

      {subtab === "jd" && (
        <section class="pp-card">
          <div class="pp-card-stripe" />
          <div class="pp-card-inner">
            <label class="pp-field-group">
              <span class="pp-field-label">目标公司 / 岗位</span>
              <input
                class="pp-field-input"
                placeholder="例如：Senior AI Systems Engineer (English Round)"
                value={prep.jdTitle}
                onInput={(event) => {
                  const value = event.currentTarget.value;
                  onUpdatePrep((next) => {
                    next.jdTitle = value;
                  });
                }}
              />
            </label>
            <label class="pp-field-group">
              <span class="pp-field-label">岗位 JD 与本场侧重点</span>
              <textarea
                class="pp-field-textarea"
                rows={7}
                placeholder="粘贴目标岗位 JD、面试轮次重点（如 Hiring Manager / System Design / Behavioral）..."
                value={prep.jdBody}
                onInput={(event) => {
                  const value = event.currentTarget.value;
                  onUpdatePrep((next) => {
                    next.jdBody = value;
                  });
                }}
              />
            </label>
            <SelectField
              label="英文答案默认形式"
              value={prep.defaultStyle}
              options={[
                { value: "bullets", label: "简洁英文要点 Bullets（防念稿，推荐）" },
                { value: "spoken", label: "完整自然英文口语 Full Spoken" },
                { value: "concise", label: "极简英文关键词 Keywords Only" },
              ]}
              onChange={(value) =>
                onUpdatePrep((next) => {
                  next.defaultStyle = value as InterviewAnswerStyle;
                })
              }
            />
          </div>
        </section>
      )}

      {saved && <p class="pp-saved-foot">✓ 已自动保存到本地备战库</p>}

      {importOpen && (
        <div class="pp-modal-mask" role="dialog" aria-modal="true" aria-label="粘贴导入预设问答">
          <div class="pp-modal-box">
            <h3>粘贴导入预设问答</h3>
            <p class="pp-sec-note">
              按 <code>Q:</code> / <code>A:</code>（或 <code>问：</code> / <code>答：</code>）格式粘贴，自动解析成多张卡片：
            </p>
            <textarea
              class="pp-field-textarea"
              rows={8}
              placeholder={"Q: Walk me through a tough production bottleneck you resolved.\nA: Peak P99 hit 1.8s -> L1 cache + singleflight -> P99 120ms, DB QPS -78%."}
              value={importText}
              onInput={(e) => setImportText(e.currentTarget.value)}
            />
            <div class="pp-modal-actions">
              <button
                class="pp-act-btn"
                type="button"
                onClick={() => setImportOpen(false)}
              >
                取消
              </button>
              <button class="pp-add-btn" type="button" onClick={() => void handleBulkImport()}>
                解析并导入
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
