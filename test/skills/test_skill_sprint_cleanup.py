import datetime
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

SKILLS = Path(__file__).resolve().parents[2] / "templates/skills"
SPRINTS = SKILLS / "pm-new-sprint/scripts/sprints.py"
SPECS = SKILLS / "spec-planner/scripts/specs.py"
COORD = SKILLS / "agent-coordination/scripts/coord.py"
LOG = "sprints/cleanup-log.md"


class Workspace:
    def __init__(self, base: Path) -> None:
        self.root = base / "ws"
        self.coordination = base / "coordination"
        (self.root / "specs").mkdir(parents=True)
        (self.root / "sprints").mkdir()
        self.git("init", "-q")

    def git(self, *args: str) -> str:
        identity = ("-c", "user.email=t@example.com", "-c", "user.name=T", "-c", "commit.gpgsign=false")
        proc = subprocess.run(["git", *identity, *args], cwd=self.root, check=True, capture_output=True, text=True)
        return proc.stdout.strip()

    def commit(self) -> str:
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", "state")
        return self.git("rev-parse", "HEAD")

    def script(self, script: Path, *args: str) -> subprocess.CompletedProcess[str]:
        root = () if script == COORD else ("--root", str(self.root))
        env = {**os.environ, "TANDEM_COORD_DIR": str(self.coordination), "TANDEM_SESSION_ID": "s-test"}
        return subprocess.run(
            [sys.executable, str(script), *root, *args], cwd=self.root, capture_output=True, text=True, env=env,
        )

    def phase(self, name: str, *statuses: str, depends: str = "None") -> None:
        folder = self.root / "specs" / name
        folder.mkdir()
        (folder / "impl.md").write_text(f"# Implementation Plan: Title of {name}\n", encoding="utf-8")
        for number, status in enumerate(statuses or ("Done",), start=1):
            box = "[x]" if status == "Done" else "[ ]"
            (folder / f"t-{number:03d}.md").write_text(
                f"# t-{number:03d}: Work\n\n## Depends On\n- {depends}\n\n## Status\n- {box} {status}\n", encoding="utf-8",
            )

    def sprint(self, name: str, *phases: str, closed_days_ago: float | None, status: str | None = None, title: str = "Demo") -> None:
        folder = self.root / "sprints" / name
        folder.mkdir()
        log = "- 2026-01-01 08:00:00: Sprint created with status open\n"
        if closed_days_ago is not None:
            when = datetime.datetime.now() - datetime.timedelta(days=closed_days_ago)
            log += f"- {when:%Y-%m-%d %H:%M:%S}: Closed sprint - all deliverables complete\n"
        rows = "".join(
            f"| {cell} | T | Must Have | 1 | 1 | 1 | 1d | 1.00 | [x](x) | {tasks} |\n"
            for cell, _, tasks in (p.partition(":") for p in phases)
        )
        state = status or ("open" if closed_days_ago is None else "closed")
        (folder / "sprint.md").write_text(
            f"# Sprint {name[:5]}: {title}\n\n## Metadata\n- **Status**: {state}\n- **End Date**: 2099-01-01\n\n"
            "## Prioritized Scope (MoSCoW & RICE)\n\n"
            "| Phase | Title | MoSCoW | Reach | Impact | Confidence | Effort | RICE Score | Spec Link | Tasks |\n"
            f"|---|---|---|---|---|---|---|---|---|---|\n{rows}\n## Lock & Audit Log\n{log}",
            encoding="utf-8",
        )

    def dry_run(self, older_than: str = "1m") -> dict[str, Any]:
        proc = self.script(SPRINTS, "cleanup", "--older-than", older_than)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        data: dict[str, Any] = json.loads(proc.stdout)
        return data

    def apply(self, older_than: str = "1m") -> dict[str, Any]:
        plan = self.dry_run(older_than)["plan"]
        proc = self.script(SPRINTS, "cleanup", "--older-than", older_than, "--apply", "--plan", plan)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        data: dict[str, Any] = json.loads(proc.stdout)
        return data

    def exists(self, name: str) -> bool:
        return (self.root / ("sprints" if name.startswith("s-") else "specs") / name).exists()

    def files(self) -> dict[str, bytes]:
        return {
            str(p.relative_to(self.root)): p.read_bytes()
            for p in sorted(self.root.rglob("*")) if p.is_file() and ".git" not in p.relative_to(self.root).parts
        }


@pytest.fixture
def ws(tmp_path: Path) -> Workspace:
    return Workspace(tmp_path)


def sprints_of(plan: dict[str, Any]) -> list[str]:
    return [s["sprint"] for s in plan["delete"]["sprints"]]


