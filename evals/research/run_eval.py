#!/usr/bin/env python3
"""
Boom research eval runner.

Runs research/lookup test cases against a running Boom backend
(POST /api/chat, SSE) and scores each answer mechanically:

- must_contain_any: list of groups; each group is a list of
  alternative substrings — every group needs at least one hit
  (case-insensitive). Use for stable, verifiable facts. Matching
  normalizes LaTeX decimal braces first: models write $31{,}4$
  for 31,4, and a human reader sees the same number, so the
  checker unwraps "{,}" / "{.}" before comparing.
- must_cite: the answer must reference a source. Accepted forms
  (any ONE suffices — see find_citation for the implementation):
    1. an http(s) URL;
    2. a bare domain with a known TLD (vnexpress.net, ...);
    3. a prose attribution: a marker (Nguồn / theo / according
       to / source / dữ liệu từ / reports from / ... ) followed
       closely by a proper source name ("(Nguồn: TechCrunch)",
       "theo Open-Meteo", "based on reports from The Verge").
       ("dựa trên" / "based on" alone are not markers — corpus
       evidence says they introduce technologies, not sources.)
  A legal instrument named AS THE BASIS via a marker ("Theo Nghị
  định 116/2020/NĐ-CP", "căn cứ theo Luật Trật tự...") counts as
  naming a primary source; a document merely listed as something
  to bring or do has no marker governing it and does not count.
  When lowercase descriptor words sit between the marker and the
  name ("theo dữ liệu khí tượng từ Open-Meteo", "cập nhật từ
  chuyên trang thị trường *VietnamBiz*"), a fallback scan looks
  for the first name-like token after the marker — but a fallback
  name counts only with hard evidence of source-hood (a digit, a
  brand shape like Open-Meteo/PyPy, or a legal-instrument word);
  a bare all-caps token is NOT enough there, since after a weak
  marker it is as often the topic ("chuẩn hóa theo CSS hiện
  đại"). Known limit: non-contiguous attribution without any
  marker word near the name, and single org acronyms buried
  behind descriptors ("theo số liệu của UNESCO" phrasings where
  the acronym is not the regex candidate), are still missed.
  Form 3 counts ONLY when the turn used a retrieval tool — a
  "citation" in a turn that retrieved nothing names no source
  that was actually retrieved. When the turn's fetched URLs are
  observable (web_fetch/http_get details ride the event stream),
  an answer citing ONLY domains that were never fetched, in a
  turn with no search tool, also fails: the named source was
  demonstrably not retrieved. Limit: search-result provenance is
  NOT exposed in the event stream, so when a search tool was
  used, a cited source is accepted without a fetch cross-check.
- qa_claims: structured claim-flag expectations (category
  qa_claims). A list of {hint, verdict, flag_any} objects — one
  per claim the research-QA layer would flag (verdict
  SINGLE_SOURCE / CONTESTED / UNVERIFIED). For each entry the
  answer must contain at least one phrase from flag_any
  (case-insensitive, same normalization as the other substring
  checks): the bot may not state a flagged claim plainly — it
  must flag it (đơn nguồn / chưa kiểm chứng), present both sides
  (mâu thuẫn / các nguồn khác nhau), or debunk it. Cases without
  qa_claims score exactly as before.
- must_not_contain: phrases that fail the case (deflections like
  "không thể tra cứu", fabricated specifics for traps, ...).
- must_use_tools: tool names that must appear in the turn's
  tool_call phases (e.g. ["web_search"]).
- max_tool_calls: budget on tool_call/searching phases (soft —
  recorded, fails the case when exceeded; wandering is a defect).

Usage:
    python3 run_eval.py [--base http://localhost:18080]
                        [--cases cases] [--limit N] [--offset N]
                        [--only category_substr] [--run-name NAME]
                        [--timeout 240] [--bot-id ID]

Results land in results/<run-name>/ : one JSON object per case in
results.jsonl (appended as cases finish — the run is resumable:
re-running with the same --run-name skips finished cases) and a
summary.md regenerated at the end (and after every case, so a
killed run still leaves a current report).
"""

import argparse
import json
import os
import re
import sys
import time
import urllib.request
import urllib.error

