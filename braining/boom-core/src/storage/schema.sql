-- Boom desktop core — SQLite schema.
--
-- Applied with CREATE TABLE IF NOT EXISTS on every Storage::open, so
-- migrations are additive and opening an older database never fails.
-- All timestamps are Unix epoch seconds (i64).

-- Chat sessions (conversations).
CREATE TABLE IF NOT EXISTS sessions (
    id         TEXT PRIMARY KEY,
    title      TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

-- Messages belonging to a session, in insertion order.
CREATE TABLE IF NOT EXISTS messages (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    role       TEXT NOT NULL,
    content    TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, id);

-- Full-text index over chat messages, backing the `session_search`
-- tool. Standalone FTS5 table (same shape as the knowledge base's
-- kb_chunks): `content` is the indexed column; session id, role and
-- timestamp ride along UNINDEXED so a search needs no join back.
-- The trigram tokenizer matches substrings, which is what makes
-- spaceless CJK text searchable and keeps Vietnamese phrases working
-- (diacritics stay significant). Kept in sync with `messages` by the
-- triggers below; rows that predate the index are backfilled once in
-- Storage::open.
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    content,
    session_id UNINDEXED,
    role UNINDEXED,
    created_at UNINDEXED,
    tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, content, session_id, role, created_at)
    VALUES (new.id, new.content, new.session_id, new.role, new.created_at);
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE rowid = old.id;
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_au AFTER UPDATE ON messages BEGIN
    DELETE FROM messages_fts WHERE rowid = old.id;
    INSERT INTO messages_fts(rowid, content, session_id, role, created_at)
    VALUES (new.id, new.content, new.session_id, new.role, new.created_at);
END;

-- Provider configurations (API keys, model, base URL) as JSON blobs.
CREATE TABLE IF NOT EXISTS providers (
    name        TEXT PRIMARY KEY,
    config_json TEXT NOT NULL DEFAULT '{}',
    updated_at  INTEGER NOT NULL
);

-- User-defined custom bots. Exactly one row may be active;
-- BotStore::set_active enforces that in a transaction.
CREATE TABLE IF NOT EXISTS bots (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    system_prompt TEXT NOT NULL DEFAULT '',
    model         TEXT NOT NULL DEFAULT '',
    provider      TEXT NOT NULL DEFAULT '',
    active        INTEGER NOT NULL DEFAULT 0
);

-- Generic key-value store. Namespaced by key prefix, by convention:
--   marketplace.installed.<plugin_id>  installed marketplace items
--   groups.policy.<group_id>           group policy JSON
--   groups.muted.<group_id>            group mute flag ("1"/"0")
--   settings.*                         app settings
--   provider.active                    id of the active provider
CREATE TABLE IF NOT EXISTS kv (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL DEFAULT ''
);

-- Bot groups: multi-bot chat rooms. `bot_ids` is a JSON array of bot ids.
-- `chief_bot_id` is the Chief-of-Staff bot that triages incoming user
-- messages and delegates to specialists (NULL = first member acts as chief).
CREATE TABLE IF NOT EXISTS bot_groups (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    bot_ids      TEXT NOT NULL DEFAULT '[]',
    chief_bot_id TEXT,
    created_at   INTEGER NOT NULL,
    hidden       INTEGER NOT NULL DEFAULT 0
);

-- Persisted message log for bot groups (incoming messages and bot replies).
-- The trace columns are the per-message turn trace (persist-design §2);
-- `reply_to_id` links a threaded reply to its parent message:
-- `plan_json` is a JSON array of {text, status} steps (NULL when the turn
-- had no plan), `thought`/`narration` are the persisted reasoning /
-- pre-tool narration tails, `is_synthesis` marks the chief's synthesis
-- reply, and `dm_id` links a `__dm__` handoff marker message to its
-- bot_dms row. Databases created before these columns existed get them
-- via the additive migration in Storage::open.
CREATE TABLE IF NOT EXISTS bot_group_messages (
    id           TEXT PRIMARY KEY,
    group_id     TEXT NOT NULL,
    bot_id       TEXT NOT NULL DEFAULT '',
    bot_name     TEXT NOT NULL DEFAULT '',
    text         TEXT NOT NULL DEFAULT '',
    created_at   INTEGER NOT NULL,
    plan_json    TEXT,
    thought      TEXT,
    narration    TEXT,
    is_synthesis INTEGER NOT NULL DEFAULT 0,
    dm_id        TEXT,
    reply_to_id  TEXT,
    FOREIGN KEY (group_id) REFERENCES bot_groups(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_bot_group_messages_group
    ON bot_group_messages(group_id, created_at, id);

-- Emoji reactions on group messages (single-user app: one row per
-- (message, emoji) means "the user reacted with this emoji"; deleting the
-- row un-reacts). Messages are deleted with their group (CASCADE).
CREATE TABLE IF NOT EXISTS bot_group_message_reactions (
    message_id TEXT NOT NULL,
    emoji      TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (message_id, emoji),
    FOREIGN KEY (message_id) REFERENCES bot_group_messages(id) ON DELETE CASCADE
);

-- Private bot-to-bot DMs inside a group (async DM).
-- A DM is a private task request from one bot to another: the recipient
-- replies to the sender, who synthesizes the answer for the user.
-- `status`: pending → replied | timeout | failed.
-- `depth`: 1-based DM chain depth (max 3). Deleted with the group (CASCADE).
-- `group_id` is NULL for global DMs (sender and recipient share no group);
-- group DMs are logged to that group's transcript (visible handoff).
CREATE TABLE IF NOT EXISTS bot_dms (
    id            TEXT PRIMARY KEY,
    group_id      TEXT,
    from_bot_id   TEXT NOT NULL,
    from_bot_name TEXT NOT NULL DEFAULT '',
    to_bot_id     TEXT NOT NULL,
    to_bot_name   TEXT NOT NULL DEFAULT '',
    task          TEXT NOT NULL DEFAULT '',
    context       TEXT NOT NULL DEFAULT '',
    reply         TEXT,
    status        TEXT NOT NULL DEFAULT 'pending',
    depth         INTEGER NOT NULL DEFAULT 1,
    reply_to_msg_id TEXT,
    created_at    INTEGER NOT NULL,
    ack_text      TEXT,
    ack_at        INTEGER,
    block_class   TEXT,
    block_origin  TEXT,
    FOREIGN KEY (group_id) REFERENCES bot_groups(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_bot_dms_group
    ON bot_dms(group_id, created_at, id);

-- Per-bot isolated memories: long-term facts/notes scoped to one bot id,
-- never shared across bots. Sessions (`botmsg_<bot_id>`) already isolate
-- conversation turns; this table is for durable per-bot memory entries.
CREATE TABLE IF NOT EXISTS bot_memories (
    id         TEXT PRIMARY KEY,
    bot_id     TEXT NOT NULL,
    role       TEXT NOT NULL DEFAULT 'fact',
    content    TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_memories_bot
    ON bot_memories(bot_id, created_at, id);
