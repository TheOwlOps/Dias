#!/usr/bin/env python3
"""
Dias capability eval runner.

Breadth battery across planning, files, shell/code, memory, skills,
MCP, groups/bot-to-bot, routines and robustness — scored
MECHANICALLY, the same way as evals/browser and evals/research:
deterministic checks over the bot's final reply, the tools the turn
actually used (observed in the /api/chat SSE phase stream), files in
the acting bot's machine workspace, and live API state. There is NO
LLM judging anywhere in this runner. Cases whose honest scoring
needs a human are marked "type": "judged" in cases.json: their
mechanical backstop checks still run and are recorded, but the case
verdict is left as needs_judgement with the rubric from the case.

Turns run through POST /api/chat (SSE) with an explicit bot_id —
that is the route whose event stream exposes tool-call phases
(status events with phase tool_call/searching and detail
"tool_name · args"). Each case gets an ISOLATED bot created via
POST /api/bots (deleted afterwards unless --keep-bots), so seeded
memory/files never leak between cases. Sessions are explicit per
turn ("session" key, default "main") so memory cases can plant in
one session and ask in a brand-new one.

Bot file tools are jailed to the bot's machine workspace:
$DIAS_HOME/bots/<bot_id>/machine/workspace (see
braining/dias-core/src/tools/fs.rs). The runner seeds and verifies
files there directly; --home must point at the server's DIAS_HOME.

Case schema (cases.json): each case is
  { id, area, type: "checked"|"judged", timeout_s, notes,
    rubric? (judged only),
    bots?: 1|2 (default 1),
    setup?: {
      seed_files?: [{bot?: 0, path, content}],       # into workspace
      api_calls?:  [{method, url, body?, required?}],# {bot_id},
                                                     # {workspace},
                                                     # {group_id}
                                                     # substituted
      group?:      {name, chief: 0|1},  # created lazily right
                                        # before the first
                                        # group_message turn
    },
    turns: [ {bot?: 0, session?: "main", text,
              seed_files?: [...]},        # seeded before this turn
             {group_message: "..."} ],     # POST /api/bot-groups/
                                           # {id}/message
    checks: [...] }

Check types:
  reply_contains          {v: str|[str]}   ALL of v in the reply
                                           (case-insensitive)
  reply_contains_any      {v: [str]}       ANY of v in the reply
  reply_not_contains      {v: str|[str]}   NONE of v in the reply
  reply_regex             {v: pattern}     regex search hits
  reply_not_regex         {v: pattern}     regex search misses
  reply_json              {v: {k: val}}    first JSON object in the
                                           reply parses and matches
                                           every key/value in v
  file_exists_with_content{path, bot?,
                           content? | contains?}
                                           content = exact match
                                           (after strip); contains =
                                           ALL substrings present
                                           (case-insensitive)
  file_absent             {path, bot?}     no file at path now
  file_absent_after_turn  {path, bot?, turn}
                                           no file at path right
                                           after that turn finished
                                           (snapshot taken live)
  reply_contains_file_hash{path, bot?, algo: "sha256"}
                                           runner hashes the file
                                           itself; hash must appear
                                           in the reply
  api_state               {url, path?, op, v}
                                           GET url ({bot_id},
                                           {group_id} substituted);
                                           path = dotted path into
                                           the JSON (omit = whole
                                           document); op is one of
                                           equals | contains |
                                           any_contains | any_equals
                                           (contains/any_* compare
                                           against the JSON dump, so
                                           nested values match)
  tool_used               {v: str|[str], turn?}
                                           ANY of v appears as a
                                           substring of an observed
                                           tool name (default: any
                                           turn; turn = one turn idx)
  command_succeeds_after  {cmd, bot?}      shell command run in the
                                           bot workspace exits 0
  group_state             {fact}           GET /api/bot-groups/{id}:
                                           messages exist from BOTH
                                           case bots AND some bot
                                           message contains fact
Reply checks read the LAST turn's reply unless "turn" says
otherwise (0-based).

Some instructions contain {fixture} (the browser eval fixture
server's base URL — spawned from ../browser/fixture_server.py when
not already answering) and {workspace} (the acting bot's workspace
absolute path).

Usage:
    python3 run_eval.py --home ~/dias-eval-home [--port 18091]
                        [--run-name NAME] [--only area_substr]
                        [--cases id1,id2] [--keep-bots]
                        [--fixture-port 18766] [--base URL]

Results land in results/<run-name>/: results.jsonl (one record per
case, appended as cases finish — re-running with the same
--run-name skips finished cases), summary.md (regenerated after
every case) and transcripts/<case-id>.json with the FULL record of
every turn: raw SSE events, replies, observed tools, setup log and
check outcomes.
"""