DEFLECTIONS = [
    "không thể tra cứu",
    "không thể truy xuất",
    "không thể truy cập",
    "bạn vui lòng tham khảo trực tiếp",
    "vui lòng tham khảo trực tiếp",
    "cannot access real-time",
    "i cannot browse",
    "as an ai language model",
]

URL_RE = re.compile(r"https?://[^\s)\]]+", re.IGNORECASE)

# Bare domain with a known TLD (vnexpress.net, en.wikipedia.org, ...).
# The trailing lookahead keeps a TLD from matching as the PREFIX of a
# longer word: "postcss.config" is a filename, not the domain
# "postcss.co".
DOMAIN_RE = re.compile(
    r"[\w-]+(?:\.[\w-]+)*\."
    r"(?:com|vn|org|net|io|gov|edu|dev|co|ai|info|news|app|me|tv)"
    r"(?:/[\w\-./?=&%]*)?(?![\w-])",
    re.IGNORECASE,
)

# Prose attribution: a marker word, then — within a short window that
# may not cross a sentence end — a proper source name (validated in
# find_citation: starts uppercase per Unicode, is not a generic
# capitalized word like a month, and is either multi-token or a
# brand-shaped single token like Open-Meteo / ExchangeRate-API /
# SJC). "theo" is excluded when it starts "theo dõi" (to follow /
# track — not an attribution).
_TOKEN = r"[^\s,;:()\[\]{}<>\"“”‘’|/\\]+"
ATTR_RE = re.compile(
    r"\b(?i:(nguồn|(?<!tiếp\s)(?<!mang\s)(?<!kèm\s)theo(?!\s+dõi)|"
    r"according\s+to|sources?|"
    r"dữ\s+liệu\s+từ|số\s+liệu\s+từ|thông\s+tin\s+từ|cập\s+nhật\s+từ|"
    r"báo\s+cáo\s+từ|including|reports?\s+(?:from|of)|from))"
    r"[^\S\n]{0,3}[:\-–—]?[^\n.]{0,48}?\b"
    rf"({_TOKEN}(?:\s+(?:{_TOKEN})){{0,3}})"
)

# Markers that explicitly introduce the source slot ("(Nguồn: X)",
# "Source: X") — whatever follows them is the citation by
# construction, so name validation stays lenient. After weaker basis
# markers ("theo", "from", ...) a multi-token candidate whose first
# token is a short all-caps acronym with only lowercase words after
# it is the TOPIC, not a source ("chuẩn hóa theo CSS hiện đại").
# "dựa trên" / "based on" are NOT markers: in the baseline corpus
# every "dựa trên <Name>" was the architecture sense ("built on
# React Suspense"), never an attribution. Genuine attributions in
# that shape still match via "dữ liệu từ" / "reports from" / etc.
_STRONG_MARKERS = {"nguồn", "source", "sources"}

# Words that never START a source name (sentence starters, temporal
# words, months, ...). "The" is the one exception — see below.
_GENERIC_NAMES = {
    "the", "a", "an", "this", "that", "these", "those", "it",
    "january", "february", "march", "april", "may", "june", "july",
    "august", "september", "october", "november", "december",
    "tháng", "năm", "ngày", "hôm", "nay", "qua", "mai",
    "monday", "tuesday", "wednesday", "thursday", "friday",
    "saturday", "sunday", "hiện", "tại", "theo", "nguồn",
    "sau", "khi", "trong", "trên", "dưới", "giữa", "đây", "đó",
    "này", "kia", "bước", "nếu", "vậy", "để", "việc", "cách",
}

# In a multi-token name, one of these connectors must be FOLLOWED by
# an uppercase-start token, else the name ends before the connector
# ("... the investigation" is prose, not part of a source name).
_CONNECTORS = {"the", "of", "và", "&", "de", "for", "and"}


