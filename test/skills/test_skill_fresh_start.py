"""fresh_start.py: what it deletes, what it never deletes, and what it runs."""
from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "templates/skills/spec-planner/scripts/fresh_start.py"
GIT_ENV = {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull}
IGNORE = "node_modules/\ntarget/\nvendor/\ndist/\n.venv/\n__pycache__/\n.env\n.agent-workspace/\nworktrees/\n"
TOOL = """#!{python}
import json, os, sys, time
name = os.path.basename(sys.argv[0])
keep = {{k: v for k, v in os.environ.items() if "CACHE" in k.upper() or "STORE" in k.upper() or "TARGET_DIR" in k or k == "CI"}}
with open({log!r}, "a") as f:
    f.write(json.dumps({{"tool": name, "args": sys.argv[1:], "cwd": os.getcwd(), "env": keep}}) + "\\n")
print("secret-token-in-output")
if name == "slow":
    if os.fork() == 0:
        time.sleep(3)
        open({late!r}, "w").close()
        os._exit(0)
    time.sleep(60)
sys.exit(1 if [name, *sys.argv[1:]] == json.loads(os.environ.get("FAIL", "[]")) else 0)
"""


def git(cwd: Path, *args: str) -> str:
    base = ["git", "-c", "user.name=t", "-c", "user.email=t@example.com"]
    return subprocess.run([*base, *args], cwd=cwd, check=True, capture_output=True, text=True,
                          env={**os.environ, **GIT_ENV}).stdout


class Repo:
    def __init__(self, tmp: Path) -> None:
        self.tmp, self.root, self.bin = tmp, tmp / "ws", tmp / "bin"
        self.calls_file, self.late = tmp / "calls.jsonl", tmp / "late"
        skills = self.root / ".agents/skills"
        self.script = skills / "spec-planner/scripts/fresh_start.py"
        self.script.parent.mkdir(parents=True)
        shutil.copy(SCRIPT, self.script)
        shutil.copy(SCRIPT.with_name("specs.py"), self.script.with_name("specs.py"))
        self.coord = skills / "agent-coordination/scripts/coord.py"
        self.coord.parent.mkdir(parents=True)
        self.sessions([])
        self.bin.mkdir()
        for tool in ("npm", "cargo", "composer", "bun", "pnpm", "uv", "go", "slow"):
            path = self.bin / tool
            path.write_text(TOOL.format(python=sys.executable, log=str(self.calls_file), late=str(self.late)))
            path.chmod(0o755)
        (self.root / "specs").mkdir()
        self.write("AGENTS.md", "# ws\n")
        self.write(".gitignore", IGNORE)
        git(self.root, "init", "-q", "-b", "trunk")
        self.commit()

    def sessions(self, sessions: list[dict[str, Any]], claims: list[dict[str, Any]] | None = None) -> None:
        body = {"sessions": sessions, "claims": claims or []}
        self.coord.write_text(f"import json, sys\nassert sys.argv[1:] == ['overview'], 'whoami registers a new session'\n"
                              f"print(json.dumps({body!r}))\n")

    def write(self, rel: str, text: str = "x") -> Path:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def commit(self) -> None:
        git(self.root, "add", "-A")
        git(self.root, "commit", "-q", "--allow-empty", "-m", "c")

    def run(self, *args: str, root: Path | None = None, **env: str) -> subprocess.CompletedProcess[str]:
        base = {k: v for k, v in os.environ.items() if k not in ("CI", "TANDEM_SESSION_ID")}
        path = f"{self.bin}{os.pathsep}/usr/bin{os.pathsep}/bin"
        git_dir = os.path.dirname(shutil.which("git") or "")
        return subprocess.run(
            [sys.executable, str(self.script), "--root", str(root or self.root), *args], cwd=self.root,
            capture_output=True, text=True, timeout=60,
            env={**base, **GIT_ENV, "PATH": f"{path}{os.pathsep}{git_dir}", **env},
        )

    def ok(self, *args: str, **kw: Any) -> dict[str, Any]:
        proc = self.run(*args, **kw)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        return json.loads(proc.stdout)

    def bad(self, *args: str, code: int = 1, **kw: Any) -> dict[str, Any]:
        proc = self.run(*args, **kw)
        assert proc.returncode == code, proc.stdout + proc.stderr
        return json.loads(proc.stdout)

    def calls(self) -> list[dict[str, Any]]:
        return [json.loads(line) for line in self.calls_file.read_text().splitlines()] if self.calls_file.exists() else []

    def commands(self) -> list[str]:
        return [" ".join([c["tool"], *c["args"]]) for c in self.calls()]


