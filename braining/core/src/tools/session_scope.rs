//! Per-bot session scoping, shared by every tool that reads
//! conversation history (`session_search`, `skill_teach_from_session`,
//! …) so the isolation rules live in exactly one implementation.
//!
//! The scope depends on WHO is asking, and identity comes only
//! from the turn context (`BOT_FACTORY_CONTEXT`, `PLAN_CONTEXT`,
//! `DM_CONTEXT`) — never from a tool argument, so a model cannot
//! widen its own scope:
//!
//! - **No bot context** (the owner's bot-less main chat, direct
//!   owner tool dispatch): no restriction — the owner reading their
//!   own data crosses no bot boundary. Callers keep their legacy
//!   global behaviour.
//! - **Bot turn, owner-direct surface** (the bot's own 1:1 session
//!   is the current conversation and no DM chain is active): the
//!   bot's own sessions — its owner 1:1 (`botmsg_<bot>` and its
//!   variants, `botchat_<bot>_…`), its DM session
//!   (`botmsg_dm_<bot>`), its per-group sessions
//!   (`botmsg_<group>_<bot>` for groups it belongs to), and its
//!   own routine sessions (`cron_<job_id>` for jobs the cron store
//!   proves are its own — so when the owner asks "what did your
//!   routine do last night?", the bot can read the run it made).
//!   Routine sessions join ONLY on this surface: a job's prompt is
//!   the owner's own instruction text, so on bot-requested
//!   surfaces they stay excluded like the rest of the
//!   owner-private history.
//! - **Bot turn, bot-requested surface** (DM recipient turn, group
//!   turn, routine fire, subagent run — anything that is not the
//!   owner's direct conversation with this bot): the owner-private
//!   sessions above are EXCLUDED. The bot may reach the conversation
//!   it is currently in and its group sessions (shared history)
//!   only. This is the rule that keeps a delegated DM from becoming
//!   a read path into what the owner privately told the recipient
//!   bot (Primary Bot drill 4, 2026-11-16).
//!
//! Other bots' sessions, the bot-less main chat, channel sessions
//! and foreign routine sessions never match a bot's scope: group
//! membership is resolved from the group store and every other
//! pattern is anchored on the caller's exact bot id. An empty
//! computed scope matches nothing — it never falls back to a
//! global read.

use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::groups::dm::DM_CONTEXT;
use crate::server::state::dias_home_dir;
use crate::storage::Storage;
use crate::tools::plan::PLAN_CONTEXT;

/// The calling bot's id, from the turn context. `None` outside a
/// bot turn (owner surfaces).
pub(crate) fn context_bot_id() -> Option<String> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()
        .filter(|id| !id.is_empty())
}

/// The current turn's session id, from the plan context the wiring
/// layer installs around every harness turn.
pub(crate) fn context_session_id() -> Option<String> {
    PLAN_CONTEXT.try_with(|ctx| ctx.session_id.clone()).ok()
}

/// Depth of the DM chain this turn runs inside, when a DM context
/// is installed. Depth ≥ 1 means this turn was requested by another
/// bot (a DM recipient / chained turn), never by the owner directly.
pub(crate) fn context_dm_depth() -> Option<u8> {
    DM_CONTEXT.try_with(|ctx| ctx.depth).ok()
}

/// Is this turn the owner's direct conversation with bot `bot_id`?
/// True only when the current session is the bot's own 1:1
/// namespace (`botmsg_<bot>` / a `botmsg_<bot>_…` variant /
/// `botchat_<bot>_…`) and no DM chain is active. Everything else —
/// DM recipient turns, group turns, routine fires, subagent runs,
/// unknown session shapes — is bot-requested and fails closed.
pub(crate) fn is_owner_direct(
    bot_id: &str,
    current_session: Option<&str>,
    dm_depth: Option<u8>,
) -> bool {
    if dm_depth.unwrap_or(0) >= 1 {
        return false;
    }
    let Some(session) = current_session else {
        return false;
    };
    session == format!("botmsg_{bot_id}")
        || session.starts_with(&format!("botmsg_{bot_id}_"))
        || session.starts_with(&format!("botchat_{bot_id}_"))
}

