# 🧰 Tools Reference — Boom Tool Registry

Every tool a Boom bot can call, as registered in the Rust core. The source of truth is `ToolRegistry::with_builtins()` in `braining/boom-core/src/tools/mod.rs` — this page is a map of that registry by module and toolset, not a second catalog to keep in sync by hand.

<img alt="Area: reference" src="https://img.shields.io/badge/area-reference-0969da" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

> [!NOTE]
> **Total: 159 built-in tools.** The count is locked by tests in `braining/boom-core/src/tools/mod.rs` (`tool_names().len() == 159`). Tools served by connected MCP servers are additional and dynamic — they are not built-ins and are not counted here.

---

## How the registry works

- Each tool implements the `Tool` trait (`name`, `description`, JSON-Schema `schema`, `execute`) and registers under exactly one **toolset** in `ToolRegistry`.
- `GET /api/tools` lists the live registry; `POST /api/tools/run` dispatches one tool by name (see [API.md](API.md)).
- **ToolDeck** (`braining/boom-core/src/harness/react/deck.rs`) selects the per-turn subset the model is shown: a small core set is presented with full schemas, the rest are listed by name in an index, and the `search_tools` meta-tool loads a tool's full schema on demand when a turn needs it. Presentation is not reachability — a direct call by name is still validated and executed against the full scoped list.
- A bot can only search and call within its own scoped tool list; a subagent child's deck covers only its inherited list.

---

## Toolsets at a glance

Counts below are the `reg.register(...)` calls in `braining/boom-core/src/tools/mod.rs`, plus `channels::register_all` in `braining/boom-core/src/tools/channels.rs` and the final `search_tools` registration.

| Toolset | Tools | Module(s) in `braining/boom-core/src/tools/` |
|---|---:|---|
| `web` | 22 | `web.rs`, `research.rs`, `youtube.rs`, `github.rs`, `scrape.rs`, `web_harvest.rs`, `crawl.rs`, `http.rs`, `price_watch.rs`, `link_inspect.rs` |
| `channels` | 25 | `channels.rs` |
| `social` | 7 | `x_dm.rs`, `x_social.rs` |
| `browser` | 20 | `browser.rs`, `meeting.rs` |
| `desktop` | 8 | `desktop.rs`, `cua.rs` |
| `file` | 14 | `fs.rs`, `archive.rs` |
| `skills` | 12 | `skills.rs`, `teach.rs` |
| `memory` | 9 | `memory.rs`, `lessons.rs`, `brief.rs`, `session_search.rs` |
| `data` | 10 | `data.rs`, `code_exec.rs` |
| `terminal` | 8 | `shell.rs`, `ssh.rs` |
| `system` | 6 | `system.rs`, `usage.rs` |
| `subagent` | 7 | `braining/boom-core/src/harness/subagent.rs`, `braining/boom-core/src/harness/council.rs`, `braining/boom-core/src/tools/agent_run.rs` |
| `planning` | 4 | `plan.rs`, `goals.rs` |
| `cron` | 4 | `cron.rs` |
| `knowledge` | 4 | `knowledge.rs` |
| `speech` | 3 | `speech.rs` (+ `speech/` backends) |
| `documents` | 3 | `documents.rs` |
| `media` | 2 | `image.rs`, `vision.rs` |
| `shared` | 2 | `shared.rs` |
| `dm` | 3 | `dm.rs`, `primary_note.rs`, `work_submit.rs` |
| `bots` | 1 | `bot_admin.rs` |
| `artifacts` | 1 | `pages.rs` |
| `discovery` | 1 | `discovery.rs` |
| **Total** | **159** | |

---

## Toolsets in detail

### `file` — files and archives (14)

`fs.rs`: `file_read`, `file_write`, `file_edit`, `file_append`, `file_info`, `file_delete`, `file_copy`, `file_move`, `file_exists`, `dir_list`, `glob`, `grep`. `archive.rs`: `archive_extract`, `archive_create`. File tools run inside the calling bot's filesystem jail — paths outside the bot's workspace are refused.

### `terminal` — shell and SSH (8)

`shell.rs`: `shell_run`, `shell_bg`, `process_list`, `process_output`, `process_kill`. `ssh.rs`: `ssh_exec`, `ssh_upload`, `ssh_download` — SSH runs only against hosts from Boom's host book that are enabled for the calling bot.

### `web` — search, fetch, scrape, crawl (22)