@pytest.fixture
def repo(tmp_path: Path) -> Repo:
    return Repo(tmp_path)


def paths(items: list[dict[str, Any]]) -> list[str]:
    return sorted(i["path"] for i in items)


def node(repo: Repo, where: str = "", scripts: dict[str, str] | None = None, lock: str | None = "package-lock.json") -> None:
    prefix = f"{where}/" if where else ""
    repo.write(f"{prefix}package.json", json.dumps({"scripts": scripts or {}, "dependencies": {"a": "1"}}))
    if lock:
        repo.write(f"{prefix}{lock}", "{}")


def test_scan_lists_what_can_be_rebuilt_and_deletes_nothing(repo: Repo) -> None:
    node(repo)
    repo.write("api/Cargo.toml", "[package]\n")
    repo.write("web/composer.json", "{}")
    repo.commit()
    for made in ("node_modules/a/i.js", "api/target/debug/x", "web/vendor/autoload.php", "py/__pycache__/m.pyc"):
        repo.write(made, "x" * 5000)
    data = repo.ok("scan")
    assert paths(data["remove"]) == ["api/target", "node_modules", "py/__pycache__", "web/vendor"]
    assert all(i["bytes"] >= 5000 for i in data["remove"])
    assert (repo.root / "node_modules/a/i.js").exists()


def test_clean_deletes_only_what_the_scan_lists(repo: Repo) -> None:
    node(repo)
    repo.commit()
    repo.write("node_modules/a/i.js")
    keep = [repo.write(p) for p in (".env", ".agent-workspace/foundry.db", "notes.txt", "other/target/keep", "other/node_modules/keep")]
    data = repo.ok("clean")
    assert paths(data["removed"]) == ["node_modules"]
    assert not (repo.root / "node_modules").exists()
    assert all(p.exists() for p in keep), "no manifest beside it, or not a build folder"


def test_tracked_files_are_kept(repo: Repo) -> None:
    repo.write("composer.json", "{}")
    tracked = repo.write("vendor/lib/a.php")
    git(repo.root, "add", "-f", "vendor/lib/a.php")
    repo.commit()
    repo.write("vendor/lib/b.php")
    data = repo.ok("clean")
    assert data["removed"] == [] and data["kept"] == [{"path": "vendor", "reason": "tracked"}]
    assert tracked.exists() and (repo.root / "vendor/lib/b.php").exists()


def test_a_symlinked_folder_is_kept_and_stops_the_clean(repo: Repo) -> None:
    node(repo)
    repo.commit()
    outside = repo.tmp / "shared"
    outside.mkdir()
    (outside / "keep").write_text("x")
    (repo.root / "node_modules").symlink_to(outside)
    data = repo.bad("clean")
    assert data["kept"] == [{"path": "node_modules", "reason": "symlink"}]
    assert (outside / "keep").exists() and (repo.root / "node_modules").is_symlink()


def test_links_inside_a_deleted_folder_are_not_followed(repo: Repo) -> None:
    node(repo)
    repo.commit()
    outside = repo.tmp / "pkg"
    outside.mkdir()
    (outside / "keep").write_text("x")
    (repo.root / "node_modules").mkdir()
    (repo.root / "node_modules/linked").symlink_to(outside)
    repo.ok("clean")
    assert (outside / "keep").exists() and not (repo.root / "node_modules").exists()


