# checkerfix-20261022 — checker fixes, re-score, targeted live re-run

## What was wrong in the baseline (2026-10-21, 159/300)

77 of the 141 failing baseline cases failed ONLY on `cites_source`, and
115 failed it at all — the single largest failure class. Two checker
defects caused most of that:

1. **math_lookup demanded citations for pure computations.** 12 of 15
   math cases carried `must_cite: true` although every input is given
   in the prompt and the expected answer is arithmetic (unit
   conversions, percentages, compound interest). Correct computed
   answers scored 0/15 for the category.
2. **The citation test only accepted a URL or a bare domain**
   (`https?://` or `name.tld`). Answers that attributed in prose —
   "(Nguồn: ExchangeRate-API)", "theo Open-Meteo", "Theo Quyết định
   876/QĐ-TTg" — failed even when the turn had really retrieved the
   named source.

## Checker rules — before / after

Before: `must_cite` ⇔ answer matches `https?://` or a bare domain.

After (`find_citation` in run_eval.py), a citation is any ONE of:

1. an http(s) URL;
2. a bare domain with a known TLD (with a lookahead so a filename
   like `postcss.config` does not count as the domain `postcss.co`);
3. a prose attribution: a marker (Nguồn / theo / according to /
   source / dữ liệu từ / số liệu từ / thông tin từ / cập nhật từ /
   reports from / including / from …) followed closely by a proper
   source name (validated: not a generic/month/starter word;
   acronym-then-lowercase-description after a weak marker is the
   TOPIC, not a source — "chuẩn hóa theo CSS hiện đại" is rejected).
   A legal instrument named as the basis ("Theo Nghị định
   116/2020/NĐ-CP") counts as naming a primary source.
   - Form 3 counts ONLY if the turn used a retrieval tool — a
     "citation" in a turn that retrieved nothing is rejected.
   - When the turn's fetched URLs are observable (tool phase details
     now ride the event stream and are recorded as `tool_details`),
     an answer citing ONLY domains never fetched — in a turn with no
     search tool — is rejected ("named source not retrieved").
     Limit: search-result provenance is not exposed in the stream,
     so with a search tool in the turn, no fetch cross-check applies.
   - Fallback for descriptors between marker and name ("theo dữ
     liệu khí tượng từ Open-Meteo", "cập nhật từ chuyên trang thị
     trường *VietnamBiz*"): scan a short window after the marker
     for the first name-like token, but accept only with hard
     evidence of source-hood (a digit, a brand shape like
     Open-Meteo/PyPy, a legal-instrument word). A bare all-caps
     token is not enough (topic-vs-source ambiguity). Known limit:
     single org acronyms buried behind descriptors are still
     missed (e.g. some "số liệu của UNESCO" phrasings).

Also: `must_contain_any` matching normalizes LaTeX decimal braces
(`$31{,}4$` → `31,4`) so a human-equal rendering is not a miss.

Adversarial self-tests (9 cases): prose cite + retrieval → pass;
same cite with NO retrieval tool → fail; generic "thông tin từ thị
trường" → fail; filename-as-domain → fail; "theo CSS hiện đại" →
fail; Open-Meteo / VietnamBiz descriptor shapes → pass.

## Case-definition fix

`10_math_lookup.jsonl`: `must_cite` removed from the 12 pure
computation cases (math-001..004, 007..014). Kept on the three real
lookups (math-005 ounce/gold — also requires web_search; math-006
airport distance; math-015 Sa Pa temperature record).

## Offline re-score — the checker-only delta

Re-scoring the 300 recorded baseline ANSWERS with the fixed
checker + fixed case definitions (identical answers, so code
changes cannot confound): **159 → 190 (+31), zero cases flip down.**

| category | baseline | re-scored |
|---|---|---|
| math_lookup | 0/15 | 12/15 |
| news_recent | 7/20 | 13/20 |
| current_structural_vi | 21/35 | 26/35 |
| comparison_multihop | 3/30 | 7/30 |
| howto_procedural | 9/15 | 11/15 |
| tech_docs | 7/30 | 8/30 |
| vietnam_specific | 1/25 | 2/25 |
| all others | — | unchanged |

The 3 math cases still failing on re-score are the kept-citation
lookups: math-005 (baseline turn used no tool at all), math-006
(searched, no citation in answer), math-015 (prose-named source in
a shape still missed + over tool budget) — real or known-limit,
not format phantoms.

## Spot-check: 10 previously-failing cases from other categories

Classified by reading the recorded baseline answers (not fixed —
classification only):

- **Phantom 8/10** (answer was fine, old checker wrong): live-vi-001
  "(nguồn: Webgia / SJC)", live-vi-007 "(Nguồn: ExchangeRate-API)",
  live-vi-014 (Open-Meteo named as data source), live-vi-019
  (VietnamBiz named), news-004 "(Nguồn: … – Wikipedia)", vn-014
  (Quyết định 1579/QĐ-TTg named), how-015 (Luật Trật tự named as
  basis), cmp-030 (Quyết định 876 named). All 8 pass the fixed
  checker on their recorded answers.
- **Real 2/10**: live-vi-021 (durian price never retrieved, generic
  ranges, no source), live-vi-022 (no named source at all — "thông
  tin từ thị trường").

## Live re-run (this run, checkerfix-20261022)

Server: boom-core-server on home4 :18083, antigravity →
gemini-3.8-flash-tiered (same provider/model as baseline). Binary
note: the from-worktree rebuild was stuck for hours behind a
machine-wide cargo lock convoy (≈20 workers; hardlinked
`.cargo-build-lock` shared with the main target), so the run used
the current main-repo build (this branch + 2 plan-wave commits).
The checker-only effect is isolated by the offline re-score above;
the live run validates end-to-end behavior on current code.

Completed categories (valid, turn-completed records only):

| category | baseline | live | offline re-score |
|---|---|---|---|
| math_lookup | 0/15 | **12/15** | 12/15 |
| news_recent | 7/20 | **12/20** | 13/20 |
| comparison_multihop | 3/30 | **7/30** | 7/30 |
| howto_procedural | 9/15 | 7/11 run | 11/15 |

Partial / not run live:

- current_structural_vi: 10/35 valid records before the runner
  subprocess died under memory pressure (5 passed; the same 10 ids
  scored 8 in baseline — small, load-degraded sample, NOT a
  category delta). Remaining 25 ids have no records; resume below.
- vietnam_specific, tech_docs: live not run; only the offline
  re-score applies (2/25, 8/30).

Live and re-score agree closely where both exist (12=12, 7=7,
12≈13): the baseline's citation losses were overwhelmingly checker
phantoms, and the fixed checker is not inflating live results.

## Remaining real-failure themes (live run)

1. **"No source cited" is now the dominant real failure (36 of 86
   records).** The model often retrieves (search/fetch present in
   the turn) but names no source in any form — no URL, no domain,
   no attribution. This is a model/prompt citation-discipline
   problem, no longer a checker problem.
2. **"No number in answer" (×6), concentrated in
   current_structural_vi price questions:** the turn retrieved and
   even cited (e.g. sjc.com.vn, petrolimex.com.vn verified against
   retrieved fetches) but the final answer omits the figure asked
   for.
3. Tool-budget overruns on multi-hop turns (7–8 calls vs budget 6)
   and occasional no-tool answers to lookup-required cases
   (math-005 answered from memory, used zero tools).
4. Fact variance on records questions (math-015: −4,2 °C claimed
   vs the expected −6 °C record).

## Run state / resume

86 valid records are committed in results.jsonl (math, news,
comparison complete; howto 11/15; current_vi 10/35). The server
was killed at wrap-up. To finish the remaining 84 cases
(current_vi 25, howto 4, vietnam 25, tech_docs 30), restart the
server on :18083 and re-run, per category:

    python3 run_eval.py --base http://127.0.0.1:18083 \
      --only <category> --run-name checkerfix-20261022

(resume skips ids already recorded; delete any record whose
checks.turn_completed is false before resuming).
