#!/usr/bin/env python3
"""Return a checkout to a clean, freshly built state before a phase starts. Local development only.

Stdlib only. JSON on stdout. Exit codes: 0 ok, 1 refused or failed, 2 invalid input.

  fresh_start.py [--root DIR] scan     {"root", "remove": [{path, kind, bytes}], "kept": [{path, reason}],
                                        "projects": [{path, tool}], "warnings"}. Deletes nothing.
  fresh_start.py [--root DIR] clean    Deletes what `scan` lists. {"removed", "kept", "freed_bytes"}.
                                        Exit 1 when something that should go had to be kept.
  fresh_start.py [--root DIR] verify   Installs from the lockfiles, builds and tests every project.
                                        {"result": "Passed"|"Failed", "projects", "seconds", "log"}.
  fresh_start.py [--root DIR] run [--record TASK.md]
                                        clean, then verify. --record writes the outcome to the
                                        `## Fresh Start Result` section of a Fresh Start task; without it,
                                        `result_text` holds the same lines.

--root is the top folder of a git checkout inside this project (default: the current folder).
--allow-shared continues although another active session works in the checkout; --session names your own.

A folder is deleted only when it has a known name, sits beside the manifest that explains it, is ignored
by git, holds no tracked file, and is not a symlink. Shared download caches, other worktrees, `.env` files
and `.agent-workspace` are never touched.

Docker: the containers, networks and locally built images of this checkout's own Compose projects are removed,
and rebuilt without cache. Volumes and pulled images stay. A remote Docker server is refused.

A committed `.fresh-start.json` can change the steps. Commands are argument lists and never use a shell:
  {"skip": ["demo"], "remove": ["generated"], "timeout_seconds": 3600, "docker": true,
   "projects": {"api": {"install": [["make", "deps"]], "build": [], "test": [["make", "test"]]}}}
"""
from __future__ import annotations

import argparse
import datetime
import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path, PurePosixPath
from typing import Any, NoReturn

CONFIG = ".fresh-start.json"
CONFIG_KEYS = {"skip", "remove", "projects", "timeout_seconds", "docker"}
STEPS = ("install", "build", "test")
DEFAULT_TIMEOUT = 3600
MAX_TIMEOUT = 6 * 3600
MIN_FREE_BYTES = 2_000_000_000
MAX_CONFIG_BYTES = 100_000
RESULT_SECTION = "Fresh Start Result"
FRESH_TITLE_RE = re.compile(r"^# t-\d{3}: Fresh Start:")
NOT_WALKED = {".git", ".agent-workspace", ".factory", "codebase-symlinks", "worktrees"}
NOT_BUILT = {"fixtures", "__fixtures__", "testdata", "templates", "examples"}
PROTECTED = NOT_WALKED | {"specs", "sprints", "knowledgebase", ".agents", ".claude", ".codex", ".gemini", ".opencode", ".github"}
CACHE_DIRS = {"__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache"}
DEPENDENCY_DIRS = {"node_modules", "vendor", ".venv", "venv"}
MANIFESTS: tuple[tuple[str, tuple[str, ...], tuple[str, ...]], ...] = (
    ("cargo", ("Cargo.toml",), ("target",)),
    ("node", ("package.json",),
     ("node_modules", ".next", ".nuxt", ".svelte-kit", ".turbo", ".parcel-cache", "dist", "build", "out", "coverage")),
    ("composer", ("composer.json",), ("vendor",)),
    ("python", ("pyproject.toml", "requirements.txt", "setup.py"),
     (".venv", "venv", ".tox", ".nox", "build", "dist", "htmlcov")),
    ("go", ("go.mod",), ()),
    ("gradle", ("build.gradle", "build.gradle.kts"), ("build", ".gradle")),
    ("maven", ("pom.xml",), ("target",)),
)
HARMLESS_REASONS = {"tracked"}
COMPOSE_FILES = ("compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml")
COMPOSE = ["docker", "compose", "--profile", "*"]
COMPOSE_NAME_RE = re.compile(r"^[a-z0-9][a-z0-9_-]*$")
PROJECT_LABEL = "com.docker.compose.project"


def fail(message: str, code: int = 2, **extra: Any) -> NoReturn:
    print(json.dumps({"error": message, **extra}))
    sys.exit(code)


def git(root: Path, *args: str, data: bytes | None = None) -> subprocess.CompletedProcess[bytes]:
    try:
        return subprocess.run(["git", "-C", str(root), *args], input=data, capture_output=True, check=False)
    except OSError:
        fail("git is not installed", 1)