@pytest.mark.parametrize(("make", "reason"), [
    ("dist/.env", "holds .env"), ("vendor/acme/lib/.git/HEAD", "holds a git checkout"),
])
def test_folders_that_may_hold_work_are_kept(repo: Repo, make: str, reason: str) -> None:
    node(repo)
    repo.write("composer.json", "{}")
    repo.commit()
    repo.write(make)
    data = repo.bad("clean")
    assert [k["reason"] for k in data["kept"]] == [reason]
    assert (repo.root / make).exists()


def test_a_folder_git_does_not_ignore_is_kept(repo: Repo) -> None:
    node(repo)
    repo.write(".gitignore", ".env\n")
    repo.commit()
    repo.write("node_modules/a.js")
    assert repo.bad("clean")["kept"] == [{"path": "node_modules", "reason": "not ignored by git"}]
    assert (repo.root / "node_modules/a.js").exists()


def test_other_worktrees_and_nested_checkouts_are_not_scanned(repo: Repo) -> None:
    node(repo)
    repo.commit()
    git(repo.root, "worktree", "add", "-q", "worktrees/other", "-b", "other")
    repo.write("worktrees/other/node_modules/a.js")
    repo.write("sub/package.json", "{}")
    repo.write("sub/node_modules/a.js")
    git(repo.root / "sub", "init", "-q")
    assert repo.ok("scan")["remove"] == []


def test_read_only_files_are_deleted(repo: Repo) -> None:
    node(repo)
    repo.commit()
    made = repo.write("node_modules/ro/a.js")
    made.chmod(0o400)
    made.parent.chmod(0o500)
    repo.ok("clean")
    assert not (repo.root / "node_modules").exists()


def test_it_refuses_ci_subfolders_and_checkouts_outside_the_project(repo: Repo) -> None:
    (repo.root / "sub").mkdir()
    other = repo.tmp / "other"
    other.mkdir()
    git(other, "init", "-q")
    (other / "package.json").write_text("{}")
    (other / "node_modules").mkdir()
    for step in ("scan", "clean", "verify", "run"):
        assert "local development" in repo.bad(step, CI="true")["error"]
        assert "top folder" in repo.bad(step, root=repo.root / "sub", code=2)["error"]
        assert "outside this project" in repo.bad(step, root=other)["error"]
    assert "not a git checkout" in repo.bad("scan", root=repo.tmp, code=2)["error"]
    assert (other / "node_modules").exists()


def test_a_linked_codebase_and_its_worktrees_are_inside_the_project(repo: Repo) -> None:
    linked = repo.tmp / "linked"
    linked.mkdir()
    (linked / "a").write_text("x")
    git(linked, "init", "-q")
    git(linked, "add", "a")
    git(linked, "commit", "-qm", "c")
    git(linked, "worktree", "add", "-q", str(repo.tmp / "wt"), "-b", "w")
    (repo.root / "codebase-symlinks").mkdir()
    (repo.root / "codebase-symlinks/linked").symlink_to(linked)
    assert repo.ok("scan", root=linked)["remove"] == []
    assert repo.ok("scan", root=repo.tmp / "wt")["remove"] == []


def test_another_active_session_in_the_checkout_stops_it(repo: Repo) -> None:
    node(repo)
    repo.commit()
    repo.write("node_modules/a.js")
    here = str(repo.root)
    repo.sessions([
        {"id": "me", "cwd": here, "worktree": here, "stale": False},
        {"id": "old", "cwd": here, "worktree": here, "stale": True},
        {"id": "elsewhere", "cwd": here, "worktree": str(repo.tmp), "stale": False},
    ])
    repo.ok("clean", TANDEM_SESSION_ID="me")
    repo.write("node_modules/a.js")
    repo.sessions([{"id": "peer", "cwd": here, "worktree": "", "stale": False}])
    assert repo.bad("clean")["sessions"] == ["peer"]
    assert (repo.root / "node_modules").exists()
    repo.ok("clean", "--allow-shared")
    assert not (repo.root / "node_modules").exists()


