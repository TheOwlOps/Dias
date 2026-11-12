/** @vitest-environment jsdom */
/**
 * RoutineDraftCard (Wave 4, item 2): the in-transcript card for a
 * chat-staged routine draft. It may only CONFIRM + OPEN the draft in
 * the Routines editor — it has no save/create affordance of its own
 * (Wave 3's guard: drafts never become jobs from anywhere but the
 * editor's Save).
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/language", () => ({
  useLanguage: () => ({
    locale: "en",
    setLocale: () => {},
    t: (key: string, params?: Record<string, string | number>) =>
      params ? `${key}|${Object.values(params).join("|")}` : key,
  }),
}));

import { RoutineDraftCard, openRoutineDraft, OPEN_ROUTINE_DRAFT_EVENT } from "./RoutineDraftCard";
import { parseRoutineDrafts, type RoutineDraftSummary } from "../lib/api";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const draft: RoutineDraftSummary = {
  id: "draft_abc",
  bot_id: "bot-7",
  name: "Mock routine",
  prompt: "Do the mock thing",
  created_at: 1700000000,
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
});

describe("RoutineDraftCard", () => {
  it("renders the draft identity + the never-runs-until-you-save banner, with ONE action: Review", async () => {
    const onOpen = vi.fn();
    await act(async () => {
      root.render(<RoutineDraftCard draft={draft} onOpen={onOpen} />);
    });
    const card = container.querySelector('[data-kind="routine-draft"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("botPanel.routine.draftFromChat");
    expect(card!.textContent).toContain("Mock routine");
    expect(card!.textContent).toContain("Do the mock thing");
    expect(card!.textContent).toContain("botPanel.routine.draftBanner");
    const buttons = [...card!.querySelectorAll("button")];
    expect(buttons.map((b) => b.textContent)).toEqual(["botPanel.routine.draftReview"]);
    await act(async () => {
      buttons[0].click();
    });
    expect(onOpen).toHaveBeenCalledWith(draft);
  });

  it("openRoutineDraft dispatches the App event with bot + draft ids", async () => {
    const seen: unknown[] = [];
    const listener = (e: Event) => seen.push((e as CustomEvent).detail);
    window.addEventListener(OPEN_ROUTINE_DRAFT_EVENT, listener);
    try {
      openRoutineDraft("bot-7", "draft_abc");
    } finally {
      window.removeEventListener(OPEN_ROUTINE_DRAFT_EVENT, listener);
    }
    expect(seen).toEqual([{ botId: "bot-7", draftId: "draft_abc" }]);
  });
});

describe("parseRoutineDrafts", () => {
  it("parses the list shape and defaults missing fields", () => {
    const out = parseRoutineDrafts({
      bot_id: "bot-7",
      drafts: [
        { id: "draft_1", bot_id: "bot-7", name: "N", prompt: "P", created_at: 5 },
        { id: "draft_2", bot_id: "bot-7", prompt: "Q" },
        "junk",
      ],
    });
    expect(out).toEqual([
      { id: "draft_1", bot_id: "bot-7", name: "N", prompt: "P", created_at: 5 },
      { id: "draft_2", bot_id: "bot-7", name: null, prompt: "Q", created_at: 0 },
    ]);
    expect(parseRoutineDrafts({})).toEqual([]);
    expect(parseRoutineDrafts(null)).toEqual([]);
  });
});
