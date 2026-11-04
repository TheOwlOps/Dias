/**
 * Wave 0 item 7 — CreateBot preview seed = saved look.
 *
 * The invariant under test: for any server-assigned id, resolving
 * the created bot's stored look yields EXACTLY the look the dialog
 * preview rendered (seed-derived from the typed name), while
 * template looks are carried unchanged and pre-existing bots (null
 * variant, id-hash derivation) are untouched by construction — this
 * change only affects what a create draft sends.
 */
import { describe, expect, it } from "vitest";
import { createBotPreviewSeed, resolveCreateDraftLook } from "./CreateBotDialog";
import { botColor, resolveAvatarLook } from "./BotAvatar";

const SERVER_ID = "bot_1799999999_99999_424242424";

describe("resolveCreateDraftLook", () => {
  it("manual creation: the saved look equals the preview look for any server id", () => {
    for (const name of ["Zephyr", "Coder Two", "a", "Nghiên cứu"]) {
      const draft = resolveCreateDraftLook(name, null, null);
      const preview = resolveAvatarLook(createBotPreviewSeed(name));
      const saved = resolveAvatarLook(SERVER_ID, draft.avatar_variant);
      expect(saved, name).toEqual(preview);
      expect(botColor(SERVER_ID, draft.avatar_color), name).toBe(
        botColor(createBotPreviewSeed(name)),
      );
      expect(botColor(SERVER_ID, draft.avatar_color), name).toBe(draft.avatar_color);
    }
  });

  it("pins a full shape.face variant, so the draft is explicit, not seed-dependent", () => {
    const draft = resolveCreateDraftLook("Zephyr", null, null);
    expect(draft.avatar_variant).toMatch(/^[a-z]+\.[a-z]+$/);
    expect(draft.avatar_color).toMatch(/^#[0-9a-f]{6}$/i);
  });

  it("template creation: a bundled full variant + colour are carried verbatim", () => {
    const draft = resolveCreateDraftLook("Researcher", "squircle.attentive", "#3b93f0");
    expect(draft).toEqual({ avatar_variant: "squircle.attentive", avatar_color: "#3b93f0" });
    // …and still renders identically under the server id.
    expect(resolveAvatarLook(SERVER_ID, draft.avatar_variant)).toEqual(
      resolveAvatarLook(createBotPreviewSeed("Researcher"), "squircle.attentive"),
    );
  });

  it("template creation: a bare shape keeps its shape and pins the previewed face", () => {
    const name = "Helper";
    const draft = resolveCreateDraftLook(name, "blob", null);
    const preview = resolveAvatarLook(createBotPreviewSeed(name), "blob");
    expect(draft.avatar_variant.startsWith("blob.")).toBe(true);
    expect(resolveAvatarLook(SERVER_ID, draft.avatar_variant)).toEqual(preview);
  });
});
