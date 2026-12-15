# 🧩 Extensions — How Dias Is Extended Today

Dias has three current extension surfaces — **skills**, **MCP servers**, and **connectors** — plus the in-app **Marketplace** that distributes bots and MCP servers. This page describes that model as it exists in the tree today.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

> [!IMPORTANT]
> An earlier design unified extensions into a single Python plugin system — a directory with `plugin.json` + `entry.py`, loaded in-process under a permission sandbox. **That system is retired.** No `plugin.json`/`entry.py` loader, `PluginManager`, or `PluginSandbox` exists in the current Rust core, and nothing in this tree loads Python plugin code. The sections below describe what replaced it; the retired design is summarised at the end for orientation only.

---

## The current model at a glance

| Surface | Unit | Runs code? | Where it lives | How it is added |
|---|---|---|---|---|
| Skills | Directory with `SKILL.md` | No — guidance the model reads | `skills/` (shipped) and `$DIAS_HOME/skills` (installed) | `install_skill` / `install_skill_pack` tools, skill registry, per-bot custom-skill flow |
| MCP servers | A server process speaking the Model Context Protocol | Yes — as its own process, driven by the `dias-mcp` runtime | Configured servers in Dias's storage; runtime in `plugins/dias-mcp/` | Marketplace catalog install, manual add, or config import — with review |
| Connectors | A Rust module implementing the connector trait | Yes — in-process in the core | `braining/dias-core/src/connectors/` | Built into the core; the owner connects an account in the app |
| Marketplace bots | A bot package (template + skills + configuration) | The bot runs on the normal harness | Community catalog + local install state | In-app Marketplace install |

---

## 1. Skills — guidance extensions

A skill is a directory containing a `SKILL.md`: YAML frontmatter (`name`, `description`, version, author) followed by instructions the model reads when the skill applies. Skills run no code of their own, so they need no permission system — the tools a skill tells the model to call go through the same broker and approval rules as any other tool call.

- Discovery and reading: `list_skills`, `view_skill`, `search_skills`.
- Installing: `install_skill` (from a skills.sh link, a GitHub repo, or a Gist) and `install_skill_pack` stage the candidate first; `approve_skill` / `approve_all_staged_skills` / `reject_skill` are the review gate before it becomes active.
- Per-bot custom skills: a skill pasted or linked for one bot is previewed, security-reviewed, and installed per bot through `braining/dias-core/src/tools/bot_skills.rs` and the `/api/bots/{id}/custom-skills` routes. A per-bot custom skill starts disabled until the owner enables it for that bot.
- The shipped catalog (61 skills) is catalogued in [SKILLS.md](SKILLS.md).

---

## 2. MCP servers — executable extensions

Executable extension happens through the **Model Context Protocol**. The runtime is the `dias-mcp` crate in `plugins/dias-mcp/` — an MCP client (and protocol implementation) that the core drives; the `dias-mcp` binary is also shipped beside the core server binary, and the Docker image copies it next to `dias-core-server` for the same reason.

How a server flows through Dias:

1. **Discover** — the in-app catalog (`GET /api/mcp/catalog`) serves the bundled catalog from `plugins/dias-mcp/catalog.json` (77 entries), layered with a last-good remote refresh: the effective catalog starts as the embedded snapshot, may be replaced by the on-disk cache, and is refreshed in the background from the community catalog repository. A failed refresh keeps serving the last-good catalog.
2. **Validate and install** — `POST /api/mcp/validate` checks a server definition; `POST /api/mcp/install` installs from the catalog; servers can also be added manually or brought in via `POST /api/mcp/import/preview` + install. OAuth-capable servers connect through `/api/mcp/oauth/url` → `/api/mcp/oauth/callback`, with the client registered via `/api/mcp/oauth/client`.
3. **Review** — a newly added server is not silently trusted: the server routes expose an approval step (`/api/mcp/servers/{name}/approval`, `/api/mcp/servers/{name}/approve`) before its tools are served to bots.
4. **Run** — once running, the server's tools are bridged into the tool registry's dispatch path (`braining/dias-core/src/tools/mcp_adapter.rs`) alongside the 150 built-ins, and appear in `GET /api/tools`. `GET /api/mcp/servers/{name}/tools` lists what a running server offers; `/api/mcp/servers/{name}/refresh` re-reads it.
5. **Manage** — `GET /api/mcp/servers`, `GET`/`DELETE /api/mcp/servers/{name}`, and `GET /api/mcp/servers/export` cover listing, removal, and export. Dias also exposes itself as an MCP server (`GET /api/mcp/dias-server`).

