/**
 * Wave 0 item 7 — CreateBot preview seed = saved look.
 *
 * The invariant under test: for any server-assigned id, resolving
 * the created bot's stored look yields EXACTLY the look the dialog
 * preview rendered, while template looks are carried unchanged and
 * pre-existing bots (null variant, id-hash derivation) are
 * untouched by construction — this change only affects what a
 * create draft sends.
 *
 * Accessories (Rogue port, 2026-11-14): the dialog preview renders
 * the DRAFT variant (resolveCreateDraftLook's output), so the
 * invariant is stated against the draft: preview look =
 * resolveAvatarLook(seed, draft.avatar_variant), saved look =
 * resolveAvatarLook(serverId, draft.avatar_variant) — identical,
 * accessory included. A manually created bot's draft pins the
 * seed-derived accessory (botAccessory); a pre-existing bot's
 * stored variant has no accessory segment and keeps resolving to
 * 'none'.
 */
import { describe, expect, it } from "vitest";
import { createBotPreviewSeed, resolveCreateDraftLook } from "./CreateBotDialog";
import { botAccessory, botColor, resolveAvatarLook } from "./BotAvatar";

const SERVER_ID = "bot_1799999999_99999_424242424";

describe("resolveCreateDraftLook", () => {
  it("manual creation: the saved look equals the preview look for any server id", () => {
    for (const name of ["Zephyr", "Coder Two", "a", "Nghiên cứu"]) {
      const draft = resolveCreateDraftLook(name, null, null);
      const seed = createBotPreviewSeed(name);
      // The preview renders the draft variant under the seed.
      const preview = resolveAvatarLook(seed, draft.avatar_variant);
      const saved = resolveAvatarLook(SERVER_ID, draft.avatar_variant);
      expect(saved, name).toEqual(preview);
      // …and the pinned look is the seed-derived one, accessory too.
      const seedLook = resolveAvatarLook(seed);
      expect(saved.shape, name).toBe(seedLook.shape);
      expect(saved.face, name).toBe(seedLook.face);
      expect(saved.accessory, name).toBe(botAccessory(seed));
      expect(botColor(SERVER_ID, draft.avatar_color), name).toBe(
        botColor(createBotPreviewSeed(name)),
      );
      expect(botColor(SERVER_ID, draft.avatar_color), name).toBe(draft.avatar_color);
    }
  });

  it("pins a full shape.face.accessory variant, so the draft is explicit, not seed-dependent", () => {
    const draft = resolveCreateDraftLook("Zephyr", null, null);
    expect(draft.avatar_variant).toMatch(/^[a-z]+\.[a-z]+\.[a-z]+$/);
    expect(draft.avatar_color).toMatch(/^#[0-9a-f]{6}$/i);
  });

  it("template creation: a bundled full variant + colour are carried verbatim", () => {
    const draft = resolveCreateDraftLook("Researcher", "squircle.attentive", "#3b93f0");
    expect(draft).toEqual({ avatar_variant: "squircle.attentive", avatar_color: "#3b93f0" });
    // …and still renders identically under the server id, bare of
    // any accessory (a bundled look is carried as-is).
    expect(resolveAvatarLook(SERVER_ID, draft.avatar_variant)).toEqual(
      resolveAvatarLook(createBotPreviewSeed("Researcher"), "squircle.attentive"),
    );
    expect(resolveAvatarLook(SERVER_ID, draft.avatar_variant).accessory).toBe("none");
  });

  it("template creation: a bare shape keeps its shape and pins the previewed face + accessory", () => {
    const name = "Helper";
    const draft = resolveCreateDraftLook(name, "blob", null);
    const seed = createBotPreviewSeed(name);
    const preview = resolveAvatarLook(seed, "blob");
    expect(draft.avatar_variant.startsWith("blob.")).toBe(true);
    const saved = resolveAvatarLook(SERVER_ID, draft.avatar_variant);
    expect(saved.shape).toBe(preview.shape);
    expect(saved.face).toBe(preview.face);
    expect(saved.accessory).toBe(botAccessory(seed));
    // Preview (draft variant under the seed) == saved look.
    expect(saved).toEqual(resolveAvatarLook(seed, draft.avatar_variant));
  });
});
