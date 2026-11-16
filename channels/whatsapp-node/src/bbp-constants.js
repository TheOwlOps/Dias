// Shared BBP v1 constants for the WhatsApp Personal bridge.
//
// This module is deliberately dependency-free (no Baileys import) so
// bridge.json's drift guard, the surface (src/bbp.ts) and lightweight
// tooling all read the SAME capability declaration — the exact JSON
// translation of Rust's `whatsapp_personal_capabilities()` in
// braining/boom-core/src/server/channels/model.rs (key order matches
// the Rust struct field order, like the Zalo bridge's constant).
//
// bridge.json embeds `capabilities` = BBP_CAPABILITIES and a
// top-level `pacing` = PACING (the manifest-level copy from the §8
// sketch; the capabilities object carries the same policy nested).
export const BRIDGE_VERSION = "0.1.0";
export const CHANNEL_ID = "whatsapp-personal";
export const ACCOUNT_ID = "default";
/** Retcode for a refused not-yet-risk-acknowledged login start.
 *  Zalo's surface uses the 3xxx band for client errors (3002 =
 *  validation); 3003 is the WhatsApp bridge's documented
 *  RISK_NOT_ACKNOWLEDGED code in that same band. The error envelope's
 *  data is { message: "risk_not_acknowledged", code:
 *  "RISK_NOT_ACKNOWLEDGED" }. */
export const RETCODE_RISK_NOT_ACKNOWLEDGED = 3003;
/** Retcode when the pacing daily soft cap is exhausted. 5xxx is
 *  Zalo's availability band (5001 = not_logged_in); 5003 = the send
 *  is refused by the bridge's own pacing policy (surfaced, never
 *  silently dropped). data.code = "PACING_DAILY_CAP". */
export const RETCODE_PACING_DAILY_CAP = 5003;
export const PACING = {
    min_interval_ms: 1200,
    jitter_ms: 800,
    daily_soft_cap: 250,
};
export const BBP_CAPABILITIES = {
    direct_messages: true,
    groups: true,
    threads: false,
    max_text_len: null,
    segments: {
        text: "native",
        mention: "native",
        reply: "native",
        image: "native",
        voice: "native",
        video: "native",
        file: "native",
        sticker: "native",
        location: "native",
        contact: "native",
        link: "native",
        face: "unsupported",
        poke: "unsupported",
        forward: "degraded",
    },
    edit: "native",
    delete_for_everyone: "native",
    // Rust ReactionSupport::Any serializes as the bare string "any".
    reactions: "any",
    typing: true,
    presence: true,
    receipt_delivered: true,
    receipt_read: true,
    reply_window: null,
    media_max_bytes: null,
    history_backfill: "degraded",
    multi_account: false,
    pacing: {
        min_interval_ms: 1200,
        jitter_ms: 800,
        daily_soft_cap: 250,
    },
};
/** BBP action names this bridge actually implements (bridge.json). */
export const BBP_ACTIONS = [
    "message.send",
    "message.edit",
    "message.react",
    "message.delete",
    "typing.start",
    "conversation.get",
    "conversation.members",
    "user.get",
    "account.status",
    "account.logout",
    "account.login.start",
    "account.ack_risk",
];
/** BBP event kinds this bridge actually emits (bridge.json). */
export const BBP_EVENTS = [
    "message.created",
    "message.deleted",
    "reaction.added",
    "typing",
    "receipt.delivered",
    "receipt.read",
    "login.state_changed",
    "meta.heartbeat",
    "meta.error",
];
