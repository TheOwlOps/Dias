/** @vitest-environment jsdom */
/** Develop Mos console: nav tabs render, overview lists bots with
 *  their Rogue characters, exit returns to normal mode. */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../lib/language";
import type { Bot } from "../lib/types";
import { DevelopMosConsole } from "./DevelopMosConsole";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

vi.mock("./BackendStatus", () => ({ default: () => <div>backend</div> }));
vi.mock("./ChannelMonitor", () => ({
  ChannelMonitor: () => <div>channels</div>,
}));
vi.mock("./BotActivityPanel", () => ({
  BotActivityPanel: ({ botId }: { botId: string }) => <div>activity:{botId}</div>,
}));

const bot = (id: string, name: string): Bot =>
  ({
    id,
    name,
    description: "",
    system_prompt: "",
    avatar_emoji: "",
    avatar_variant: "daruma-do",
    allowed_tools: [],
    denied_tools: [],
    channel_bindings: [],
  }) as unknown as Bot;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("DevelopMosConsole", () => {
  it("renders nav, bot overview with daruma avatars, and exit", async () => {
    const onExit = vi.fn();
    await act(async () => {
      root.render(
        <LanguageProvider>
          <DevelopMosConsole
            bots={[bot("bot_1", "Coder"), bot("bot_2", "Nghiên cứu")]}
            workingBotId="bot_1"
            onExit={onExit}
          />
        </LanguageProvider>,
      );
    });
    expect(container.textContent).toContain("Develop Mos");
    expect(container.textContent).toContain("Coder");
    expect(container.textContent).toContain("Nghiên cứu");
    expect(container.querySelectorAll("svg").length).toBeGreaterThan(2);

    const buttons = [...container.querySelectorAll("button")];
    const exit = buttons.find((b) => b.textContent?.includes("Normal") || b.textContent?.includes("thường") || b.textContent?.includes("normalMode"));
    expect(exit).toBeTruthy();
    act(() => exit!.click());
    expect(onExit).toHaveBeenCalledOnce();
  });

  it("activity tab shows the selected bot's panel", async () => {
    await act(async () => {
      root.render(
        <LanguageProvider>
          <DevelopMosConsole
            bots={[bot("bot_1", "Coder")]}
            workingBotId={null}
            onExit={() => {}}
          />
        </LanguageProvider>,
      );
    });
    const coder = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Coder"),
    );
    act(() => coder!.click());
    expect(container.textContent).toContain("activity:bot_1");
  });
});