> [!NOTE]
> MCP servers run as separate processes with their own credentials. Dias holds the connection configuration and any OAuth tokens in its own secret storage; a server's tools still pass through Dias's permission broker when a bot calls them, and a payment-shaped call still parks for the owner's approval.

---

## 3. Connectors — built-in service integrations

Connectors are first-party integrations compiled into the core. Each lives in `braining/dias-core/src/connectors/<id>.rs` and implements the shared connector trait in `braining/dias-core/src/connectors/mod.rs`: a stable `id()`, a display name, and an OAuth or token connect flow. Tokens are stored one JSON file per connector at `$DIAS_HOME/connectors/<id>.json`, written atomically with mode `0600`.

The 22 connector ids in `ALL_CONNECTOR_IDS`:

| Group | Connector ids |
|---|---|
| Google | `gmail`, `gcalendar`, `gdrive`, `health`, `gsearchconsole`, `ganalytics`, `gads` |
| Work | `github`, `shopify`, `stripe`, `canva`, `meta_ads`, `qbooks` |
| Media and social | `spotify`, `social` |
| Travel and local | `flightaware`, `duffel`, `ticketmaster`, `places` |
| System | `finances`, `tailscale`, `email` |

The owner connects an account from the app's Connections surface; the API side is `GET /api/connectors`, `POST /api/connectors/{id}/connect`, `POST /api/connectors/{id}/token`, and the OAuth routes under `/api/connectors/{id}/oauth/…`. Adding a new connector is a core contribution (a new module + registration), not an install — see the trait documentation at the top of `connectors/mod.rs` for the contract a new connector must keep.

---

## 4. Marketplace — distribution

The Marketplace is the distribution layer over the surfaces above:

- **Bots** — `GET /api/marketplace` serves the community bot catalog; `POST /api/marketplace/install` installs a bot package, `/api/marketplace/installed` lists what is installed, and `/api/marketplace/uninstall` removes one. Bot templates have their own routes under `/api/bot-templates` (including `publish` and `use-community`).
- **MCP servers** — the catalog in §2 is the Marketplace's server shelf.
- **Skills** — the skill registry routes (`/api/skills/registry`, `/api/skills/marketplace`) publish and install shared skills through the same staging-and-review flow as §1.

Install is review-first throughout: staged skills wait for approval, new MCP servers wait for approval, and an installed package can be withdrawn/uninstalled cleanly.

---

## The retired Python plugin design (historical)

For orientation only — none of this exists in the current tree:

| Retired piece | What it was | Replaced by |
|---|---|---|
| `plugin.json` + `entry.py` directories | Python code plugins loaded in-process with full agent privileges | MCP servers (separate processes, §2) |
| `PluginManifest` / `PluginManager` / `PluginSandbox` under `agent/src/extensibility/` | Manifest validation, lifecycle (`install → enable → disable → uninstall`), and a declared-permissions sandbox (`network`, `filesystem`, `shell`, `env`) | Staging + approval review for skills and MCP servers; the permission broker for tool calls |
| `skill_loader.py` / `skills_hub.py` / `plugin_registry.py` | The two pre-unification loaders the design was meant to merge | `braining/dias-core/src/tools/skills.rs` and the registry in `braining/dias-core/src/tools/mod.rs` |
| Proposed tools `list_plugins`, `enable_plugin`, `install_plugin`, … | Plugin lifecycle as agent tools | Never shipped; the skill and MCP tool families in [TOOLS.md](TOOLS.md) cover the space |

The design's instincts — declare what an extension needs, review before it runs, never let an extension silently gain reach — survive in the current model; the mechanism moved from in-process Python to staged review plus separate MCP processes.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
