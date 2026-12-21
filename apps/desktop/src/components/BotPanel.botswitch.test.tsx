/** @vitest-environment jsdom */
/**
 * BotPanel bot-switch stale state.
 *
 * App keeps ONE BotPanel mounted and swaps its `bot` prop when the
 * owner switches bots. Two surfaces kept the previous bot's local
 * state across that swap:
 *
 * 1. The bot EDIT form: `editing` + name/description/systemPrompt/
 *    provider/model were seeded once from the initial bot and never
 *    reset. Switch mid-edit and the panel showed bot B wearing bot
 *    A's unsaved values — and Save would have written A's identity
 *    onto B (`updateBot(bot.id, …)` uses the CURRENT bot's id with
 *    the STALE field values).
 * 2. The routine CREATE form in BotRoutines: the botId reset effect
 *    closed the form but kept its field values, so a half-typed
 *    routine for bot A reappeared — and could be saved — under bot B.
 *
 * Rendered without a LanguageProvider, so labels are i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { parseBot } from "../lib/api";
import type { Bot } from "../lib/types";
import BotPanel, { BotRoutines } from "./BotPanel";

vi.mock("./BotAvatar", () => ({
  BotAvatar: () => null,
  botCharacter: () => ({ id: "daruma-do", name: "Daruma Đỏ" }),
}));
vi.mock("./CharacterPicker", () => ({ CharacterPicker: () => null }));
vi.mock("./ShareTemplateDialog", () => ({ default: () => null }));
vi.mock("./AllowedSendersEditor", () => ({ AllowedSendersEditor: () => null }));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

function makeBot(id: string, name: string, prompt: string): Bot {
  return parseBot({
    id,
    name,
    description: `${name} description`,
    system_prompt: prompt,
    avatar_emoji: "",
    avatar_variant: "blob",
    avatar_color: null,
    allowed_tools: [],
    denied_tools: [],
    channel_bindings: [],
    skill_names: [],
    provider_id: null,
    model: null,
    created_at: "2026-10-27T00:00:00Z",
    updated_at: "2026-10-27T00:00:00Z",
    is_active: true,
  });
}

const BOT_A = makeBot("bot-a", "Alpha", "Alpha prompt");
const BOT_B = makeBot("bot-b", "Beta", "Beta prompt");

let container: HTMLDivElement;
let root: Root;

function installFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => ({ ok: true, json: async () => ({}) })),
  );
}

async function render(node: React.ReactNode) {
  await act(async () => {
    root.render(node);
  });
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

function setValue(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto =
    el instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
  act(() => {
    setter?.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

function buttonByText(text: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => b.textContent?.trim() === text,
  );
  if (!btn) throw new Error(`button not found: ${text}`);
  return btn as HTMLButtonElement;
}

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  installFetch();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("BotPanel bot switch", () => {
  it("mid-edit switch closes the edit form and drops bot A's unsaved values", async () => {
    await render(<BotPanel bot={BOT_A} onClose={() => {}} onBotUpdated={() => {}} />);
    await click(buttonByText("bot.edit"));
    const nameInput = container.querySelector<HTMLInputElement>(
      'input[aria-label="bot.nameLabel"]',
    );
    expect(nameInput).not.toBeNull();
    expect(nameInput!.value).toBe("Alpha");
    setValue(nameInput!, "AlphaEdited");
    const promptInput = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="bot.systemPrompt"]',
    );
    expect(promptInput).not.toBeNull();
    setValue(promptInput!, "Alpha prompt EDITED");

    // Owner switches to bot B while the panel stays mounted.
    await render(<BotPanel bot={BOT_B} onClose={() => {}} onBotUpdated={() => {}} />);

    // The panel must show bot B, not bot A's edit session: no stale
    // values anywhere, and no Save button that could write A's
    // identity onto B.
    expect(container.textContent).not.toContain("AlphaEdited");
    expect(container.textContent).not.toContain("Alpha prompt EDITED");
    expect(
      container.querySelector('input[aria-label="bot.nameLabel"]'),
    ).toBeNull();
    expect(container.querySelector(".botpanel-name")?.textContent).toBe("Beta");
    expect(
      [...container.querySelectorAll("button")].some(
        (b) => b.textContent?.trim() === "providers.save",
      ),
    ).toBe(false);
  });

  it("a late cron response cannot replace the new bot's routines", async () => {
    let finish!: () => void;
    const pending = new Promise<void>((resolve) => { finish = resolve; });
    vi.stubGlobal("fetch", async (url: string) => {
      const stale = url.endsWith("/bot-a/crons");
      if (stale) await pending;
      const name = stale ? "Alpha job" : "Beta job";
      return { ok: true, json: async () => ({ crons: [{ id: "job", name, prompt: name }] }) };
    });
    await render(<BotRoutines botId="bot-a" channels={[]} />);
    await render(<BotRoutines botId="bot-b" channels={[]} />);
    await act(async () => finish());
    expect(container.querySelector(".botpanel-routine-name")?.textContent).toBe("Beta job");
  });

  it("routine create form typed for bot A does not reappear under bot B", async () => {
    await render(<BotRoutines botId="bot-a" channels={[]} />);
    await click(buttonByText("botPanel.routine.createButton"));
    const nameInput = container.querySelector<HTMLInputElement>(
      "form.botpanel-routine-form input.botpanel-routine-input",
    );
    expect(nameInput).not.toBeNull();
    setValue(nameInput!, "Alpha's routine");

    await render(<BotRoutines botId="bot-b" channels={[]} />);
    await click(buttonByText("botPanel.routine.createButton"));
    const nameInputB = container.querySelector<HTMLInputElement>(
      "form.botpanel-routine-form input.botpanel-routine-input",
    );
    expect(nameInputB).not.toBeNull();
    expect(nameInputB!.value).toBe("");
    const promptB = container.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="botPanel.routine.promptPlaceholder"]',
    );
    expect(promptB?.value ?? "").toBe("");
  });
});
