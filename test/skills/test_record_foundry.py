"""The Foundry recording tool: what it refuses, and how it shortens waits."""
import importlib.util
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "docs/recordings/record_foundry.py"
spec = importlib.util.spec_from_file_location("record_foundry", SCRIPT)
rec = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rec)

ORIGIN = "git@github.com:someone/sandbox.git"


@pytest.mark.parametrize("marker", rec.AGENT_MARKERS)
def test_refuses_a_terminal_marked_as_an_agents(marker):
    assert marker in rec.refusal({marker: "worker"}, ORIGIN, ORIGIN)


def test_refuses_any_other_repository():
    assert "origin" in rec.refusal({}, "git@github.com:someone/production.git", ORIGIN)
    assert "origin" in rec.refusal({}, "", ORIGIN)
    assert rec.refusal({}, ORIGIN, ORIGIN) is None


@pytest.mark.parametrize("text", ["/merge #1", "/force-merge 1", "  /MERGE #1", "/settings", "/hotfix x"])
def test_never_types_a_command_that_merges_or_changes_settings(text, tmp_path):
    take = rec.Take(tmp_path, tmp_path / "x.cast", 1)
    take.tmux = lambda *args: pytest.fail("a key was sent")
    with pytest.raises(rec.Stopped):
        take.type(text)


def test_waits_are_squeezed_and_the_rest_keeps_its_pace():
    events = [[1.0, "o", "a"], [10.0, "o", "b"], [60.0, "o", "c"], [110.0, "o", "d"], [112.0, "o", "e"]]
    times = [at for at, _, _ in rec.speed_up(events, [(10.0, 110.0)], 5.0)]
    assert times == [1.0, 10.0, 12.5, 15.0, 17.0]


def test_a_short_wait_is_left_alone():
    events = [[1.0, "o", "a"], [4.0, "o", "b"]]
    assert rec.speed_up(events, [(1.0, 4.0)], 5.0) == events


@pytest.mark.parametrize("text, kind", [
    ("/Users/someone/project", "home folder"),
    ("mail me@example.com now", "email"),
    ("key sk-ant-api03-abc", "key"),
    ("key AQ." + "x" * 40, "key"),
    ("key AIza" + "x" * 35, "key"),
    ("\x1b[32m/Us\x1b[0mers/someone", "home folder"),
])
def test_private_text_is_found_through_colour_codes(text, kind):
    assert kind in rec.private_text(text)


def test_ordinary_text_is_not_private():
    assert rec.private_text("\x1b[1m@P1\x1b[0m assessing I#1, 1 to merge") == []
