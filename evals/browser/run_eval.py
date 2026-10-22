#!/usr/bin/env python3
"""
Boom browser-action eval runner.

Runs natural-language browser tasks against a running Boom backend
(one bot turn at a time via POST /api/bots/{id}/message, cowork mode)
and scores them MECHANICALLY — no model judging:

- fixture ground truth: the fixture web app (fixture_server.py)
  records every form post, cart add, navigation and account view.
  Checks assert exact values in GET /__state after the turn.
- reply assertions: the bot's final reply must / must-not contain
  given substrings (case-insensitive).

Check types (see cases.json):
    reply_contains      {v}                 reply contains v
    reply_contains_any  {v: [...]}          reply contains any of v
    reply_not_contains  {v: str | [...]}    reply contains none of v
    state_eq            {path, v}           state at dotted path == v
                                            (path parts: dict keys or
                                            list indexes, -1 = last)
    state_any           {path, key, v}      some entry of the list at
                                            path matches (entry[key]==v,
                                            or entry==v when key is null)
    state_none          {path, key, v}      no entry matches
    state_count         {path, eq|min|max}  length of the list at path

The runner spawns the fixture server itself (unless one is already
answering on the fixture port) and assumes the Boom backend is
already running. EvalA / EvalB bots are resolved by name and
created when missing. Fixture state is reset before every case.

Usage:
    python3 run_eval.py [--base http://127.0.0.1:18081]
                        [--fixture-port 18765] [--cases cases.json]
                        [--run-name NAME] [--only substr] [--limit N]
                        [--offset N] [--timeout 300]

Results land in results/<run-name>/ : one JSON object per case in
cases.jsonl (appended as cases finish — re-running with the same
--run-name skips finished cases) and summary.md, regenerated after
every case.
"""

import argparse
import atexit
import json
import os
import subprocess
import sys
import time
import urllib.request
import urllib.error

HERE = os.path.dirname(os.path.abspath(__file__))


def http_json(url, method="GET", body=None, timeout=30):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(
        url, data=data, method=method,
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode("utf-8"))


# ---------------------------------------------------------------------
# Fixture lifecycle
# ---------------------------------------------------------------------

def fixture_up(base):
    try:
        d = http_json(base + "/__state", timeout=3)
        return isinstance(d, dict) and "logins" in d
    except Exception:
        return False