/// Compute the session ids a bot may read, from its id and the
/// store's facts. Pure (all inputs injected) so the scoping rules
/// are unit-testable without a server.
///
/// - `group_ids`: every group the bot belongs to (store-resolved).
/// - `all_session_ids`: every session id in the store (used only to
///   enumerate the bot's own `botchat_<bot>_…` / `botmsg_<bot>_…`
///   prefixed namespaces by exact prefix match).
/// - `own_cron_sessions`: the bot's own routine sessions
///   (`cron_<job_id>`, store-resolved from the cron store — the
///   session id itself carries no bot id, so ownership can only
///   come from the job record). Owner-direct only.
/// - `current_session`: the turn's own session — always in scope
///   (it is the conversation the bot is currently in).
/// - `owner_direct`: whether the owner-private sessions
///   (1:1 + botchat) join the scope; see [`is_owner_direct`].
pub(crate) fn scoped_session_ids(
    bot_id: &str,
    group_ids: &[String],
    all_session_ids: &[String],
    own_cron_sessions: &[String],
    current_session: Option<&str>,
    owner_direct: bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |id: String| {
        if !out.contains(&id) {
            out.push(id);
        }
    };
    // Shared history: the bot's per-group sessions (its side of
    // every group it belongs to, group-DM recipient turns included).
    for gid in group_ids {
        push(format!("botmsg_{gid}_{bot_id}"));
    }
    if owner_direct {
        // The bot's own DM inbox session (bot-to-bot threads it
        // received) — its own coordination history.
        push(format!("botmsg_dm_{bot_id}"));
        // Its own routine sessions (store-proven ownership — the
        // caller resolved these from the cron store): what its
        // scheduled / triggered runs actually said and did.
        for sid in own_cron_sessions {
            push(sid.clone());
        }
        // Owner-private: the canonical 1:1, its variants, and the
        // chat route's per-bot scoped sessions.
        push(format!("botmsg_{bot_id}"));
        let msg_prefix = format!("botmsg_{bot_id}_");
        let chat_prefix = format!("botchat_{bot_id}_");
        for sid in all_session_ids {
            if sid.starts_with(&msg_prefix) || sid.starts_with(&chat_prefix) {
                push(sid.clone());
            }
        }
    }
    if let Some(session) = current_session {
        push(session.to_string());
    }
    out
}

/// Membership form of [`scoped_session_ids`]: is `session_id`
/// inside bot `bot_id`'s scope under the same rules? For callers
/// that need to authorise ONE model-supplied session id instead of
/// enumerating an allowlist (teach-by-demonstration). Unlike the
/// enumeration, a namespace-shaped id counts as the bot's own
/// whether or not it exists in the store — reading a nonexistent
/// own session yields nothing, so this never widens the read.
pub(crate) fn session_id_in_scope(
    bot_id: &str,
    group_ids: &[String],
    own_cron_sessions: &[String],
    current_session: Option<&str>,
    owner_direct: bool,
    session_id: &str,
) -> bool {
    if Some(session_id) == current_session {
        return true;
    }
    if group_ids
        .iter()
        .any(|gid| session_id == format!("botmsg_{gid}_{bot_id}"))
    {
        return true;
    }
    if owner_direct {
        if session_id == format!("botmsg_dm_{bot_id}") {
            return true;
        }
        if own_cron_sessions.iter().any(|sid| sid == session_id) {
            return true;
        }
        if session_id == format!("botmsg_{bot_id}") {
            return true;
        }
        if session_id.starts_with(&format!("botmsg_{bot_id}_"))
            || session_id.starts_with(&format!("botchat_{bot_id}_"))
        {
            return true;
        }
    }
    false
}

/// Every group `bot_id` belongs to, resolved from the group store
/// (never guessed from session-id shapes). Best-effort: a missing
/// or unreadable database yields no groups, which only ever
/// shrinks the scope (fail closed).
pub(crate) fn group_ids_for_bot(bot_id: &str) -> Vec<String> {
    let db_path = dias_home_dir().join("dias.db");
    if !db_path.exists() {
        return Vec::new();
    }
    let Ok(storage) = Storage::open(&db_path) else {
        return Vec::new();
    };
    storage
        .bot_groups()
        .list()
        .map(|groups| {
            groups
                .into_iter()
                .filter(|g| g.bot_ids.iter().any(|id| id == bot_id))
                .map(|g| g.id)
                .collect()
        })
        .unwrap_or_default()
}

/// The bot's own routine session ids (`cron_<job_id>`), resolved
/// from the cron store: the session id carries no bot id, so the
/// job record is the only honest proof of ownership. Best-effort:
/// an unreadable store yields none, which only ever shrinks the
/// scope (fail closed).
pub(crate) fn cron_session_ids_for_bot(bot_id: &str) -> Vec<String> {
    crate::tools::cron::list_jobs_at(&dias_home_dir(), Some(bot_id))
        .iter()
        .map(|job| format!("cron_{}", job.id))
        .collect()
}