def git_path(root: Path, *args: str) -> Path | None:
    proc = git(root, "rev-parse", *args)
    if proc.returncode != 0:
        return None
    path = Path(os.fsdecode(proc.stdout.rstrip(b"\n")))
    return (path if path.is_absolute() else root / path).resolve()


def main_checkout(root: Path) -> Path:
    common = git_path(root, "--git-common-dir")
    return common.parent if common is not None and common.name == ".git" else root


def project_folders() -> list[Path]:
    here = Path.cwd().resolve()
    workspace = next((d for d in (here, *here.parents)
                      if (d / "specs").is_dir() or (d / ".factory/workspace.json").is_file()), None)
    if workspace is None:
        return []
    folders = [workspace, main_checkout(workspace)]
    for base in list(folders):
        links = base / "codebase-symlinks"
        if links.is_dir():
            folders += [entry.resolve() for entry in links.iterdir() if entry.is_dir()]
    return folders


def check_root(value: str) -> Path:
    if os.environ.get("CI", "").strip().lower() not in ("", "0", "false"):
        fail("a fresh start is for local development only; CI already starts clean", 1)
    root = Path(value).resolve()
    top = git_path(root, "--show-toplevel") if root.is_dir() else None
    if top is None:
        fail(f"{root} is not a git checkout")
    if top != root:
        fail(f"--root must be the top folder of the checkout: {top}")
    folders = project_folders()
    if not folders:
        fail("run this from the agent workspace, which has a specs/ folder", 1)
    candidates = (root, main_checkout(root))
    if not any(c == f or f in c.parents for c in candidates for f in folders):
        fail(f"{root} is outside this project; link it in codebase-symlinks/ first", 1)
    return root


def relative_path(value: Any) -> str | None:
    if not isinstance(value, str) or not value or "\\" in value or "\0" in value:
        return None
    path = PurePosixPath(value)
    if path.is_absolute() or ".." in path.parts:
        return None
    return path.as_posix()


def load_config(root: Path) -> dict[str, Any]:
    path = root / CONFIG
    if not path.is_symlink() and not path.exists():
        return {"skip": [], "remove": [], "projects": {}, "timeout_seconds": DEFAULT_TIMEOUT, "docker": True}
    if path.is_symlink() or not path.is_file() or path.stat().st_size > MAX_CONFIG_BYTES:
        fail(f"{CONFIG} must be a small regular file")
    if git(root, "diff", "--quiet", "HEAD", "--", CONFIG).returncode != 0 or not tracked(root, [CONFIG]):
        fail(f"commit {CONFIG} first: only a committed version is used")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except ValueError:
        fail(f"{CONFIG} is not valid JSON")
    if not isinstance(data, dict) or set(data) - CONFIG_KEYS:
        fail(f"{CONFIG}: use only {', '.join(sorted(CONFIG_KEYS))}")
    config: dict[str, Any] = {"projects": {}}
    for key in ("skip", "remove"):
        values = data.get(key, [])
        cleaned = [relative_path(v) for v in values] if isinstance(values, list) else [None]
        if None in cleaned:
            fail(f"{CONFIG}: {key} takes paths inside the repository")
        config[key] = cleaned
    for rel in config["remove"]:
        parts = PurePosixPath(rel).parts
        if not parts or PROTECTED & set(parts) or any(p.startswith(".env") for p in parts):
            fail(f"{CONFIG}: {rel!r} is protected and cannot be removed")
    timeout = data.get("timeout_seconds", DEFAULT_TIMEOUT)
    if isinstance(timeout, bool) or not isinstance(timeout, int) or not 1 <= timeout <= MAX_TIMEOUT:
        fail(f"{CONFIG}: timeout_seconds is a whole number from 1 to {MAX_TIMEOUT}")
    config["timeout_seconds"] = timeout
    config["docker"] = data.get("docker", True)
    if not isinstance(config["docker"], bool):
        fail(f"{CONFIG}: docker is true or false")
    projects = data.get("projects", {})
    if not isinstance(projects, dict):
        fail(f"{CONFIG}: projects is an object")
    for name, steps in projects.items():
        rel = relative_path(name)
        if rel is None or not isinstance(steps, dict) or set(steps) - set(STEPS):
            fail(f"{CONFIG}: projects maps a folder to {', '.join(STEPS)}")
        for commands in steps.values():
            if not isinstance(commands, list) or not all(
                isinstance(c, list) and c and all(isinstance(a, str) and a and "\0" not in a for a in c) for c in commands
            ):
                fail(f"{CONFIG}: a command is a list of arguments, for example [\"npm\", \"test\"]")
        config["projects"][rel] = steps
    return config