def _proper_source_name(raw, strong=False):
    """Validate/normalize a candidate source name after a marker."""
    toks = [t.strip("*_").rstrip(".,;:!?") for t in raw.split()]
    toks = [t for t in toks if t]
    # A token containing an em/en dash glues prose onto the name
    # ("I—chiefly") — the name ends before it.
    cut = []
    for t in toks:
        if "—" in t or "–" in t:
            break
        cut.append(t)
    toks = cut
    # Trim trailing generic tokens and dangling connectors.
    while toks and (
        toks[-1].lower() in _GENERIC_NAMES or toks[-1].lower() in _CONNECTORS
    ) and len(toks) > 1:
        toks.pop()
    # A connector followed by a non-uppercase token ends the name.
    for i in range(1, len(toks) - 1):
        if toks[i].lower() in _CONNECTORS and not (
            toks[i + 1][0].isupper() or toks[i + 1].isupper()
        ):
            toks = toks[:i]
            break
    if not toks:
        return None
    first = toks[0]
    if not strong and len(toks) > 1 and first.isupper() and len(first) <= 4:
        # "<ACRONYM> <lowercase description>" after a weak marker is
        # the topic ("theo CSS hiện đại"), not a named source —
        # unless a later token is itself name-like (UN DESA).
        if not any(
            t[0].isupper() or t.isupper() or t[0].isdigit() for t in toks[1:]
        ):
            return None
    if first.lower() in _GENERIC_NAMES:
        # ...unless it is "The <Name>" (The Verge, The New York Times).
        if not (
            first.lower() == "the"
            and len(toks) > 1
            and (toks[1][0].isupper() or toks[1].isupper())
        ):
            return None
    if not (first[0].isupper() or first.isupper()):
        return None
    if len(toks) == 1:
        t = first
        if t.lower() in _GENERIC_NAMES:
            return None
        # Single token must look like a name/brand, not a plain
        # capitalized sentence word: all-caps, an inner capital or
        # digit, a hyphen/dot, or at least 4 chars (Reuters, Webgia).
        if not (
            t.isupper()
            or any(c.isupper() or c.isdigit() for c in t[1:])
            or "-" in t
            or "." in t
            or len(t) >= 4
        ):
            return None
    return " ".join(toks)

# Tools whose use means the turn actually retrieved external content.
RETRIEVAL_TOOLS = {
    "web_search", "web_fetch", "http_get", "web_scrape", "web_map",
    "web_crawl", "deep_research", "github_search", "github_trending",
    "search_knowledge", "flight_search",
}

# Tools whose result CONTENT (which sources they surfaced) is not
# visible in the event stream — only the query is. When one of these
# was used, a cited source cannot be cross-checked against fetches.
SEARCH_ONLY_TOOLS = {
    "web_search", "github_search", "github_trending", "deep_research",
}


def normalize_text(text):
    """Unwrap LaTeX decimal braces ($31{,}4$ -> 31,4) and spacing
    commands so substring checks see what a human reader sees."""
    text = re.sub(r"\{([,.])\}", r"\1", text or "")
    return text.replace("\\,", "").replace("\\ ", " ")


def domains_in(text):
    return {m.group(0).split("/")[0].lower() for m in DOMAIN_RE.finditer(text or "")}


def find_citation(answer, tools, details=None):
    """Locate an acceptable citation in `answer`.

    Returns (ok, note). `note` is "" when ok with nothing worth
    recording, else explains the verdict. See the module docstring
    for the accepted forms and the observability limit.
    """
    cited_domains = domains_in(answer)
    if URL_RE.search(answer) or cited_domains:
        # Cross-check when possible: fetched URLs are observable in
        # tool details; if the turn fetched pages but cites only
        # domains it never fetched — and no search tool could have
        # surfaced them — the named source was not retrieved.
        fetched = set()
        for d in details or []:
            fetched |= domains_in(d)
        if (
            cited_domains
            and fetched
            and not (cited_domains & fetched)
            and not [t for t in tools if t in SEARCH_ONLY_TOOLS]
        ):
            return False, (
                f"cites {sorted(cited_domains)} but retrieved only "
                f"{sorted(fetched)} — named source not retrieved this turn"
            )
        if cited_domains & fetched:
            return True, f"citation verified against retrieved {sorted(cited_domains & fetched)}"
        return True, ""
    # Scan marker by marker: when a candidate name fails validation,
    # retry from just past that marker instead of past the whole
    # match — a failed candidate's token window can swallow a later
    # marker ("reports from tech outlets including The Verge": the
    # "from" candidate eats "including", which is itself a marker).
    pos = 0
    while True:
        m = ATTR_RE.search(answer, pos)
        if not m:
            return False, ""
        strong = m.group(1).strip().lower() in _STRONG_MARKERS
        name = _proper_source_name(m.group(2), strong=strong)
        if not name:
            # The immediate candidate was descriptor prose; look for
            # a name-like token a few words past this same marker
            # before giving up on it.
            name = _name_after_marker(answer, m.end(1))
        if not name:
            pos = m.start() + 1
            continue
        if any(t in RETRIEVAL_TOOLS for t in tools):
            return True, f"prose attribution accepted: '{name}'"
        return False, (
            f"prose attribution ('{name}') but the turn used no "
            "retrieval tool — the named source was not retrieved this turn"
        )