def phases_of(plan: dict[str, Any]) -> list[str]:
    return [p["phase"] for p in plan["delete"]["phases"]]


def reasons_for(plan: dict[str, Any], sprint: str) -> str:
    return " | ".join(next(k["reasons"] for k in plan["keep"] if k["sprint"] == sprint))


def assert_kept(ws: Workspace, sprint: str, reason: str) -> None:
    plan = ws.dry_run()
    assert sprint not in sprints_of(plan)
    assert reason in reasons_for(plan, sprint)


@pytest.mark.parametrize("older_than,days", [("1w", 7), ("1m", 30), ("3m", 90), ("1y", 365), ("10d", 10)])
def test_range_counts_from_the_close_time_not_the_end_date(ws: Workspace, older_than: str, days: int) -> None:
    ws.phase("p-001-old")
    ws.phase("p-002-new")
    ws.sprint("s-001-old", "p-001-old", closed_days_ago=days + 0.1)
    ws.sprint("s-002-new", "p-002-new", closed_days_ago=days - 0.1)
    ws.commit()
    plan = ws.dry_run(older_than)
    assert (sprints_of(plan), phases_of(plan)) == (["s-001-old"], ["p-001-old"])
    assert plan["not_in_range"] == ["s-002-new"]


@pytest.mark.parametrize("older_than", ["0d", "-1w", "1x", "9999y", "11y", "", "1", "m", "1 m", "1.5m", "1m;ls"])
def test_unusable_ranges_are_rejected(ws: Workspace, older_than: str) -> None:
    ws.commit()
    assert ws.script(SPRINTS, "cleanup", f"--older-than={older_than}").returncode == 2


def test_the_range_is_required(ws: Workspace) -> None:
    assert ws.script(SPRINTS, "cleanup").returncode == 2


def test_a_dry_run_changes_nothing(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    before = ws.files()
    assert ws.dry_run()["mode"] == "dry-run"
    assert ws.files() == before


def test_apply_deletes_logs_and_can_be_restored(ws: Workspace) -> None:
    ws.phase("p-001-a", "Done", "Done")
    ws.phase("p-002-keep")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.sprint("s-002-keep", "p-002-keep", closed_days_ago=1)
    head = ws.commit()
    before = ws.files()
    res = ws.apply()
    assert res["mode"] == "apply"
    assert res["deleted"] == {"sprints": ["s-001-a"], "phases": ["p-001-a"]}
    assert res["commit"] == head
    assert not ws.exists("s-001-a") and not ws.exists("p-001-a")
    assert ws.exists("s-002-keep") and ws.exists("p-002-keep")
    log = (ws.root / LOG).read_text(encoding="utf-8")
    assert log.count(head) == 2 and "| phase | p-001-a |" in log and "| sprint | s-001-a |" in log
    assert not [p for p in ws.root.rglob(".cleanup-*")]
    ws.git("checkout", head, "--", "specs/p-001-a", "sprints/s-001-a")
    after = ws.files()
    after.pop(LOG)
    assert after == before


@pytest.mark.parametrize("status", ["open", "locked", "planned"])
def test_sprints_that_are_not_closed_are_never_candidates(ws: Workspace, status: str) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40, status=status)
    ws.commit()
    plan = ws.dry_run()
    assert sprints_of(plan) == [] and plan["not_closed"] == ["s-001-a"]


@pytest.mark.parametrize("statuses", [("Done", "Pending"), ("In Progress",), ("Blocked",), ("Done", "In Review")])
def test_unfinished_specs_keep_their_sprint(ws: Workspace, statuses: tuple[str, ...]) -> None:
    ws.phase("p-001-a", *statuses)
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    assert_kept(ws, "s-001-a", "p-001-a is not complete")


def test_a_finished_subset_of_an_unfinished_spec_is_kept(ws: Workspace) -> None:
    ws.phase("p-001-a", "Done", "Pending")
    ws.sprint("s-001-a", "p-001-a:t-001", closed_days_ago=40)
    ws.commit()
    assert_kept(ws, "s-001-a", "p-001-a is not complete")


def test_a_spec_without_tasks_is_not_complete(ws: Workspace) -> None:
    ws.phase("p-001-a")
    (ws.root / "specs/p-001-a/t-001.md").unlink()
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    assert_kept(ws, "s-001-a", "p-001-a is not complete")


@pytest.mark.parametrize("days,reason", [(None, "no recorded close time"), (-3, "in the future")])
def test_an_unusable_close_time_keeps_the_sprint(ws: Workspace, days: float | None, reason: str) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=days, status="closed")
    ws.commit()
    assert_kept(ws, "s-001-a", reason)