`http.rs`: `http_get`, `http_post`, `download_file`. `web.rs`: `web_search`, `web_fetch`. `research.rs`: `deep_research` (see [DEEPSEARCH.md](DEEPSEARCH.md)). `scrape.rs`: `web_scrape`. `web_harvest.rs`: `web_harvest` — unified native web engine (`scrape`, `extract`, `search`, `map`, `crawl`) with rendered DOM capture, pre-scrape browser actions, tag filters, rich OpenGraph/JSON-LD metadata, wildcard multi-page structured extraction, and per-bot change tracking. `crawl.rs`: `web_map`, `web_crawl`, `web_crawl_status`, `web_crawl_result`, `web_crawl_cancel`. `youtube.rs`: `youtube_video`, `youtube_transcript`, `youtube_search`, `youtube_channel`, `youtube_playlist`, `youtube_comments`. `github.rs`: `github_trending`. `price_watch.rs`: `price_watch` — Deal Watcher: durable per-bot price watches on a product URL; Boom re-checks the page in the background, keeps the price history, and records an owner-visible alert when the price drops below the watch's target (or drops at all with no target). It only observes and reports — it never buys or orders. `link_inspect.rs`: `link_inspect` — one-call evidence pack for any URL a bot is handed: it classifies the link (GitHub repo, GitHub file, YouTube video, web page) and returns capped, structured facts (repo metadata, license, top-level tree and README excerpt; video metadata; page title/description/main content). It only collects evidence — missing fields are named, never invented — and leaves the analysis to the model.

### `browser` — the bot's own browser (20)

`browser.rs`: `browser_open`, `browser_snapshot`, `browser_screenshot`, `browser_click`, `browser_click_at`, `browser_drag`, `browser_key`, `browser_type`, `browser_dialog`, `browser_upload`, `browser_wait`, `browser_scroll`, `browser_close_tab`, `browser_close`, `browser_status`, `browser_request_help`, `browser_fill_saved_login`. `meeting.rs`: `meeting_join`, `meeting_status`, `meeting_leave`. Each bot browses in its own isolated browser context and on-disk profile.

### `channels` — channel operations (25)

`channels.rs` registers the send/edit/inspect operations for the connected channels: Telegram (`telegram_send_photo`, `telegram_send_document`, `telegram_send_sticker`, `telegram_edit_message`, `telegram_delete_message`, `telegram_get_chat_info`, `telegram_get_chat_members`, `telegram_pin_message`), Discord (`discord_send_embed`, `discord_edit_message`, `discord_delete_message`, `discord_add_reaction`, `discord_get_channel_info`, `discord_get_guild_info`, `discord_list_members`), Messenger (`messenger_send_image`, `messenger_send_quick_replies`, `messenger_send_buttons`, `messenger_get_user_profile`, `messenger_set_typing`), and Slack (`slack_send_blocks`, `slack_update_message`, `slack_delete_message`, `slack_list_channels`, `slack_get_user_info`).

### `desktop` — native OS desktop & Cua sandbox computer use (8)

`desktop.rs`: `desktop_screenshot` (DPI-aware + optional built-in Vision analysis), `desktop_windows` (list/focus/minimize/maximize), `desktop_ui_tree` (Windows UI Automation accessibility tree with clickable element centers), `desktop_click` (DPI-aware click/double-click/right-click/move/scroll), `desktop_drag`, `desktop_type` (Unicode text + OS hotkeys), `desktop_clipboard` (secret-shield redacted read / write). `cua.rs`: `cua_computer` — drives isolated **Cua** (`trycua/cua`, `cua-computer-server`) OS VMs and Docker desktop sandboxes (`start_sandbox`, `stop_sandbox`, `screenshot`, `accessibility_tree`, `click`, `drag`, `scroll`, `type`, `hotkey`, `run_command`, `clipboard`, `open`). Gated by `$BOOM_HOME/desktop-permissions.json`, `$BOOM_HOME/cua.json`, and the global Emergency Kill-Switch.

### `social` — X (Twitter) DMs, search, timelines, trends & posting (7)

`x_dm.rs`: `x_dm_conversations`, `x_dm_read`, `x_dm_send`. `x_social.rs`: `x_search`, `x_timeline`, `x_trends`, `x_post` — all driven through the calling bot's own persistent browser profile with zero X API keys. The owner signs in to X once in the bot's live browser view; signed-out profiles report `not_logged_in` and identity checks report `challenge` honestly.

### `memory` — memory, lessons, session history (9)

