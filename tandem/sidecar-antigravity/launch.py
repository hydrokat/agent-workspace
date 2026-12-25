"""Starts the sidecar with `python -IB launch.py`.

`-I` keeps the current folder, which is the agent's worktree, off the import path, so
a file in the repository cannot stand in for a module.
"""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from tandem_antigravity.main import start  # noqa: E402

if __name__ == "__main__":
    start()
