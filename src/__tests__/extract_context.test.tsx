import { describe, expect, it } from "vitest";
import { translator } from "../i18n";
import { simplifyGlobalContext, simplifyMeetingContext } from "../meeting_notes_ui";
import { globalContent, meetingContent } from "../test/fixtures";

const t = translator("en-US");

describe("legacy background compatibility", () => {
  it("keeps every old meeting field visible in the single text and converts only a copy", () => {
    const content = meetingContent({
      title: "Roadmap", date: "2026-10-26", purpose: "Agree priorities", agenda: ["Review milestones"],
      background: "Beta week two", priorFactsAndDecisions: ["One week delay"], keyNumbers: ["12%"],
      constraints: ["Fixed headcount"], questionsToDiscuss: ["Early rollout?"], sourceNotes: ["Brief page 3"],
      freeText: "Keep this wording.\n  Including indentation.",
      participants: [{ id: "p-1", canonicalName: "Alex", aliases: ["AC"], commonAsrErrors: ["Alec"], description: "Mobile lead", role: "Host", speakerLabel: "Speaker 1" }],
      glossary: [{ id: "g-1", term: "ASR", aliases: ["Speech recognition"], commonAsrErrors: ["A S R"], meaning: "Audio to text" }],
    });
    const before = structuredClone(content);
    const converted = simplifyMeetingContext(content, t);
    for (const text of ["Roadmap", "2026-10-26", "Agree priorities", "Review milestones", "Beta week two", "One week delay", "12%", "Fixed headcount", "Early rollout?", "Brief page 3", "Alex", "AC", "Alec", "Mobile lead", "Host", "Speaker 1", "ASR", "Speech recognition", "A S R", "Audio to text"]) expect(converted.freeText).toContain(text);
    expect(converted.freeText.startsWith(content.freeText)).toBe(true);
    expect(converted).toEqual(meetingContent({ freeText: converted.freeText }));
    expect(simplifyMeetingContext(converted, t)).toEqual(converted);
    expect(content).toEqual(before);
  });

  it("retains global identity, people and glossary ids while bringing every removed field into editable text", () => {
    const content = globalContent({
      identity: { canonicalName: "Alex", aliases: [" AC ", "ac"], commonAsrErrors: ["Alec"] },
      rolesAndAffiliations: ["Product lead"], knowledgeBackground: "Rust and audio", preferredLanguages: ["English", "中文"], timezone: "Asia/Tokyo",
      recurringOrganizations: [{ id: "org", canonicalName: "Trans-N", aliases: ["TN"], commonAsrErrors: ["trans en"], description: "Employer" }],
      recurringProductsAndProjects: [{ id: "project", canonicalName: "Resonote", aliases: ["RN"], commonAsrErrors: ["Reso note"], description: "Recorder" }],
      recurringPeople: [{ id: "person", canonicalName: "Sam", aliases: ["S"], commonAsrErrors: ["Samm"], description: "Teammate" }],
      glossary: [{ id: "term", term: "VAD", aliases: ["Voice detector"], commonAsrErrors: ["V A D"], meaning: "Voice activity detection" }], freeText: "Original notes",
    });
    const before = structuredClone(content);
    const converted = simplifyGlobalContext(content, t);
    for (const text of ["Original notes", "Product lead", "Rust and audio", "English", "中文", "Asia/Tokyo", "Trans-N", "TN", "trans en", "Employer", "Resonote", "RN", "Reso note", "Recorder"]) expect(converted.freeText).toContain(text);
    expect(converted.identity).toEqual({ canonicalName: "Alex", aliases: ["AC", "Alec"], commonAsrErrors: [] });
    expect(converted.recurringPeople[0]).toEqual({ ...content.recurringPeople[0], aliases: ["S", "Samm"], commonAsrErrors: [] });
    expect(converted.glossary[0]).toEqual({ ...content.glossary[0], aliases: ["Voice detector", "V A D"], commonAsrErrors: [] });
    expect(converted.rolesAndAffiliations).toEqual([]);
    expect(converted.recurringOrganizations).toEqual([]);
    expect(converted.recurringProductsAndProjects).toEqual([]);
    expect(converted.knowledgeBackground).toBe("");
    expect(converted.timezone).toBe("");
    expect(converted.preferredLanguages).toEqual([]);
    expect(simplifyGlobalContext(converted, t)).toEqual(converted);
    expect(content).toEqual(before);
  });

  it("keeps free text verbatim when there are no old structured values, including empty input", () => {
    for (const text of ["", "\n", "  中文, English\n\nsecond paragraph  "]) {
      expect(simplifyMeetingContext(meetingContent({ freeText: text }), t).freeText).toBe(text);
      expect(simplifyGlobalContext(globalContent({ freeText: text }), t).freeText).toBe(text);
    }
  });
});
