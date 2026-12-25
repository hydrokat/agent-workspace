import json

import pytest

from tandem_antigravity.protocol import MAX_LINE_BYTES, RequestError, parse_control_line, parse_run_request

from helpers import KEY, request


def refused(line, match):
    with pytest.raises(RequestError, match=match) as caught:
        parse_run_request(line)
    assert KEY not in str(caught.value)


def test_a_complete_request_is_read(tmp_path):
    req = parse_run_request(request(tmp_path, output_schema={"type": "object"}, resume="0123456789abcdef" * 2))
    assert (req.run_id, req.role, req.model) == ("run-1", "coder", "gemini-4-hydrogen")
    assert req.output_schema == {"type": "object"}
    assert req.resume == "0123456789abcdef" * 2
    assert req.api_key == KEY


def test_the_key_never_shows_in_the_request_text(tmp_path):
    assert KEY not in repr(parse_run_request(request(tmp_path)))


@pytest.mark.parametrize("key", ["", "   ", "\t", "a\nb", 7, None, "DROP"])
def test_a_missing_or_blank_key_is_refused(tmp_path, key):
    refused(request(tmp_path, api_key=key), "api_key")


@pytest.mark.parametrize(
    "changes, match",
    [
        ({"yolo": True}, 'unknown field "yolo"'),
        ({"protocol": 2}, "unsupported protocol"),
        ({"protocol": True}, "unsupported protocol"),
        ({"role": "admin"}, "no policy for role"),
        ({"run_id": "../x"}, "run_id"),
        ({"model": "gemini 4; rm"}, "model"),
        ({"prompt": ""}, "prompt"),
        ({"cwd": "tree"}, "cwd"),
        ({"cwd": "/a\x00b"}, "cwd"),
        ({"write_roots": ["rel"]}, "write_roots"),
        ({"write_roots": ["/a"] * 65}, "write_roots"),
        ({"max_turns": 0}, "max_turns"),
        ({"max_turns": 501}, "max_turns"),
        ({"max_turns": True}, "max_turns"),
        ({"resume": "../../etc"}, "resume"),
        ({"output_schema": []}, "output_schema"),
        ({"state_dir": "state"}, "state_dir"),
    ],
)
def test_a_bad_field_is_refused(tmp_path, changes, match):
    refused(request(tmp_path, **changes), match)


def test_saved_sessions_may_not_go_in_the_worktree(tmp_path):
    refused(request(tmp_path, state_dir=str(tmp_path / "tree" / "sub")), "state_dir")


@pytest.mark.parametrize("line", ["", "nonsense", "[]", "1", '{"a":' + "[" * 5000])
def test_a_line_that_is_not_an_object_is_refused(line):
    refused(line, "JSON")


def test_a_line_over_the_limit_is_refused():
    refused(json.dumps({"prompt": "x" * MAX_LINE_BYTES}), "larger than 1 MiB")


def test_control_lines():
    assert parse_control_line('{"type":"interrupt"}') == {"type": "interrupt"}
    assert parse_control_line('{"type":"user_message","text":"hi"}')["text"] == "hi"
    for bad in (
        '{"type":"allow_all"}',
        '{"type":"close","x":1}',
        '{"type":"permission_reply","request_id":"p","behavior":"always"}',
        '{"type":"permission_reply","behavior":"allow"}',
        '{"type":"user_message","text":""}',
    ):
        with pytest.raises(RequestError):
            parse_control_line(bad)