def test_verify_installs_builds_and_tests_from_the_lockfiles(repo: Repo) -> None:
    node(repo, "web", {"build": "b", "test": "t"})
    node(repo, "app", {"test": "t"}, "bun.lock")
    repo.write("api/Cargo.toml", "[package]\n")
    repo.write("api/Cargo.lock")
    repo.write("php/composer.json", '{"scripts": {"test": "phpunit"}}')
    repo.write("php/composer.lock", "{}")
    repo.commit()
    data = repo.ok("verify")
    assert repo.commands() == [
        "cargo fetch --locked", "cargo build --locked", "cargo test --locked --no-fail-fast",
        "bun install --frozen-lockfile", "bun run test",
        "composer install --no-interaction --prefer-dist", "composer run-script test",
        "npm ci", "npm run build", "npm run test",
    ]
    assert data["result"] == "Passed" and [p["path"] for p in data["projects"]] == ["api", "app", "php", "web"]


def test_installs_use_an_empty_cache_that_is_removed_afterwards(repo: Repo) -> None:
    node(repo)
    repo.commit()
    repo.ok("verify")
    cache = repo.calls()[0]["env"]["npm_config_cache"]
    assert "fresh-start" in cache and not Path(cache).exists()


def test_members_of_a_workspace_are_built_once_by_its_root(repo: Repo) -> None:
    node(repo, "", {"test": "t"})
    node(repo, "packages/a", {"test": "t"}, None)
    repo.commit()
    repo.ok("verify")
    assert repo.commands() == ["npm ci", "npm run test"]


def test_dependencies_without_a_lockfile_fail(repo: Repo) -> None:
    node(repo, lock=None)
    repo.commit()
    data = repo.bad("verify")
    assert data["result"] == "Failed" and "lockfile" in data["projects"][0]["error"]
    assert repo.commands() == []


def test_a_failing_step_skips_the_rest_of_that_project_only(repo: Repo) -> None:
    node(repo, "a", {"build": "b", "test": "t"})
    repo.write("b/Cargo.toml", "[package]\n")
    repo.write("b/Cargo.lock")
    repo.commit()
    data = repo.bad("verify", FAIL='["npm", "run", "build"]')
    assert repo.commands() == ["npm ci", "npm run build", "cargo fetch --locked", "cargo build --locked", "cargo test --locked --no-fail-fast"]
    assert [p["result"] for p in data["projects"]] == ["Failed", "Passed"] and data["result"] == "Failed"


def test_output_goes_to_a_private_log_and_not_to_the_report(repo: Repo) -> None:
    node(repo)
    repo.commit()
    proc = repo.run("verify")
    log = Path(json.loads(proc.stdout)["log"])
    assert "secret-token" not in proc.stdout + proc.stderr and "secret-token" in log.read_text()
    assert stat.S_IMODE(log.stat().st_mode) == 0o600
    assert git(repo.root, "status", "--porcelain") == ""


def test_a_missing_tool_is_a_failure_with_its_name(repo: Repo) -> None:
    node(repo, lock="yarn.lock")
    repo.commit()
    assert "yarn is not installed" in json.dumps(repo.bad("verify"))


def test_the_time_limit_stops_the_command_and_its_children(repo: Repo) -> None:
    repo.write(".fresh-start.json", json.dumps({"timeout_seconds": 1, "projects": {".": {"test": [["slow"]]}}}))
    repo.commit()
    started = time.monotonic()
    data = repo.bad("verify")
    assert "time limit" in json.dumps(data) and time.monotonic() - started < 20
    time.sleep(3)
    assert not repo.late.exists(), "the child process was stopped too"


