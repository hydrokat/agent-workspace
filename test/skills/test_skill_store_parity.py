import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPECS_PY = ROOT / "templates/skills/spec-planner/scripts/specs.py"
SPRINTS_PY = ROOT / "templates/skills/pm-new-sprint/scripts/sprints.py"


class TestStoreWrapperParity(unittest.TestCase):
    def _make_store_workspace(self) -> Path:
        tmp = Path(tempfile.mkdtemp(prefix="store_wrap_"))
        factory = tmp / ".factory"
        factory.mkdir(parents=True)
        (factory / "workspace.json").write_text(json.dumps({"authority": "store"}), encoding="utf-8")
        return tmp

    def _make_fake_tandem(self, tmp: Path) -> Path:
        script = tmp / "fake-tandem"
        script.write_text(
            "#!/usr/bin/env python3\nimport json, sys\nprint(json.dumps({'argv': sys.argv[1:]}))\n",
            encoding="utf-8",
        )
        script.chmod(script.stat().st_mode | stat.S_IEXEC)
        return script

    def test_store_mode_forwards_args_without_shell(self) -> None:
        ws = self._make_store_workspace()
        fake = self._make_fake_tandem(ws)
        env = {**os.environ, "TANDEM_BIN": str(fake)}
        tricky = "title; rm -rf / && $(whoami)"

        for script, sub in [(SPECS_PY, "spec"), (SPRINTS_PY, "sprint")]:
            proc = subprocess.run(
                [sys.executable, str(script), "--root", str(ws), "list", tricky],
                capture_output=True,
                text=True,
                env=env,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            payload = json.loads(proc.stdout)
            self.assertEqual(payload["argv"], [sub, "--root", str(ws), "list", tricky])

    def test_store_mode_fails_exit_2_when_tandem_missing(self) -> None:
        ws = self._make_store_workspace()
        env = {
            **os.environ,
            "PATH": "",
            "XDG_STATE_HOME": str(ws / "empty-state"),
            "HOME": str(ws / "empty-home"),
        }
        env.pop("TANDEM_SELF", None)
        env.pop("TANDEM_BIN", None)
        for script in (SPECS_PY, SPRINTS_PY):
            proc = subprocess.run(
                [sys.executable, str(script), "--root", str(ws), "list"],
                capture_output=True,
                text=True,
                env=env,
                check=False,
            )
            self.assertEqual(proc.returncode, 2, f"{script}: {proc.stdout} {proc.stderr}")
            self.assertIn("tandem", proc.stdout + proc.stderr)


if __name__ == "__main__":
    unittest.main()