`memory.rs`: `remember_fact`, `recall_facts`, `forget_fact`, `set_user_location`, `get_current_location`. `lessons.rs`: `record_lesson`, `list_lessons`. `brief.rs`: `bot_brief`. `session_search.rs`: `session_search` — scoped to the calling bot's own sessions and to the surface the turn runs on, so a delegated bot cannot reach the owner's private history through another bot.

### `planning` and `cron` — plans, goals, routines (8)

`plan.rs`: `update_plan`. `goals.rs`: `goal_set`, `goal_progress`, `goal_get`. `cron.rs`: `cron_add`, `cron_list`, `cron_remove`, `routine_draft`.

### `knowledge`, `documents`, `data` (17)

`knowledge.rs`: `ingest_knowledge`, `search_knowledge`, `list_knowledge`, `delete_knowledge_doc`. `documents.rs`: `create_docx`, `create_xlsx`, `create_pdf`. `data.rs`: `json_parse`, `json_query`, `base64_encode`, `base64_decode`, `hash_sha256`, `hash_md5`, `read_sheet`, `sqlite_query`, `calculate`. `code_exec.rs`: `code_exec` — sandboxed Python/JavaScript/shell code interpreter with workspace artifact auto-discovery.

### `skills` — skill lifecycle (12)

`skills.rs`: `list_skills`, `view_skill`, `install_skill`, `install_skill_pack`, `approve_skill`, `approve_all_staged_skills`, `reject_skill`, `search_skills`, `publish_skill`, `rate_skill`, `learn_from_conversation`. `teach.rs`: `skill_teach_from_session`. See [SKILLS.md](SKILLS.md).

### `speech`, `media`, `system` (11)

`speech.rs`: `speech_speak`, `speech_voices`, `speech_transcribe`. `image.rs` / `vision.rs`: `generate_image`, `analyze_image`. `system.rs`: `env_get`, `env_list`, `date_now`, `uuid_new`, `machine_info`. `usage.rs`: `my_usage`.

### `subagent`, `dm`, `bots`, `shared`, `artifacts`, `discovery` (14)

Subagent delegation: `spawn_subagent`, `run_council`, `subagent_status`, `subagent_result`, `subagent_list`, `subagent_cancel`. External agent delegation: `agent_run` (`agent_run.rs`) — hand a task to an external CLI agent from the owner's agent book (registry, presets and the spawn engine live in the `boom-agents` crate, `braining/boom-agents/`); only agents the owner enabled for the calling bot work, the working directory stays inside the bot's workspace jail, and each run is tracked as a job in the Tasks view. Bot-to-bot messaging: `dm_bot` (`dm.rs`), `primary_note` (`primary_note.rs`). Work contracts: `dm_bot` accepts an optional `contract` — a typed assignment (`goal`, `inputs`, machine-checkable `done_when` conditions, `result_fields`) that the core verifies deterministically before the work counts as done; the recipient submits through `work_submit` (`work_submit.rs`), failed verification returns the exact gaps for up to 2 repair rounds, and an unverifiable result escalates to the owner unfinished instead of being marked done. The contract machinery (types, store, verifier) lives in `braining/boom-core/src/server/work_contract.rs`. Bot administration: `create_bot` (`bot_admin.rs`). Shared scratch space: `shared_write`, `shared_read`. Report pages: `create_page` (`pages.rs`). Discovery: `search_tools` (`discovery.rs`) — keyword search over the full built-in catalog, returning matching tools with their schemas; it is registered last because it searches a snapshot of everything registered before it.

---

## Supporting modules

Some files under `braining/boom-core/src/tools/` support the registry without registering a toolset of their own:

| Module | Role |
|---|---|
| `adaptive.rs` | Self-healing element relocation for selector-driven extraction in `web_scrape` |
| `challenge_help.rs` | The browser help-request flow behind `browser_request_help` |
| `extract.rs`, `json_schema.rs`, `retrieval.rs` | Structured extraction and retrieval helpers used by scrape/research tools |
| `geolocate.rs` | Location lookup behind the memory location tools |
| `hidden_instructions.rs` | Detection of instructions planted in fetched content; warnings ride on tool results |
| `mcp_adapter.rs`, `mcp_tasks.rs` | Bridging MCP server tools into the registry's dispatch path |
| `bot_skills.rs` | Per-bot custom-skill storage and review behind the `/api/bots/{id}/custom-skills` routes |

> [!TIP]
> To check the catalog yourself, call `GET /api/tools` on a running core, or read the registrations in `braining/boom-core/src/tools/mod.rs` — if this page and the registry ever disagree, the registry wins.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Boom README</a></sub></p>
