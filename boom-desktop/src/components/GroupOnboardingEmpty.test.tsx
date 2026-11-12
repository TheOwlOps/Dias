/**
 * SSR tests for GroupOnboardingEmpty.
 *
 * No DOM environment and no testing-library in this repo (see
 * REPORT-tests-design.md §0/§4b): each case renders with
 * renderToStaticMarkup in the node environment and asserts on the HTML
 * string. No LanguageProvider is mounted, so useLanguage() falls back to
 * its default context where t() returns the key itself — every label
 * assertion below is therefore an assertion on the i18n KEY.
 *
 * No variant-selection helper was extracted (design §4b chốt không tách):
 * `variant` is a caller-owned prop and every gate is observable in HTML:
 *  - animation: empty-chat -> src="/boomi-waving.mp4",
 *    everything else -> src="/boomi-sleeping.mp4";
 *  - samples are gated hard on variant === "empty-chat" AND
 *    onSamplePrompt AND a non-empty samples list (GO-13/14/15), and
 *    samplesNote lives inside that same block (GO-13);
 *  - the progress line only renders for no-bots / needs-one-more with a
 *    needBotsNote; "{count}" is replaced globally, otherwise
 *    " {botCount}/2" is appended (GO-04/05/07);
 *  - showMembers / showSteps are NOT gated by variant (GO-20 pin).
 *
 * Residual gap (by design): click behaviour — chips calling
 * onSamplePrompt(text), CTAs calling their callbacks — cannot be
 * checked with static markup.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { GroupOnboardingEmpty } from "./GroupOnboardingEmpty";
import type { GroupOnboardingEmptyProps } from "./GroupOnboardingEmpty";
import type { BotRef } from "../lib/botGroups";

// Fixtures from REPORT-tests-design.md §1.2.
const ala: BotRef = { id: "bot-a", name: "Ala", avatar_emoji: "🦉" };
const bee: BotRef = { id: "bot-b", name: "Bee", avatar_emoji: "🐝" };

const noop = () => {};

function html(props: GroupOnboardingEmptyProps): string {
  return renderToStaticMarkup(<GroupOnboardingEmpty {...props} />);
}

describe("GroupOnboardingEmpty no-groups", () => {
  it("GO-01: no-groups shows title, description, both CTAs and the sleeping animation", () => {
    const out = html({
      variant: "no-groups",
      botCount: 0,
      onCreateGroup: noop,
      onCreateBot: noop,
    });
    expect(out).toContain("group.noBotGroupsYet");
    expect(out).toContain("group.noBotGroupsDesc");
    expect(out).toContain("group.newGroup");
    expect(out).toContain("sidebar.createBot");
    expect(out).toContain('src="/boomi-sleeping.mp4"');
  });

  it("GO-02: no-groups without any callback renders no button at all (pin)", () => {
    const out = html({ variant: "no-groups", botCount: 0 });
    expect(out).not.toContain("<button");
  });

  it("GO-03: no-groups with only onCreateGroup shows the primary CTA and no secondary", () => {
    const out = html({ variant: "no-groups", botCount: 0, onCreateGroup: noop });
    expect(out).toContain("group.newGroup");
    expect(out).not.toContain("sidebar.createBot");
  });

  it("GO-20: members stack renders even for no-groups (showMembers is not variant-gated, pin); progress stays gated", () => {
    const out = html({
      variant: "no-groups",
      botCount: 99,
      members: [ala, bee],
      onCreateGroup: noop,
    });
    expect(out).toContain("Ala");
    expect(out).toContain('aria-label="Ala, Bee"');
    expect(out).not.toContain("99/2");
  });
});

describe("GroupOnboardingEmpty bot progress (no-bots / needs-one-more)", () => {
  it("GO-04: no-bots shows the shared title, create-bot CTA and {count}-replaced progress", () => {
    const out = html({
      variant: "no-bots",
      botCount: 0,
      onCreateBot: noop,
      needBotsNote: "Need {count} more",
    });
    expect(out).toContain("group.noBotsYet");
    expect(out).toContain("sidebar.createBot");
    expect(out).toContain("Need 0 more");
  });

  it("GO-05: needs-one-more appends \" {botCount}/2\" when the note has no placeholder", () => {
    const out = html({
      variant: "needs-one-more",
      botCount: 1,
      onCreateBot: noop,
      needBotsNote: "Create one more bot",
    });
    expect(out).toContain("Create one more bot 1/2");
  });

  it("GO-06: needs-one-more without needBotsNote renders no progress line", () => {
    const out = html({ variant: "needs-one-more", botCount: 1 });
    expect(out).not.toContain("/2");
  });

  it("GO-07: {count} is replaced globally — every occurrence (pin)", () => {
    const out = html({
      variant: "no-bots",
      botCount: 1,
      needBotsNote: "{count} of {count} ready",
    });
    expect(out).toContain("1 of 1 ready");
  });
});

describe("GroupOnboardingEmpty empty-chat", () => {
  it("GO-08: empty-chat with a group name welcomes by name, shows the description and waving animation, no buttons", () => {
    const out = html({ variant: "empty-chat", groupName: "Alpha", botCount: 2 });
    expect(out).toContain("group.welcomeTo Alpha");
    expect(out).toContain("group.emptyChatDesc");
    expect(out).toContain('src="/boomi-waving.mp4"');
    expect(out).not.toContain("<button");
  });

  it("GO-09: empty-chat without a group name falls back to the plain chat title", () => {
    const out = html({ variant: "empty-chat", botCount: 2 });
    expect(out).toContain(">group.chat<");
    expect(out).not.toContain("group.welcomeTo");
  });

  it("GO-10: empty-chat with members and a found chief shows the stack, member names and the chief line", () => {
    const out = html({
      variant: "empty-chat",
      groupName: "Alpha",
      botCount: 2,
      members: [ala, bee],
      chiefBotId: "bot-b",
    });
    expect(out).toContain("group.teamWorkspace");
    expect(out).toContain("group.members");
    expect(out).toContain("Bee");
    expect(out).toContain("group.chief");
    expect(out).toContain('aria-label="Ala, Bee"');
  });

  it("GO-11: a stale chief hides the chief line while members still render", () => {
    const out = html({
      variant: "empty-chat",
      groupName: "Alpha",
      botCount: 2,
      members: [ala, bee],
      chiefBotId: "bot-gone",
    });
    expect(out).toContain('aria-label="Ala, Bee"');
    expect(out).not.toContain("group.chief");
  });

  it("GO-12: sample chips and the samples note render for empty-chat with onSamplePrompt", () => {
    const out = html({
      variant: "empty-chat",
      botCount: 2,
      samples: ["S1", "S2"],
      samplesNote: "Try:",
      onSamplePrompt: noop,
    });
    expect(out).toContain("Try:");
    expect(out).toContain("<button");
    expect(out).toContain("S1");
    expect(out).toContain("S2");
  });

  it("GO-13: without onSamplePrompt both the chips and the samples note disappear (pin)", () => {
    const out = html({
      variant: "empty-chat",
      botCount: 2,
      samples: ["S1", "S2"],
      samplesNote: "Try:",
    });
    expect(out).not.toContain("S1");
    expect(out).not.toContain("Try:");
  });

  it("GO-14: an empty samples list renders no chips and no note", () => {
    const out = html({
      variant: "empty-chat",
      botCount: 2,
      samples: [],
      samplesNote: "Try:",
      onSamplePrompt: noop,
    });
    expect(out).not.toContain("<button");
    expect(out).not.toContain("Try:");
  });

  it("GO-15: samples never render outside empty-chat, even with a callback (pin)", () => {
    const out = html({
      variant: "no-groups",
      botCount: 0,
      samples: ["S1"],
      onSamplePrompt: noop,
      onCreateGroup: noop,
    });
    expect(out).not.toContain("S1");
  });

  it("GO-16: steps render as an ordered list with titles and descriptions", () => {
    const out = html({
      variant: "empty-chat",
      botCount: 2,
      steps: [
        { title: "Step A", desc: "Do A" },
        { title: "Step B", desc: "Do B" },
      ],
    });
    expect(out).toContain("<ol");
    expect(out).toContain("Step A");
    expect(out).toContain("Do A");
    expect(out).toContain("Step B");
    expect(out).toContain("Do B");
  });

  it("GO-17: an empty steps list renders no ordered list", () => {
    const out = html({ variant: "empty-chat", botCount: 2, steps: [] });
    expect(out).not.toContain("<ol");
  });
});

describe("GroupOnboardingEmpty no-members", () => {
  it("GO-18: no-members shows its title with no description, plus primary and secondary CTAs", () => {
    const out = html({
      variant: "no-members",
      botCount: 2,
      onAddBot: noop,
      onCreateBot: noop,
    });
    expect(out).toContain("group.noMembersYet");
    expect(out).not.toContain("group.emptyChatDesc");
    expect(out).not.toContain("group.noBotGroupsDesc");
    expect(out).toContain("group.add");
    expect(out).toContain("sidebar.createBot");
  });

  it("GO-19: the secondary CTA survives on its own when onAddBot is missing", () => {
    const out = html({ variant: "no-members", botCount: 2, onCreateBot: noop });
    expect(out).not.toContain("group.add");
    expect(out).toContain("sidebar.createBot");
  });
});