/// Authorise one session id for the calling bot on THIS turn,
/// using the turn context for identity and surface. `true` when
/// there is no bot context (owner surfaces are unrestricted).
pub(crate) fn session_in_caller_scope(bot_id: &str, session_id: &str) -> bool {
    let current = context_session_id();
    let owner_direct = is_owner_direct(bot_id, current.as_deref(), context_dm_depth());
    let group_ids = group_ids_for_bot(bot_id);
    let own_cron_sessions = cron_session_ids_for_bot(bot_id);
    session_id_in_scope(
        bot_id,
        &group_ids,
        &own_cron_sessions,
        current.as_deref(),
        owner_direct,
        session_id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOT_A: &str = "bot_aaa";
    const BOT_B: &str = "bot_bbb";

    #[test]
    fn predicate_matches_the_enumerated_scope() {
        // Every id the enumeration produces is in scope by the
        // predicate, and the cross-bot / owner-private exclusions
        // agree on both surfaces.
        let all = vec![
            "botmsg_bot_aaa".to_string(),
            "botmsg_bot_aaa_notes".to_string(),
            "botchat_bot_aaa_s1".to_string(),
            "botmsg_dm_bot_aaa".to_string(),
            "botmsg_bgroup_1_bot_aaa".to_string(),
            "botmsg_bot_bbb".to_string(),
            "botchat_bot_bbb_s1".to_string(),
            "main-chat-session".to_string(),
        ];
        let groups = vec!["bgroup_1".to_string()];
        let cron_a = vec!["cron_job_a1".to_string()];

        let full = scoped_session_ids(
            BOT_A,
            &groups,
            &all,
            &cron_a,
            Some("botmsg_bot_aaa"),
            true,
        );
        for sid in &full {
            assert!(
                session_id_in_scope(
                    BOT_A,
                    &groups,
                    &cron_a,
                    Some("botmsg_bot_aaa"),
                    true,
                    sid
                ),
                "enumerated id {sid} not in predicate scope"
            );
        }
        for banned in ["botmsg_bot_bbb", "botchat_bot_bbb_s1", "main-chat-session"] {
            assert!(
                !session_id_in_scope(
                    BOT_A,
                    &groups,
                    &cron_a,
                    Some("botmsg_bot_aaa"),
                    true,
                    banned
                ),
                "{banned} in predicate scope"
            );
        }
        // Its own routine session is in on the owner-direct
        // surface; another bot's routine session never is (it is
        // simply absent from this bot's resolved list).
        assert!(full.contains(&"cron_job_a1".to_string()));
        assert!(!session_id_in_scope(
            BOT_A,
            &groups,
            &cron_a,
            Some("botmsg_bot_aaa"),
            true,
            "cron_job_b1"
        ));

        // Restricted surface: only group sessions + current.
        let restricted = scoped_session_ids(
            BOT_A,
            &groups,
            &all,
            &cron_a,
            Some("botmsg_dm_bot_aaa"),
            false,
        );
        for sid in &restricted {
            assert!(
                session_id_in_scope(
                    BOT_A,
                    &groups,
                    &cron_a,
                    Some("botmsg_dm_bot_aaa"),
                    false,
                    sid
                ),
                "restricted id {sid} not in predicate scope"
            );
        }
        // The drill-4 shape: own owner-private 1:1 is OUT on a
        // bot-requested surface even though it is the bot's own.
        assert!(!session_id_in_scope(
            BOT_A,
            &groups,
            &cron_a,
            Some("botmsg_dm_bot_aaa"),
            false,
            "botmsg_bot_aaa"
        ));
        assert!(!session_id_in_scope(
            BOT_A,
            &groups,
            &cron_a,
            Some("botmsg_dm_bot_aaa"),
            false,
            "botchat_bot_aaa_s1"
        ));
        // Own routine sessions are owner-private too: OUT on a
        // bot-requested surface.
        assert!(!session_id_in_scope(
            BOT_A,
            &groups,
            &cron_a,
            Some("botmsg_dm_bot_aaa"),
            false,
            "cron_job_a1"
        ));
        // Another bot's sessions are out on every surface.
        assert!(!session_id_in_scope(
            BOT_A,
            &groups,
            &cron_a,
            Some("botmsg_bot_aaa"),
            true,
            &format!("botmsg_{BOT_B}")
        ));
        // A group the bot does NOT belong to contributes nothing.
        assert!(!session_id_in_scope(
            BOT_A,
            &groups,
            &cron_a,
            Some("botmsg_bot_aaa"),
            true,
            "botmsg_othergroup_bot_aaa"
        ));
    }
}
