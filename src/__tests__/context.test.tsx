import { fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { useState } from "preact/hooks";
import { describe, expect, it } from "vitest";
import { translator } from "../i18n";
import { CONTEXT_CHARACTER_LIMIT, TagInput } from "../meeting_notes_ui";
import { SESSION_ID, analysisView, errorPayload, globalContent, globalContextDocument, historyEntry, meetingContent, scriptAppDefaults } from "../test/fixtures";
import { contextField, expandSession, openTab, renderApp, selectDetailTab, settingsSection, typeInto } from "../test/render";
import { callsOf, lastCall, script, scriptFailure } from "../test/tauri";
import type { GlobalContextContent, MeetingContextContent } from "../types";

const t = translator("en-US");
const ADD = `+ ${t("listAdd")}`;
const person = (name: string, id = "") => ({ aliases: [], canonicalName: name, commonAsrErrors: [], description: "", id });

function characterCount(scope: HTMLElement) {
  const text = scope.querySelector(".context-count")?.textContent ?? "";
  const match = text.match(/(\d+)\s*\/\s*(\d+)/);
  if (!match) throw new Error(`no character count in: ${text}`);
  return { characters: Number(match[1]), limit: Number(match[2]) };
}

function Tags() {
  const [values, setValues] = useState(["Alex"]);
  return <TagInput label="Aliases" t={t} values={values} onChange={setValues} />;
}

function enterTag(input: HTMLElement, text: string) {
  typeInto(input, text);
  fireEvent.keyDown(input, { key: "Enter" });
}

describe("Enter alias tags", () => {
  it("commits trimmed tags on Enter, keeps commas as part of a name and ignores blank/duplicate entries", () => {
    render(<Tags />);
    const input = screen.getByLabelText("Aliases") as HTMLInputElement;
    enterTag(input, "  AC, Jr.  ");
    expect(screen.getByRole("button", { name: "Remove: AC, Jr." })).toBeTruthy();
    expect(input.value).toBe("");
    enterTag(input, "alex");
    enterTag(input, "  ");
    expect(screen.getAllByRole("button")).toHaveLength(2);
    expect(input.value).toBe("");
  });

  it("waits for Chinese IME confirmation and accepts the next Enter", () => {
    render(<Tags />);
    const input = screen.getByLabelText("Aliases");
    fireEvent.compositionStart(input);
    typeInto(input, "小张");
    fireEvent.keyDown(input, { key: "Enter", isComposing: true, keyCode: 229 });
    expect(screen.queryByRole("button", { name: "Remove: 小张" })).toBeNull();
    fireEvent.compositionEnd(input);
    fireEvent.keyDown(input, { key: "Enter", keyCode: 229 });
    expect(screen.queryByRole("button", { name: "Remove: 小张" })).toBeNull();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.getByRole("button", { name: "Remove: 小张" })).toBeTruthy();
  });

  it("commits a pending entry on blur, removes individual chips and supports empty-input Backspace", () => {
    render(<Tags />);
    const input = screen.getByLabelText("Aliases");
    typeInto(input, "AC");
    fireEvent.blur(input);
    expect(screen.getByRole("button", { name: "Remove: AC" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Remove: Alex" }));
    fireEvent.keyDown(input, { key: "Backspace" });
    expect(screen.queryAllByRole("button")).toHaveLength(0);
  });
});

describe("simplified global background", () => {
  it("has four sections, shows removed legacy data as text and saves current revision and ids", async () => {
    scriptAppDefaults({ globalContext: globalContextDocument({ content: globalContent({ recurringPeople: [{ ...person("张三", "person-1"), aliases: ["小张"], commonAsrErrors: ["章三"] }], rolesAndAffiliations: ["Product lead"] }), revision: 4 }) });
    await renderApp(t);
    openTab(t, "settings");
    expect(contextField(t("contextIdentity"))).toBeTruthy();
    const people = contextField(t("contextRecurringPeople"));
    expect(contextField(t("contextGlossary"))).toBeTruthy();
    expect((screen.getByLabelText(t("contextFreeText")) as HTMLTextAreaElement).value).toContain("Product lead");
    expect(screen.queryByLabelText(t("contextTimezone"))).toBeNull();
    expect(screen.queryByRole("button", { name: t("extractFromText") })).toBeNull();
    expect(callsOf("save_global_context")).toHaveLength(0);
    fireEvent.click(within(people).getByRole("button", { name: "Remove: 章三" }));
    fireEvent.click(within(people).getByRole("button", { name: ADD }));
    const added = within(people).getAllByRole("listitem")[1];
    typeInto(within(added).getByLabelText(t("contextCanonicalName")), "Alex Chen");
    const aliases = within(added).getByLabelText(t("contextAliases"));
    enterTag(aliases, "Alex");
    typeInto(aliases, "AC, Jr.");
    fireEvent.blur(aliases);
    fireEvent.click(screen.getByRole("button", { name: t("saveGlobalContext") }));
    await waitFor(() => expect(callsOf("save_global_context")).toHaveLength(1));
    const call = lastCall("save_global_context");
    expect(call?.args.expectedGlobalContextRevision).toBe(4);
    const content = call?.args.content as GlobalContextContent;
    expect(content.recurringPeople.map((entry) => entry.id)).toEqual(["person-1", ""]);
    expect(content.recurringPeople[0].aliases).toEqual(["小张"]);
    expect(content.recurringPeople[0].commonAsrErrors).toEqual([]);
    expect(content.recurringPeople[1]).toMatchObject({ aliases: ["Alex", "AC, Jr."], canonicalName: "Alex Chen" });
    expect(content.rolesAndAffiliations).toEqual([]);
    expect(content.freeText).toContain("Product lead");
  });

  it("reorders, edits and removes people without changing remaining ids", async () => {
    scriptAppDefaults({ globalContext: globalContextDocument({ content: globalContent({ recurringPeople: [person("张三", "person-1"), person("Alex", "person-2")] }) }) });
    await renderApp(t);
    openTab(t, "settings");
    const people = contextField(t("contextRecurringPeople"));
    fireEvent.click(within(within(people).getAllByRole("listitem")[0]).getByTitle(t("listMoveDown")));
    const rows = within(people).getAllByRole("listitem");
    expect((within(rows[0]).getByLabelText(t("contextCanonicalName")) as HTMLInputElement).value).toBe("Alex");
    fireEvent.click(within(rows[0]).getByTitle(t("listRemove")));
    typeInto(within(people).getByLabelText(t("contextDescription")), "Host");
    fireEvent.click(screen.getByRole("button", { name: t("saveGlobalContext") }));
    await waitFor(() => expect(callsOf("save_global_context")).toHaveLength(1));
    expect((lastCall("save_global_context")?.args.content as GlobalContextContent).recurringPeople).toEqual([{ ...person("张三", "person-1"), description: "Host" }]);
  });

  it("adds glossary tags and stores identity aliases through the same save path", async () => {
    scriptAppDefaults();
    await renderApp(t);
    openTab(t, "settings");
    enterTag(within(contextField(t("contextIdentity"))).getByLabelText(t("contextAliases")), "老板");
    const glossary = contextField(t("contextGlossary"));
    fireEvent.click(within(glossary).getByRole("button", { name: ADD }));
    typeInto(within(glossary).getByLabelText(t("contextTerm")), "ASR");
    enterTag(within(glossary).getByLabelText(t("contextAliases")), "语音识别");
    typeInto(within(glossary).getByLabelText(t("contextMeaning")), "Audio to text");
    fireEvent.click(screen.getByRole("button", { name: t("saveGlobalContext") }));
    await waitFor(() => expect(callsOf("save_global_context")).toHaveLength(1));
    const content = lastCall("save_global_context")?.args.content as GlobalContextContent;
    expect(content.identity.aliases).toEqual(["老板"]);
    expect(content.glossary).toEqual([{ id: "", term: "ASR", aliases: ["语音识别"], commonAsrErrors: [], meaning: "Audio to text" }]);
  });

  it("reloads a revision conflict into the simplified editor", async () => {
    const stored = globalContextDocument({ content: globalContent({ rolesAndAffiliations: ["Old role"] }), revision: 4 });
    const reloaded = globalContextDocument({ content: globalContent({ rolesAndAffiliations: ["Reloaded role"] }), revision: 9 });
    scriptAppDefaults({ globalContext: stored });
    let reads = 0;
    script("get_global_context", () => reads++ === 0 ? stored : reloaded);
    scriptFailure("save_global_context", errorPayload({ code: "CONTEXT_REVISION_CONFLICT", messageKey: "meetingNotesErrorContextRevisionConflict", retryable: false }));
    await renderApp(t);
    openTab(t, "settings");
    fireEvent.click(screen.getByRole("button", { name: t("saveGlobalContext") }));
    expect(await screen.findByText(t("contextConflictReloaded"))).toBeTruthy();
    expect((screen.getByLabelText(t("contextFreeText")) as HTMLTextAreaElement).value).toContain("Reloaded role");
    expect(callsOf("get_global_context")).toHaveLength(2);
  });

  it("counts the editable payload and blocks oversized global saves", async () => {
    scriptAppDefaults({ globalContext: globalContextDocument({ content: globalContent({ knowledgeBackground: "x".repeat(5_000) }) }) });
    await renderApp(t);
    openTab(t, "settings");
    const section = settingsSection(t("globalContext"));
    expect(characterCount(section).limit).toBe(CONTEXT_CHARACTER_LIMIT);
    expect(characterCount(section).characters).toBeGreaterThan(5_000);
    typeInto(screen.getByLabelText(t("contextFreeText")), "x".repeat(CONTEXT_CHARACTER_LIMIT));
    expect((screen.getByRole("button", { name: t("saveGlobalContext") }) as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("single meeting background", () => {
  async function openMeeting(content = meetingContent({ title: "Old title", agenda: ["Old agenda"] })) {
    scriptAppDefaults({ analysis: analysisView({ meetingContext: { content, revision: 2, updatedAt: "2026-08-15T02:00:00.000Z" } }), history: [historyEntry()] });
    await renderApp(t);
    openTab(t, "history");
    await expandSession(t);
    selectDetailTab(t, "tabContext");
    return screen.getByLabelText(t("meetingContext")) as HTMLTextAreaElement;
  }

  it("shows one text box, allows replacement and saves the correct revision", async () => {
    const input = await openMeeting();
    expect(input.value).toContain("Old title");
    expect(input.value).toContain("Old agenda");
    expect(document.querySelectorAll(".context-editor textarea")).toHaveLength(1);
    expect(document.querySelectorAll(".context-editor input")).toHaveLength(0);
    expect(screen.queryByRole("button", { name: t("extractFromText") })).toBeNull();
    expect(callsOf("save_session_context")).toHaveLength(0);
    typeInto(input, "Q3 roadmap review\nFocus on rollout dates.");
    fireEvent.click(screen.getByRole("button", { name: t("saveMeetingContext") }));
    await waitFor(() => expect(callsOf("save_session_context")).toHaveLength(1));
    expect(lastCall("save_session_context")?.args).toMatchObject({ expectedMeetingContextRevision: 2, sessionId: SESSION_ID, content: meetingContent({ freeText: "Q3 roadmap review\nFocus on rollout dates." }) });
    await waitFor(() => expect(callsOf("get_session_analysis")).toHaveLength(2));
  });

  it("generates using the exact edited text and the revision returned by its save", async () => {
    const input = await openMeeting();
    typeInto(input, "Focus on budget");
    fireEvent.click(screen.getByRole("button", { name: t("generateMeetingNotes") }));
    await waitFor(() => expect(callsOf("generate_session_analysis")).toHaveLength(1));
    expect(lastCall("save_session_context")?.args.content).toEqual(meetingContent({ freeText: "Focus on budget" }));
    expect(lastCall("generate_session_analysis")?.args.request).toMatchObject({ expectedMeetingContextRevision: 3, sessionId: SESSION_ID });
  });

  it("saves an untouched legacy background as all its visible text", async () => {
    const input = await openMeeting();
    const visible = input.value;
    fireEvent.click(screen.getByRole("button", { name: t("saveMeetingContext") }));
    await waitFor(() => expect(callsOf("save_session_context")).toHaveLength(1));
    expect(lastCall("save_session_context")?.args.content).toEqual(meetingContent({ freeText: visible }));
  });

  it("keeps clearing meaningful and blocks oversized meeting saves", async () => {
    const input = await openMeeting();
    typeInto(input, "");
    fireEvent.click(screen.getByRole("button", { name: t("saveMeetingContext") }));
    await waitFor(() => expect(callsOf("save_session_context")).toHaveLength(1));
    expect(lastCall("save_session_context")?.args.content as MeetingContextContent).toEqual(meetingContent());
    typeInto(input, "x".repeat(CONTEXT_CHARACTER_LIMIT));
    expect((screen.getByRole("button", { name: t("saveMeetingContext") }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("reports a conflict and reloads the current analysis", async () => {
    await openMeeting();
    scriptFailure("save_session_context", JSON.stringify(errorPayload({ code: "CONTEXT_REVISION_CONFLICT", messageKey: "meetingNotesErrorContextRevisionConflict", retryable: false })));
    fireEvent.click(screen.getByRole("button", { name: t("saveMeetingContext") }));
    expect(await screen.findByText(t("meetingNotesErrorContextRevisionConflict"))).toBeTruthy();
    await waitFor(() => expect(callsOf("get_session_analysis")).toHaveLength(2));
  });
});