def tracked(root: Path, paths: list[str]) -> set[str]:
    if not paths:
        return set()
    proc = git(root, "--literal-pathspecs", "ls-files", "-z", "--", *paths)
    files = [os.fsdecode(f) for f in proc.stdout.split(b"\0") if f]
    return {p for p in paths if any(f == p or f.startswith(p + "/") for f in files)}


def ignored(root: Path, paths: list[str]) -> set[str]:
    if not paths:
        return set()
    proc = git(root, "check-ignore", "-z", "--stdin", data=b"\0".join(os.fsencode(p) for p in paths))
    return {os.fsdecode(p) for p in proc.stdout.split(b"\0") if p}


def under(path: str, folders: list[str]) -> bool:
    return any(f == "." or path == f or path.startswith(f + "/") for f in folders)


def walk(root: Path, skip: list[str]) -> tuple[list[tuple[str, str]], dict[str, set[str]]]:
    """The deletable folders by path and kind, and the file names of every folder that has a manifest."""
    found: list[tuple[str, str]] = []
    manifests: dict[str, set[str]] = {}
    names = {name for _, files, _ in MANIFESTS for name in files} | set(COMPOSE_FILES)
    for current, dirs, files in os.walk(root, followlinks=False):
        rel = Path(current).relative_to(root).as_posix()
        if rel != "." and (".git" in dirs or ".git" in files):
            dirs[:] = []
            continue
        removable = {d for _, wanted, folders in MANIFESTS if set(wanted) & set(files) for d in folders}
        if names & set(files):
            manifests[rel] = set(files)
        keep = []
        for name in sorted(dirs):
            path = name if rel == "." else f"{rel}/{name}"
            if name in NOT_WALKED or under(path, skip):
                continue
            egg_info = name.endswith(".egg-info") and "python" in {k for k, w, _ in MANIFESTS if set(w) & set(files)}
            if name in CACHE_DIRS:
                found.append((path, "cache"))
            elif name in removable or egg_info:
                found.append((path, "dependencies" if name in DEPENDENCY_DIRS else "build"))
            elif name not in DEPENDENCY_DIRS and not (Path(current) / name).is_symlink():
                keep.append(name)
        dirs[:] = keep
    return found, manifests


def folder_facts(path: Path, kind: str) -> tuple[int, str | None]:
    total, reason = 0, None
    if not path.is_dir():
        return path.lstat().st_blocks * 512, None
    for current, dirs, files in os.walk(path, followlinks=False):
        if ".git" in dirs or ".git" in files:
            reason = "holds a git checkout"
        reason = next((f"holds {d}" for d in (".agent-workspace", ".factory") if d in dirs), reason)
        for name in files:
            may_hold_env = kind == "configured" or (kind == "build" and path.name in ("dist", "build", "out"))
            if may_hold_env and name.startswith(".env"):
                reason = reason or f"holds {name}"
            try:
                total += os.lstat(os.path.join(current, name)).st_blocks * 512
            except OSError:
                continue
    return total, reason


def scan(root: Path, config: dict[str, Any]) -> dict[str, Any]:
    found, manifests = walk(root, config["skip"])
    known = {path for path, _ in found}
    for rel in config["remove"]:
        path = root / rel
        if rel not in known and (path.exists() or path.is_symlink()):
            found.append((rel, "configured"))
    folders = [path for path, _ in found]
    found = [(path, kind) for path, kind in found if not under(path, [f for f in folders if f != path])]
    names = [path for path, _ in found]
    tracked_paths, ignored_paths = tracked(root, names), ignored(root, names)
    remove: list[dict[str, Any]] = []
    kept: list[dict[str, str]] = []
    for rel, kind in sorted(found):
        path = root / rel
        reason: str | None = None
        size = 0
        if path.is_symlink() or path.parent.resolve() != root / PurePosixPath(rel).parent:
            reason = "symlink"
        elif rel in tracked_paths:
            reason = "tracked"
        elif rel not in ignored_paths:
            reason = "not ignored by git"
        elif Path(sys.prefix).resolve().is_relative_to(path):
            reason = "this script is running from it"
        else:
            size, reason = folder_facts(path, kind)
        if reason is None:
            remove.append({"path": rel, "kind": kind, "bytes": size})
        elif kind != "cache":
            kept.append({"path": rel, "reason": reason})
    return {"remove": remove, "kept": kept, "manifests": manifests}