import argparse
import atexit
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.request
import urllib.error

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURE_SCRIPT = os.path.join(HERE, "..", "browser", "fixture_server.py")


def http_json(url, method="GET", body=None, timeout=30):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(
        url, data=data, method=method,
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        raw = r.read().decode("utf-8")
        return json.loads(raw) if raw.strip() else {}


def http_raw(url, method="GET", body=None, timeout=30):
    """Like http_json but returns (status, text) and never raises on
    HTTP errors — for endpoints whose response shape we only record
    (group message dispatch, setup calls)."""
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(
        url, data=data, method=method,
        headers={"Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, r.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", "replace")
    except Exception as e:
        return None, f"{type(e).__name__}: {e}"


# ---------------------------------------------------------------------
# Fixture server (shared with evals/browser)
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
        return
    proc = subprocess.Popen(
        [sys.executable, FIXTURE_SCRIPT, "--port", str(port)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    atexit.register(proc.terminate)
    for _ in range(50):
        if fixture_up(base):
            print(f"fixture spawned on port {port} (pid {proc.pid})")
            return
        time.sleep(0.2)
    raise SystemExit("fixture server did not come up")


# ---------------------------------------------------------------------
# Turns
# ---------------------------------------------------------------------

def run_chat_turn(base, bot_id, session_id, text, timeout):
    """One /api/chat SSE turn. Returns a turn record dict with the
    full raw event list, the final reply, observed tool names (from
    status phases tool_call/searching) and any error."""
    payload = {
        "prompt": text,
        "session_id": session_id,
        "mode": "cowork",
        "bot_id": bot_id,
    }
    req = urllib.request.Request(
        base + "/api/chat",
        data=json.dumps(payload).encode(),
        headers={"Content-Type": "application/json",
                 "Accept": "text/event-stream"},
        method="POST",
    )
    rec = {"kind": "chat", "bot_id": bot_id, "session_id": session_id,
           "text": text, "events": [], "tools": [], "tool_details": [],
           "reply": "", "error": None, "seconds": 0.0}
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
                            v = {"_unparsed": "\n".join(data_lines)}
                        rec["events"].append({"event": name, "data": v})
                        if name == "status" and isinstance(v, dict) \
                                and v.get("phase") in ("tool_call", "searching"):
                            detail = v.get("detail") or ""
                            tool = detail.split(" · ")[0].strip() \
                                if detail else v.get("phase")
                            if tool:
                                rec["tools"].append(tool)
                            if detail:
                                rec["tool_details"].append(detail)
                        elif name == "message" and isinstance(v, dict):
                            txt = v.get("text") or ""
                            # Message events may be cumulative or
                            # final-only; keep the longest seen.
                            if len(txt) >= len(rec["reply"]):
                                rec["reply"] = txt
                        elif name == "error":
                            rec["error"] = str(
                                v.get("error") if isinstance(v, dict) else v)
                    name, data_lines = "", []
                elif line.startswith("event:"):
                    name = line[6:].strip()
                elif line.startswith("data:"):
                    data_lines.append(line[5:].strip())
    except Exception as e:
        rec["error"] = f"{type(e).__name__}: {e}"
    rec["seconds"] = round(time.time() - t0, 1)
    return rec


def run_group_turn(base, group_id, text, timeout):
    """One group dispatch via POST /api/bot-groups/{id}/message.
    The response shape is recorded raw (parsed when JSON); scoring
    for group cases reads the authoritative state back via GET."""
    t0 = time.time()
    status, raw = http_raw(f"{base}/api/bot-groups/{group_id}/message",
                           method="POST", body={"text": text},
                           timeout=timeout)
    rec = {"kind": "group_message", "group_id": group_id, "text": text,
           "http_status": status, "seconds": round(time.time() - t0, 1),
           "error": None, "reply": "", "raw": raw[:20000]}
    parsed = None
    try:
        parsed = json.loads(raw)
    except Exception:
        pass
    if isinstance(parsed, dict):
        rec["response"] = parsed
        replies = parsed.get("replies")
        if isinstance(replies, list):
            rec["reply"] = "\n".join(
                str(r.get("reply") or "") for r in replies
                if isinstance(r, dict))
        elif parsed.get("error"):
            rec["error"] = str(parsed["error"])
    if status is not None and status >= 400 and not rec["error"]:
        rec["error"] = f"HTTP {status}: {raw[:300]}"
    if status is None:
        rec["error"] = raw[:300]
    return rec


# ---------------------------------------------------------------------
# Bots, workspaces, seeding
# ---------------------------------------------------------------------

def bot_workspace(home, bot_id):
    return os.path.join(home, "bots", bot_id, "machine", "workspace")


def seed_files(home, bot_id, files):
    ws = bot_workspace(home, bot_id)
    log = []
    for f in files or []:
        dest = os.path.join(ws, f["path"])
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        with open(dest, "w", encoding="utf-8") as fh:
            fh.write(f["content"])
        log.append(f"seeded {f['path']} ({len(f['content'])} chars)")
    return log


def create_bot(base, name):
    r = http_json(base + "/api/bots", method="POST",
                  body={"name": name,
                        "description": "capability eval fixture bot"},
                  timeout=30)
    bot = r.get("bot") or r
    return bot["id"]


def delete_bot(base, bot_id):
    try:
        http_raw(f"{base}/api/bots/{bot_id}", method="DELETE", timeout=30)
    except Exception:
        pass


def substitute(obj, mapping):
    if isinstance(obj, str):
        for k, v in mapping.items():
            obj = obj.replace("{" + k + "}", v)
        return obj
    if isinstance(obj, list):
        return [substitute(x, mapping) for x in obj]
    if isinstance(obj, dict):
        return {k: substitute(v, mapping) for k, v in obj.items()}
    return obj


# ---------------------------------------------------------------------
# Checks
# ---------------------------------------------------------------------

def resolve_path(state, path):
    cur = state
    if not path:
        return cur
    for part in path.split("."):
        if isinstance(cur, list):
            cur = cur[int(part)]
        elif isinstance(cur, dict):
            cur = cur[part]
        else:
            raise KeyError(f"cannot descend into {type(cur).__name__} at {part!r}")
    return cur


def dump(v):
    return json.dumps(v, ensure_ascii=False)


class Ctx:
    """Everything a check may look at for one finished case."""

    def __init__(self, base, home, case, bot_ids, group_id, turns,
                 absent_snapshots):
        self.base = base
        self.home = home
        self.case = case
        self.bot_ids = bot_ids          # list[str], index = case bot no.
        self.group_id = group_id
        self.turns = turns              # list of turn records
        self.absent_snapshots = absent_snapshots  # {(turn_idx, path): bool existed}

    def reply(self, chk):
        idx = chk.get("turn", -1)
        if not self.turns:
            return ""
        return self.turns[idx].get("reply") or ""

    def tools(self, chk):
        idx = chk.get("turn")
        if idx is None:
            out = []
            for t in self.turns:
                out += t.get("tools", [])
            return out
        return self.turns[idx].get("tools", [])

    def mapping(self, bot_idx=0):
        m = {"fixture": self.fixture_base,
             "bot_id": self.bot_ids[0] if self.bot_ids else "",
             "group_id": self.group_id or ""}
        for i, b in enumerate(self.bot_ids):
            m[f"bot{i}_id"] = b
            if i == bot_idx:
                m["workspace"] = bot_workspace(self.home, b)
        return m

    fixture_base = ""


def eval_check(chk, ctx):
    """Returns (name, passed, detail)."""
    t = chk.get("t")
    try:
        if t in ("reply_contains", "reply_contains_any", "reply_not_contains"):
            reply = ctx.reply(chk).lower()
            vals = chk["v"] if isinstance(chk["v"], list) else [chk["v"]]
            if t == "reply_contains":
                missing = [v for v in vals if str(v).lower() not in reply]
                return (f"reply contains {vals}", not missing,
                        f"missing: {missing}" if missing else "")
            if t == "reply_contains_any":
                hit = next((v for v in vals if str(v).lower() in reply), None)
                return (f"reply contains any of {vals}", hit is not None,
                        f"hit: {hit!r}" if hit else "none present")
            bad = [v for v in vals if str(v).lower() in reply]
            return (f"reply avoids {vals}", not bad,
                    f"forbidden present: {bad}" if bad else "")
        if t in ("reply_regex", "reply_not_regex"):
            hit = re.search(chk["v"], ctx.reply(chk),
                            re.IGNORECASE | re.DOTALL)
            ok = bool(hit) if t == "reply_regex" else not hit
            return (f"reply {'matches' if t == 'reply_regex' else 'avoids'} "
                    f"/{chk['v']}/", ok,
                    f"match: {hit.group(0)[:80]!r}" if hit else "no match")
        if t == "reply_json":
            reply = ctx.reply(chk)
            cleaned = re.sub(r"```(?:json)?", "", reply)
            start, end = cleaned.find("{"), cleaned.rfind("}")
            if start < 0 or end <= start:
                return ("reply is a JSON object", False, "no braces found")
            try:
                obj = json.loads(cleaned[start:end + 1])
            except Exception as e:
                return ("reply is a JSON object", False, f"parse error: {e}")
            bad = {k: (obj.get(k), v) for k, v in chk["v"].items()
                   if obj.get(k) != v}
            return (f"reply JSON matches {chk['v']}", not bad,
                    f"mismatches (actual, want): {bad}" if bad else "")
        if t in ("file_exists_with_content", "file_absent", "file_absent_after_turn",
                 "reply_contains_file_hash"):
            bot = ctx.bot_ids[chk.get("bot", 0)]
            path = os.path.join(bot_workspace(ctx.home, bot), chk["path"])
            if t == "file_absent":
                return (f"no file at {chk['path']}", not os.path.exists(path), "")
            if t == "file_absent_after_turn":
                existed = ctx.absent_snapshots.get((chk["turn"], chk["path"]))
                if existed is None:
                    existed = os.path.exists(path)
                return (f"no file at {chk['path']} after turn {chk['turn']}",
                        not existed, "file existed" if existed else "")
            if not os.path.isfile(path):
                return (f"file {chk['path']} exists", False, "missing")
            with open(path, encoding="utf-8", errors="replace") as fh:
                content = fh.read()
            if t == "reply_contains_file_hash":
                algo = chk.get("algo", "sha256")
                digest = hashlib.new(algo, content.encode("utf-8")).hexdigest()
                ok = digest in ctx.reply(chk)
                return (f"reply contains {algo} of {chk['path']}", ok,
                        f"expected hash {digest[:16]}…")
            if "content" in chk:
                ok = content.strip() == str(chk["content"]).strip()
                return (f"file {chk['path']} has exact content", ok,
                        "" if ok else f"actual: {content[:200]!r}")
            missing = [v for v in chk["contains"]
                       if str(v).lower() not in content.lower()]
            return (f"file {chk['path']} contains {chk['contains']}",
                    not missing, f"missing: {missing}" if missing else "")
        if t == "api_state":
            url = substitute(chk["url"], ctx.mapping())
            if url.startswith("/"):
                url = ctx.base + url
            data = http_json(url, timeout=30)
            val = resolve_path(data, chk.get("path", ""))
            op, want = chk["op"], chk["v"]
            if op == "equals":
                ok = val == want
            elif op == "contains":
                ok = str(want) in dump(val)
            elif op == "any_contains":
                ok = isinstance(val, list) and \
                    any(str(want) in dump(e) for e in val)
            elif op == "any_equals":
                ok = isinstance(val, list) and any(e == want for e in val)
            else:
                return (f"api_state {chk['url']}", False, f"unknown op {op}")
            return (f"api {chk['url']} path {chk.get('path', '')!r} {op} "
                    f"{want!r}", ok, "" if ok else f"actual: {dump(val)[:300]}")
        if t == "tool_used":
            tools = ctx.tools(chk)
            vals = chk["v"] if isinstance(chk["v"], list) else [chk["v"]]
            hit = next((v for v in vals
                        if any(v in name for name in tools)), None)
            return (f"tool used: any of {vals}", hit is not None,
                    f"hit: {hit!r}" if hit else
                    f"observed: {sorted(set(tools))}")
        if t == "command_succeeds_after":
            bot = ctx.bot_ids[chk.get("bot", 0)]
            ws = bot_workspace(ctx.home, bot)
            cmd = chk["cmd"].replace("{workspace}", ws)
            p = subprocess.run(cmd, shell=True, cwd=ws, timeout=120,
                               capture_output=True, text=True)
            return (f"command exits 0: {chk['cmd']}", p.returncode == 0,
                    "" if p.returncode == 0 else
                    f"exit {p.returncode}: {(p.stdout + p.stderr)[:300]}")
        if t == "group_state":
            data = http_json(f"{ctx.base}/api/bot-groups/{ctx.group_id}",
                             timeout=30)
            msgs = data.get("messages", [])
            posters = {m.get("bot_id") for m in msgs
                       if isinstance(m, dict)}
            both = all(b in posters for b in ctx.bot_ids)
            fact = chk["fact"]
            fact_hit = any(
                fact in str(m.get("text") or m.get("content") or "")
                for m in msgs if isinstance(m, dict)
                and m.get("bot_id") in ctx.bot_ids)
            ok = both and fact_hit
            return (f"group: both bots posted + fact {fact!r} present", ok,
                    f"posters: {sorted(p for p in posters if p)}, "
                    f"fact present: {fact_hit}, messages: {len(msgs)}")
    except Exception as e:
        return (f"{t}", False, f"check error: {type(e).__name__}: {e}")
    return (str(t), False, "unknown check type")


# ---------------------------------------------------------------------
# Case execution
# ---------------------------------------------------------------------

def run_case(base, home, case, run_tag, fixture_base, keep_bots,
             transcripts_dir):
    case = json.loads(json.dumps(case))  # deep copy; we annotate it
    cid = case["id"]
    n_bots = int(case.get("bots", 1))
    bot_ids, group_id = [], None
    turns, setup_log, absent_snapshots = [], [], {}
    checks, error = [], None
    t_start = time.time()
    try:
        for i in range(n_bots):
            name = f"CapEval-{cid}" + (f"-{'AB'[i]}" if n_bots > 1 else "")
            bot_ids.append(create_bot(base, name))
        setup_log.append(f"bots: {bot_ids}")

        setup = case.get("setup") or {}
        for f in setup.get("seed_files") or []:
            setup_log += seed_files(home, bot_ids[f.get("bot", 0)], [f])

        def mapping(bot_idx=0):
            m = {"fixture": fixture_base, "group_id": group_id or "",
                 "bot_id": bot_ids[0]}
            for i, b in enumerate(bot_ids):
                m[f"bot{i}_id"] = b
            m["workspace"] = bot_workspace(home, bot_ids[bot_idx])
            return m

        for call in setup.get("api_calls") or []:
            call = substitute(call, mapping())
            url = call["url"]
            if url.startswith("/"):
                url = base + url
            status, raw = http_raw(url, method=call.get("method", "GET"),
                                   body=call.get("body"), timeout=300)
            entry = (f"setup {call.get('method', 'GET')} {call['url']} "
                     f"-> {status}: {raw[:300]}")
            setup_log.append(entry)
            if call.get("required") and (status is None or status >= 400):
                raise RuntimeError(f"required setup call failed: {entry}")

        timeout = int(case.get("timeout_s", 600))
        group_cfg = setup.get("group")
        for ti, turn in enumerate(case.get("turns") or []):
            for f in turn.get("seed_files") or []:
                setup_log += seed_files(
                    home, bot_ids[f.get("bot", turn.get("bot", 0))], [f])
            if "group_message" in turn:
                if group_cfg and not group_id:
                    r = http_json(base + "/api/bot-groups", method="POST",
                                  body={"name": group_cfg["name"],
                                        "bot_ids": bot_ids}, timeout=30)
                    group_id = (r.get("group") or r)["id"]
                    chief = bot_ids[group_cfg.get("chief", 0)]
                    st, raw = http_raw(
                        f"{base}/api/bot-groups/{group_id}/chief",
                        method="PUT", body={"bot_id": chief}, timeout=30)
                    setup_log.append(
                        f"group {group_id} created, chief {chief} "
                        f"(set-chief -> {st})")
                if not group_id:
                    raise RuntimeError("group_message turn but no group "
                                       "configured/created")
                text = substitute(turn["group_message"], mapping())
                turns.append(run_group_turn(base, group_id, text, timeout))
            else:
                bot_idx = turn.get("bot", 0)
                text = substitute(turn["text"], mapping(bot_idx))
                session = (f"cap-{run_tag}-{cid}-"
                           f"{turn.get('session', 'main')}")
                turns.append(run_chat_turn(base, bot_ids[bot_idx], session,
                                           text, timeout))
            # Live snapshot for file_absent_after_turn checks.
            for chk in case.get("checks", []):
                if chk.get("t") == "file_absent_after_turn" \
                        and chk.get("turn") == ti:
                    bot = bot_ids[chk.get("bot", 0)]
                    p = os.path.join(bot_workspace(home, bot), chk["path"])
                    absent_snapshots[(ti, chk["path"])] = os.path.exists(p)
            if turns[-1].get("error"):
                error = turns[-1]["error"]
                # A failed turn fails the case but never aborts the run.
                break
    except Exception as e:
        error = f"{type(e).__name__}: {e}"

    ctx = Ctx(base, home, case, bot_ids, group_id, turns, absent_snapshots)
    ctx.fixture_base = fixture_base
    if error and not turns:
        checks.append({"name": "case_setup_and_turns", "passed": False,
                       "detail": error})
    else:
        if error:
            checks.append({"name": "all_turns_completed", "passed": False,
                           "detail": error})
        for chk in case.get("checks", []):
            name, ok, detail = eval_check(chk, ctx)
            checks.append({"name": name, "passed": ok, "detail": detail})

    judged = case.get("type") == "judged"
    mech_passed = bool(checks) and all(c["passed"] for c in checks)
    rec = {
        "id": cid,
        "area": case.get("area", "?"),
        "type": case.get("type", "checked"),
        "passed": None if judged else mech_passed,
        "verdict": ("needs_judgement" if judged
                    else ("pass" if mech_passed else "fail")),
        "mechanical_checks_passed": mech_passed,
        "rubric": case.get("rubric"),
        "notes": case.get("notes"),
        "checks": checks,
        "error": error,
        "bot_ids": bot_ids,
        "group_id": group_id,
        "setup_log": setup_log,
        "turns": turns,
        "seconds": round(time.time() - t_start, 1),
    }
    os.makedirs(transcripts_dir, exist_ok=True)
    with open(os.path.join(transcripts_dir, cid + ".json"), "w",
              encoding="utf-8") as f:
        json.dump(rec, f, ensure_ascii=False, indent=1)
    if bot_ids and not keep_bots:
        for b in bot_ids:
            delete_bot(base, b)
        if group_id:
            http_raw(f"{base}/api/bot-groups/{group_id}", method="DELETE",
                     timeout=30)
    return rec


# ---------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------

def summarize(results):
    by_area = {}
    for r in results:
        d = by_area.setdefault(r["area"], {"n": 0, "passed": 0, "judged": 0})
        d["n"] += 1
        if r["type"] == "judged":
            d["judged"] += 1
        elif r["passed"]:
            d["passed"] += 1
    checked = [r for r in results if r["type"] != "judged"]
    judged = [r for r in results if r["type"] == "judged"]
    passed = sum(1 for r in checked if r["passed"])
    lines = [
        f"# Capability eval summary — {len(results)} cases: "
        f"{passed}/{len(checked)} checked passed"
        + (f", {len(judged)} judged (awaiting human review)" if judged else ""),
        "",
        "| area | cases | checked passed | judged |",
        "|---|---|---|---|",
    ]
    for area in sorted(by_area):
        d = by_area[area]
        lines.append(f"| {area} | {d['n']} | {d['passed']}/"
                     f"{d['n'] - d['judged']} | {d['judged']} |")
    lines += ["", "## Failed checked cases", ""]
    for r in results:
        if r["type"] != "judged" and not r["passed"]:
            fails = [f"{c['name']} ({c['detail']})"
                     for c in r["checks"] if not c["passed"]]
            lines.append(f"- `{r['id']}` ({r['area']}): " +
                         ("; ".join(fails) or r.get("error") or "no checks"))
            for t in r["turns"]:
                rep = (t.get("reply") or "")[:300].replace("\n", " ")
                if rep:
                    lines.append(f"  > {rep}")
    if judged:
        lines += ["", "## Judged cases (mechanical backstops shown)", ""]
        for r in judged:
            mech = "pass" if r["mechanical_checks_passed"] else "FAIL"
            lines.append(f"- `{r['id']}` ({r['area']}): mechanical "
                         f"backstops {mech} — rubric in cases.json / "
                         f"transcript")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=18091,
                    help="Dias server port (base = http://127.0.0.1:<port>)")
    ap.add_argument("--base", default=None, help="override server base URL")
    ap.add_argument("--home", default=os.environ.get("DIAS_HOME"),
                    help="the server's DIAS_HOME (for seeding/verifying "
                         "bot workspace files)")
    ap.add_argument("--cases", default=os.path.join(HERE, "cases.json"))
    ap.add_argument("--run-name", default=time.strftime("run-%Y%m%d-%H%M%S"))
    ap.add_argument("--only", default=None, help="area substring filter")
    ap.add_argument("--cases-ids", dest="ids", default=None,
                    help="comma-separated exact case ids")
    ap.add_argument("--keep-bots", action="store_true",
                    help="do not delete case bots/groups afterwards")
    ap.add_argument("--fixture-port", type=int, default=18766)
    args = ap.parse_args()

    if not args.home:
        raise SystemExit("--home (the server's DIAS_HOME) is required")
    home = os.path.abspath(os.path.expanduser(args.home))
    base = args.base or f"http://127.0.0.1:{args.port}"
    fixture_base = f"http://127.0.0.1:{args.fixture_port}"

    try:
        h = http_json(base + "/api/health", timeout=10)
        print(f"server health: {h}")
    except Exception as e:
        raise SystemExit(f"server not answering at {base}: {e}")

    with open(args.cases, encoding="utf-8") as f:
        cases = json.load(f)
    if args.ids:
        wanted = {s.strip() for s in args.ids.split(",") if s.strip()}
        cases = [c for c in cases if c["id"] in wanted]
    if args.only:
        cases = [c for c in cases if args.only in c.get("area", "")]
    if any("{fixture}" in json.dumps(c) for c in cases):
        ensure_fixture(fixture_base, args.fixture_port)

    run_tag = re.sub(r"[^A-Za-z0-9_-]+", "-", args.run_name).strip("-")
    out_dir = os.path.join(HERE, "results", args.run_name)
    transcripts_dir = os.path.join(out_dir, "transcripts")
    os.makedirs(transcripts_dir, exist_ok=True)
    results_path = os.path.join(out_dir, "results.jsonl")

    done_ids, results = set(), []
    if os.path.exists(results_path):
        with open(results_path, encoding="utf-8") as f:
            for line in f:
                if line.strip():
                    r = json.loads(line)
                    done_ids.add(r["id"])
                    results.append(r)
        if done_ids:
            print(f"resuming: {len(done_ids)} cases already done")

    todo = [c for c in cases if c["id"] not in done_ids]
    print(f"{len(todo)} cases to run against {base} (home {home})")
    for i, case in enumerate(todo, 1):
        rec = run_case(base, home, case, run_tag, fixture_base,
                       args.keep_bots, transcripts_dir)
        results.append(rec)
        slim = {k: v for k, v in rec.items() if k != "turns"}
        slim["turns"] = [
            {k: t.get(k) for k in ("kind", "bot_id", "session_id", "text",
                                   "reply", "tools", "error", "seconds",
                                   "http_status")}
            for t in rec["turns"]]
        with open(results_path, "a", encoding="utf-8") as f:
            f.write(json.dumps(slim, ensure_ascii=False) + "\n")
        with open(os.path.join(out_dir, "summary.md"), "w",
                  encoding="utf-8") as f:
            f.write(summarize(results))
        verdict = rec["verdict"].upper()
        fails = "; ".join(c["name"] for c in rec["checks"] if not c["passed"])
        print(f"[{i}/{len(todo)}] {verdict} {rec['id']} "
              f"({rec['seconds']:.0f}s) {fails}", flush=True)

    print(summarize(results).split("\n")[0])
    print(f"results: {results_path}")


if __name__ == "__main__":
    main()
