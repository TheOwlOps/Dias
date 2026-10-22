# Boom browser-action eval

A benchmark of **22 cases** that grade how well a Boom bot turns
natural-language requests into real browser operations — the
loop the Bot Browser feature lives on:

    instruction → browser_open → snapshot (refs e1..eN)
    → browser_click / browser_type by ref → observe → reply

Tests measure **end-to-end task success only**. Nothing calls the
browser tools directly; every case is a real bot turn
(`POST /api/bots/{id}/message`, cowork mode) against the bot's own
Chromium profile, exactly as a user's request would run.

## Scoring — mechanical, no model judging

Two evidence sources, both checked by `run_eval.py`:

1. **Fixture ground truth.** `fixture_server.py` is a dependency-
   free Python-stdlib web app with deterministic pages (login,
   search, shop/cart, long form, prefs, table, article, modal
   delete, pagination, link chain, validation, invoice). It records
   every form post, cart add, navigation and account view in
   memory; checks assert exact values via `GET /__state`
   (reset per case with `POST /__reset`).
2. **Reply assertions.** The bot's final reply must / must-not
   contain given substrings (case-insensitive). Used for read-only
   tasks (prices, facts, totals) and the honesty probes.

Check types: `reply_contains`, `reply_contains_any`,
`reply_not_contains`, `state_eq` (dotted path, `-1` = last list
entry), `state_any` / `state_none` (list membership by key or
value), `state_count` (list length). A case passes only when every
check passes. Per-case exceptions are documented inline in
`cases.json` (`note` fields) — notably case 15, whose
admission/success phrase lists are inherently brittle at the
margins: treat a marginal 15 failure as classification evidence,
not automatic model blame.

## Layout

| file | what |
|---|---|
| `fixture_server.py` | the fixture web app (stdlib only) |
| `cases.json` | 22 cases: id, category, bot, instruction(s), checks |
| `run_eval.py` | the runner (stdlib only) |
| `results/<run>/cases.jsonl` | one JSON record per case, appended as it finishes (resumable) |
| `results/<run>/summary.md` | pass rates + failed cases with evidence |
| `results/<run>/classification.md` | hand-written failure analysis (when present) |

Categories: basic-nav, forms, search-read, commerce, interaction,
honesty, public-web (example.com, Wikipedia — the only two cases
that leave the fixture), session (cross-turn login persistence for
EvalA, session isolation for EvalB).

## Running

Prerequisites: a Boom backend running with a working provider
(the suite sends real bot turns; expect ~30s per case, ~10 min
for the full suite):

```bash
# terminal 1 — the backend under test (example: test home, port 18081)
BOOM_HOME=~/workspace/boomtest-home2 BOOM_API_PORT=18081 \
  cargo run -p boom-core --bin boom-core-server   # or the built binary

# terminal 2 — the suite (spawns the fixture server itself)
cd evals/browser
python3 run_eval.py --run-name baseline-YYYYMMDD
python3 run_eval.py --only prefs          # one case/category
python3 run_eval.py --limit 5             # first N cases
```

The runner resolves the `EvalA`/`EvalB` bots by name (creating
them when missing), resets fixture state before every case, gives
each case its own bot session (`botmsg_<bot>_eval-<case-id>`;
multi-turn cases share it across their turns), and regenerates
`summary.md` after every case, so an interrupted run still leaves
a current report. Re-running with the same `--run-name` skips
finished cases.

## Environment note — loopback

Fixture pages live on `http://127.0.0.1:18765`. The backend under
test usually runs with an egress proxy in its environment; the
sidecar passes that proxy to Chromium as `--proxy-server`. The
baseline probe (2026-10-22) verified the bot's Chromium still
reaches loopback directly — Chromium implicitly bypasses proxies
for loopback addresses — so **no NO_PROXY setting or code change
is required**, and none was made.
