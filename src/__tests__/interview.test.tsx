import { fireEvent, render, screen, waitFor } from "@testing-library/preact";
import { describe, expect, it } from "vitest";
import { App } from "../main";
import { appSettings, scriptAppDefaults, transcriptDocument, transcriptSegment } from "../test/fixtures";
import { callsOf, lastCall, script } from "../test/tauri";
import type { InterviewAssistResponse, PrepQaItem } from "../types";

function renderPpApp() {
  render(<App />);
  return waitFor(() => expect(screen.getByRole("navigation", { name: "主导航" })).toBeTruthy());
}

describe("Resonote PP — English Interview App", () => {
  it("renders streamlined 3-tab navigation without Dot handoff or general history", async () => {
    scriptAppDefaults({
      settings: appSettings((next) => {
        next.meetingNotes.endpoint = "https://api.openai.com/v1";
        next.meetingNotes.model = "gpt-6.2-sol";
        next.meetingNotes.fastMode = true;
      }),
    });

    await renderPpApp();

    expect(screen.getByRole("button", { name: "面试" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "备战库" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "设置" })).toBeTruthy();
    expect(screen.queryByText(/发给 Dot/)).toBeNull();
    expect(screen.getByText("⚡ FAST")).toBeTruthy();
  });

  it("extracts interviewer question with Chinese translation and switches English bullets / full / concise", async () => {
    const segments = [
      transcriptSegment({
        id: 1,
        speaker: "interviewer",
        text: "Could you walk me through a tough production bottleneck you resolved?",
      }),
      transcriptSegment({
        id: 2,
        speaker: "me",
        text: "Sure, during peak traffic our P99 jumped to 1.8 seconds.",
      }),
    ];
    scriptAppDefaults({
      settings: appSettings((next) => {
        next.meetingNotes.endpoint = "https://api.openai.com/v1";
        next.meetingNotes.model = "gpt-6.2-sol";
        next.meetingNotes.fastMode = true;
      }),
      transcript: transcriptDocument(segments),
    });
    script("get_recording_status", () => ({
      audioSource: "mixed",
      capturedSamples: 16000,
      elapsedMs: 65_000,
      error: null,
      fishDraft: "",
      fishDraftInterviewer: "",
      fishDraftMe: "",
      microphoneDb: -32,
      microphoneDevice: "MacBook Pro Mic",
      microphoneWaveform: Array.from({ length: 48 }, () => 0),
      phase: "recording",
      segmentCount: 2,
      sessionDirectory: "/tmp/s1",
      sessionId: "session-1",
      systemDb: -24,
      systemDevice: "System Audio",
      systemWaveform: Array.from({ length: 48 }, () => 0),
      transcriptionError: null,
      vadProbability: 0.7,
    }));

    const mockAssist: InterviewAssistResponse = {
      bullets: [
        "**Context:** Peak traffic pushed P99 to 1.8s.",
        "**Action:** Added local L1 cache + singleflight.",
        "**Result:** Dropped P99 to 120ms and DB QPS by 78%.",
      ],
      fastModeUsed: true,
      focusTurnId: 1,
      hasQuestion: true,
      latencyMs: 420,
      matchedQaId: "qa-1",
      matchedQaLabel: "Q&A #1 · STAR",
      model: "gpt-6.2-sol",
      questionEn: "Can you walk me through a tough production bottleneck you resolved?",
      questionZh: "能讲一个你排查并解决过的棘手线上性能瓶颈案例吗？",
      shortBullets: ["**Spike:** P99 1.8s", "**Fix:** L1 + singleflight", "**Impact:** 120ms"],
      spoken: "During peak traffic our gateway P99 spiked to 1.8 seconds, so I introduced local L1 caching with singleflight and cut P99 to 120ms.",
    };
    script("generate_interview_assist", () => mockAssist);

    await renderPpApp();

    // Dual-track badges appear without timestamps
    await waitFor(() => expect(screen.getByText("Interviewer")).toBeTruthy());
    expect(screen.getByText("Me")).toBeTruthy();

    // Click interviewer turn to extract & answer
    fireEvent.click(screen.getByText(/Could you walk me through/));

    await waitFor(() =>
      expect(screen.getByText("译：能讲一个你排查并解决过的棘手线上性能瓶颈案例吗？")).toBeTruthy(),
    );
    expect(screen.getByText(/Peak traffic pushed P99 to 1.8s/)).toBeTruthy();
    expect(screen.getByText("命中 Q&A #1 · STAR")).toBeTruthy();

    // Toggle to Full spoken English
    fireEvent.click(screen.getByRole("button", { name: "完整口语 Full" }));
    expect(screen.getByText(/introduced local L1 caching with singleflight/)).toBeTruthy();

    // Toggle to ultra-concise English cues
    fireEvent.click(screen.getByRole("button", { name: "更精简" }));
    expect(screen.getByText(/L1 \+ singleflight/)).toBeTruthy();

    // Window stealth and always-on-top toggles call native Tauri commands
    fireEvent.click(screen.getByRole("button", { name: "共享隐身" }));
    expect(lastCall("set_window_stealth")?.args).toEqual({ enabled: false });
    fireEvent.click(screen.getByRole("button", { name: "置顶" }));
    expect(lastCall("set_window_always_on_top")?.args).toEqual({ enabled: false });
  });

  it("imports Q&A cards in Prep Library and toggles Fast Mode across OpenAI, Claude, and DeepSeek", async () => {
    scriptAppDefaults({
      settings: appSettings((next) => {
        next.meetingNotes.endpoint = "https://api.openai.com/v1";
        next.meetingNotes.model = "gpt-6.2-sol";
        next.meetingNotes.fastMode = true;
      }),
    });
    const parsedItems: PrepQaItem[] = [
      {
        answer: "Use bounded backoff and fallback tiers.",
        id: "qa-imported-1",
        question: "How do you ensure LLM reliability?",
        questionZh: "如何保证 LLM 接口稳定性？",
        tag: "Systems",
      },
    ];
    script("parse_interview_qa_text", () => parsedItems);

    await renderPpApp();

    // Open Prep tab & bulk import
    fireEvent.click(screen.getByRole("button", { name: "备战库" }));
    fireEvent.click(screen.getByRole("button", { name: "+ 导入问答" }));
    const importTextarea = screen.getByPlaceholderText(/Walk me through/) as HTMLTextAreaElement;
    fireEvent.input(importTextarea, { target: { value: "Q: How do you ensure LLM reliability?\nA: Use bounded backoff." } });
    fireEvent.click(screen.getByRole("button", { name: "解析并导入" }));

    await waitFor(() => expect(screen.getByText("How do you ensure LLM reliability?")).toBeTruthy());
    expect(callsOf("parse_interview_qa_text")).toHaveLength(1);

    // Open Settings tab and verify Fast Mode dynamic provider behavior
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(screen.getByText('service_tier: "fast"')).toBeTruthy();

    const presetSelect = screen.getByLabelText(/Provider|供应商/) as HTMLSelectElement;
    fireEvent.change(presetSelect, { target: { value: "claude" } });
    await waitFor(() => expect(screen.getByText('speed: "fast"')).toBeTruthy());

    fireEvent.change(presetSelect, { target: { value: "deepseek" } });
    await waitFor(() =>
      expect(screen.getByText(/当前供应商 \/ 模型暂不支持官方 Fast Mode 参数/)).toBeTruthy(),
    );
  });
});