def test_the_config_overrides_steps_skips_folders_and_adds_paths(repo: Repo) -> None:
    node(repo, "", {"test": "t"})
    node(repo, "demo")
    repo.write(".gitignore", IGNORE + "generated/\n")
    repo.write(".fresh-start.json", json.dumps({
        "skip": ["demo"], "remove": ["generated"], "projects": {".": {"test": [["npm", "run", "check; touch pwned"]]}},
    }))
    repo.commit()
    repo.write("generated/x")
    assert paths(repo.ok("clean")["removed"]) == ["generated"]
    repo.ok("verify")
    assert repo.commands() == ["npm ci", "npm run check; touch pwned"]
    assert not list(repo.root.glob("pwned"))


@pytest.mark.parametrize("config", [
    {"remove": ["../other"]}, {"remove": ["/etc"]}, {"remove": [".git"]}, {"remove": [".agent-workspace"]}, {"remove": ["."]},
    {"remove": ["specs"]}, {"projects": {".": {"test": ["npm test"]}}}, {"projects": {"../x": {}}}, {"typo": 1}, {"timeout_seconds": 0}, [],
])
def test_an_unsafe_or_wrong_config_is_refused(repo: Repo, config: Any) -> None:
    repo.write(".fresh-start.json", json.dumps(config))
    repo.commit()
    assert ".fresh-start.json" in repo.bad("scan", code=2)["error"]


def test_a_config_that_is_not_committed_is_refused(repo: Repo) -> None:
    repo.write(".fresh-start.json", "{}")
    assert "commit" in repo.bad("scan", code=2)["error"]


def fresh_task(repo: Repo) -> Path:
    return repo.write("specs/p-001-demo/t-001.md", "# t-001: Fresh Start: Clean, Rebuild, Test\n\n## Objectives\n- [ ] a\n\n"
                      "## Fresh Start Result\n- Not run yet\n\n## Status\n- [ ] Pending\n")


def test_run_cleans_verifies_and_records_the_result(repo: Repo) -> None:
    node(repo, "", {"test": "t"})
    task = fresh_task(repo)
    repo.commit()
    repo.write("node_modules/a.js")
    data = repo.ok("run", "--record", "specs/p-001-demo/t-001.md")
    text = task.read_text()
    assert data["result"] == "Passed" and paths(data["removed"]) == ["node_modules"]
    assert "- **Result** (`ws`): Passed" in text and "Not run yet" not in text and "## Status\n- [ ] Pending" in text
    assert "`npm ci`" in text and data["result_text"] in text
    repo.bad("run", "--record", "specs/p-001-demo/t-001.md", FAIL='["npm", "ci"]')
    text = task.read_text()
    assert text.count("- **Result**") == 1 and "- **Result** (`ws`): Failed" in text


def test_run_stops_before_building_when_the_clean_is_incomplete(repo: Repo) -> None:
    node(repo)
    repo.commit()
    (repo.root / "node_modules").symlink_to(repo.tmp)
    assert repo.bad("run")["result"] == "Failed"
    assert repo.commands() == []


STORE_TANDEM = """#!{python}
import json, sys
db, args = {db!r}, sys.argv[1:]
root = args[args.index("--root") + 1]
docs = json.load(open(db))
def option(name):
    return args[args.index(name) + 1]
action, key = args[1], args[2]
assert args[0] == "spec" and root.endswith("ws"), args
if key not in docs:
    sys.exit("document not found: " + key)
if action == "write":
    if int(option("--base-revision")) != docs[key]["revision"]:
        sys.exit("revision conflict")
    docs[key] = {{"body": open(option("--file")).read(), "revision": docs[key]["revision"] + 1}}
    json.dump(docs, open(db, "w"))
print(json.dumps(docs[key]))
"""


