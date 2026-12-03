/** @vitest-environment jsdom */
/**
 * Voice-memo → ChatView tests: a `boom:voice-memo` event (dispatched
 * by the composer mic toggle in ComposerMenu) goes through
 * ChatView's one attachment pipeline. Without `toDraft` it sends
 * IMMEDIATELY through the normal send path: the user message
 * carries the audio attachment (rendered as an inline player) and
 * its text is the transcript — or, when the transcript is null,
 * the honest localized no-transcript note naming the reason; the
 * memo still sends in that case. With `toDraft: true` (what the
 * merged mic toggle dispatches) the same clip + text stage into
 * the composer instead — attachment rail + draft — and nothing
 * sends until the owner presses Send.
 *
 * Network functions are stubbed exactly like ChatView.dmSession.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { Bot, ChatReply, ChatRequest } from "../lib/types";
import { ChatView } from "./ChatView";

const BOOMI: Bot = {
  id: "bot-boomi",
  name: "Boomi",
  description: "",
  system_prompt: "",
  avatar_emoji: "B",
  allowed_tools: [],
  denied_tools: [],
  channel_bindings: [],
  provider_id: null,
  is_active: true,
};

const mocks = vi.hoisted(() => ({
  postChat: vi.fn(),
  never: () => new Promise<never>(() => {}),
}));

vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return {
    ...real,
    postChat: mocks.postChat,
    listBotTemplates: vi.fn(async () => []),
    getSessionMessages: vi.fn(async () => []),
    getSessionPlan: vi.fn(async () => null),
    getTurnStatus: vi.fn(mocks.never),
    getBrowserStatus: vi.fn(mocks.never),
    getApprovals: vi.fn(async () => ({
      pending: [],
      grants: [],
      broker_timeout_secs: null,
    })),
    getNeedsHumanTickets: vi.fn(async () => []),
    getAutoReview: vi.fn(async () => null),
    getRoutineDrafts: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    compactSession: vi.fn(async () => ({ ok: true })),
    cancelTurn: vi.fn(async () => ({})),
    setActiveBot: vi.fn(async () => {}),
    getProvidersState: vi.fn(async () => ({ providers: [], active: null })),
    setProviderEffort: vi.fn(async () => {}),
    setProviderModel: vi.fn(async () => {}),
    browserViewUrl: () => "",
    postBrowserViewInput: vi.fn(async () => ({})),
  };
});

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

if (typeof window !== "undefined" && !window.matchMedia) {
  window.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia;
}
class NoopObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver ??= NoopObserver;
(globalThis as Record<string, unknown>).IntersectionObserver ??= NoopObserver;
if (typeof Element !== "undefined" && !Element.prototype.scrollIntoView) {
  Element.prototype.scrollIntoView = () => {};
}
if (
  typeof Element !== "undefined" &&
  !(Element.prototype as { scrollTo?: unknown }).scrollTo
) {
  (Element.prototype as { scrollTo: () => void }).scrollTo = () => {};
}

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function stubFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: unknown) => {
      const url = String(input);
      if (url.includes("/locales/")) return jsonResponse(200, en);
      if (url.includes("/api/health")) {
        return jsonResponse(200, { configured: true, status: "ok" });
      }
      return jsonResponse(404, { error: "not found" });
    }),
  );
}

let host: HTMLDivElement;
let root: Root | null = null;

async function flush(times = 10) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
  }
}

async function mount() {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => {
    root!.render(
      <LanguageProvider>
        <ChatView sessionId={null} onTogglePanel={() => {}} bots={[BOOMI]} />
      </LanguageProvider>,
    );
  });
  await flush();
}

async function dispatchMemo(detail: {
  transcript: string | null;
  transcriptError: string | null;
  toDraft?: boolean;
}) {
  const file = new File([new Blob(["fake-audio"], { type: "audio/webm" })], "voice-memo-42.webm", {
    type: "audio/webm",
  });
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent("boom:voice-memo", { detail: { file, ...detail } }),
    );
  });
  await flush(14);
}

const OK_REPLY: ChatReply = {
  reply: "đã nghe",
  session_id: "",
  strategy: "auto",
  errors: {},
};

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem("boom.locale", "en");
  localStorage.setItem("boom.activeBotId", BOOMI.id);
  stubFetch();
  mocks.postChat.mockReset();
  mocks.postChat.mockResolvedValue(OK_REPLY);
});

afterEach(async () => {
  if (root) {
    await act(async () => {
      root!.unmount();
    });
    root = null;
  }
  host?.remove();
  vi.unstubAllGlobals();
});

describe("ChatView voice memo", () => {
  it("sends immediately with the transcript as text and the clip as an audio attachment + player", async () => {
    await mount();
    await dispatchMemo({ transcript: "nội dung ghi âm", transcriptError: null });

    expect(mocks.postChat).toHaveBeenCalledTimes(1);
    const req = mocks.postChat.mock.calls[0][0] as ChatRequest;
    expect(req.prompt).toBe("nội dung ghi âm");
    expect(req.bot_id).toBe(BOOMI.id);

    const player = host.querySelector("[data-voice-memo-player]");
    expect(player, "memo renders an inline player").not.toBeNull();
    const audio = player!.querySelector("audio");
    expect(audio?.getAttribute("src")).toMatch(/^data:audio\/webm/);
    const userRow = host.querySelector(".gc-row-user");
    expect(userRow?.textContent).toContain("nội dung ghi âm");
  });

  it("stages instead of sending when the mic toggle asks for the draft (toDraft): clip on the attachment rail, transcript in the draft", async () => {
    await mount();
    await dispatchMemo({
      transcript: "nội dung ghi âm",
      transcriptError: null,
      toDraft: true,
    });

    expect(mocks.postChat).not.toHaveBeenCalled();
    const chip = host.querySelector(".gc-attachments .gc-attachment-name");
    expect(chip, "staged clip renders on the attachment rail").not.toBeNull();
    expect(chip!.textContent).toBe("voice-memo-42.webm");
    const input = host.querySelector<HTMLTextAreaElement>(".gc-input");
    expect(input?.value).toContain("nội dung ghi âm");
    // Nothing was sent, so no memo bubble/player exists yet.
    expect(host.querySelector("[data-voice-memo-player]")).toBeNull();
  });

  it("still sends when the transcript is null — text is the localized no-transcript note with the reason", async () => {
    await mount();
    await dispatchMemo({ transcript: null, transcriptError: "whisper missing" });

    const expected = en.composer.voiceMemoNoTranscript.replace(
      "{reason}",
      "whisper missing",
    );
    expect(mocks.postChat).toHaveBeenCalledTimes(1);
    const req = mocks.postChat.mock.calls[0][0] as ChatRequest;
    expect(req.prompt).toBe(expected);

    const player = host.querySelector("[data-voice-memo-player]");
    expect(player, "memo still renders its player").not.toBeNull();
    const userRow = host.querySelector(".gc-row-user");
    expect(userRow?.textContent).toContain(expected);
  });
});
