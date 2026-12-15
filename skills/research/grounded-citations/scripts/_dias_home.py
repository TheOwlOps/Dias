"""Resolve DIAS_HOME for standalone skill scripts.

Skill scripts may run outside the Dias process (system Python, nix env,
CI) where ``dias_constants`` is not importable.  This module provides the
same ``get_dias_home()`` contract without requiring it on ``sys.path``.

When ``dias_constants`` IS available it is used directly so profile
resolution and any future enhancements are picked up automatically.
"""

from __future__ import annotations

import os
from pathlib import Path

try:
    from dias_constants import get_dias_home
except (ModuleNotFoundError, ImportError):

    def get_dias_home() -> Path:
        """Return the Dias home directory (default: ``~/.dias``)."""
        val = os.environ.get("DIAS_HOME", "").strip()
        return Path(val) if val else Path.home() / ".dias"