def migrated(repo: Repo) -> tuple[Path, str]:
    """A workspace whose specs are in the database: no specs/ folder, and a tandem that holds the task."""
    body = fresh_task(repo).read_text()
    shutil.rmtree(repo.root / "specs")
    repo.write(".factory/workspace.json", json.dumps({"authority": "store"}))
    repo.write(".gitignore", IGNORE + ".factory/\n")
    db = repo.tmp / "db.json"
    db.write_text(json.dumps({"specs/p-001-demo/t-001.md": {"body": body, "revision": 3}}))
    tandem = repo.tmp / "tandem"
    tandem.write_text(STORE_TANDEM.format(python=sys.executable, db=str(db)))
    tandem.chmod(0o755)
    return db, str(tandem)


def test_in_a_migrated_workspace_the_result_is_recorded_in_the_database(repo: Repo) -> None:
    node(repo, "", {"test": "t"})
    db, tandem = migrated(repo)
    repo.commit()
    data = repo.ok("run", "--record", "specs/p-001-demo/t-001.md", TANDEM_SELF=tandem)
    stored = json.loads(db.read_text())["specs/p-001-demo/t-001.md"]
    assert stored["revision"] == 4
    assert data["result_text"] in stored["body"] and "Not run yet" not in stored["body"]
    assert not (repo.root / "specs").exists()


def test_a_task_that_is_not_in_the_database_stops_it_before_anything_is_deleted(repo: Repo) -> None:
    node(repo)
    _, tandem = migrated(repo)
    repo.commit()
    repo.write("node_modules/a.js")
    assert "p-002" in repo.bad("run", "--record", "specs/p-002-x/t-001.md", code=2, TANDEM_SELF=tandem)["error"]
    assert repo.commands() == [] and (repo.root / "node_modules/a.js").exists()


@pytest.mark.parametrize("target", ["AGENTS.md", "specs/p-001-demo/t-002.md", "../out.md"])
def test_the_result_is_only_written_to_a_fresh_start_task(repo: Repo, target: str) -> None:
    fresh_task(repo)
    repo.write("specs/p-001-demo/t-002.md", "# t-002: Something else\n")
    (repo.tmp / "out.md").write_text("# t-001: Fresh Start: x\n")
    repo.commit()
    repo.bad("run", "--record", target, code=2)
    assert repo.commands() == []


def test_a_session_id_can_be_given(repo: Repo) -> None:
    repo.sessions([{"id": "peer", "cwd": str(repo.root), "worktree": "", "stale": False}])
    repo.bad("clean")
    repo.ok("clean", "--session", "peer")


def test_a_configured_folder_with_env_files_is_kept(repo: Repo) -> None:
    repo.write(".gitignore", IGNORE + "generated/\n")
    repo.write(".fresh-start.json", '{"remove": ["generated"]}')
    repo.commit()
    kept = repo.write("generated/deep/.env.local")
    assert repo.bad("clean")["kept"][0]["reason"] == "holds .env.local" and kept.exists()


def test_a_stop_signal_ends_the_build_and_removes_the_cache(repo: Repo) -> None:
    repo.write(".fresh-start.json", '{"projects": {".": {"test": [["slow"]]}}}')
    repo.commit()
    env = {k: v for k, v in os.environ.items() if k != "CI"}
    proc = subprocess.Popen([sys.executable, str(repo.script), "verify"], cwd=repo.root, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, env={**env, **GIT_ENV, "PATH": f"{repo.bin}{os.pathsep}{env['PATH']}"})
    deadline = time.monotonic() + 20
    while not repo.calls() and time.monotonic() < deadline:
        time.sleep(0.05)
    cache = Path(repo.calls()[0]["env"]["npm_config_cache"]).parent
    assert cache.exists()
    proc.terminate()
    proc.communicate(timeout=20)
    assert proc.returncode != 0 and not cache.exists()
    time.sleep(3)
    assert not repo.late.exists()


