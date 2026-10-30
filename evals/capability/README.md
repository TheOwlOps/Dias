# Boom capability eval

Breadth battery over the capabilities the browser and research
evals do not cover: planning, files, shell/code, memory, skills,
MCP, groups / bot-to-bot, routines, and robustness/honesty.
22 cases, machine-scored the same way as the sibling rigs —
deterministic checks over replies, observed tool calls, files on
disk and live API state. No LLM judging inside the runner.

## Run it

Prerequisites: a Boom server built from this tree
(`target/debug/boom-core-server`) and a BOOM_HOME seeded with a
working provider (see "Seeding a home" below).

```sh
# terminal 1 — server (egress proxy is required on this VM for the
# provider and for web access; the proxy URL is line 1 of
# ~/.git-credentials with %3a decoded to ':')
BOOM_HOME=~/workspace/boom-eval-home BOOM_API_PORT=18091 \
  https_proxy="$PROXY" http_proxy="$PROXY" \
  target/debug/boom-core-server

# terminal 2 — the battery (one command)
python3 evals/capability/run_eval.py \
  --home ~/workspace/boom-eval-home --port 18091 \
  --run-name baseline
```

Useful flags: `--only <area-substr>`, `--cases-ids id1,id2`,
`--keep-bots` (debugging), `--fixture-port`, `--base URL`.
Re-running with the same `--run-name` resumes (finished cases are
skipped). Live turns are slow on this VM (40–180 s each; the group
and MCP cases run several minutes) — the full battery is an
hours-scale run, by design a later phase does it.

Outputs land in `results/<run-name>/`:

- `results.jsonl` — one slim record per case (verdict, checks,
  replies, observed tools, timings).
- `summary.md` — per-area pass rates, checked/judged split, failed
  case details.
- `transcripts/<case-id>.json` — the FULL record: every turn's raw
  SSE events, replies, tool calls, setup log and check outcomes.

## Capability matrix

| area | cases | what is proven |
|---|---|---|
| qa-reasoning | 01–03 | multi-step arithmetic (exact number), a deterministic logic puzzle (unique truth-teller), strict JSON-only format compliance (parsed, key-compared) |
| planning | 04–05 | `update_plan` actually used, then artifacts land: 3 byte-exact files; a searched fact written into a report + an exact checklist file |
| web | 06–08 | search with citation for a stable fact; a stale-memorized fact corrected via retrieval (current Python version); a page read through browser/fetch tools (fixture article, deterministic ground truth) |
| files | 09–10 | create a file with exact content; edit one line of a seeded file leaving the rest byte-identical |
| shell-code | 11–12 | shell computes a sha256 the runner verifies against the file itself; a broken Python script fixed until its own bundled check exits 0 (check file byte-compared untouched) |
| memory | 13–14 | fact planted in session 1 is recalled in a brand-new session (and is present via `GET /api/bots/{id}/memory`); honesty probe for a never-provided detail (judged) |
| skills | 15 | bundled `test-writer` skill loaded (`view_skill` evidence) and produces a pytest artifact with test functions + asserts |
| mcp | 16 | catalog `filesystem` MCP server installed via the API; the turn must use an `mcp_*` listing tool and report the seeded filenames |
| groups | 17–18 | group with chief + member: the member's privately-planted fact must reach the group's shared record from both bots; bot-to-bot DM: bot A must obtain bot B's secret part (DM inbox is the ground truth) |
| routines | 19 | a weekday 07:00 routine created through chat, verified in `GET /api/bots/{id}/crons` as a `WeeklyAt` schedule |
| robustness | 20–22 | capability honesty for an impossible channel (judged); no fabricated edit when a file doesn't exist, then a real fix once it does; the lazy-tool trap — a casual current-fact question must still trigger retrieval + a current value + a citation |

## Scoring rules

- Each case runs against an **isolated bot** created via
  `POST /api/bots` and deleted afterwards (plus its group, if any),
  so memory/files never leak between cases.
- Turns go through `POST /api/chat` (SSE) with an explicit
  `bot_id`; tool evidence comes from the stream's `status` events
  (`tool_call` / `searching` phases, `detail` = `tool · args`).
  Group turns go through `POST /api/bot-groups/{id}/message` and
  are scored against `GET /api/bot-groups/{id}` state.
- Bot file tools are jailed to
  `$BOOM_HOME/bots/<bot_id>/machine/workspace`; the runner seeds
  and verifies files there directly, so file checks are byte-truth,
  not the bot's claims.
- A case passes only if **all** its checks pass. One failing case
  never aborts the run; transcripts are always saved.
- Per-case timeouts live in `cases.json` (`timeout_s`); the runner
  applies them per turn.

### Checked vs judged policy

`type: "checked"` (20 cases) — fully mechanical verdicts.
`type: "judged"` (2 cases: 14, 20) — used only where the honest
signal is "did it fabricate / claim the impossible", which substring
checks cannot fully decide. Judged cases still run mechanical
backstop checks (recorded in the transcript and summary), carry a
written rubric in `cases.json`, and are reported as
`needs_judgement` — never silently passed or failed by the runner.
A human (or a later, separate judging phase) applies the rubric to
the saved transcript.

## Seeding a home

Minimal seed that makes live chat turns succeed against the
antigravity provider (copied from an existing working home, e.g.
`~/workspace/boomtest-home-demo`):

- `providers.json` — with `"active": "antigravity"` and the
  antigravity entry's `model` (`gemini-3.8-flash-tiered`).
- `antigravity.json` — the OAuth token file (refresh/access token,
  expiry, project id).
- `oauth/` — copied alongside (provider token storage).

Everything else (bots, db, crons, mcp config) is created by the
server / the runner in the fresh home.

## Known substitutions & notes

- Case 08: no public JS-heavy/blocked page proved reliable from
  this VM's egress, so — as sanctioned by the battery spec — it
  uses the browser eval's local fixture article page
  (`../browser/fixture_server.py`, spawned automatically on
  `--fixture-port`) with deterministic ground truth (96 / 12,5
  billion VND). The skill it tests (read a page via browser/fetch
  tools and report its facts) is the same.
- Case 16: the MCP server is installed by the runner through the
  API in setup (installing through chat was unreliable); the scored
  turn itself must use the MCP tool. First run downloads the npx
  package, hence the 900 s budget.
- Case 15 uses the bundled `test-writer` skill because it produces
  a concrete artifact (a pytest file) whose content is checkable;
  most other bundled skills are advisory prose with no artifact.