def delete(path: Path) -> None:
    if not path.is_dir():
        path.unlink()
        return
    for current, _, _ in os.walk(path, followlinks=False):
        mode = os.lstat(current).st_mode
        if stat.S_IMODE(mode) & 0o700 != 0o700:
            os.chmod(current, stat.S_IMODE(mode) | 0o700)
    shutil.rmtree(path)


def clean(root: Path, config: dict[str, Any]) -> dict[str, Any]:
    plan = scan(root, config)
    removed, kept = [], list(plan["kept"])
    for item in plan["remove"]:
        path = root / item["path"]
        if path.is_symlink() or path.parent.resolve() != root / PurePosixPath(item["path"]).parent:
            kept.append({"path": item["path"], "reason": "symlink"})
            continue
        try:
            delete(path)
            removed.append(item)
        except OSError as error:
            kept.append({"path": item["path"], "reason": f"could not be deleted: {error.strerror}"})
    return {
        "removed": removed, "kept": kept, "freed_bytes": sum(i["bytes"] for i in removed),
        "ok": all(k["reason"] in HARMLESS_REASONS for k in kept),
    }


def read_json(path: Path) -> dict[str, Any]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def node_steps(folder: Path, files: set[str]) -> dict[str, list[list[str]]] | str:
    package = read_json(folder / "package.json")
    scripts = package.get("scripts") if isinstance(package.get("scripts"), dict) else {}
    if "pnpm-lock.yaml" in files:
        tool, install = "pnpm", ["pnpm", "install", "--frozen-lockfile"]
    elif "yarn.lock" in files:
        modern = ".yarnrc.yml" in files
        tool, install = "yarn", ["yarn", "install", "--immutable" if modern else "--frozen-lockfile"]
    elif files & {"bun.lock", "bun.lockb"}:
        tool, install = "bun", ["bun", "install", "--frozen-lockfile"]
    elif files & {"package-lock.json", "npm-shrinkwrap.json"}:
        tool, install = "npm", ["npm", "ci"]
    elif any(package.get(k) for k in ("dependencies", "devDependencies", "optionalDependencies")):
        return "package.json has dependencies but no lockfile"
    else:
        tool, install = "npm", []
    steps: dict[str, list[list[str]]] = {"install": [install] if install else []}
    for step in ("build", "test"):
        command = scripts.get(step)
        real = isinstance(command, str) and "no test specified" not in command
        steps[step] = [[tool, "run", step]] if real else []
    return steps


def python_steps(folder: Path, files: set[str]) -> dict[str, list[list[str]]] | str:
    text = ""
    for name in ("pyproject.toml", "requirements.txt"):
        if name in files:
            text += (folder / name).read_text(encoding="utf-8", errors="replace")
    has_pytest = "pytest" in text
    if "uv.lock" in files:
        return {"install": [["uv", "sync", "--frozen"]], "build": [],
                "test": [["uv", "run", "--frozen", "pytest"]] if has_pytest else []}
    if "poetry.lock" in files:
        return {"install": [["poetry", "install"]], "build": [], "test": [["poetry", "run", "pytest"]] if has_pytest else []}
    if "requirements.txt" in files:
        python = ".venv/bin/python"
        return {"install": [["python3", "-m", "venv", ".venv"], [python, "-m", "pip", "install", "-r", "requirements.txt"]],
                "build": [], "test": [[python, "-m", "pytest"]] if has_pytest else []}
    if re.search(r"^dependencies\s*=\s*\[\s*[\"'\n]", text, re.MULTILINE) or "[dependency-groups]" in text:
        return "pyproject.toml has dependencies but no lockfile"
    return {step: [] for step in STEPS}


def default_steps(tool: str, folder: Path, files: set[str]) -> dict[str, list[list[str]]] | str:
    if tool == "cargo":
        if "Cargo.lock" not in files:
            return "Cargo.toml has no lockfile"
        return {"install": [["cargo", "fetch", "--locked"]], "build": [["cargo", "build", "--locked"]],
                "test": [["cargo", "test", "--locked", "--no-fail-fast"]]}
    if tool == "node":
        return node_steps(folder, files)
    if tool == "composer":
        package = read_json(folder / "composer.json")
        if "composer.lock" not in files:
            return "composer.json has no lockfile" if package.get("require") or package.get("require-dev") else {s: [] for s in STEPS}
        scripts = package.get("scripts") if isinstance(package.get("scripts"), dict) else {}
        test = [["composer", "run-script", "test"]] if "test" in scripts else (
            [["vendor/bin/phpunit"]] if files & {"phpunit.xml", "phpunit.xml.dist"} else [])
        return {"install": [["composer", "install", "--no-interaction", "--prefer-dist"]], "build": [], "test": test}
    if tool == "python":
        return python_steps(folder, files)
    if tool == "go":
        return {"install": [["go", "mod", "download"]], "build": [["go", "build", "./..."]], "test": [["go", "test", "./..."]]}
    if tool == "gradle":
        return {"install": [], "build": [["./gradlew" if "gradlew" in files else "gradle", "build", "--no-build-cache"]], "test": []}
    return {"install": [], "build": [["./mvnw" if "mvnw" in files else "mvn", "-B", "verify"]], "test": []}