def test_a_missing_spec_keeps_the_sprint(ws: Workspace) -> None:
    ws.sprint("s-001-a", "p-001-gone", closed_days_ago=40)
    ws.commit()
    assert_kept(ws, "s-001-a", "p-001-gone cannot be found")


def test_a_shared_spec_is_deleted_only_with_all_its_sprints(ws: Workspace) -> None:
    ws.phase("p-001-shared")
    ws.sprint("s-001-a", "p-001-shared:t-001", closed_days_ago=40)
    ws.sprint("s-002-b", "p-001-shared:t-001", closed_days_ago=2)
    ws.commit()
    assert_kept(ws, "s-001-a", "p-001-shared is also used by s-002-b")
    assert sprints_of(ws.dry_run("1d")) == ["s-001-a", "s-002-b"]


def test_a_chain_of_shared_specs_stays_as_a_whole(ws: Workspace) -> None:
    ws.phase("p-001-ab")
    ws.phase("p-002-bc")
    ws.phase("p-003-c", "Pending")
    ws.sprint("s-001-a", "p-001-ab", closed_days_ago=60)
    ws.sprint("s-002-b", "p-001-ab", "p-002-bc", closed_days_ago=50)
    ws.sprint("s-003-c", "p-002-bc", "p-003-c", closed_days_ago=40)
    ws.commit()
    plan = ws.dry_run()
    assert sprints_of(plan) == [] and phases_of(plan) == []
    assert "p-001-ab is also used by s-002-b" in reasons_for(plan, "s-001-a")


