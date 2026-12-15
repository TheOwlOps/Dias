"""Resolve DIAS_HOME for standalone skill scripts.

Skill scripts may run outside the Dias process (e.g. system Python,
nix env, CI) where ``dias_constants`` is not importable.  This module
provides the same ``get_dias_home()`` and ``display_dias_home()``
contracts as ``dias_constants`` without requiring it on ``sys.path``.

When ``dias_constants`` IS available it is used directly so that any
future enhancements (profile resolution, Docker detection, etc.) are
picked up automatically.  The fallback path replicates the core logic
from ``dias_constants.py`` using only the stdlib.

All scripts under ``google-workspace/scripts/`` should import from here
instead of duplicating the ``DIAS_HOME = Path(os.getenv(...))`` pattern.
"""

from __future__ import annotations

import os
from pathlib import Path

try:
    from dias_constants import display_dias_home
    from dias_constants import get_dias_home
except (ModuleNotFoundError, ImportError):

    def get_dias_home() -> Path:
        """Return the Dias home directory (default: ~/.dias).

        Mirrors ``dias_constants.get_dias_home()``."""
        val = os.environ.get("DIAS_HOME", "").strip()
        return Path(val) if val else Path.home() / ".dias"

    def display_dias_home() -> str:
        """Return a user-friendly ``~/``-shortened display string.

        Mirrors ``dias_constants.display_dias_home()``."""
        home = get_dias_home()
        try:
            return "~/" + home.relative_to(Path.home()).as_posix()
        except ValueError:
            return str(home)
