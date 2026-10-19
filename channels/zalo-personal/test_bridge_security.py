# -*- coding: utf-8 -*-
"""Security tests for bridge.py: `_safe_path` symlink escape + `instance_id`.

Run:  python3 test_bridge_security.py
"""
import os
import re
import sys
import tempfile

# BOOM_HOME must be set before importing bridge (it is read at import time).
TMP = tempfile.mkdtemp(prefix="boom_bridge_sec_")
HOME = os.path.join(TMP, "home")
OUTSIDE = os.path.join(TMP, "outside")
os.makedirs(HOME)
os.makedirs(OUTSIDE)
os.environ["BOOM_HOME"] = HOME

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bridge  # noqa: E402

FAILURES = []


def check(name, cond, detail=""):
    print(("PASS " if cond else "FAIL ") + name + (f" ({detail})" if detail and not cond else ""))
    if not cond:
        FAILURES.append(name)


def main():
    # A normal file inside $BOOM_HOME is accepted.
    good = os.path.join(HOME, "doc.pdf")
    with open(good, "w") as f:
        f.write("x")
    got = bridge._safe_path("doc.pdf", bridge.ALLOWED_FILE_EXT)
    check("regular file inside BOOM_HOME accepted",
          got == os.path.realpath(good), f"got={got}")

    # A symlink inside $BOOM_HOME pointing at a file OUTSIDE must be rejected.
    secret = os.path.join(OUTSIDE, "secret.txt")
    with open(secret, "w") as f:
        f.write("top-secret")
    os.symlink(secret, os.path.join(HOME, "evil.pdf"))
    check("symlink to outside file rejected",
          bridge._safe_path("evil.pdf", {".pdf"}) is None)

    # A symlink inside $BOOM_HOME pointing at a directory OUTSIDE must be rejected.
    os.symlink(OUTSIDE, os.path.join(HOME, "evildir"))
    check("symlink to outside dir rejected",
          bridge._safe_path("evildir/secret.txt", {".txt"}) is None)

    # A symlink that stays inside $BOOM_HOME still works.
    os.symlink(good, os.path.join(HOME, "alias.pdf"))
    check("symlink staying inside BOOM_HOME accepted",
          bridge._safe_path("alias.pdf", {".pdf"}) == os.path.realpath(good))

    # Classic traversal still rejected (regression).
    check("'..' traversal rejected",
          bridge._safe_path("../outside/secret.txt", {".txt"}) is None)
    check("absolute path rejected",
          bridge._safe_path(secret, {".txt"}) is None)

    # instance_id: present in /status payload, 128-bit hex, matches module const.
    payload = bridge._status_payload()
    iid = payload.get("instance_id")
    check("/status payload carries instance_id", iid == bridge.INSTANCE_ID)
    check("instance_id is 128-bit hex",
          isinstance(iid, str) and re.fullmatch(r"[0-9a-f]{32}", iid) is not None,
          f"got={iid!r}")
    check("INSTANCE_ID_PATH lives directly under BOOM_HOME",
          os.path.dirname(bridge.INSTANCE_ID_PATH) == os.path.realpath(HOME) or
          os.path.dirname(bridge.INSTANCE_ID_PATH) == HOME)

    print()
    if FAILURES:
        print(f"{len(FAILURES)} FAILURES: {FAILURES}")
        sys.exit(1)
    print("all bridge security tests passed")


if __name__ == "__main__":
    main()