LOCKS = {
    "cargo": {"Cargo.lock"}, "composer": {"composer.lock"}, "python": {"uv.lock", "poetry.lock"},
    "node": {"package-lock.json", "npm-shrinkwrap.json", "pnpm-lock.yaml", "yarn.lock", "bun.lock", "bun.lockb"},
    "go": {"go.mod"}, "gradle": {"settings.gradle", "settings.gradle.kts"}, "maven": {"pom.xml"},
}


def find_projects(root: Path, manifests: dict[str, set[str]], config: dict[str, Any]) -> list[dict[str, Any]]:
    projects: list[dict[str, Any]] = []
    known = tracked(root, [f if d == "." else f"{d}/{f}" for d, files in manifests.items()
                           for f in files if any(f in names for _, names, _ in MANIFESTS)])
    for rel in sorted({*manifests, *config["projects"]}, key=lambda r: ("" if r == "." else r)):
        files, custom = manifests.get(rel, set()), config["projects"].get(rel)
        parents = [p.as_posix() for p in PurePosixPath(rel).parents] if rel != "." else []
        if custom is None and NOT_BUILT & set(PurePosixPath(rel).parts):
            continue
        tools = [tool for tool, names, _ in MANIFESTS
                 if any((n if rel == "." else f"{rel}/{n}") in known for n in names if n in files)]
        for tool in tools or ([""] if custom else []):
            covered = tool and not (LOCKS[tool] & files and tool not in ("go", "maven")) and any(
                LOCKS[tool] & manifests.get(p, set()) for p in parents)
            if covered and custom is None and tool != "go":
                continue
            steps = default_steps(tool, root / rel, files) if tool else {s: [] for s in STEPS}
            error = None
            if isinstance(steps, str):
                error, steps = steps, {s: [] for s in STEPS}
                if custom is not None and "install" in custom:
                    error = None
            if custom is not None:
                steps = {**steps, **custom} if tool == (tools or [""])[0] else {s: [] for s in STEPS}
            if error or any(steps.values()):
                projects.append({"path": rel, "tool": tool or "configured", "steps": steps, "error": error})
    return projects


def docker_output(args: list[str], cwd: Path, problem: str) -> str:
    try:
        proc = subprocess.run(["docker", *args], cwd=cwd, capture_output=True, text=True, timeout=60, check=False)
    except FileNotFoundError:
        fail(f"Docker is not installed; install it, or set \"docker\": false in {CONFIG}", 1)
    except subprocess.TimeoutExpired:
        fail(f"{problem}: Docker did not answer", 1)
    if proc.returncode != 0:
        fail(problem, 1)
    return proc.stdout


def docker_projects(root: Path, manifests: dict[str, set[str]], config: dict[str, Any]) -> list[dict[str, Any]]:
    """This checkout's Compose projects, matched by project name and working folder. Refuses a shared name."""
    if not config["docker"]:
        return []
    files = [name if rel == "." else f"{rel}/{name}" for rel, found in manifests.items()
             for name in COMPOSE_FILES if name in found and not NOT_BUILT & set(PurePosixPath(rel).parts)]
    folders = sorted({PurePosixPath(f).parent.as_posix() for f in tracked(root, files)})
    if not folders:
        return []
    host = os.environ.get("DOCKER_HOST") or docker_output(
        ["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"], root, "cannot read the Docker context").strip()
    if not host.startswith(("unix://", "npipe://")):
        fail("only a local Docker server can be cleaned, and the current one is remote", 1)
    docker_output(["version", "--format", "{{.Server.Version}}"], root,
                  f"Docker is not running; start it, or set \"docker\": false in {CONFIG}")
    projects = []
    for rel in folders:
        folder = root / rel
        text = docker_output([*COMPOSE[1:], "config", "--format", "json"], folder,
                             f"the Compose file in {rel} is not valid; run `docker compose config` there to see why")
        try:
            model = json.loads(text)
            name, services = model["name"], model.get("services") or {}
        except (ValueError, KeyError, TypeError):
            fail(f"cannot read the Compose project in {rel}", 1)
        if not COMPOSE_NAME_RE.match(name):
            fail(f"unexpected Compose project name in {rel}", 1)
        label = ["--filter", f"label={PROJECT_LABEL}={name}"]
        rows = docker_output(["ps", "-a", "--no-trunc", *label, "--format",
                              f'{{{{.ID}}}}\t{{{{.Label "{PROJECT_LABEL}.working_dir"}}}}'], root, "cannot list containers")
        containers = []
        for row in rows.splitlines():
            ident, _, where = row.partition("\t")
            if not where or Path(where).resolve() != folder.resolve():
                fail(f"the Compose project name {name!r} is also used by {where or 'an unknown folder'}; remove that project's "
                     f"containers, give one of them another name, or set \"docker\": false in {CONFIG}", 1)
            containers.append(ident)
        projects.append({
            "path": rel, "project": name, "containers": containers,
            "images": sorted({i.split("\t")[1 if "<none>" in i else 0] for i in docker_output(
                ["images", *label, "--format", "{{.Repository}}:{{.Tag}}\t{{.ID}}"], root, "cannot list images").splitlines() if i}),
            "networks": docker_output(["network", "ls", "-q", "--no-trunc", *label], root, "cannot list networks").split(),
            "builds": any(isinstance(s, dict) and s.get("build") for s in services.values()),
        })
    return projects


