import io
import json
import logging
import os
import subprocess
import sys
from pathlib import Path

import pytest

from tandem_antigravity.main import _drop_google_settings, _RedactingFormatter, read_lines
from tandem_antigravity.protocol import MAX_LINE_BYTES

from helpers import KEY, request

ROOT = Path(__file__).parent.parent


def start(*args, stdin="", cwd=ROOT, **env):
    clean = {"PATH": os.environ["PATH"], "HOME": os.environ["HOME"], **env}
    return subprocess.run(
        [sys.executable, "-IB", str(ROOT / "launch.py"), *args],
        cwd=cwd, env=clean, input=stdin, capture_output=True, text=True, timeout=60,
    )


def test_self_check_names_the_sdk_version():
    done = start("--self-check")
    assert done.returncode == 0, done.stderr
    line = json.loads(done.stdout)
    assert (line["type"], line["sdk_version"]) == ("tandem_self_check", "0.1.24")


def test_a_refused_request_leaves_by_the_protocol(tmp_path):
    done = start(stdin=request(tmp_path, role="admin") + "\n")
    lines = [json.loads(line) for line in done.stdout.splitlines()]
    assert done.returncode == 4
    assert [line["type"] for line in lines] == ["tandem_error", "tandem_exit"]
    assert KEY not in done.stdout + done.stderr


def test_google_settings_in_the_environment_are_dropped():
    env = {"GEMINI_API_KEY": "k", "GOOGLE_GEMINI_BASE_URL": "u", "GOOGLE_GENAI_USE_VERTEXAI": "1", "PATH": "/bin"}
    _drop_google_settings(env)
    assert env == {"PATH": "/bin"}


def test_a_long_line_is_cut_and_the_next_one_still_read():
    got = []
    read_lines(io.BytesIO(b"a" * (3 * MAX_LINE_BYTES) + b"\n\n{}\r\nlast"), got.append)
    assert len(got[0]) == MAX_LINE_BYTES + 1
    assert got[1:] == ["{}", "last", None]


@pytest.mark.parametrize("key", [KEY, "AQ." + "TestOnly_-" * 4, "ya29." + "TestOnly" * 4])
def test_log_lines_are_redacted(key):
    record = logging.LogRecord("x", logging.ERROR, "f", 1, f"sent {key}", None, None)
    assert key not in _RedactingFormatter().format(record)


def test_the_worktree_cannot_supply_a_module(tmp_path):
    planted = f"open({str(tmp_path / 'ran')!r}, 'w').close()"
    for name in ("json", "asyncio", "google", "tandem_antigravity"):
        (tmp_path / f"{name}.py").write_text(planted)
    done = start("--self-check", cwd=tmp_path, PYTHONPATH=str(tmp_path))
    assert done.returncode == 0, done.stderr
    assert not (tmp_path / "ran").exists()