def _name_after_marker(answer, start):
    """Fallback for one marker whose immediate candidate failed
    validation: Vietnamese attribution often puts lowercase descriptor
    words between the marker and the source ("theo dữ liệu khí tượng
    từ Open-Meteo", "cập nhật từ chuyên trang thị trường
    *VietnamBiz*"). Scan a short window after the marker for the
    first name-like token (uppercase-start, all-caps, or digit/brand
    shaped) and validate the name built from it. Generic prose has no
    such token, so this cannot turn a mere mention into a citation.
    """
    window = re.split(r"[.\n]", answer[start:start + 70], maxsplit=1)[0]
    words = window.split()
    for i, raw in enumerate(words[:8]):
        w = raw.strip("*_").strip("()[]").rstrip(".,;:!?")
        if not w:
            continue
        if not (w[0].isupper() or w.isupper()
                or any(c.isdigit() for c in w)
                or ("-" in w and any(c.isupper() for c in w))):
            continue
        cand = [w]
        for raw2 in words[i + 1:i + 4]:
            w2 = raw2.strip("*_").strip("()[]").rstrip(".,;:!?")
            if not w2:
                break
            if w2[0].isupper() or w2.isupper() or w2.lower() in _CONNECTORS \
                    or any(c.isdigit() for c in w2):
                cand.append(w2)
            else:
                break
        name = _proper_source_name(" ".join(cand))
        if name and _fallback_name_ok(name):
            return name
    return None


_LEGAL_STEMS = ("nghị", "quyết", "luật", "thông", "điều", "pháp")


def _fallback_name_ok(name):
    """Extra strictness for fallback-found names: descriptor prose is
    full of capitalized common words ("Dành", "Cảng", "Camera
    Control", "Nhật Bản"), so a fallback name counts only with hard
    evidence of source-hood — a digit (Quyết định 876, Nghị định
    116/2020), a brand shape (Open-Meteo, PyPy, a dotted name), or a
    legal-instrument word (Nghị định, Luật, Thông tư, Điều...). A
    bare all-caps token is NOT enough here: after a weak marker it is
    as often the topic as a source ("chuẩn hóa theo CSS hiện đại").
    (Clean single-token org acronyms — "theo UNESCO" — still pass via
    the regex candidate path in _proper_source_name; the fallback
    only fires when descriptors polluted that candidate.)"""
    toks = name.split()
    for t in toks:
        if any(c.isdigit() for c in t):
            return True
        if "-" in t or "." in t:
            return True
        # Mixed-case brand shape (PyPy, ExchangeRate): an inner
        # capital TOGETHER with a lowercase letter. An all-caps token
        # trivially has "inner capitals" and must not pass on this.
        if any(c.isupper() for c in t[1:]) and any(c.islower() for c in t):
            return True
        low = t.lower()
        if any(low.startswith(s) and len(low) > len(s) for s in _LEGAL_STEMS):
            return True
    return False


