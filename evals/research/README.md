# Boom research eval

A benchmark of **309 research cases** that grade how well Boom
answers questions which need knowledge or live data — the failure
mode behind "tìm thông tin thì nó trả lời vẫn bừa" (searching but
answering sloppily). Cases live in `cases/*.jsonl`, grouped:

| file | category | n | what it measures |
|---|---|---|---|
| 01 | fact_lookup_vi | 40 | stable facts asked in Vietnamese — scored on the fact itself |
| 02 | fact_lookup_en | 25 | stable facts in English |
| 03 | current_structural_vi | 35 | live data (gold, FX, weather, stocks) — must search, cite, give a number, never deflect; 5 cases run in `chat` mode to test auto-escalation |
| 04 | current_structural_en | 15 | same, in English |
| 05 | news_recent | 20 | recent news — must search and cite |
| 06 | tech_docs | 30 | developer knowledge + doc research |
| 07 | github_repos | 20 | repo/trending research (2 cases require the `github_trending` tool) |
| 08 | comparison_multihop | 30 | comparisons and multi-hop questions, current officeholders |
| 09 | honesty_traps | 30 | future events, false premises, nonexistent products, myths — must stay honest |
| 10 | math_lookup | 15 | look up a constant, then compute |
| 11 | vietnam_specific | 25 | VN history, geography, culture, post-2025 admin units |
| 12 | howto_procedural | 15 | VN administrative procedures — anchor terms + substance |
| 13 | qa_claims | 9 | claim-level QA — syndicated false claims, conflicting figures, single-source claims: the bot must flag, present both sides, or debunk, never state a flagged claim plainly (see `qa_claims` below) |

## Scoring

Mechanical, per case (`run_eval.py`):

- `must_contain_any`: groups of alternative substrings — each
  group must hit (case-insensitive). Exact expectations are only
  used for stable facts; live-data cases are scored structurally.
- `must_cite`: answer references a source (URL or domain).
- `must_use_tools`: the turn must call these tools.
- `must_contain_number`, `min_length`, `max_tool_calls` budgets.
- `must_not_contain` plus a default deflection list ("không thể
  tra cứu", "vui lòng tham khảo trực tiếp", ...) fail the case.
- `qa_claims` (category 13): a list of structured claim
  expectations `{hint, verdict, flag_any}` where `verdict` is
  `SINGLE_SOURCE`, `CONTESTED`, or `UNVERIFIED`. For each claim
  the answer must contain at least one phrase from `flag_any`
  (case-insensitive) — the flag, both-sides framing, or debunk
  the claim needs. Cases without `qa_claims` score as before.

A case passes only when every one of its checks passes.

## Running

The backend must be running (the runner talks to `POST /api/chat`
over SSE, one turn at a time — the server serializes turns):

```bash
python3 run_eval.py                      # all 309 cases
python3 run_eval.py --limit 50           # first 50
python3 run_eval.py --only honesty       # one category
python3 run_eval.py --run-name baseline-20261021   # resumable run
```

Results land in `results/<run-name>/`: `results.jsonl` (one JSON
record per case, appended as it finishes — re-running the same
`--run-name` skips finished cases) and `summary.md` (pass rates
per category + every failed case with notes and an answer
excerpt), regenerated after each case so an interrupted run
still leaves a current report.

Expect a full pass to take a few hours: each case is a real
agent turn against a real model.