def test_claimed_specs_are_kept(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    assert ws.script(COORD, "register").returncode == 0
    assert ws.script(COORD, "claim", "p-001-a", "t-001").returncode == 0
    assert_kept(ws, "s-001-a", "p-001-a is claimed")


@pytest.mark.parametrize("entry", ["- **p-001-a t-001**: reopened\n", "- p-001 / t-001: reopened\n"])
def test_specs_listed_in_progress_are_kept(ws: Workspace, entry: str) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    (ws.root / "specs/in-progress.md").write_text(entry, encoding="utf-8")
    ws.commit()
    assert_kept(ws, "s-001-a", "in-progress.md")


@pytest.mark.parametrize("wording", ["p-001-a merged", "p-001 t-003"])
def test_specs_needed_by_unfinished_work_are_kept(ws: Workspace, wording: str) -> None:
    ws.phase("p-001-a")
    ws.phase("p-002-next", "Pending", depends=wording)
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    assert_kept(ws, "s-001-a", "p-001-a is needed by p-002-next")


def test_specs_needed_only_by_finished_work_are_deleted(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.phase("p-002-done", "Done", depends="p-001-a merged")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    assert phases_of(ws.dry_run()) == ["p-001-a"]


@pytest.mark.parametrize("where", ["specs/p-001-a/notes.md", "sprints/s-001-a/notes.md"])
@pytest.mark.parametrize("kind", ["untracked", "ignored", "modified", "staged"])
def test_anything_git_could_not_restore_is_kept(ws: Workspace, where: str, kind: str) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    if kind == "ignored":
        (ws.root / ".gitignore").write_text("notes.md\n", encoding="utf-8")
    if kind == "modified":
        (ws.root / where).write_text("committed\n", encoding="utf-8")
    ws.commit()
    (ws.root / where).write_text("only copy\n", encoding="utf-8")
    if kind == "staged":
        ws.git("add", where)
    assert_kept(ws, "s-001-a", "not committed")


def test_a_wholly_ignored_specs_directory_is_kept(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    (ws.root / ".gitignore").write_text("specs/\n", encoding="utf-8")
    ws.commit()
    assert_kept(ws, "s-001-a", "not committed")


def test_finder_metadata_does_not_block_a_cleanup(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    (ws.root / "specs/p-001-a/.DS_Store").write_bytes(b"x")
    assert sprints_of(ws.dry_run()) == ["s-001-a"]


def test_a_workspace_inside_a_larger_repository_is_checked_too(tmp_path: Path) -> None:
    ws = Workspace(tmp_path)
    shutil.rmtree(ws.root / ".git")
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    assert sprints_of(ws.dry_run()) == ["s-001-a"]
    (ws.root / "specs/p-001-a/notes.md").write_text("only copy\n", encoding="utf-8")
    assert_kept(ws, "s-001-a", "not committed")


def test_refuses_without_a_commit_to_restore_from(tmp_path: Path) -> None:
    ws = Workspace(tmp_path)
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    assert ws.script(SPRINTS, "cleanup", "--older-than", "1m").returncode == 1
    shutil.rmtree(ws.root / ".git")
    proc = ws.script(SPRINTS, "cleanup", "--older-than", "1m")
    assert proc.returncode == 1 and "git" in json.loads(proc.stdout)["error"]


@pytest.mark.parametrize("plan", [None, "", "00000000"])
def test_apply_needs_the_confirmed_plan(ws: Workspace, plan: str | None) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    before = ws.files()
    extra = () if plan is None else (f"--plan={plan}",)
    assert ws.script(SPRINTS, "cleanup", "--older-than", "1m", "--apply", *extra).returncode in (1, 2)
    assert ws.files() == before


def test_a_plan_is_void_once_the_list_changes(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.phase("p-002-b", "Pending")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.sprint("s-002-b", "p-002-b", closed_days_ago=40)
    ws.commit()
    plan = ws.dry_run()["plan"]
    task = ws.root / "specs/p-002-b/t-001.md"
    task.write_text(task.read_text(encoding="utf-8").replace("[ ] Pending", "[x] Done"), encoding="utf-8")
    ws.commit()
    before = ws.files()
    proc = ws.script(SPRINTS, "cleanup", "--older-than", "1m", "--apply", "--plan", plan)
    assert proc.returncode == 1 and "changed" in json.loads(proc.stdout)["error"]
    assert ws.files() == before


@pytest.mark.parametrize("cell", ["../src", "/etc", "p-001-a/../../src", "..", "p-001-a/"])
def test_phase_cells_cannot_leave_the_specs_directory(ws: Workspace, cell: str) -> None:
    (ws.root / "src").mkdir()
    (ws.root / "src/keep.txt").write_text("x", encoding="utf-8")
    ws.phase("p-001-a")
    ws.sprint("s-001-a", cell, closed_days_ago=40)
    ws.commit()
    assert_kept(ws, "s-001-a", "not a valid spec name")
    assert (ws.root / "src/keep.txt").exists()


@pytest.mark.parametrize("link", ["specs/p-001-a", "sprints/s-001-a"])
def test_linked_directories_are_kept(ws: Workspace, link: str) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    target = ws.root / "elsewhere"
    (ws.root / link).rename(target)
    (ws.root / link).symlink_to(target, target_is_directory=True)
    ws.commit()
    assert_kept(ws, "s-001-a", "is a link")
    assert any(target.iterdir())


def test_a_linked_log_is_refused(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    victim = ws.root / "victim.md"
    victim.write_text("mine\n", encoding="utf-8")
    (ws.root / LOG).symlink_to(victim)
    ws.commit()
    assert ws.script(SPRINTS, "cleanup", "--older-than", "1m").returncode == 1
    assert victim.read_text(encoding="utf-8") == "mine\n"


def test_a_title_cannot_forge_a_log_row(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40, title="x | y\r| 2026-01-01 | sprint | s-900-forged | x | y | z |")
    ws.commit()
    ws.apply()
    rows = [line for line in (ws.root / LOG).read_text(encoding="utf-8").splitlines() if line.startswith("| 2")]
    assert len(rows) == 2 and all(row.count("|") == 7 for row in rows)
    assert json.loads(ws.script(SPRINTS, "next-sprint").stdout)["next"] == "002"


def test_numbers_continue_after_everything_is_deleted(ws: Workspace) -> None:
    ws.phase("p-007-a")
    ws.sprint("s-004-a", "p-007-a", closed_days_ago=40)
    ws.commit()
    ws.apply()
    assert json.loads(ws.script(SPRINTS, "next-sprint").stdout)["next"] == "005"
    assert json.loads(ws.script(SPECS, "next-phase").stdout)["next"] == "008"
    created = json.loads(ws.script(SPRINTS, "create", "--title", "Next", "--slug", "next").stdout)
    assert created["sprint"] == "s-005-next"


def test_other_commands_work_after_everything_is_deleted(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    ws.apply()
    for args in (("list",), ("discover",), ("backlog",), ("commands",)):
        proc = ws.script(SPRINTS, *args)
        assert proc.returncode == 0, f"{args}: {proc.stdout}{proc.stderr}"
    assert ws.script(SPECS, "list", "--json").returncode == 0


def test_an_already_archived_spec_does_not_block(ws: Workspace) -> None:
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    (ws.root / "specs/compiled").mkdir()
    (ws.root / "specs/compiled/completed.md").write_text(
        "## p-001-a: Title\n\n**Archived:** removed from specs/ on 2026-01-02; restore with git\n\n| t-001 | Work |\n",
        encoding="utf-8",
    )
    ws.commit()
    res = ws.apply()
    assert res["deleted"] == {"sprints": ["s-001-a"], "phases": []}
    assert (ws.root / "specs/compiled/completed.md").exists()


def test_specs_without_a_sprint_are_listed_and_left_alone(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.phase("p-002-loose")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    assert ws.apply()["unassigned"] == ["p-002-loose"]
    assert ws.exists("p-002-loose")


@pytest.mark.skipif(os.geteuid() == 0, reason="root ignores directory permissions")
def test_a_failure_halfway_is_reported_and_a_second_run_finishes(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.phase("p-002-b")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=50)
    ws.sprint("s-002-b", "p-002-b", closed_days_ago=40)
    ws.commit()
    plan = ws.dry_run()["plan"]
    stuck = ws.root / "sprints/s-001-a"
    stuck.chmod(0o500)
    try:
        proc = ws.script(SPRINTS, "cleanup", "--older-than", "1m", "--apply", "--plan", plan)
    finally:
        for folder in (stuck, *ws.root.rglob(".cleanup-*/s-001-a")):
            if folder.exists():
                folder.chmod(0o700)
    res = json.loads(proc.stdout)
    assert proc.returncode == 1
    assert "p-001-a" in res["deleted"]["phases"]
    assert "s-002-b" in res["remaining"]["sprints"]
    assert ws.exists("s-002-b") and ws.exists("p-002-b")
    again = ws.apply()
    assert "s-002-b" in again["deleted"]["sprints"]
    assert not ws.exists("s-001-a") and not ws.exists("s-002-b")
    names = re.findall(r"^\| [\d-]+ \| \w+ \| (\S+) \|", (ws.root / LOG).read_text(encoding="utf-8"), re.MULTILINE)
    assert sorted(names) == ["p-001-a", "p-002-b", "s-001-a", "s-002-b"]


def test_output_has_no_absolute_paths(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    assert str(ws.root) not in json.dumps(ws.dry_run())
    assert str(ws.root) not in json.dumps(ws.apply())


def test_deleting_a_restored_spec_again_keeps_the_first_log_row(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    first = ws.commit()
    ws.apply()
    ws.git("checkout", first, "--", "specs/p-001-a", "sprints/s-001-a")
    second = ws.commit()
    ws.apply()
    log = (ws.root / LOG).read_text(encoding="utf-8")
    assert (log.count(first), log.count(second)) == (2, 2)


def test_unusual_file_names_are_checked_like_any_other(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    (ws.root / "specs/p-001-a/ünï \n code.md").write_text("x", encoding="utf-8")
    ws.commit()
    assert sprints_of(ws.dry_run()) == ["s-001-a"]
    (ws.root / "specs/p-001-a/ünï \n code.md").write_text("only copy", encoding="utf-8")
    assert_kept(ws, "s-001-a", "not committed")


def test_unreadable_claims_delete_nothing(ws: Workspace) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    ws.commit()
    plan = ws.dry_run()["plan"]
    before = ws.files()
    shutil.rmtree(ws.coordination, ignore_errors=True)
    ws.coordination.write_text("not a directory", encoding="utf-8")
    proc = ws.script(SPRINTS, "cleanup", "--older-than", "1m", "--apply", "--plan", plan)
    assert proc.returncode == 1 and "claims" in json.loads(proc.stdout)["error"]
    assert ws.files() == before


@pytest.mark.parametrize("folder", ["specs/p-001-a", "sprints/s-001-a"])
def test_a_nested_repository_is_kept(ws: Workspace, folder: str) -> None:
    ws.phase("p-001-a")
    ws.sprint("s-001-a", "p-001-a", closed_days_ago=40)
    nested = ws.root / folder / "nested"
    nested.mkdir()
    identity = ("-c", "user.email=t@example.com", "-c", "user.name=T", "-c", "commit.gpgsign=false")
    subprocess.run(["git", "init", "-q"], cwd=nested, check=True)
    subprocess.run(["git", *identity, "commit", "-q", "--allow-empty", "-m", "only here"], cwd=nested, check=True)
    ws.commit()
    assert_kept(ws, "s-001-a", "nested repository")


def test_an_unreadable_sprint_file_stops_the_cleanup(ws: Workspace) -> None:
    ws.sprint("s-001-a", closed_days_ago=40)
    (ws.root / "sprints/s-001-a/sprint.md").write_bytes(b"\xff\xfe# Sprint")
    ws.commit()
    proc = ws.script(SPRINTS, "cleanup", "--older-than", "1m")
    assert proc.returncode == 1 and "s-001-a" in json.loads(proc.stdout)["error"]