def clean_docker(root: Path, projects: list[dict[str, Any]]) -> None:
    for project in projects:
        for command, key in ((["rm", "--force"], "containers"), (["network", "rm"], "networks"), (["image", "rm"], "images")):
            if project[key]:
                docker_output([*command, *project[key]], root, f"cannot remove the {key} of {project['project']}")


def cache_env(cache: str) -> dict[str, str]:
    flags = f"{os.environ.get('GOFLAGS', '')} -modcacherw".strip()
    return {
        "npm_config_cache": f"{cache}/npm", "npm_config_store_dir": f"{cache}/pnpm", "YARN_CACHE_FOLDER": f"{cache}/yarn",
        "BUN_INSTALL_CACHE_DIR": f"{cache}/bun", "COMPOSER_CACHE_DIR": f"{cache}/composer", "UV_CACHE_DIR": f"{cache}/uv",
        "PIP_CACHE_DIR": f"{cache}/pip", "GOMODCACHE": f"{cache}/gomod", "GOCACHE": f"{cache}/gobuild", "GOFLAGS": flags,
    }


def stop_group(proc: subprocess.Popen[bytes]) -> None:
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(proc.pid, sig)
        except (ProcessLookupError, PermissionError):
            break
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            continue
    proc.wait()


def run_command(command: list[str], cwd: Path, env: dict[str, str], log: Any, timeout: int) -> tuple[bool, str]:
    log.write(f"\n$ {json.dumps(command)}  (in {cwd})\n".encode())
    log.flush()
    try:
        proc = subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                start_new_session=True)
    except FileNotFoundError:
        return False, f"{command[0]} is not installed"
    except OSError as error:
        return False, f"{command[0]} could not start: {error.strerror}"
    try:
        code = proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        stop_group(proc)
        return False, f"stopped at the time limit of {timeout} seconds"
    except BaseException:
        stop_group(proc)
        raise
    return code == 0, "" if code == 0 else f"exit code {code}"


def open_log(root: Path) -> tuple[Path, Any]:
    folder = git_path(root, "--git-path", "fresh-start")
    if folder is None:
        fail("cannot find the checkout's git folder", 1)
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    handle, name = tempfile.mkstemp(prefix=f"{stamp}-", suffix=".log", dir=folder)
    return Path(name), os.fdopen(handle, "wb")