DOCKER = """#!{python}
import json, os, sys
state_file, log = {state!r}, {log!r}
state, args = json.load(open(state_file)), sys.argv[1:]
with open(log, "a") as f:
    f.write(json.dumps({{"tool": "docker", "args": args, "cwd": os.getcwd(), "env": {{}}}}) + "\\n")
def value(prefix):
    return next((a[len(prefix):] for a in args if a.startswith(prefix)), None)
name = value("label=com.docker.compose.project=")
if args[0] == "context":
    print(state["host"])
elif args[0] == "version":
    sys.exit(0 if state["running"] else 1)
elif args[0] == "compose" and "config" in args:
    if state.get("broken"):
        sys.exit("DB_PASSWORD=hunter2 is wrong")
    print(json.dumps({{"name": state["name"], "services": {{"app": {{"build": {{"context": "."}}}}, "db": {{"image": "postgres"}}}}}}))
elif args[0] == "ps":
    for c in state["containers"]:
        if c["project"] == name:
            print(c["id"] + "\\t" + c["dir"])
elif args[0] == "images":
    print("\\n".join(i["id"] + "\\t" + i["id"] for i in state["images"] if i["project"] == name))
elif args[:2] == ["network", "ls"]:
    print("\\n".join(n["id"] for n in state["networks"] if n["project"] == name))
elif "rm" in args:
    kind = {{"rm": "containers", "rmi": "images", "network": "networks", "image": "images"}}[args[0]]
    state[kind] = [x for x in state[kind] if x["id"] not in args]
    json.dump(state, open(state_file, "w"))
"""


class Docker:
    def __init__(self, repo: Repo) -> None:
        self.repo, self.file = repo, repo.tmp / "docker.json"
        repo.write("compose.yaml", "services: {}\n")
        repo.commit()
        tool = repo.bin / "docker"
        tool.write_text(DOCKER.format(python=sys.executable, state=str(self.file), log=str(repo.calls_file)))
        tool.chmod(0o755)
        self.set(host="unix:///var/run/docker.sock", running=True, name="shop", networks=[{"id": "n1", "project": "shop"}],
                 containers=[self.container("c1", "shop", repo.root), self.container("c9", "other", repo.tmp)],
                 images=[{"id": "i1", "project": "shop"}, {"id": "i9", "project": "other"}])

    def container(self, ident: str, project: str, where: Path) -> dict[str, str]:
        return {"id": ident, "project": project, "dir": str(where)}

    def state(self) -> dict[str, Any]:
        return json.loads(self.file.read_text()) if self.file.exists() else {}

    def set(self, **values: Any) -> None:
        self.file.write_text(json.dumps({**self.state(), **values}))

    def ids(self) -> list[str]:
        state = self.state()
        return sorted(x["id"] for kind in ("containers", "images", "networks") for x in state[kind])


@pytest.fixture
def docker(repo: Repo) -> Docker:
    return Docker(repo)


def test_scan_lists_docker_objects_and_removes_none(repo: Repo, docker: Docker) -> None:
    data = repo.ok("scan")["docker"]
    assert data == [{"path": ".", "project": "shop", "containers": ["c1"], "images": ["i1"], "networks": ["n1"], "builds": True}]
    assert docker.ids() == ["c1", "c9", "i1", "i9", "n1"]


def test_clean_removes_only_this_projects_docker_objects(repo: Repo, docker: Docker) -> None:
    repo.ok("clean")
    assert docker.ids() == ["c9", "i9"]
    words = {a for c in repo.calls() for a in c["args"]}
    assert ["image", "rm", "i1"] in [c["args"] for c in repo.calls()], "by name and without force"
    assert not words & {"prune", "volume", "-v", "--volumes", "down"}


