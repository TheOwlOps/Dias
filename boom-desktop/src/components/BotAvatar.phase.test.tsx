/** @vitest-environment jsdom */
/**
 * Chat-phase faces (Rogue port, 2026-11-14) — mechanism pins:
 *
 * - CHAT_PHASE_EXPRESSIONS is upstream's table verbatim
 *   (thinking→penseur, working→determine, typing→attentif,
 *   listening→curieux, speaking/happy→heureux, celebrating→hilare,
 *   sleeping→dodo, error→degoute, idle/offline→own face);
 * - BotAvatar resolves status → phase → face: a work phase
 *   BORROWS its face, and when the phase ends the bot is back on
 *   ITS OWN resting face — proven at render level (frozen tiles
 *   hold the idle state, a baseFace state, so the worn face is
 *   directly comparable) and at the live-engine level (the view
 *   pushes expression changes into BotEngine.setExpression);
 * - the borrow never leaks across bots: two bots in the same
 *   phase wear the same borrowed face, at rest each wears its own.
 */
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  BotAvatar,
  effectiveAvatarExpression,
  parseAvatarVariant,
  type BotAvatarStatus,
} from "./BotAvatar";
import { BloubView } from "./bloub/BloubView";
import {
  CHAT_PHASE_EXPRESSIONS,
  chatPhaseExpression,
} from "./bloub/chatPhases";
import { BotEngine } from "./bloub/engine";
import { EXPRESSION_BY_ID } from "./bloub/expressions";
import { SHAPE_BY_ID } from "./bloub/skins";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  vi.spyOn(console, "error").mockImplementation(() => {});
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

function render(node: ReactNode): string {
  act(() => root.render(node));
  return container.innerHTML;
}

/** The eyes are holes cut through the body mask; their matrices
 *  are the face the bot is wearing, in numbers. */
function eyeSignature(html: string): string[] {
  return [...html.matchAll(/transform="(matrix\([^"]*\))"/g)].map((m) => m[1]!);
}

describe("the phase table", () => {
  it("is upstream's CHAT_PHASE_EXPRESSIONS verbatim", () => {
    expect(CHAT_PHASE_EXPRESSIONS).toEqual({
      offline: null,
      sleeping: "dodo",
      idle: null,
      listening: "curieux",
      thinking: "penseur",
      working: "determine",
      typing: "attentif",
      speaking: "heureux",
      happy: "heureux",
      celebrating: "hilare",
      error: "degoute",
    });
    expect(chatPhaseExpression("thinking")?.id).toBe("penseur");
    expect(chatPhaseExpression("celebrating")?.id).toBe("hilare");
    expect(chatPhaseExpression("sleeping")?.id).toBe("dodo");
    expect(chatPhaseExpression("idle")).toBeNull();
    expect(chatPhaseExpression("offline")).toBeNull();
  });
});

describe("borrow-and-return resolution", () => {
  const dreamy = parseAvatarVariant("blob.dreamy")!;
  const zen = parseAvatarVariant("blob.zen")!;

  it("presence phases keep the bot's OWN resting face", () => {
    for (const status of ["idle", "online", "waiting", "offline"] as BotAvatarStatus[]) {
      expect(effectiveAvatarExpression(dreamy, status)?.id).toBe("reveur");
      expect(effectiveAvatarExpression(zen, status)?.id).toBe("zen");
    }
  });

  it("work phases borrow the table's face, whatever the bot's own face is", () => {
    const borrow: Array<[BotAvatarStatus, string]> = [
      ["thinking", "penseur"],
      ["working", "determine"],
      ["streaming", "attentif"],
      ["listening", "curieux"],
      ["speaking", "heureux"],
      ["happy", "heureux"],
      ["blocked", "degoute"],
    ];
    for (const [status, face] of borrow) {
      expect(effectiveAvatarExpression(dreamy, status)?.id).toBe(face);
      expect(effectiveAvatarExpression(zen, status)?.id).toBe(face);
    }
  });
});

describe("borrow-and-return at render", () => {
  const tile = (variant: string, status: BotAvatarStatus) => (
    <BotAvatar
      botId="bot_phase"
      avatarVariant={variant}
      name="Phasey"
      size={48}
      color="#345678"
      status={status}
      animated={false}
    />
  );

  it("a thinking bot wears penseur; back to idle it wears its own face again", () => {
    const rest = eyeSignature(render(tile("blob.dreamy", "idle")));
    const thinking = eyeSignature(render(tile("blob.dreamy", "thinking")));
    expect(thinking).not.toEqual(rest);
    // The borrowed face on screen is exactly penseur on the same
    // body: compare against the view driven by hand.
    const byHand = eyeSignature(
      render(
        <BloubView
          ink="#345678"
          size={48}
          state="idle"
          shapeRadii={SHAPE_BY_ID.get("cercle")!.radii}
          expression={EXPRESSION_BY_ID.get("penseur")}
          frozenAt={0.9}
        />,
      ),
    );
    expect(thinking).toEqual(byHand);
    // Return: the phase ends, the bot's own face is back, byte-level.
    expect(eyeSignature(render(tile("blob.dreamy", "idle")))).toEqual(rest);
  });

  it("the borrow is shared, the resting face is not", () => {
    const aRest = eyeSignature(render(tile("blob.dreamy", "idle")));
    const bRest = eyeSignature(render(tile("blob.zen", "idle")));
    expect(aRest).not.toEqual(bRest);
    const aThink = eyeSignature(render(tile("blob.dreamy", "thinking")));
    const bThink = eyeSignature(render(tile("blob.zen", "thinking")));
    expect(aThink).toEqual(bThink);
  });
});

describe("the live engine path", () => {
  it("expression prop changes reach BotEngine.setExpression (borrow, then return)", () => {
    // No RAF in this test: the loop never ticks, the effects still run.
    vi.stubGlobal("requestAnimationFrame", () => 0);
    vi.stubGlobal("cancelAnimationFrame", () => {});
    const spy = vi.spyOn(BotEngine.prototype, "setExpression");
    const heureux = EXPRESSION_BY_ID.get("heureux")!;
    const penseur = EXPRESSION_BY_ID.get("penseur")!;
    render(
      <BloubView ink="#345678" size={64} state="idle" expression={heureux} />,
    );
    expect(spy).not.toHaveBeenCalled();
    render(
      <BloubView ink="#345678" size={64} state="idle" expression={penseur} />,
    );
    expect(spy).toHaveBeenCalledTimes(1);
    expect(spy.mock.calls[0]![0]).toBe(penseur);
    render(
      <BloubView ink="#345678" size={64} state="idle" expression={heureux} />,
    );
    expect(spy).toHaveBeenCalledTimes(2);
    expect(spy.mock.calls[1]![0]).toBe(heureux);
    vi.unstubAllGlobals();
  });
});