def verify(root: Path, config: dict[str, Any]) -> dict[str, Any]:
    _, manifests = walk(root, config["skip"])
    projects = find_projects(root, manifests, config)
    projects += [{"path": d["path"], "tool": "docker", "error": None,
                  "steps": {"install": [], "build": [[*COMPOSE, "build", "--no-cache", "--pull"]], "test": []}}
                 for d in docker_projects(root, manifests, config) if d["builds"]]
    free = shutil.disk_usage(root).free
    if free < MIN_FREE_BYTES:
        fail(f"only {human(free)} free on this disk; a rebuild needs more", 1)
    log_path, log = open_log(root)
    cache = tempfile.mkdtemp(prefix="fresh-start-cache-")
    env = {**os.environ, **cache_env(cache)}
    for name in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"):
        env.pop(name, None)
    started = time.monotonic()
    report: list[dict[str, Any]] = []
    try:
        with log:
            for project in projects:
                entry: dict[str, Any] = {"path": project["path"], "tool": project["tool"], "result": "Passed", "commands": []}
                if project["error"]:
                    entry.update(result="Failed", error=project["error"])
                for command in [] if project["error"] else [c for step in STEPS for c in project["steps"][step]]:
                    begun = time.monotonic()
                    print(f"[fresh start] {project['path']}: {' '.join(command)}", file=sys.stderr, flush=True)
                    passed, why = run_command(command, root / project["path"], env, log, config["timeout_seconds"])
                    entry["commands"].append({
                        "command": command, "ok": passed, "seconds": round(time.monotonic() - begun, 1),
                        **({"error": why} if why else {}),
                    })
                    if not passed:
                        entry["result"] = "Failed"
                        break
                report.append(entry)
    finally:
        shutil.rmtree(cache, ignore_errors=True)
    passed = all(p["result"] == "Passed" for p in report)
    return {
        "result": "Passed" if passed else "Failed", "projects": report,
        "seconds": round(time.monotonic() - started, 1), "log": str(log_path),
    }


def human(size: float) -> str:
    for unit in ("B", "KB", "MB", "GB"):
        if size < 1000 or unit == "GB":
            return f"{size:.0f} {unit}" if unit in ("B", "KB") else f"{size:.1f} {unit}"
        size /= 1000
    return ""


class StoredTask:
    """A task in the workspace database, for a workspace that has no `specs/` files."""

    def __init__(self, workspace: Path, doc_id: str) -> None:
        self.workspace, self.name, self.doc_id = workspace, PurePosixPath(doc_id).name, doc_id
        self.revision = 0

    def tandem(self, *args: str) -> str:
        from specs import _resolve_tandem_binary

        binary = _resolve_tandem_binary()
        if not binary:
            raise OSError("tandem is required to reach the database; install it or run ./run.sh")
        proc = subprocess.run([binary, "spec", *args, "--root", str(self.workspace)], capture_output=True, text=True)
        if proc.returncode != 0:
            raise OSError(f"{self.doc_id}: {(proc.stderr or proc.stdout).strip()}")
        return proc.stdout

    def read_text(self) -> str:
        document = json.loads(self.tandem("read", self.doc_id))
        self.revision = document["revision"]
        return document["body"]

    def write_text(self, text: str) -> None:
        with tempfile.NamedTemporaryFile("w", encoding="utf-8", suffix=".md") as file:
            file.write(text)
            file.flush()
            self.tandem("write", self.doc_id, "--file", file.name, "--base-revision", str(self.revision))


class TaskFile:
    def __init__(self, path: Path) -> None:
        self.path, self.name = path, path.name

    def read_text(self) -> str:
        return self.path.read_text(encoding="utf-8")

    def write_text(self, text: str) -> None:
        handle, name = tempfile.mkstemp(dir=self.path.parent, prefix=".fresh-start-")
        with os.fdopen(handle, "w", encoding="utf-8") as out:
            out.write(text)
        shutil.copymode(self.path, name)
        os.replace(name, self.path)


def record_target(value: str) -> TaskFile | StoredTask:
    sys.dont_write_bytecode = True
    from specs import _uses_store_authority

    path = Path(value).resolve()
    folder = Path.cwd().resolve()
    workspace = next((d for d in (folder, *folder.parents)
                      if (d / "specs").is_dir() or (d / ".factory/workspace.json").is_file()), None)
    refusal = "--record takes a task file under specs/"
    if workspace is None or not path.is_relative_to(workspace / "specs"):
        fail(refusal)
    target: TaskFile | StoredTask
    if _uses_store_authority(["--root", str(workspace)]):
        target = StoredTask(workspace, path.relative_to(workspace).as_posix())
    elif path.is_file():
        target = TaskFile(path)
    else:
        fail(refusal)
    try:
        text = target.read_text()
    except (OSError, ValueError, KeyError) as error:
        fail(str(error))
    if not FRESH_TITLE_RE.match(text):
        fail(f"{target.name} is not a Fresh Start task")
    return target


def result_lines(root: Path, report: dict[str, Any]) -> list[str]:
    head = git(root, "rev-parse", "--short", "HEAD").stdout.decode().strip() or "no commit"
    minutes, seconds = divmod(round(report.get("seconds", 0)), 60)
    lines = [
        f"- **Result** (`{main_checkout(root).name}`): {report['result']} on {datetime.date.today().isoformat()} at "
        f"`{head}`, {minutes} min {seconds} s, {human(report['freed_bytes'])} removed",
    ]
    for item in report["kept"]:
        lines.append(f"  - kept `{item['path']}`: {item['reason']}")
    for project in report.get("projects", []):
        if project.get("error"):
            lines.append(f"  - `{project['path']}`: {project['error']}")
        for command in project["commands"]:
            outcome = "passed" if command["ok"] else f"failed, {command['error']}"
            text = " ".join(command["command"]).replace("`", "'").replace("\n", " ")
            lines.append(f"  - `{project['path']}`: `{text}` {outcome} ({command['seconds']} s)")
    return lines


