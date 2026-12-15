# AGENTS.md — working on Boom

A guide for AI agents and new contributors. Read this first; it covers
what Boom is, where things live, how to build and test, and the
invariants your changes must not break.

## What Boom is

Boom is an open-source desktop app that runs a **roster of AI bots** on
the user's own machine. Each bot is a persistent worker with its own
computer (workspace, Chromium browser profile, files, shell), memory,
skills, and schedule. Bots chat 1:1 with the owner, work together in
group chats, message each other directly, and run routines while the
owner is away. The agent engine is a Rust core that runs **in-process**
in the Tauri desktop app — there is no Boom cloud and no separate
backend to deploy. Owners bring their own model providers.

## Repository map

| Path | What lives there | Stack |
|---|---|---|
| `braining/boom-core/` | The agent engine: agent loop (`harness/`), LLM providers (`providers/`), service connectors (`connectors/`), the tool registry (`tools/`), the local HTTP API (`server/`), storage, groups, security, SSH, proxy. Also builds the headless `boom-core-server` binary. | Rust |
| `braining/boom-agents/` | External CLI-agent orchestration: the owner's agent book, headless run engine with structured-output parsing and a time leash. The core keeps only the thin wiring (the `agent_run` tool, per-bot enablement, routes). | Rust |
| `braining/boom-video/` | Video analysis pipeline: probe, frame sampling, timeline merge, and artifact cache. | Rust |
| `braining/cli/` | Command-line front-end for the core. | Rust |
| `boom-desktop/` | The desktop app: React UI in `src/`, Tauri shell in `src-tauri/`. This is the shipped product. | TypeScript + React, Tauri 2 |
| `boom-installer/` | Windows graphical setup shell that embeds and drives the NSIS installer payload silently. | Rust, Tauri 2 |
| `boom-mobile/` | A dependency-free PWA at the root, plus the native Android app in `android/`. | HTML/JS; Kotlin + Compose |
| `channels/` | Standalone channel bridges that run beside the core: `facebook-personal/`, `whatsapp-node/`, `zalo-node/`. (Built-in channels live in `braining/boom-core/src/server/channels/`.) | Node / Python |
| `plugins/boom-mcp/` | The MCP runtime the core uses to host MCP servers. | Rust |
| `plugins/examples/` | Example `boom.plugin` packages — installable bundles of MCP servers, skills, and starter instructions — plus the sample skill they reference. | JSON / Markdown |
| `thirdparty/` | Vendored MCP servers Boom maintains itself (permissive licenses only, each with its upstream LICENSE, `UPSTREAM.md` and `CHANGES.md` — see `thirdparty/README.md`). | JavaScript / Python |
| `skills/` | Bundled skills — one directory per skill, each with a `SKILL.md`. | Markdown |
| `assets/` | Brand assets (logo). | — |
| `docs/` | Documentation; start at `docs/README.md`. | Markdown |
| `evals/` | Evaluation suites for bot behaviour. | Mixed |
| `deploy/` | Docker/Podman packaging for running `boom-core-server` 24/7. | Shell |
| `tools/` | The browser-automation sidecar (`browser-sidecar/`) the core spawns for its `browser_*` tools. | Node |
| `scripts/` | Release and build helper scripts (checksums, `latest.json`, cross-builds). | Shell / PowerShell |
| `provider-ui-design/` | Design records for the provider settings UI (design note + capability-parity checklist). | Markdown |

Bot data lives outside the repo in `$BOOM_HOME` (default `~/.boom`):
rosters, sessions, memory, channel credentials, and the API token.

## Build & test

```bash
# Core (from the repo root)
export PATH="$HOME/.cargo/bin:$PATH"
cargo test -p boom-core            # core test suite
cargo build -p boom-core           # lib + boom-core-server binary

# Desktop (from boom-desktop/)
npm ci
npm test                           # vitest suite
npm run typecheck                  # tsc --noEmit
npm run tauri dev                  # run the app
npm run tauri build                # production bundle
```

Practical notes:

- When you work in a **git worktree**, give it its own
  `CARGO_TARGET_DIR` — sharing a target dir across worktrees produces
  stale binaries and phantom test results.
