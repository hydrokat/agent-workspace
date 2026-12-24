import json
import re
import subprocess
import sys
from pathlib import Path

import pytest

SKILLS_DIR = Path(__file__).resolve().parents[2] / "templates/skills"
SCRIPT = SKILLS_DIR / "pm-new-sprint/scripts/sprints.py"
SKILL = SKILLS_DIR / "pm-sprint-cleanup"


def test_skill_assets_and_metadata() -> None:
    text = (SKILL / "SKILL.md").read_text(encoding="utf-8")
    assert "name: pm-sprint-cleanup" in text
    assert '"/pm-sprint-cleanup"' in (SKILL / "agents/openai.yaml").read_text(encoding="utf-8")
    assert (SKILL / "assets/cleanup-report.md").is_file()
    for label, value in (("1 week", "1w"), ("1 month", "1m"), ("3 months", "3m"), ("1 year", "1y")):
        assert f"**{label}**" in text
        assert f"cleanup --older-than {value}\n" in text


def test_the_user_confirms_before_anything_is_deleted() -> None:
    text = (SKILL / "SKILL.md").read_text(encoding="utf-8")
    steps = text[text.index("## Step 0"):]
    assert steps.index("## Step 2: Show The Dry Run") < steps.index("## Step 3: Ask For Confirmation") < steps.index("--apply")
    assert re.findall(r"^python3 .*--apply.*$", text, re.MULTILINE) == [
        "python3 .agents/skills/pm-new-sprint/scripts/sprints.py cleanup --older-than <range> --apply --plan <plan>",
    ]
    assert "Unattended Runs Stop At The Dry Run" in text


@pytest.mark.parametrize("status,usable", [("closed", True), ("open", False), ("planned", False), (None, False)])
def test_catalog_offers_cleanup_only_with_a_closed_sprint(tmp_path: Path, status: str | None, usable: bool) -> None:
    (tmp_path / "specs").mkdir()
    if status:
        folder = tmp_path / "sprints/s-001-a"
        folder.mkdir(parents=True)
        (folder / "sprint.md").write_text(f"# Sprint s-001: A\n\n- **Status**: {status}\n", encoding="utf-8")
    proc = subprocess.run(
        [sys.executable, str(SCRIPT), "--root", str(tmp_path), "commands"], capture_output=True, text=True, check=True,
    )
    entry = next(c for c in json.loads(proc.stdout)["commands"] if c["command"] == "/pm-sprint-cleanup")
    assert entry["usable"] is usable