def record(target: TaskFile | StoredTask, root: Path, report: dict[str, Any]) -> None:
    text = target.read_text()
    lines = result_lines(root, report)
    label = lines[0].split(":", 1)[0]
    match = re.search(rf"^## {RESULT_SECTION}\n(.*?)(?=^## |\Z)", text, re.MULTILINE | re.DOTALL)
    blocks = re.findall(r"^- \*\*Result\*\*.*(?:\n  .*)*", match.group(1), re.MULTILINE) if match else []
    others = [b for b in blocks if b.split(":", 1)[0] != label]
    section = f"## {RESULT_SECTION}\n" + "\n".join([*others, *lines]) + "\n\n"
    if match:
        text = text[:match.start()] + section + text[match.end():]
    else:
        at = text.find("\n## Status")
        text = text.rstrip("\n") + "\n\n" + section if at < 0 else text[:at + 1] + section + text[at + 1:]
    target.write_text(text)


def other_sessions(root: Path, session: str | None) -> tuple[list[str], list[str]]:
    mine = session or os.environ.get("TANDEM_SESSION_ID", "")
    coord = Path(__file__).resolve().parents[2] / "agent-coordination/scripts/coord.py"
    try:
        proc = subprocess.run([sys.executable, str(coord), "overview"], capture_output=True, text=True, timeout=15, check=True)
        overview = json.loads(proc.stdout)
        sessions = overview["sessions"]
        stale = {s["id"] for s in sessions if s.get("stale")}
        used = [(s["id"], s.get("worktree") or s.get("cwd")) for s in sessions]
        used += [(c["session"], c.get("worktree")) for c in overview["claims"]]
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, AttributeError):
        return [], ["agent-coordination is unavailable; other sessions were not checked"]
    busy = {who for who, where in used if where and who != mine and who not in stale and Path(where).resolve() == root}
    return sorted(busy), []


def refuse_shared(root: Path, allowed: bool, session: str | None) -> list[str]:
    busy, warnings = other_sessions(root, session)
    if busy and not allowed:
        fail("another session is working in this checkout. If one of these is you, pass --session with your id; "
             "otherwise ask the user before using --allow-shared", 1, sessions=busy)
    return warnings


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", default=".")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("scan")
    commands.add_parser("verify")
    for name in ("clean", "run"):
        command = commands.add_parser(name)
        command.add_argument("--allow-shared", action="store_true")
        command.add_argument("--session", help="this session's agent-coordination id")
        if name == "run":
            command.add_argument("--record", metavar="TASK.md")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    root = check_root(args.root)
    config = load_config(root)
    target = record_target(args.record) if getattr(args, "record", None) else None
    if args.command == "scan":
        found = scan(root, config)
        projects = find_projects(root, found["manifests"], config)
        print(json.dumps({
            "root": str(root), "remove": found["remove"], "kept": found["kept"],
            "projects": [{k: p[k] for k in ("path", "tool", "steps", "error")} for p in projects],
            "docker": docker_projects(root, found["manifests"], config),
        }))
        return
    if args.command == "verify":
        report = {"root": str(root), **verify(root, config)}
        print(json.dumps(report))
        sys.exit(0 if report["result"] == "Passed" else 1)
    warnings = refuse_shared(root, args.allow_shared, args.session)
    docker = docker_projects(root, walk(root, config["skip"])[1], config)
    cleaned = clean(root, config)
    clean_docker(root, docker)
    ok = cleaned.pop("ok")
    removed_docker = [{k: d[k] for k in ("path", "project", "containers", "images", "networks")} for d in docker]
    report = {"root": str(root), **cleaned, "docker": removed_docker, "warnings": warnings}
    if args.command == "run":
        report.update(verify(root, config) if ok else {"result": "Failed", "projects": []})
        ok = ok and report["result"] == "Passed"
        report["result_text"] = "\n".join(result_lines(root, report))
        if target is not None:
            try:
                record(target, root, report)
            except (OSError, ValueError, KeyError) as error:
                report["record_error"] = str(error)
                ok = False
    print(json.dumps(report))
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
