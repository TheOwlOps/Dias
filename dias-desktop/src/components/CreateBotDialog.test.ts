/**
 * CreateBot preview seed = saved character.
 *
 * The invariant: for any server-assigned id, the created bot wears
 * EXACTLY the Rogue character the dialog preview rendered, because
 * the draft pins the character id itself as avatar_variant.
 * Template looks (legacy variants or character ids) resolve to the
 * same character in preview and after saving.
 */
import { describe, expect, it } from "vitest";
import { createBotPreviewSeed, resolveCreateDraftLook } from "./CreateBotDialog";
import { BOT_CHARACTERS, botCharacter, botColor } from "./BotAvatar";

const SERVER_ID = "bot_1799999999_99999_424242424";
const CAST_IDS = new Set(BOT_CHARACTERS.map((c) => c.id));

describe("resolveCreateDraftLook", () => {
  it("manual creation: pins the seed-derived character id", () => {
    for (const name of ["Zephyr", "Coder Two", "a", "Nghiên cứu"]) {
      const draft = resolveCreateDraftLook(name, null, null);
      const seed = createBotPreviewSeed(name);
      expect(CAST_IDS.has(draft.avatar_variant), name).toBe(true);
      expect(draft.avatar_variant, name).toBe(botCharacter(seed).id);
      // Saved bot (any server id) wears the previewed character.
      expect(botCharacter(SERVER_ID, draft.avatar_variant).id, name).toBe(
        botCharacter(seed, draft.avatar_variant).id,
      );
      expect(botColor(SERVER_ID, draft.avatar_color), name).toBe(draft.avatar_color);
    }
  });

  it("template creation: a bundled character id is carried verbatim", () => {
    const draft = resolveCreateDraftLook("Researcher", "daruma-ngoc", "#3b93f0");
    expect(draft).toEqual({ avatar_variant: "daruma-ngoc", avatar_color: "#3b93f0" });
  });

  it("template creation: a legacy variant pins the character it seeds", () => {
    const draft = resolveCreateDraftLook("Researcher", "squircle.attentive", "#3b93f0");
    expect(draft.avatar_variant).toBe(
      botCharacter("any-seed", "squircle.attentive").id,
    );
    expect(draft.avatar_color).toBe("#3b93f0");
    // Preview and saved bot agree.
    expect(botCharacter(SERVER_ID, draft.avatar_variant).id).toBe(
      botCharacter(createBotPreviewSeed("Researcher"), "squircle.attentive").id,
    );
  });

  it("pins an explicit variant + colour, never seed-dependent after save", () => {
    const draft = resolveCreateDraftLook("Zephyr", null, null);
    expect(draft.avatar_variant).toMatch(/^[a-z]+(-[a-z]+)+$/);
    expect(draft.avatar_color).toMatch(/^#[0-9a-f]{6}$/i);
  });
});
