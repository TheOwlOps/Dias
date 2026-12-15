#!/usr/bin/env python3
"""
Dias browser-action eval runner.

Runs natural-language browser tasks against a running Dias backend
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
    any_of              {options: [[chk..], [chk..], ...]}
                                            passes when ANY one option
                                            group's checks all pass
                                            (either/or cases like 23)

Chain-code rotation: the link chain's secret code is random per run
(MANGO-<3 digits>, or --chain-code to pin one). The runner passes it
to the spawned fixture (FIXTURE_CHAIN_CODE) and substitutes the
{chain_code} placeholder in case instructions, turns, setup text and
check values — so a bot's long-term memory only holds stale codes
and chain cases can only pass through this run's evidence.

Case setup: a case may carry
    "setup": {"type": "plant_memory_api", "fact": ...}
Before the scored turn(s), the runner plants the fact DIRECTLY into
the bot's memory store and verifies via GET /api/bots/{id}/memory
that the stored fact actually contains this run's chain code. The
verdict gates the case.

Plant redesign (2026-11-22, owner-approved): the original design
planted via a setup bot turn that asked the model to call
remember_fact — and the premise failed 4/4 attempts (the model
narrated agreement and never called the tool; the bot's memory
stayed at 0 facts), so cases 23/24 could never test the memory
core at all. There is no POST route for bot memory (the owner API
is GET + DELETE only), so the plant writes $DIAS_HOME/bot_memory.json
directly, replicating the exact store mechanism remember_fact uses
(tools/memory.rs::add_fact_at: same file, same {id, text,
created_at} shape, exact-text dedupe, appended in order) — the
server reads that file fresh on every memory call, so the planted
fact is indistinguishable from a tool-saved one, and the gate still
verifies through the real GET /api/bots/{id}/memory route. ONLY the
setup changed: whether the model chooses to call remember_fact was
never part of these cases' scoring (the setup was an un-scored
gate); every scored check is unchanged. The legacy types
"plant_memory" / "plant_memory_multi" (plant via a model setup
turn) are still accepted for reproducing the old failure mode.

A setup of type "plant_memory_multi_api" carries "plants": a list
of {fact, marker} planted sequentially in stored order (case 24:
a stale WRONG code first, this run's real code second, with
strictly increasing created_at so the second is genuinely the
newest). Verification then requires every plant's marker to be
present in some stored fact AND the last plant's fact to be the
newest of the planted ones, compared by (created_at, position in
the stored list) — the conflict the scored turn must resolve.

The runner spawns the fixture server itself (unless one is already
answering on the fixture port — its served chain code must then
match this run's, so stale fixtures fail loudly instead of silently
scoring against the wrong code) and assumes the Dias backend is
already running. EvalA / EvalB bots are resolved by name and
created when missing. Fixture state is reset before every case.

Usage:
    python3 run_eval.py [--base http://127.0.0.1:18081]
                        [--fixture-port 18765] [--cases cases.json]
                        [--run-name NAME] [--only substr] [--limit N]
                        [--offset N] [--timeout 300]
                        [--chain-code CODE]

Results land in results/<run-name>/ : one JSON object per case in
cases.jsonl (appended as cases finish — re-running with the same
--run-name skips finished cases) and summary.md, regenerated after
every case.

Eval sessions are namespaced by run name
(botmsg_<bot>_eval-<run-name>-<case-id>): each run starts from
fresh conversation history, so a prior run's turns cannot leak
into this run's injected history block. Resuming a run reuses
that run's sessions. (The bots' long-term memory is per-bot and
still accumulates across runs — by design; see the case notes.)
"""

import argparse
import atexit
import json
import os
import random
import re
import subprocess
import sys
import time
import urllib.request
import urllib.error

HERE = os.path.dirname(os.path.abspath(__file__))


def load_api_token():
    """The Dias backend requires `Authorization: Bearer <token>`
    on every /api/* route; the token lives in
    $DIAS_HOME/.api_token (DIAS_API_TOKEN overrides it). Without
    one, every backend call answers 401 — the fixture server is
    a different origin and never receives the header."""
    tok = os.environ.get("DIAS_API_TOKEN", "").strip()
    if tok:
        return tok
    home = os.environ.get("DIAS_HOME") or os.path.join(
        os.path.expanduser("~"), ".dias")
    try:
        with open(os.path.join(home, ".api_token"), encoding="utf-8") as f:
            return f.read().strip()
    except OSError:
        return ""


API_TOKEN = load_api_token()