def test_a_project_with_the_same_name_in_another_folder_is_untouched(repo: Repo, docker: Docker) -> None:
    node(repo)
    repo.commit()
    repo.write("node_modules/a.js")
    docker.set(containers=[docker.container("c1", "shop", repo.root), docker.container("c2", "shop", repo.tmp / "elsewhere")])
    data = repo.bad("run")
    assert "elsewhere" in data["error"] and "shop" in data["error"]
    assert docker.ids() == ["c1", "c2", "i1", "i9", "n1"] and (repo.root / "node_modules").exists()
    assert not [c for c in repo.calls() if "build" in c["args"]]


@pytest.mark.parametrize("env", [{}, {"DOCKER_HOST": "ssh://prod.example.com"}])
def test_a_remote_docker_server_is_refused(repo: Repo, docker: Docker, env: dict[str, str]) -> None:
    if not env:
        docker.set(host="tcp://10.0.0.5:2376")
    assert "local" in repo.bad("run", **env)["error"]
    assert docker.ids() == ["c1", "c9", "i1", "i9", "n1"]


def test_docker_that_is_not_running_stops_before_anything_is_deleted(repo: Repo, docker: Docker) -> None:
    node(repo)
    repo.commit()
    repo.write("node_modules/a.js")
    docker.set(running=False)
    assert "not running" in repo.bad("clean")["error"]
    assert (repo.root / "node_modules").exists()


def test_a_broken_compose_file_is_reported_without_its_output(repo: Repo, docker: Docker) -> None:
    docker.set(broken=True)
    proc = repo.run("clean")
    assert proc.returncode == 1 and "compose" in proc.stdout.lower() and "hunter2" not in proc.stdout + proc.stderr


def test_verify_rebuilds_images_without_cache(repo: Repo, docker: Docker) -> None:
    data = repo.ok("run")
    assert "docker compose --profile * build --no-cache --pull" in repo.commands()
    assert [p["tool"] for p in data["projects"]] == ["docker"]


def test_docker_can_be_turned_off(repo: Repo, docker: Docker) -> None:
    repo.write(".fresh-start.json", '{"docker": false}')
    repo.commit()
    docker.set(running=False)
    assert repo.ok("run")["projects"] == []
    assert repo.calls() == []


def test_docker_is_not_needed_without_a_compose_file(repo: Repo) -> None:
    assert repo.ok("scan")["docker"] == []


def test_a_configured_folder_around_other_targets_is_deleted_once(repo: Repo) -> None:
    node(repo, "gen/app")
    repo.write(".gitignore", IGNORE + "gen/out/\n")
    repo.write(".fresh-start.json", '{"remove": ["gen/out", "gen/out/deep"]}')
    repo.commit()
    repo.write("gen/out/deep/x")
    assert paths(repo.ok("clean")["removed"]) == ["gen/out"]


@pytest.mark.parametrize("folder", [".agent-workspace", ".factory"])
def test_a_configured_folder_with_tandems_database_is_kept(repo: Repo, folder: str) -> None:
    repo.write(".gitignore", IGNORE + "gen/\n")
    repo.write(".fresh-start.json", '{"remove": ["gen"]}')
    repo.commit()
    database = repo.write(f"gen/{folder}/foundry.db")
    assert repo.bad("clean")["kept"][0]["reason"] == f"holds {folder}" and database.exists()


def test_a_workspace_that_keeps_its_specs_in_the_store_is_recognized(repo: Repo) -> None:
    (repo.root / "specs").rmdir()
    assert "from the agent workspace" in repo.bad("scan")["error"]
    repo.write(".factory/workspace.json", '{"authority": "store"}')
    assert repo.ok("scan")["remove"] == []


def test_cargo_builds_in_the_checkout_and_reports_every_failing_suite(repo: Repo) -> None:
    repo.write("Cargo.toml", "[package]\n")
    repo.write("Cargo.lock")
    repo.commit()
    repo.ok("verify", CARGO_TARGET_DIR="/old/target", CARGO_BUILD_TARGET_DIR="/old/target")
    assert repo.commands()[-1] == "cargo test --locked --no-fail-fast"
    assert not any("TARGET_DIR" in name for call in repo.calls() for name in call["env"])
