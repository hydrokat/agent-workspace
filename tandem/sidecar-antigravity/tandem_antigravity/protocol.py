"""The lines tandem and this sidecar exchange, one JSON object each.

The first line is the run request. It has the same shape as the one for
`tandem/sidecar`, less the fields only Claude Code needs, plus `api_key` and
`state_dir`. Unknown fields are refused, so a change on one side is noticed.
"""

import json
import os
import re
from dataclasses import dataclass, field

PROTOCOL_VERSION = 1
MAX_LINE_BYTES = 1024 * 1024
MAX_WRITE_ROOTS = 64
MAX_PATH_LENGTH = 4096
MAX_REPLY_MESSAGE = 2000
MAX_TURNS = 500

ROLES = ("planner", "coder", "reviewer", "integrator", "hotfixer")

_RUN_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
_MODEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,99}")
_SESSION_ID = re.compile(r"[A-Za-z0-9-]{32,128}")
# Only characters JSON writes unchanged, so the key can be found in any output line.
_API_KEY = re.compile(r"[A-Za-z0-9._~+=-]{16,512}")
_CONTROL_CHARS = re.compile(r"[\x00-\x1f\x7f]")

_REQUEST_KEYS = {
    "protocol",
    "run_id",
    "role",
    "prompt",
    "cwd",
    "model",
    "max_turns",
    "write_roots",
    "output_schema",
    "resume",
    "state_dir",
    "api_key",
}


class RequestError(Exception):
    """A line from the host that is refused. Its text never holds a field's value."""


@dataclass(frozen=True)
class RunRequest:
    run_id: str
    role: str
    prompt: str
    cwd: str
    model: str
    max_turns: int
    write_roots: list[str]
    output_schema: dict | None
    resume: str | None
    state_dir: str
    api_key: str = field(repr=False)


def _parse_object(line, what):
    if len(line.encode("utf-8", "replace")) > MAX_LINE_BYTES:
        raise RequestError(f"{what} is larger than 1 MiB")
    try:
        value = json.loads(line)
    except (ValueError, RecursionError):
        raise RequestError(f"{what} is not JSON") from None
    if not isinstance(value, dict):
        raise RequestError(f"{what} must be a JSON object")
    return value


def _only_keys(value, allowed):
    for key in value:
        if key not in allowed:
            raise RequestError(f"unknown field {json.dumps(key[:64])}")


def _text(value, key, pattern=None):
    text = value.get(key)
    if not isinstance(text, str) or not text or (pattern and not pattern.fullmatch(text)):
        raise RequestError(f"{key} is missing or not valid")
    return text


def _absolute_path(path, key):
    if (
        not isinstance(path, str)
        or not path.startswith("/")
        or len(path) > MAX_PATH_LENGTH
        or _CONTROL_CHARS.search(path)
    ):
        raise RequestError(f"{key} must be an absolute path")
    return path


def _inside(path, root):
    path, root = os.path.realpath(path), os.path.realpath(root)
    return os.path.commonpath([path, root]) == root


def parse_run_request(line):
    value = _parse_object(line, "the run request")
    _only_keys(value, _REQUEST_KEYS)
    protocol = value.get("protocol")
    if type(protocol) is not int or protocol != PROTOCOL_VERSION:
        raise RequestError("unsupported protocol")
    if value.get("role") not in ROLES:
        raise RequestError("no policy for role")
    max_turns = value.get("max_turns")
    if type(max_turns) is not int or not 1 <= max_turns <= MAX_TURNS:
        raise RequestError(f"max_turns must be a whole number from 1 to {MAX_TURNS}")
    roots = value.get("write_roots")
    if not isinstance(roots, list) or len(roots) > MAX_WRITE_ROOTS:
        raise RequestError(f"write_roots must be a list of at most {MAX_WRITE_ROOTS} absolute paths")
    roots = [_absolute_path(root, "write_roots") for root in roots]
    schema = value.get("output_schema")
    if schema is not None and not isinstance(schema, dict):
        raise RequestError("output_schema must be a JSON object")
    resume = value.get("resume")
    if resume is not None and (not isinstance(resume, str) or not _SESSION_ID.fullmatch(resume)):
        raise RequestError("resume is not a session id")
    cwd = _absolute_path(value.get("cwd"), "cwd")
    state_dir = _absolute_path(value.get("state_dir"), "state_dir")
    if any(_inside(state_dir, root) for root in (cwd, *roots)):
        raise RequestError("state_dir must be outside the folders the agent works in")
    return RunRequest(
        run_id=_text(value, "run_id", _RUN_ID),
        role=value["role"],
        prompt=_text(value, "prompt"),
        cwd=cwd,
        model=_text(value, "model", _MODEL),
        max_turns=max_turns,
        write_roots=roots,
        output_schema=schema,
        resume=resume,
        state_dir=state_dir,
        api_key=_text(value, "api_key", _API_KEY),
    )


def parse_control_line(line):
    value = _parse_object(line, "the control line")
    kind = value.get("type")
    if kind in ("interrupt", "close"):
        _only_keys(value, {"type"})
    elif kind == "permission_reply":
        _only_keys(value, {"type", "request_id", "behavior", "message"})
        _text(value, "request_id")
        if value.get("behavior") not in ("allow", "deny"):
            raise RequestError("behavior must be allow or deny")
        message = value.get("message", "")
        if not isinstance(message, str) or len(message) > MAX_REPLY_MESSAGE:
            raise RequestError(f"message must be text of at most {MAX_REPLY_MESSAGE} characters")
    elif kind == "user_message":
        _only_keys(value, {"type", "text"})
        _text(value, "text")
    else:
        raise RequestError("unknown control line")
    return value