- The desktop app talks to the core's API at `127.0.0.1:18080`
  (`BOOM_API_PORT` overrides). Every API request needs the per-install
  token from `$BOOM_HOME/.api_token`; the desktop shell attaches it
  automatically.
- A full parallel test run can show a known family of shared-state
  flakes. Attribute any failure by re-running it in isolation before
  calling it a regression — and never loosen an assertion to go green.

## Invariants — do not break these

- **Per-bot isolation.** A bot's memory, files, credentials, sessions,
  and tool state are scoped to that bot. Caller identity comes from
  the **turn context**, never from a model-supplied argument. Tools
  that read conversation history are scope-checked: a bot can only
  search sessions that are provably its own (group membership is
  resolved from the store), and its owner-private history is reachable
  **only on owner-direct turns** — never on bot-to-bot DM, group,
  routine, or sub-agent turns. The owner's own bot-less main chat
  keeps global search. The same scoping applies to any tool that
  takes a session identifier.
- **Payments-only approvals.** Every bot action is classified and
  written to the audit trail, but only **payment / money actions**
  pause for the owner's approval; everything else runs automatically.
  The deny floors are not approvals and stay in force: the secret
  shield, the shell catastrophic floor, fail-closed handling of
  undetermined password fields, owner-route API auth, the sandbox
  jail, per-bot SSH host allowlists, MCP install review, and the
  staged-skill owner flow.
- **Secret shield.** Credentials and secrets are redacted before
  anything reaches the model, and blocked on the way out — including
  in bot-to-bot messages.
- **Bot-to-bot discipline.** Direct messages between bots are capped
  (20 per bot per day, 5 per pair per day), pass the secret shield on
  send, and stop entirely when the owner flips the messaging kill
  switch. A designated **Primary Bot** coordinates the roster through
  these same rails — it gets no exceptions and no extra access.
- **Tool registry.** Bots act through the registry in
  `braining/boom-core/src/tools/` (156 tools). ToolDeck selects the
  subset a turn actually needs; register new tools there rather than
  wiring ad-hoc calls.
- **Locales are nested JSON.** UI strings live in
  `boom-desktop/public/locales/*.json` as a **nested** tree with full
  parity across all 8 languages (1,877 keys each). Never flatten the
  files; add keys inside the tree in every language.

## Working conventions

- **No decorative code.** Every function and module must be on a real
  execution path. If nothing calls it, delete it — with evidence that
  references are truly zero. When in doubt, keep it and say why.
- **Comments earn their place.** Explain why, invariants, and safety
  boundaries; don't narrate what the next line does, and don't leave
  stale comments behind when behaviour changes. License attributions
  stay verbatim.
- **One commit per logical change**, pushed to `main`. Keep changes
  focused; a docs change does not ride along with a behaviour change.
- **UI changes ship with before/after evidence.** Any UI change an
  agent delivers must include before AND after captures of the
  **same scenario, same viewport, and same theme**, with the base
  revision and the change revision recorded alongside. After-only
  evidence counts as incomplete. If a real baseline cannot be
  captured, declare exactly what evidence is missing and report the
  work as not fully verified — never as done.
- **Agents never release.** Version bumps, tags, and release builds
  happen only on the project owner's explicit order.
- **Use Boom's own terminology** for its concepts (roster, Primary
  Bot, ToolDeck, Goal Runner, routines, the secret shield) in code,
  comments, and docs — and describe Boom in its own terms, without
  framing it against other products.

## Pointers

- Documentation index: [`docs/README.md`](docs/README.md)
- Build details: [`docs/BUILD.md`](docs/BUILD.md) ·
  [`docs/DESKTOP_BUILD.md`](docs/DESKTOP_BUILD.md)
- Tools reference: [`docs/TOOLS.md`](docs/TOOLS.md) · API:
  [`docs/API.md`](docs/API.md) · Channels:
  [`docs/channels.md`](docs/channels.md)
- Working discipline of the bots themselves:
  [`docs/working-mechanisms.md`](docs/working-mechanisms.md)