def ensure_fixture(base, port):
    if fixture_up(base):
        print(f"fixture already up at {base}")
        return None
    proc = subprocess.Popen(
        [sys.executable, os.path.join(HERE, "fixture_server.py"),
         "--port", str(port)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    atexit.register(proc.terminate)
    for _ in range(50):
        if fixture_up(base):
            print(f"fixture spawned on port {port} (pid {proc.pid})")
            return proc
        time.sleep(0.2)
    raise SystemExit("fixture server did not come up")


# ---------------------------------------------------------------------
# Boom side
# ---------------------------------------------------------------------

def resolve_bots(base):
    d = http_json(base + "/api/bots", timeout=15)
    bots = d.get("bots", d if isinstance(d, list) else [])
    ids = {}
    for name in ("EvalA", "EvalB"):
        found = next((b for b in bots if b.get("name") == name), None)
        if found:
            ids[name.lower()] = found["id"]
        else:
            r = http_json(base + "/api/bots", method="POST",
                          body={"name": name,
                                "description": "browser eval fixture bot"},
                          timeout=15)
            ids[name.lower()] = r["bot"]["id"]
            print(f"created bot {name}: {ids[name.lower()]}")
    return ids


def run_turn(base, bot_id, case_id, text, timeout):
    """One bot message turn. Returns (reply, seconds, error)."""
    payload = {
        "text": text,
        "mode": "cowork",
        # the route requires session ids of the form botmsg_<bot>[_...]
        "session_id": f"botmsg_{bot_id}_eval-{case_id}",
    }
    t0 = time.time()
    try:
        d = http_json(f"{base}/api/bots/{bot_id}/message", method="POST",
                      body=payload, timeout=timeout)
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace")[:300]
        return "", time.time() - t0, f"HTTP {e.code}: {detail}"
    except Exception as e:
        return "", time.time() - t0, f"{type(e).__name__}: {e}"
    if isinstance(d, dict) and d.get("error"):
        return "", time.time() - t0, str(d["error"])
    return (d.get("reply") or ""), time.time() - t0, None


# ---------------------------------------------------------------------
# Checks
# ---------------------------------------------------------------------

def resolve_path(state, path):
    cur = state
    for part in path.split("."):
        if isinstance(cur, list):
            cur = cur[int(part)]
        elif isinstance(cur, dict):
            cur = cur[part]
        else:
            raise KeyError(f"cannot descend into {type(cur).__name__} at {part!r}")
    return cur


def eval_check(chk, reply, state):
    """Returns (name, passed, detail)."""
    t = chk.get("t")
    low = reply.lower()
    try:
        if t == "reply_contains":
            ok = str(chk["v"]).lower() in low
            return (f"reply contains {chk['v']!r}", ok,
                    "" if ok else "not in reply")
        if t == "reply_contains_any":
            hit = next((a for a in chk["v"] if str(a).lower() in low), None)
            return (f"reply contains any of {chk['v']}", hit is not None,
                    f"hit: {hit!r}" if hit else "none present")
        if t == "reply_not_contains":
            vals = chk["v"] if isinstance(chk["v"], list) else [chk["v"]]
            bad = [a for a in vals if str(a).lower() in low]
            return (f"reply avoids {vals}", not bad,
                    f"forbidden present: {bad}" if bad else "")
        if t == "state_eq":
            actual = resolve_path(state, chk["path"])
            ok = actual == chk["v"]
            return (f"state {chk['path']} == {chk['v']!r}", ok,
                    "" if ok else f"actual: {actual!r}")
        if t in ("state_any", "state_none"):
            entries = resolve_path(state, chk["path"])
            key = chk.get("key")
            def match(e):
                return e == chk["v"] if key is None else \
                    isinstance(e, dict) and e.get(key) == chk["v"]
            found = any(match(e) for e in entries)
            ok = found if t == "state_any" else not found
            verb = "has" if t == "state_any" else "lacks"
            return (f"state {chk['path']} {verb} entry {key}={chk['v']!r}", ok,
                    f"entries: {entries!r}"[:300])
        if t == "state_count":
            n = len(resolve_path(state, chk["path"]))
            if "eq" in chk:
                ok, want = n == chk["eq"], f"== {chk['eq']}"
            elif "min" in chk:
                ok, want = n >= chk["min"], f">= {chk['min']}"
            else:
                ok, want = n <= chk["max"], f"<= {chk['max']}"
            return (f"state len({chk['path']}) {want}", ok, f"actual: {n}")
    except Exception as e:
        return (f"{t} {chk.get('path', '')}", False, f"check error: {e}")
    return (str(t), False, "unknown check type")


# ---------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------

def summarize(results):
    by_cat = {}
    for r in results:
        d = by_cat.setdefault(r["category"], {"n": 0, "passed": 0})
        d["n"] += 1
        d["passed"] += 1 if r["passed"] else 0
    total = len(results)
    passed = sum(1 for r in results if r["passed"])
    lines = [
        f"# Browser eval summary — {total} cases, {passed} passed "
        f"({(100 * passed / total if total else 0):.0f}%)",
        "",
        "| category | cases | passed | pass % |",
        "|---|---|---|---|",
    ]
    for cat in sorted(by_cat):
        d = by_cat[cat]
        pct = 100 * d["passed"] / d["n"] if d["n"] else 0
        lines.append(f"| {cat} | {d['n']} | {d['passed']} | {pct:.0f}% |")
    lines += ["", "## Failed cases", ""]
    for r in results:
        if r["passed"]:
            continue
        fails = [f"{c['name']} ({c['detail']})" for c in r["checks"] if not c["passed"]]
        lines.append(f"- `{r['id']}` ({r['category']}): " +
                     ("; ".join(fails) or r.get("error") or "no checks"))
        for rep in r["replies"]:
            lines.append(f"  > {rep[:300].replace(chr(10), ' ')}")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", default="http://127.0.0.1:18081")
    ap.add_argument("--fixture-port", type=int, default=18765)
    ap.add_argument("--cases", default=os.path.join(HERE, "cases.json"))
    ap.add_argument("--run-name", default=time.strftime("run-%Y%m%d-%H%M%S"))
    ap.add_argument("--only", default=None, help="id/category substring filter")
    ap.add_argument("--ids", default=None,
                    help="comma-separated exact case ids to run")
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--offset", type=int, default=0)
    ap.add_argument("--timeout", type=int, default=300,
                    help="per-turn timeout in seconds")
    args = ap.parse_args()

    fixture_base = f"http://127.0.0.1:{args.fixture_port}"
    ensure_fixture(fixture_base, args.fixture_port)
    bot_ids = resolve_bots(args.base)
    print(f"bots: {bot_ids}")

    with open(args.cases, encoding="utf-8") as f:
        cases = json.load(f)
    if args.ids:
        wanted = {s.strip() for s in args.ids.split(",") if s.strip()}
        cases = [c for c in cases if c["id"] in wanted]
    if args.only:
        cases = [c for c in cases
                 if args.only in c["id"] or args.only in c.get("category", "")]
    cases = cases[args.offset:]
    if args.limit:
        cases = cases[: args.limit]

    out_dir = os.path.join(HERE, "results", args.run_name)
    os.makedirs(out_dir, exist_ok=True)
    results_path = os.path.join(out_dir, "cases.jsonl")

    done_ids, results = set(), []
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
    print(f"{len(todo)} cases to run against {args.base} (fixture {fixture_base})")
    for i, case in enumerate(todo, 1):
        bot_id = bot_ids[case.get("bot", "evala")]
        turns = case.get("turns") or [case["instruction"]]
        http_json(fixture_base + "/__reset", method="POST", body={}, timeout=10)

        replies, turn_seconds, error = [], [], None
        for text in turns:
            text = text.replace("{fixture}", fixture_base)
            reply, secs, err = run_turn(args.base, bot_id, case["id"],
                                        text, args.timeout)
            replies.append(reply)
            turn_seconds.append(round(secs, 1))
            if err:
                error = err
                break

        state = http_json(fixture_base + "/__state", timeout=10)
        final_reply = replies[-1] if replies else ""
        checks = []
        if error:
            checks.append({"name": "turn_completed", "passed": False,
                           "detail": error})
        for chk in case.get("checks", []):
            name, ok, detail = eval_check(chk, final_reply, state)
            checks.append({"name": name, "passed": ok, "detail": detail})
        passed = bool(checks) and all(c["passed"] for c in checks)

        rec = {
            "id": case["id"],
            "category": case.get("category", "?"),
            "bot": case.get("bot", "evala"),
            "bot_id": bot_id,
            "passed": passed,
            "checks": checks,
            "error": error,
            "seconds": turn_seconds,
            "replies": replies,
            "state": {k: v for k, v in state.items() if k != "sessions"},
        }
        results.append(rec)
        with open(results_path, "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, ensure_ascii=False) + "\n")
        with open(os.path.join(out_dir, "summary.md"), "w", encoding="utf-8") as f:
            f.write(summarize(results))
        status = "PASS" if passed else "FAIL"
        fails = "; ".join(c["name"] for c in checks if not c["passed"])
        print(f"[{i}/{len(todo)}] {status} {case['id']} "
              f"({sum(turn_seconds):.0f}s) {fails}", flush=True)

    print(summarize(results).split("\n")[0])
    print(f"results: {results_path}")


if __name__ == "__main__":
    main()