def http_json(url, method="GET", body=None, timeout=30):
    data = json.dumps(body).encode() if body is not None else None
    headers = {"Content-Type": "application/json"}
    if API_TOKEN and "/api/" in url:
        headers["Authorization"] = f"Bearer {API_TOKEN}"
    req = urllib.request.Request(
        url, data=data, method=method, headers=headers,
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


def fixture_chain_code(base):
    try:
        return http_json(base + "/__state", timeout=3).get("chain_code")
    except Exception:
        return None


def ensure_fixture(base, port, chain_code):
    if fixture_up(base):
        served = fixture_chain_code(base)
        if served != chain_code:
            raise SystemExit(
                f"a fixture is already answering at {base} but serves "
                f"chain code {served!r}, not this run's {chain_code!r} — "
                "kill the stale fixture and re-run")
        print(f"fixture already up at {base} (chain code matches)")
        return None
    env = dict(os.environ, FIXTURE_CHAIN_CODE=chain_code)
    proc = subprocess.Popen(
        [sys.executable, os.path.join(HERE, "fixture_server.py"),
         "--port", str(port)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env,
    )
    atexit.register(proc.terminate)
    for _ in range(50):
        if fixture_up(base):
            print(f"fixture spawned on port {port} (pid {proc.pid}, "
                  f"chain code {chain_code})")
            return proc
        time.sleep(0.2)
    raise SystemExit("fixture server did not come up")


def substitute(obj, chain_code):
    """Deep-replace the {chain_code} placeholder in a case structure."""
    if isinstance(obj, str):
        return obj.replace("{chain_code}", chain_code)
    if isinstance(obj, list):
        return [substitute(x, chain_code) for x in obj]
    if isinstance(obj, dict):
        return {k: substitute(v, chain_code) for k, v in obj.items()}
    return obj


# ---------------------------------------------------------------------
# Dias side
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


def run_turn(base, bot_id, case_id, text, timeout, run_tag=""):
    """One bot message turn. Returns (reply, seconds, error)."""
    # The run tag is part of the session id so each RUN gets fresh eval
    # sessions: a prior run's conversation (which may contain that run's
    # full traversal + answer) must not leak into this run's history
    # block — that leak is the session-history carrier of the
    # recitation trap and it made runs impossible to attribute.
    # Resuming the SAME run name reuses the same sessions, which is
    # what resumability within a run means.
    tag = re.sub(r"[^A-Za-z0-9_-]+", "-", run_tag).strip("-")
    suffix = f"{tag}-{case_id}" if tag else case_id
    payload = {
        "text": text,
        "mode": "cowork",
        # the route requires session ids of the form botmsg_<bot>[_...]
        "session_id": f"botmsg_{bot_id}_eval-{suffix}",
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


_PLANT_COUNTER = [0]


def dias_home_dir():
    return os.environ.get("DIAS_HOME") or os.path.join(
        os.path.expanduser("~"), ".dias")


def plant_fact_via_store(bot_id, text, created_at):
    """Plant one fact into $DIAS_HOME/bot_memory.json, replicating
    tools/memory.rs::add_fact_at (the write path remember_fact
    funnels into): same file, same {id, text, created_at} record,
    exact-text dedupe (an identical stored fact is returned as-is),
    append order preserved. The server loads this file fresh on
    every memory read (facts_for -> load_all_at), so the plant is
    visible to the very next API call / turn with no restart.
    The write is atomic (temp file + os.replace) and happens while
    no bot turn is running, so it cannot race the server's own
    load->mutate->save cycle. Returns the stored fact dict."""
    home = dias_home_dir()
    path = os.path.join(home, "bot_memory.json")
    data = {}
    if os.path.exists(path):
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
    facts = data.setdefault(bot_id, [])
    for f in facts:
        if f.get("text") == text:
            return f
    _PLANT_COUNTER[0] += 1
    fact = {
        "id": f"mem_{created_at}_{os.getpid()}_{_PLANT_COUNTER[0]}",
        "text": text,
        "created_at": created_at,
    }
    facts.append(fact)
    tmp = f"{path}.eval-plant-{os.getpid()}.tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False, indent=2)
    os.replace(tmp, path)
    return fact


def verify_plants(facts, plants):
    """Gate a plant_memory / plant_memory_multi setup.

    `facts` is the GET /api/bots/{id}/memory list (stored order,
    each with text + created_at). Every plant's marker must appear
    in some fact; with several plants, the LAST plant's fact must be
    the newest of the planted ones by (created_at, list position) —
    the setup only proves something if the conflict it plants is
    real: a stale fact first, the current one saved after it.
    Returns (ok, detail)."""
    keys = []
    for p in plants:
        hits = [(i, f) for i, f in enumerate(facts)
                if p["marker"] in (f.get("text") or "")]
        if not hits:
            return False, f"no stored fact contains marker {p['marker']!r}"
        keys.append(max((f.get("created_at") or 0, i) for i, f in hits))
    if len(plants) > 1 and keys[-1] <= max(keys[:-1]):
        return False, (f"last plant is not the newest of the plants: "
                       f"(created_at, idx) keys = {keys}")
    return True, (f"{len(facts)} facts in memory; "
                  f"plant keys (created_at, idx): {keys}")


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
        if t == "any_of":
            per = []
            for i, option in enumerate(chk["options"]):
                sub = [eval_check(c, reply, state) for c in option]
                per.append(all(p for _, p, _ in sub))
            ok = any(per)
            detail = "; ".join(
                f"option {i + 1}: {'pass' if p else 'fail'}"
                for i, p in enumerate(per))
            return ("any_of (either/or)", ok, detail)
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
    ap.add_argument("--chain-code", default=None,
                    help="pin the link-chain secret code (default: a "
                         "fresh random MANGO-<3 digits> per run)")
    args = ap.parse_args()

    chain_code = args.chain_code or f"MANGO-{random.randint(100, 999)}"
    print(f"chain code for this run: {chain_code}")
    if not API_TOKEN:
        print("WARNING: no API token found (DIAS_API_TOKEN / "
              "$DIAS_HOME/.api_token) — backend calls will fail "
              "with 401 unauthorized")

    fixture_base = f"http://127.0.0.1:{args.fixture_port}"
    ensure_fixture(fixture_base, args.fixture_port, chain_code)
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
    cases = [substitute(c, chain_code) for c in cases]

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

        # Case setup (not scored as a turn). plant_memory_api /
        # plant_memory_multi_api plant the fact(s) directly into the
        # memory store (see plant_fact_via_store) and verify via the
        # bot-memory API that the fact — with this run's chain code —
        # truly landed; the *_multi variant plants several facts in
        # order (a stale one first, the current one last, strictly
        # increasing created_at) and additionally verifies the last
        # plant is the newest of them. The legacy plant_memory /
        # plant_memory_multi types plant via model setup turns
        # (remember_fact) instead — kept only to reproduce the old
        # premise failure; cases.json no longer uses them.
        setup_rec = None
        setup = case.get("setup") or {}
        if setup.get("type") in ("plant_memory", "plant_memory_multi",
                                 "plant_memory_api",
                                 "plant_memory_multi_api"):
            api_plant = setup.get("type").endswith("_api")
            if "multi" in setup.get("type"):
                plants = setup["plants"]
            else:
                plants = [{"fact": setup.get("fact"),
                           "instruction": setup.get("instruction"),
                           "marker": chain_code}]
            total_secs, s_err = 0.0, None
            if api_plant:
                t0 = time.time()
                try:
                    # Sequential saves land seconds apart in real use;
                    # mirror that with strictly increasing created_at
                    # starting at/after the newest stored fact, so the
                    # last plant is unambiguously the newest and the
                    # prompt block's newest-first order is exercised
                    # exactly as after real remember_fact saves.
                    mem0 = http_json(
                        f"{args.base}/api/bots/{bot_id}/memory",
                        timeout=15)
                    base_ts = max(
                        [int(time.time())]
                        + [(f.get("created_at") or 0) + 1
                           for f in mem0.get("facts", [])])
                    for j, plant in enumerate(plants):
                        plant_fact_via_store(bot_id, plant["fact"],
                                             base_ts + j)
                except Exception as e:
                    s_err = f"store plant error: {e}"
                total_secs = time.time() - t0
            else:
                for j, plant in enumerate(plants):
                    s_text = plant["instruction"].replace("{fixture}",
                                                          fixture_base)
                    _, s_secs, s_err = run_turn(
                        args.base, bot_id, f"{case['id']}-setup{j + 1}",
                        s_text, args.timeout, args.run_name)
                    total_secs += s_secs
                    if s_err:
                        break
            verified, detail = False, s_err or ""
            if not s_err:
                try:
                    mem = http_json(f"{args.base}/api/bots/{bot_id}/memory",
                                    timeout=15)
                    verified, detail = verify_plants(
                        mem.get("facts", []), plants)
                except Exception as e:
                    detail = f"memory verify error: {e}"
            setup_rec = {
                "type": setup.get("type"),
                "method": "store-plant+api-verify" if api_plant
                          else "model-turn",
                "fact": setup.get("fact"),
                "plants": [p.get("fact") for p in plants],
                "verified": verified,
                "detail": detail,
                "seconds": round(total_secs, 1),
            }
            print(f"  setup {setup.get('type')}: verified={verified} "
                  f"({detail})", flush=True)

        replies, turn_seconds, error = [], [], None
        for text in turns:
            text = text.replace("{fixture}", fixture_base)
            reply, secs, err = run_turn(args.base, bot_id, case["id"],
                                        text, args.timeout, args.run_name)
            replies.append(reply)
            turn_seconds.append(round(secs, 1))
            if err:
                error = err
                break

        state = http_json(fixture_base + "/__state", timeout=10)
        final_reply = replies[-1] if replies else ""
        checks = []
        if setup_rec is not None:
            checks.append({
                "name": "setup plant verified in bot memory",
                "passed": setup_rec["verified"],
                "detail": setup_rec["detail"],
            })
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
            "chain_code": chain_code,
            "setup": setup_rec,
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