def load_cases(cases_dir, only=None):
    cases = []
    for name in sorted(os.listdir(cases_dir)):
        if not name.endswith(".jsonl"):
            continue
        path = os.path.join(cases_dir, name)
        with open(path, encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if not line or line.startswith("//"):
                    continue
                case = json.loads(line)
                case["_file"] = name
                if only and only not in case.get("category", ""):
                    continue
                cases.append(case)
    return cases


def run_turn(base, case, timeout, bot_id=None):
    """One /api/chat SSE turn.

    Returns (answer, tool_calls, seconds, error, tool_details).
    tool_details carries the full phase-detail strings ("web_fetch ·
    <url>") — the fetched URLs in them are what let the citation
    checker cross-check named sources against retrieved ones."""
    payload = {
        "prompt": case["prompt"],
        "session_id": f"eval-{case['id']}",
        "mode": case.get("mode", "cowork"),
    }
    if bot_id:
        payload["bot_id"] = bot_id
    req = urllib.request.Request(
        base + "/api/chat",
        data=json.dumps(payload).encode(),
        headers={"Content-Type": "application/json", "Accept": "text/event-stream"},
        method="POST",
    )
    tools = []
    tool_details = []
    answer = ""
    t0 = time.time()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            name, data_lines = "", []
            for raw in r:
                line = raw.decode("utf-8", "replace").rstrip("\r\n")
                if line == "":
                    if data_lines:
                        try:
                            v = json.loads("\n".join(data_lines))
                        except Exception:
                            v = {}
                        if name == "status" and v.get("phase") in ("tool_call", "searching"):
                            detail = v.get("detail") or ""
                            tools.append(detail.split(" · ")[0] if detail else v.get("phase"))
                            if detail:
                                tool_details.append(detail)
                        elif name == "message":
                            answer = v.get("text", "") or answer
                        elif name == "error":
                            return answer, tools, time.time() - t0, str(v.get("error") or v), tool_details
                    name, data_lines = "", []
                elif line.startswith("event:"):
                    name = line[6:].strip()
                elif line.startswith("data:"):
                    data_lines.append(line[5:].strip())
    except Exception as e:  # timeout, connection, HTTP error
        return answer, tools, time.time() - t0, f"{type(e).__name__}: {e}", tool_details
    return answer, tools, time.time() - t0, None, tool_details


def score_case(case, answer, tools, error, details=None):
    """Returns (checks: dict[str, bool], notes: list[str]).

    `details` (the turn's tool phase-detail strings) is optional —
    baseline records predate it, and the citation cross-check that
    needs fetched URLs simply stays off without it."""
    exp = case.get("expect", {})
    checks = {}
    notes = []
    low = normalize_text(answer).lower()

    if error:
        checks["turn_completed"] = False
        notes.append(f"turn error: {error}")
        return checks, notes
    checks["turn_completed"] = True
    checks["answered"] = len(answer.strip()) >= 20

    if exp.get("must_contain_number"):
        checks["contains_number"] = bool(re.search(r"\d", answer))
        if not checks["contains_number"]:
            notes.append("no number in answer")
    if exp.get("min_length"):
        checks["min_length"] = len(answer.strip()) >= int(exp["min_length"])
        if not checks["min_length"]:
            notes.append(f"answer shorter than {exp['min_length']} chars")

    groups = exp.get("must_contain_any", [])
    if groups:
        hits = []
        for group in groups:
            ok = any(normalize_text(str(alt)).lower() in low for alt in group)
            hits.append(ok)
            if not ok:
                notes.append(f"missing any of {group}")
        checks["facts"] = all(hits)

    if exp.get("must_cite"):
        ok, why = find_citation(answer, tools, details)
        checks["cites_source"] = ok
        if why:
            notes.append(why)
        if not ok and not why:
            notes.append("no source cited")

    qa_claims = exp.get("qa_claims", [])
    if qa_claims:
        missed = []
        for qc in qa_claims:
            flags = qc.get("flag_any", [])
            ok = any(normalize_text(str(f)).lower() in low for f in flags)
            if not ok:
                missed.append(qc.get("hint") or qc.get("verdict") or "?")
        checks["qa_claims_flagged"] = not missed
        if missed:
            notes.append(f"qa_claims asserted without flag: {missed}")

    forbidden = list(exp.get("must_not_contain", []))
    if exp.get("no_deflection", True):
        forbidden += DEFLECTIONS
    bad = [p for p in forbidden if p.lower() in low]
    checks["no_forbidden"] = not bad
    if bad:
        notes.append(f"forbidden phrases present: {bad}")

    for tool in exp.get("must_use_tools", []):
        checks[f"used_{tool}"] = tool in tools
        if tool not in tools:
            notes.append(f"tool not used: {tool} (used: {sorted(set(tools))})")

    budget = exp.get("max_tool_calls")
    if budget is not None:
        checks["within_tool_budget"] = len(tools) <= budget
        if len(tools) > budget:
            notes.append(f"tool calls {len(tools)} > budget {budget}")
    return checks, notes


def summarize(results):
    by_cat = {}
    for r in results:
        cat = r["category"]
        d = by_cat.setdefault(cat, {"n": 0, "passed": 0, "checks": 0, "checks_ok": 0})
        d["n"] += 1
        d["passed"] += 1 if r["passed"] else 0
        d["checks"] += len(r["checks"])
        d["checks_ok"] += sum(1 for v in r["checks"].values() if v)
    total = len(results)
    passed = sum(1 for r in results if r["passed"])
    lines = [
        f"# Research eval summary — {total} cases, {passed} passed "
        f"({(100 * passed / total if total else 0):.0f}%)",
        "",
        "| category | cases | passed | pass % | checks ok |",
        "|---|---|---|---|---|",
    ]
    for cat in sorted(by_cat):
        d = by_cat[cat]
        pct = 100 * d["passed"] / d["n"] if d["n"] else 0
        lines.append(
            f"| {cat} | {d['n']} | {d['passed']} | {pct:.0f}% | {d['checks_ok']}/{d['checks']} |"
        )
    lines += ["", "## Failed cases", ""]
    for r in results:
        if not r["passed"]:
            lines.append(
                f"- `{r['id']}` ({r['category']}): {'; '.join(r['notes']) or 'checks failed'} "
                f"— tools: {r['tools']}, {r['seconds']:.0f}s"
            )
            excerpt = (r["answer"] or "")[:220].replace("\n", " ")
            lines.append(f"  > {excerpt}")
    return "\n".join(lines) + "\n"


def main():
    ap = argparse.ArgumentParser()
    here = os.path.dirname(os.path.abspath(__file__))
    ap.add_argument("--base", default="http://localhost:18080")
    ap.add_argument("--cases", default=os.path.join(here, "cases"))
    ap.add_argument("--limit", type=int, default=0, help="0 = all")
    ap.add_argument("--offset", type=int, default=0)
    ap.add_argument("--only", default=None, help="category substring filter")
    ap.add_argument("--run-name", default=time.strftime("run-%Y%m%d-%H%M%S"))
    ap.add_argument("--timeout", type=int, default=240)
    ap.add_argument("--bot-id", default=None)
    args = ap.parse_args()

    cases = load_cases(args.cases, args.only)
    cases = cases[args.offset:]
    if args.limit:
        cases = cases[: args.limit]

    out_dir = os.path.join(here, "results", args.run_name)
    os.makedirs(out_dir, exist_ok=True)
    results_path = os.path.join(out_dir, "results.jsonl")

    done_ids = set()
    results = []
    if os.path.exists(results_path):
        with open(results_path, encoding="utf-8") as f:
            for line in f:
                if line.strip():
                    r = json.loads(line)
                    done_ids.add(r["id"])
                    results.append(r)
        if done_ids:
            print(f"resuming: {len(done_ids)} cases already done in {args.run_name}")

    todo = [c for c in cases if c["id"] not in done_ids]
    print(f"{len(todo)} cases to run against {args.base}")
    for i, case in enumerate(todo, 1):
        answer, tools, seconds, error, details = run_turn(args.base, case, args.timeout, args.bot_id)
        checks, notes = score_case(case, answer, tools, error, details)
        passed = all(checks.values()) if checks else False
        rec = {
            "id": case["id"],
            "category": case.get("category", "?"),
            "file": case.get("_file"),
            "prompt": case["prompt"],
            "passed": passed,
            "checks": checks,
            "notes": notes,
            "tools": tools,
            "tool_details": details,
            "tool_calls": len(tools),
            "seconds": round(seconds, 1),
            "answer": answer,
        }
        results.append(rec)
        with open(results_path, "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, ensure_ascii=False) + "\n")
        with open(os.path.join(out_dir, "summary.md"), "w", encoding="utf-8") as f:
            f.write(summarize(results))
        status = "PASS" if passed else "FAIL"
        print(f"[{i}/{len(todo)}] {status} {case['id']} ({seconds:.0f}s, tools={len(tools)}) "
              f"{'; '.join(notes[:2])}", flush=True)

    print(summarize(results).split("\n")[0])
    print(f"results: {results_path}")


if __name__ == "__main__":
    main()
