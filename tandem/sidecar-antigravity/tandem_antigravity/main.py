"""The sidecar on stdin and stdout, started by `launch.py`."""

import asyncio
import json
import logging
import os
import signal
import sys
import threading
from importlib.metadata import version

from .protocol import MAX_LINE_BYTES
from .redact import redact
from .run import FAILED, Deps, run


def _drop_google_settings(environ):
    """The SDK reads keys, servers and Vertex AI switches from these. Only the request counts."""
    for name in list(environ):
        if name.startswith(("GEMINI_", "GOOGLE_", "ANTIGRAVITY_")):
            del environ[name]


class _RedactingFormatter(logging.Formatter):
    def format(self, record):
        return redact(super().format(record))


def read_lines(stream, put):
    """Passes on each line, holding at most one byte more than the limit, so a longer one is refused."""
    while chunk := stream.readline(MAX_LINE_BYTES + 1):
        line = chunk
        while not chunk.endswith(b"\n") and (chunk := stream.readline(MAX_LINE_BYTES + 1)):
            pass
        text = line.decode("utf-8", "replace").rstrip("\r\n")
        if text:
            put(text)
    put(None)


def _write(line):
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


async def _main():
    from google.antigravity import Agent

    loop = asyncio.get_running_loop()
    lines = asyncio.Queue()

    def put(line):
        loop.call_soon_threadsafe(lines.put_nowait, line)

    threading.Thread(target=read_lines, args=(sys.stdin.buffer, put), daemon=True).start()

    def on_stop(handler):
        for number in (signal.SIGTERM, signal.SIGINT):
            loop.add_signal_handler(number, handler)

    return await run(
        Deps(
            open_agent=Agent,
            next_line=lines.get,
            write=_write,
            sdk_version=version("google-antigravity"),
            on_stop=on_stop,
        )
    )


def self_check():
    """What `tandem agent-setup --antigravity` asks for: the locked packages load."""
    from google.antigravity import Agent  # noqa: F401

    return json.dumps(
        {
            "type": "tandem_self_check",
            "sdk_version": version("google-antigravity"),
            "python_version": ".".join(map(str, sys.version_info[:3])),
        }
    )


def main():
    handler = logging.StreamHandler(sys.stderr)
    handler.setFormatter(_RedactingFormatter())
    logging.basicConfig(level=logging.WARNING, handlers=[handler])
    _drop_google_settings(os.environ)
    if "--self-check" in sys.argv[1:]:
        _write(self_check())
        return 0
    try:
        return asyncio.run(_main())
    except Exception as error:  # pylint: disable=broad-exception-caught
        _write(json.dumps({"type": "tandem_error", "code": "internal", "message": redact(type(error).__name__)}))
        _write(json.dumps({"type": "tandem_exit", "run_id": None, "code": FAILED, "reason": "failed"}))
        return FAILED


def start():
    code = main()
    sys.stdout.flush()
    # The thread that reads stdin may still be waiting for a line.
    os._exit(code)
