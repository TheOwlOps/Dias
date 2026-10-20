#!/usr/bin/env python3
"""
Boom research eval runner.

Runs research/lookup test cases against a running Boom backend
(POST /api/chat, SSE) and scores each answer mechanically:

- must_contain_any: list of groups; each group is a list of
  alternative substrings — every group needs at least one hit
  (case-insensitive). Use for stable, verifiable facts.
- must_cite: the answer must reference a source — an http(s) link
  or a bare domain (vnexpress.net, en.wikipedia.org, ...).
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

CITE_RE = re.compile(
    r"https?://|[\w-]+\.(?:com|vn|org|net|io|gov|edu|dev|co)(?:\b|/)",
    re.IGNORECASE,
)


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
    """One /api/chat SSE turn. Returns (answer, tool_calls, seconds, error)."""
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
                        elif name == "message":
                            answer = v.get("text", "") or answer
                        elif name == "error":
                            return answer, tools, time.time() - t0, str(v.get("error") or v)
                    name, data_lines = "", []
                elif line.startswith("event:"):
                    name = line[6:].strip()
                elif line.startswith("data:"):
                    data_lines.append(line[5:].strip())
    except Exception as e:  # timeout, connection, HTTP error
        return answer, tools, time.time() - t0, f"{type(e).__name__}: {e}"
    return answer, tools, time.time() - t0, None


def score_case(case, answer, tools, error):
    """Returns (checks: dict[str, bool], notes: list[str])."""
    exp = case.get("expect", {})
    checks = {}
    notes = []
    low = answer.lower()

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
            ok = any(str(alt).lower() in low for alt in group)
            hits.append(ok)
            if not ok:
                notes.append(f"missing any of {group}")
        checks["facts"] = all(hits)

    if exp.get("must_cite"):
        checks["cites_source"] = bool(CITE_RE.search(answer))
        if not checks["cites_source"]:
            notes.append("no source cited")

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
        answer, tools, seconds, error = run_turn(args.base, case, args.timeout, args.bot_id)
        checks, notes = score_case(case, answer, tools, error)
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
