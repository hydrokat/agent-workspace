#!/usr/bin/env python3
"""Manage sprint lifecycle, RICE & MoSCoW prioritization, and collision-free work.

Stdlib only. JSON on stdout. Exit codes: 0 ok, 1 conflict/gate/locked, 2 invalid input.
"""
from __future__ import annotations

import argparse
import datetime
import html
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zlib
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any, NoReturn

SPRINT_NUM_RE = re.compile(r"^\d{3}$")
SPRINT_DIR_RE = re.compile(r"^s-(\d{3})(?:-([a-z0-9][a-z0-9-]{0,47}))?$")
SLUG_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,47}$")
PHASE_RE = re.compile(r"^p-\d{3}-[a-z0-9-]{1,48}$")
TASK_RE = re.compile(r"^t-\d{3}$")
FIELD_RE = re.compile(r"\{\{([a-z_]+)\}\}")
PLACEHOLDER_RE = re.compile(r"\[[A-Za-z0-9_\-\s]{3,}\]")
SCRIPT_TAG_RE = re.compile(r"<\s*script\b", re.IGNORECASE)
JAVASCRIPT_URL_RE = re.compile(r"javascript\s*:", re.IGNORECASE)
EVENT_HANDLER_RE = re.compile(r"\bon[a-z]+\s*=", re.IGNORECASE)
EXTERNAL_RESOURCE_RE = re.compile(r"<\s*(?:link|script)[^>]+(?:href|src)\s*=\s*[\"']https?://", re.IGNORECASE)

VALID_STATUSES = ("open", "locked", "closed", "planned")
VALID_MOSCOW = ("Must Have", "Should Have", "Could Have", "Won't Have")
VALID_IMPACT = (3.0, 2.0, 1.0, 0.5, 0.25)
VALID_CONFIDENCE = (1.0, 0.8, 0.5)

DEFAULT_CAPACITY_DAYS = 10.0
SPRINT_WINDOW_DAYS = 14
PHASE_SPLIT_DAYS = 5.0
PHASE_SPLIT_TASKS = 12

HTML_DOCS = (
    "business-requirements-document.html",
    "functional-requirements-document.html",
    "functional-specification-document.html",
)

CLOSING_DOCS = {
    "sprint-retrospective.html": "Sprint Retrospective",
    "minutes-of-the-meeting.html": "Minutes of the Meeting",
}
TEMPLATE_PLACEHOLDER_RE = re.compile(r"\[[^\]\n]+\]")
SECTION_ID_RE = re.compile(r'<section id="([a-z-]+)">')

CLEANUP_LOG = "cleanup-log.md"
CLEANUP_LOG_HEADER = """# Cleanup Log

Written by `sprints.py cleanup`. Sprint and phase numbering reads this file, so keep every row.
Restore an entry with `git checkout <commit> -- sprints/<name>` or `git checkout <commit> -- specs/<name>`.

| Deleted | Kind | Name | Title | Closed | Commit |
|---|---|---|---|---|---|
"""
CLEANUP_ROW_RE = re.compile(r"^\| \d{4}-\d{2}-\d{2} \| (?:sprint|phase) \| ([sp]-(\d{3})[a-z0-9-]*) \|", re.MULTILINE)
CLOSED_AT_RE = re.compile(r"^(\d{4}-\d{2}-\d{2})(?: (\d{2}:\d{2}:\d{2}))?: Closed sprint")
RANGE_RE = re.compile(r"([1-9]\d{0,3})([dwmy])")
RANGE_DAYS = {"d": 1, "w": 7, "m": 30, "y": 365}
MAX_RANGE_DAYS = 3650
FILE_MANAGER_METADATA = (".DS_Store", "Thumbs.db", "desktop.ini")

HOT_FILES = (
    "CHANGELOG.md", "package.json", "package-lock.json", "yarn.lock", "pnpm-lock.yaml", "uv.lock",
    "poetry.lock", "Cargo.lock", "composer.lock", "Gemfile.lock", "go.sum", "test/pack.test.js",
)


def fail(message: str, code: int = 2, **extra: Any) -> NoReturn:
    print(json.dumps({"error": message, **extra}))
    sys.exit(code)


def emit(data: dict[str, Any]) -> None:
    print(json.dumps(data))


def write_atomic(target: Path, content: str) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=target.parent, prefix=".tmp-sprints-")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(content)
        os.replace(tmp, target)
    except Exception:
        if os.path.exists(tmp):
            os.remove(tmp)
        raise


def find_workspace_root(root_arg: str | None) -> Path:
    if root_arg:
        p = Path(root_arg).resolve()
        if not p.is_dir():
            fail(f"specified workspace root does not exist: {root_arg}", 2)
        return p
    here = Path.cwd().resolve()
    for candidate in (here, *here.parents):
        if (candidate / "specs").is_dir() or (candidate / ".agent-workspace").is_dir():
            return candidate
    return here


def find_sprints_dir(root: Path) -> Path:
    sprints = root / "sprints"
    sprints.mkdir(parents=True, exist_ok=True)
    return sprints


def safe_relative_path(target: Path, base: Path) -> bool:
    try:
        target.resolve().relative_to(base.resolve())
        return True
    except ValueError:
        return False


def get_specs_script(root: Path) -> Path | None:
    candidate = root / ".agents/skills/spec-planner/scripts/specs.py"
    if candidate.is_file():
        return candidate
    pkg_candidate = root / "templates/skills/spec-planner/scripts/specs.py"
    if pkg_candidate.is_file():
        return pkg_candidate
    bundled = Path(__file__).resolve().parents[2] / "spec-planner/scripts/specs.py"
    if bundled.is_file():
        return bundled
    return None


def get_coord_script(root: Path) -> Path | None:
    candidate = root / ".agents/skills/agent-coordination/scripts/coord.py"
    if candidate.is_file():
        return candidate
    pkg_candidate = root / "templates/skills/agent-coordination/scripts/coord.py"
    if pkg_candidate.is_file():
        return pkg_candidate
    bundled = Path(__file__).resolve().parents[2] / "agent-coordination/scripts/coord.py"
    if bundled.is_file():
        return bundled
    return None


@dataclass
class PhaseScope:
    phase: str
    title: str
    moscow: str
    reach: float
    impact: float
    confidence: float
    effort: float
    rice_score: float
    spec_link: str
    tasks: list[str] = field(default_factory=list)


def scoped_tasks(phase: PhaseScope, show_tasks: list[dict[str, Any]]) -> list[dict[str, Any]]:
    if not phase.tasks:
        return show_tasks
    task_set = set(phase.tasks)
    return [t for t in show_tasks if t.get("id") in task_set]


@dataclass
class SprintModel:
    sprint_id: str
    number: str
    slug: str
    title: str
    status: str
    start_date: str
    end_date: str
    capacity_days: float
    committed_effort: float
    phases: list[PhaseScope]
    deliverables: list[str]
    audit_log: list[str]
    path: Path
    custom_sections: dict[str, str] = field(default_factory=dict)


def parse_sprint_md(sprint_dir: Path) -> SprintModel:
    sprint_file = sprint_dir / "sprint.md"
    if not sprint_file.is_file():
        fail(f"sprint file not found: {sprint_file}", 1)

    content = sprint_file.read_text(encoding="utf-8")
    lines = content.splitlines()

    title = sprint_dir.name
    first_line = lines[0] if lines else ""
    if first_line.startswith("# Sprint "):
        title = first_line.partition(":")[2].strip() or title

    m = SPRINT_DIR_RE.match(sprint_dir.name)
    num = m.group(1) if m else "000"
    slug = m.group(2) if m and m.group(2) else ""

    status = "open"
    start_date = ""
    end_date = ""
    capacity_days = DEFAULT_CAPACITY_DAYS
    committed_effort = 0.0
    declared_effort: float | None = None

    in_audit = False
    in_scope_table = False
    audit_log: list[str] = []
    phases: list[PhaseScope] = []

    custom_sections: dict[str, str] = {}
    current_custom_heading: str | None = None
    current_custom_lines: list[str] = []

    MANAGED_SECTIONS = {
        "metadata",
        "prioritized scope (moscow & rice)",
        "prioritized scope",
        "scope",
        "deliverables",
        "mandatory & auto-included items",
        "deferred backlog (won't have)",
        "lock & audit log",
        "audit log",
    }

    for line in lines:
        stripped = line.strip()
        if stripped.startswith("## "):
            heading = stripped[3:].strip()
            if current_custom_heading and current_custom_lines:
                custom_sections[current_custom_heading] = "\n".join(current_custom_lines).strip()
            current_custom_heading = None
            current_custom_lines = []

            in_audit = heading.lower() in ("lock & audit log", "audit log")
            in_scope_table = heading.lower() in ("prioritized scope (moscow & rice)", "prioritized scope", "scope")

            if heading.lower() not in MANAGED_SECTIONS:
                current_custom_heading = heading
            continue

        if current_custom_heading is not None:
            current_custom_lines.append(line)

        if in_audit:
            if stripped.startswith("- "):
                audit_log.append(stripped[2:].strip())
            continue

        if in_scope_table:
            if stripped.startswith("|") and not stripped.startswith("|---") and not stripped.startswith("| Phase"):
                cols = [c.strip() for c in stripped.strip("|").split("|")]
                if len(cols) >= 8:
                    p_name = cols[0]
                    if p_name in ("None", "-", "") or p_name.startswith("[") or p_name.startswith("{{"):
                        continue
                    p_title = cols[1]
                    p_moscow = cols[2]
                    try:
                        p_reach = float(cols[3])
                        p_impact = float(cols[4])
                        p_conf = float(cols[5])
                        p_effort = float(cols[6].rstrip("d"))
                        p_rice = float(cols[7])
                    except ValueError:
                        p_reach, p_impact, p_conf, p_effort, p_rice = 100.0, 1.0, 0.8, 1.0, 80.0
                    p_link = cols[8] if len(cols) > 8 else f"../../specs/{p_name}/impl.md"
                    p_tasks: list[str] = []
                    if len(cols) >= 10:
                        tasks_str = cols[9].strip()
                        p_tasks = [t.strip() for t in tasks_str.split(",") if t.strip() and t.strip() not in ("-", "all")]
                    phases.append(PhaseScope(
                        phase=p_name,
                        title=p_title,
                        moscow=p_moscow,
                        reach=p_reach,
                        impact=p_impact,
                        confidence=p_conf,
                        effort=p_effort,
                        rice_score=p_rice,
                        spec_link=p_link,
                        tasks=p_tasks,
                    ))
            continue

        if stripped.startswith("- **Status**:"):
            status = stripped.partition(":")[2].strip().lower()
        elif stripped.startswith("- **Start Date**:"):
            start_date = stripped.partition(":")[2].strip()
        elif stripped.startswith("- **End Date**:"):
            end_date = stripped.partition(":")[2].strip()
        elif stripped.startswith("- **AI-Assisted Capacity Limit**:"):
            val = stripped.partition(":")[2].strip().partition(" ")[0].rstrip("d")
            try:
                capacity_days = float(val)
            except ValueError:
                capacity_days = DEFAULT_CAPACITY_DAYS
        elif stripped.startswith("- **Committed Capacity**:"):
            val = stripped.partition(":")[2].strip().partition(" ")[0].rstrip("d")
            try:
                declared_effort = float(val)
            except ValueError:
                pass

    if current_custom_heading and current_custom_lines:
        custom_sections[current_custom_heading] = "\n".join(current_custom_lines).strip()

    if phases:
        committed_effort = sum(p.effort for p in phases if p.moscow != "Won't Have")
    elif declared_effort is not None:
        committed_effort = declared_effort

    deliverables = [f for f in (*HTML_DOCS, *CLOSING_DOCS) if (sprint_dir / f).is_file()]

    return SprintModel(
        sprint_id=sprint_dir.name,
        number=num,
        slug=slug,
        title=title,
        status=status,
        start_date=start_date,
        end_date=end_date,
        capacity_days=capacity_days,
        committed_effort=committed_effort,
        phases=phases,
        deliverables=deliverables,
        audit_log=audit_log,
        path=sprint_dir,
        custom_sections=custom_sections,
    )


def resolve_sprint_dir(sprints_dir: Path, sprint_arg: str | None) -> tuple[Path, str]:
    if not sprint_arg:
        open_or_locked: list[tuple[Path, str]] = []
        for entry in sorted(sprints_dir.iterdir()):
            if entry.is_dir() and SPRINT_DIR_RE.match(entry.name) and (entry / "sprint.md").is_file():
                model = parse_sprint_md(entry)
                if model.status in ("open", "locked"):
                    open_or_locked.append((entry, model.status))
        if not open_or_locked:
            fail("no active sprint (open or locked) found", 1)
        return open_or_locked[-1][0], "active"

    if "/" in sprint_arg or "\\" in sprint_arg or ".." in sprint_arg:
        fail(f"invalid sprint argument: {sprint_arg}", 2)

    target_num: str | None = None
    if SPRINT_NUM_RE.match(sprint_arg):
        target_num = sprint_arg
    elif sprint_arg.isdigit():
        target_num = f"{int(sprint_arg):03d}"
    elif sprint_arg.startswith("s-"):
        rest = sprint_arg[2:]
        if SPRINT_NUM_RE.match(rest):
            target_num = rest
        elif rest.partition("-")[0].isdigit():
            target_num = f"{int(rest.partition('-')[0]):03d}"

    for entry in sorted(sprints_dir.iterdir()):
        if entry.is_dir():
            m = SPRINT_DIR_RE.match(entry.name)
            if m:
                if entry.name == sprint_arg:
                    return entry, "explicit"
                if target_num and m.group(1) == target_num:
                    return entry, "explicit"

    fail(f"sprint not found: {sprint_arg}", 1)


def generate_minimal_html(doc_type: str, title: str, sprint_id: str, status: str, phases: list[PhaseScope]) -> str:
    escaped_title = html.escape(title, quote=True)
    escaped_sprint = html.escape(sprint_id, quote=True)
    escaped_status = html.escape(status.upper(), quote=True)
    escaped_doc = html.escape(doc_type, quote=True)

    rows: list[str] = []
    for p in phases:
        rows.append(
            f"<tr>"
            f"<td>{html.escape(p.phase, quote=True)}</td>"
            f"<td>{html.escape(p.moscow, quote=True)}</td>"
            f"<td>{p.reach}</td>"
            f"<td>{p.impact}</td>"
            f"<td>{p.confidence}</td>"
            f"<td>{p.effort}d</td>"
            f"<td>{p.rice_score:.2f}</td>"
            f"</tr>"
        )
    table_body = "\n".join(rows) if rows else "<tr><td colspan='7'>No phases assigned</td></tr>"

    return f"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{escaped_doc} - {escaped_sprint}</title>
  <style>
    body {{ font-family: system-ui, -apple-system, sans-serif; line-height: 1.5; color: #111; max-width: 960px; margin: 2rem auto; padding: 0 1rem; }}
    header {{ border-bottom: 2px solid #ddd; padding-bottom: 1rem; margin-bottom: 2rem; }}
    .badge {{ display: inline-block; padding: 0.25rem 0.5rem; background: #eee; font-weight: bold; border-radius: 4px; font-size: 0.85rem; }}
    table {{ width: 100%; border-collapse: collapse; margin-top: 1rem; }}
    th, td {{ border: 1px solid #ccc; padding: 0.5rem; text-align: left; }}
    th {{ background: #f8f9fa; }}
  </style>
</head>
<body>
  <header>
    <div class="badge">{escaped_doc}</div>
    <span class="badge">Sprint {escaped_sprint} &middot; {escaped_status}</span>
    <h1>{escaped_title}</h1>
  </header>
  <main>
    <section>
      <h2>Prioritized Scope</h2>
      <table>
        <thead>
          <tr>
            <th>Phase</th>
            <th>MoSCoW</th>
            <th>Reach</th>
            <th>Impact</th>
            <th>Confidence</th>
            <th>Effort</th>
            <th>RICE</th>
          </tr>
        </thead>
        <tbody>
          {table_body}
        </tbody>
      </table>
    </section>
  </main>
</body>
</html>
"""


def format_days(value: float) -> str:
    formatted = f"{value:.2f}"
    if formatted.endswith("0"):
        formatted = formatted[:-1]
    return formatted


def parse_day(value: str) -> datetime.date | None:
    try:
        return datetime.date.fromisoformat(value)
    except ValueError:
        return None


def window_label(start_date: str, end_date: str) -> str:
    start, end = parse_day(start_date), parse_day(end_date)
    days = (end - start).days if start and end else SPRINT_WINDOW_DAYS
    if days <= 0:
        days = SPRINT_WINDOW_DAYS
    if days % 7:
        return f"{days} Days"
    weeks = days // 7
    return f"{weeks} Week{'' if weeks == 1 else 's'} ({days} Days)"


def count_phase_tasks(phase: PhaseScope, root: Path | None) -> int:
    if phase.moscow == "Won't Have":
        return 0
    if phase.tasks:
        return len(phase.tasks)
    if root is None:
        return 0
    phase_dir = root / "specs" / phase.phase
    if not phase_dir.is_dir():
        return 0
    return sum(1 for f in phase_dir.glob("t-*.md") if f.is_file())


def render_sprint_markdown(
    sprint_id: str,
    title: str,
    status: str,
    start_date: str,
    end_date: str,
    capacity_days: float,
    phases: list[PhaseScope],
    audit_entry: list[str] | str,
    custom_sections: dict[str, str] | None = None,
    root: Path | None = None,
) -> str:
    committed = sum(p.effort for p in phases if p.moscow != "Won't Have")
    overloaded = "Yes" if committed > capacity_days or len(phases) > 3 else "No"

    if root is None:
        try:
            root = find_workspace_root(None)
        except Exception:
            root = None

    total_tasks = sum(count_phase_tasks(p, root) for p in phases)

    has_subsets = any(bool(p.tasks) for p in phases)

    rows: list[str] = []
    for p in phases:
        if root is not None and not (root / "specs" / p.phase).is_dir():
            spec_link = f"[{p.phase}](../../specs/compiled/completed.md)"
        else:
            spec_link = f"[{p.phase}](../../specs/{p.phase}/impl.md)"

        if has_subsets:
            tasks_str = ", ".join(p.tasks) if p.tasks else ""
            rows.append(
                f"| {p.phase} | {p.title} | {p.moscow} | {p.reach:g} | {p.impact:g} | {p.confidence:g} | {p.effort:g}d | {p.rice_score:.2f} | {spec_link} | {tasks_str} |"
            )
        else:
            rows.append(
                f"| {p.phase} | {p.title} | {p.moscow} | {p.reach:g} | {p.impact:g} | {p.confidence:g} | {p.effort:g}d | {p.rice_score:.2f} | {spec_link} |"
            )

    if has_subsets:
        header_table = (
            "| Phase | Title | MoSCoW | Reach | Impact | Confidence | Effort | RICE Score | Spec Link | Tasks |\n"
            "|---|---|---|---|---|---|---|---|---|---|"
        )
        empty_row = "| None | - | - | - | - | - | - | - | - | - |"
    else:
        header_table = (
            "| Phase | Title | MoSCoW | Reach | Impact | Confidence | Effort | RICE Score | Spec Link |\n"
            "|---|---|---|---|---|---|---|---|---|"
        )
        empty_row = "| None | - | - | - | - | - | - | - | - |"

    scope_table = f"{header_table}\n" + ("\n".join(rows) if rows else empty_row)

    if isinstance(audit_entry, list):
        audit_log_str = "\n".join(f"- {e}" for e in audit_entry)
    else:
        audit_log_str = audit_entry if audit_entry.startswith("- ") else f"- {audit_entry}"

    custom_pre_deliverables = ""
    custom_post_scope = ""
    if custom_sections:
        for heading, body in custom_sections.items():
            if heading.lower() in ("business objectives & context", "context", "objectives"):
                custom_pre_deliverables += f"\n## {heading}\n{body}\n"
            else:
                custom_post_scope += f"\n## {heading}\n{body}\n"

    closing_links = ""
    if root is not None:
        closing_links = "".join(
            f"- [{label}](./{name})\n"
            for name, label in CLOSING_DOCS.items()
            if (root / "sprints" / sprint_id / name).is_file()
        )

    num_str = sprint_id.partition("-")[0] if not sprint_id.startswith("s-") else f"s-{sprint_id[2:].partition('-')[0]}"
    return f"""# Sprint {num_str}: {title}

## Metadata
- **Sprint**: {sprint_id}
- **Status**: {status}
- **Start Date**: {start_date}
- **End Date**: {end_date}
- **Target Window**: {window_label(start_date, end_date)}
- **AI-Assisted Capacity Limit**: {format_days(capacity_days)} Days
- **Committed Capacity**: {format_days(committed)} Days
- **Total Phases**: {len(phases)}
- **Total Tasks**: {total_tasks}
- **Overloaded**: {overloaded}
{custom_pre_deliverables}
## Deliverables
- [Business Requirements Document (BRD)](./business-requirements-document.html)
- [Functional Requirements Document (FRD)](./functional-requirements-document.html)
- [Functional Specification Document (FSD)](./functional-specification-document.html)
{closing_links}
## Prioritized Scope (MoSCoW & RICE)

{scope_table}

## Mandatory & Auto-Included Items
- None

## Deferred Backlog (Won't Have)
- None
{custom_post_scope}
## Lock & Audit Log
{audit_log_str}
"""


def logged_deletions(sprints: Path) -> set[str]:
    log = sprints / CLEANUP_LOG
    if log.is_symlink() or not log.is_file():
        return set()
    return {m.group(1) for m in CLEANUP_ROW_RE.finditer(log.read_text(encoding="utf-8"))}


def next_sprint_number(sprints: Path) -> int:
    names = [entry.name for entry in sprints.iterdir() if entry.is_dir()]
    matches = (SPRINT_DIR_RE.match(name) for name in (*names, *logged_deletions(sprints)))
    return max((int(m.group(1)) for m in matches if m), default=0) + 1


def cmd_next_sprint(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    next_num = next_sprint_number(sprints)
    emit({"next": f"{next_num:03d}"})


def cmd_resolve(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, selection_type = resolve_sprint_dir(sprints, args.sprint)
    model = parse_sprint_md(sprint_dir)
    emit({
        "sprint": model.sprint_id,
        "number": model.number,
        "slug": model.slug,
        "path": str(sprint_dir.relative_to(root)),
        "status": model.status,
        "selected": selection_type,
    })


def cmd_create(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)

    title = args.title.strip()
    if not title:
        fail("sprint title must not be empty", 2)

    slug = args.slug.strip() if args.slug else ""
    if not slug:
        slug = re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-")[:48]
    if not SLUG_RE.match(slug):
        fail(f"invalid slug: {slug}", 2)

    status = (args.status or "open").strip().lower()
    if status not in VALID_STATUSES:
        fail(f"invalid status: {status}", 2)

    if status in ("open", "locked"):
        for entry in sprints.iterdir():
            if entry.is_dir() and SPRINT_DIR_RE.match(entry.name) and (entry / "sprint.md").is_file():
                existing = parse_sprint_md(entry)
                if existing.status in ("open", "locked"):
                    fail(
                        f"an active sprint already exists ({existing.sprint_id}), pass --status planned to queue an upcoming sprint",
                        1,
                    )

    next_num = next_sprint_number(sprints)
    sprint_id = f"s-{next_num:03d}-{slug}"
    sprint_dir = sprints / sprint_id
    if sprint_dir.exists():
        fail(f"sprint directory already exists: {sprint_id}", 1)

    start_date = args.start or datetime.date.today().isoformat()
    start_day = parse_day(start_date)
    if start_day is None:
        fail(f"invalid --start: {start_date!r} is not a YYYY-MM-DD date", 2)
    end_date = args.end or (start_day + datetime.timedelta(days=SPRINT_WINDOW_DAYS)).isoformat()
    if parse_day(end_date) is None:
        fail(f"invalid --end: {end_date!r} is not a YYYY-MM-DD date", 2)
    capacity_days = float(args.capacity_days) if args.capacity_days is not None else DEFAULT_CAPACITY_DAYS

    phases: list[PhaseScope] = []
    if args.phase:
        moscow = args.moscow or "Must Have"
        if moscow not in VALID_MOSCOW:
            fail(f"invalid MoSCoW priority: {moscow}", 2)

        reach = float(args.reach) if args.reach is not None else 100.0
        if reach <= 0:
            fail("Reach must be greater than 0", 2)

        impact = float(args.impact) if args.impact is not None else 1.0
        if impact not in VALID_IMPACT:
            fail(f"Impact must be one of {VALID_IMPACT}", 2)

        confidence = float(args.confidence) if args.confidence is not None else 0.8
        if confidence not in VALID_CONFIDENCE:
            fail(f"Confidence must be one of {VALID_CONFIDENCE}", 2)

        effort = float(args.effort) if args.effort is not None else 1.0
        if effort <= 0:
            fail("Effort must be greater than 0", 2)

        score = round((reach * impact * confidence) / effort, 2)
        phases.append(PhaseScope(
            phase=args.phase,
            title=args.phase,
            moscow=moscow,
            reach=reach,
            impact=impact,
            confidence=confidence,
            effort=effort,
            rice_score=score,
            spec_link=f"../../specs/{args.phase}/impl.md",
        ))

    sprint_dir.mkdir(parents=True, exist_ok=True)
    created_ts = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    audit_entry = f"{created_ts}: Sprint created with status {status}"

    assets_dir = Path(__file__).resolve().parents[1] / "assets"
    sprint_template = assets_dir / "sprint.md"
    if phases:
        text = render_sprint_markdown(
            sprint_id, title, status, start_date, end_date, capacity_days, phases, audit_entry, root=root
        )
        write_atomic(sprint_dir / "sprint.md", text)
    elif sprint_template.is_file():
        text = sprint_template.read_text(encoding="utf-8")
        num_str = f"s-{sprint_id[2:].partition('-')[0]}"
        text = text.replace("{{sprint_id}}", sprint_id)
        text = text.replace("{{sprint_num}}", num_str)
        text = text.replace("{{title}}", title)
        text = text.replace("{{status}}", status)
        text = text.replace("{{start_date}}", start_date)
        text = text.replace("{{end_date}}", end_date)
        text = text.replace("{{window}}", window_label(start_date, end_date))
        text = text.replace("{{capacity_days}}", format_days(capacity_days))
        text = text.replace("[Committed Days]", "0.0")
        text = text.replace("[Total Phases Count]", "0")
        text = text.replace("[Total Tasks Count]", "0")
        text = text.replace("[Creation Timestamp]", created_ts)
        write_atomic(sprint_dir / "sprint.md", text)
    else:
        text = render_sprint_markdown(
            sprint_id, title, status, start_date, end_date, capacity_days, phases, audit_entry, root=root
        )
        write_atomic(sprint_dir / "sprint.md", text)

    doc_titles = {
        "business-requirements-document.html": "Business Requirements Document",
        "functional-requirements-document.html": "Functional Requirements Document",
        "functional-specification-document.html": "Functional Specification Document",
    }
    for doc_name, doc_label in doc_titles.items():
        doc_template = assets_dir / doc_name
        if doc_template.is_file():
            d_content = doc_template.read_text(encoding="utf-8")
            d_content = d_content.replace("{{sprint_id}}", html.escape(sprint_id, quote=True))
            d_content = d_content.replace("{{title}}", html.escape(title, quote=True))
            d_content = d_content.replace("{{status}}", html.escape(status, quote=True))
            d_content = d_content.replace("{{window}}", window_label(start_date, end_date))
            write_atomic(sprint_dir / doc_name, d_content)
        else:
            d_content = generate_minimal_html(doc_label, title, sprint_id, status, phases)
            write_atomic(sprint_dir / doc_name, d_content)

    emit({
        "sprint": sprint_id,
        "path": str(sprint_dir.relative_to(root)),
        "status": status,
        "phases": [p.phase for p in phases],
        "deliverables": list(HTML_DOCS),
    })


def cmd_add_phase(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)
    model = parse_sprint_md(sprint_dir)

    if model.status == "closed":
        fail("cannot add phase to closed sprint", 1)

    if model.status == "locked":
        if not args.hotfix or not (args.reason and args.reason.strip()):
            fail(
                f"sprint {model.sprint_id} is locked; pass --hotfix and --reason to add emergency hotfix phase",
                1,
            )

    specs_script = get_specs_script(root)
    show_tasks: list[dict[str, Any]] = []
    if specs_script:
        try:
            proc_show = subprocess.run(
                [sys.executable, str(specs_script), "--root", str(root), "show", args.phase],
                capture_output=True,
                text=True,
                timeout=10,
            )
            if proc_show.returncode == 0:
                show_tasks = json.loads(proc_show.stdout).get("tasks", [])
        except Exception:
            pass

    task_map = {t["id"]: t for t in show_tasks}
    last_task_id = show_tasks[-1]["id"] if show_tasks else ""

    requested_tasks: list[str] = args.tasks or []
    auto_added: list[str] = []

    if requested_tasks:
        for t_id in requested_tasks:
            if t_id not in task_map:
                fail(f"unknown task: {t_id}", 2)
            if task_map[t_id].get("status") == "Done":
                fail(f"task already Done: {t_id}", 2)

        selected_set = set(requested_tasks)
        while True:
            added_in_pass: list[str] = []
            for t_id in list(selected_set):
                t_obj = task_map.get(t_id, {})
                for dep in (t_obj.get("depends_on") or []):
                    for dep_id in re.findall(r"\b(t-\d{3})\b", dep):
                        if dep_id in task_map and task_map[dep_id].get("status") != "Done":
                            if dep_id not in selected_set:
                                if getattr(args, "with_deps", False):
                                    selected_set.add(dep_id)
                                    added_in_pass.append(dep_id)
                                    if dep_id not in auto_added:
                                        auto_added.append(dep_id)
                                else:
                                    fail(
                                        f"task {t_id} depends on {dep_id} which is not in the sprint; pass --with-deps to include it",
                                        1,
                                    )
            if not added_in_pass:
                break
        final_tasks = sorted(selected_set)
    else:
        final_tasks = []

    existing_idx: int | None = None
    for idx, p in enumerate(model.phases):
        if p.phase == args.phase:
            existing_idx = idx
            break

    if existing_idx is not None:
        existing_phase = model.phases[existing_idx]
        if not existing_phase.tasks:
            if not requested_tasks:
                fail(f"phase {args.phase} already in sprint", 1)
            final_tasks = []
        else:
            if not requested_tasks:
                final_tasks = []
            else:
                final_tasks = sorted(set(existing_phase.tasks) | set(final_tasks))

    delivery_excluded = False
    if final_tasks:
        delivery_excluded = (last_task_id not in final_tasks)

    moscow = args.moscow or "Must Have"
    if moscow not in VALID_MOSCOW:
        fail(f"invalid MoSCoW: {moscow}", 2)

    reach = float(args.reach) if args.reach is not None else 100.0
    if reach <= 0:
        fail("Reach must be > 0", 2)

    impact = float(args.impact) if args.impact is not None else 1.0
    if impact not in VALID_IMPACT:
        fail(f"Impact must be one of {VALID_IMPACT}", 2)

    confidence = float(args.confidence) if args.confidence is not None else 0.8
    if confidence not in VALID_CONFIDENCE:
        fail(f"Confidence must be one of {VALID_CONFIDENCE}", 2)

    if args.effort is not None:
        effort = float(args.effort)
    elif final_tasks:
        effort = round(len(final_tasks) * 0.5, 1)
    else:
        effort = 1.0

    if effort <= 0:
        fail("Effort must be > 0", 2)

    score = round((reach * impact * confidence) / effort, 2)

    new_phase = PhaseScope(
        phase=args.phase,
        title=args.phase,
        moscow=moscow,
        reach=reach,
        impact=impact,
        confidence=confidence,
        effort=effort,
        rice_score=score,
        spec_link=f"../../specs/{args.phase}/impl.md",
        tasks=final_tasks,
    )
    if existing_idx is not None:
        all_phases = list(model.phases)
        all_phases[existing_idx] = new_phase
    else:
        all_phases = [*model.phases, new_phase]

    now_str = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    tasks_note = f" tasks: {', '.join(final_tasks)}" if final_tasks else ""
    log_entry = (
        f"{now_str}: Added phase {args.phase}{tasks_note} ({moscow}, RICE: {score:.2f})"
        if not args.hotfix
        else f"{now_str}: HOTFIX BYPASS added phase {args.phase}{tasks_note}. Reason: {args.reason}"
    )

    new_content = render_sprint_markdown(
        model.sprint_id,
        model.title,
        model.status,
        model.start_date,
        model.end_date,
        model.capacity_days,
        all_phases,
        [*model.audit_log, log_entry],
        model.custom_sections,
        root=root,
    )
    write_atomic(sprint_dir / "sprint.md", new_content)

    out_dict: dict[str, Any] = {
        "sprint": model.sprint_id,
        "added": args.phase,
        "status": model.status,
        "phases": [p.phase for p in all_phases],
    }
    if final_tasks or requested_tasks:
        out_dict["tasks"] = final_tasks
        out_dict["auto_added"] = auto_added
        out_dict["delivery_excluded"] = delivery_excluded
        out_dict["effort"] = effort

    emit(out_dict)


def cmd_lock(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)
    model = parse_sprint_md(sprint_dir)

    if model.status == "closed":
        fail("cannot lock closed sprint", 1)

    if model.status == "locked":
        emit({"sprint": model.sprint_id, "status": "locked", "message": "already locked"})
        return

    reason = args.reason.strip() if args.reason else "Sprint scope locked"
    now_str = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    audit_entry = f"{now_str}: Locked. Reason: {reason}"

    new_content = render_sprint_markdown(
        model.sprint_id,
        model.title,
        "locked",
        model.start_date,
        model.end_date,
        model.capacity_days,
        model.phases,
        [*model.audit_log, audit_entry],
        model.custom_sections,
        root=root,
    )
    write_atomic(sprint_dir / "sprint.md", new_content)

    emit({"sprint": model.sprint_id, "status": "locked", "reason": reason})


def cmd_unlock(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)
    model = parse_sprint_md(sprint_dir)

    if model.status != "locked":
        fail(f"sprint is {model.status}, not locked", 1)

    if not args.confirm:
        fail("unlocking a sprint requires explicit --confirm", 1)

    if not args.reason or not args.reason.strip():
        fail("unlocking a sprint requires non-empty --reason", 1)

    now_str = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    audit_entry = f"{now_str}: Unlocked scope. Reason: {args.reason.strip()}"

    new_content = render_sprint_markdown(
        model.sprint_id,
        model.title,
        "open",
        model.start_date,
        model.end_date,
        model.capacity_days,
        model.phases,
        [*model.audit_log, audit_entry],
        model.custom_sections,
        root=root,
    )
    write_atomic(sprint_dir / "sprint.md", new_content)

    emit({"sprint": model.sprint_id, "status": "open", "reason": args.reason.strip()})


@dataclass
class Completion:
    done: list[dict[str, str]] = field(default_factory=list)
    incomplete: list[dict[str, str]] = field(default_factory=list)
    incomplete_phases: list[str] = field(default_factory=list)
    unreadable_phases: list[str] = field(default_factory=list)


def sprint_completion(model: SprintModel, root: Path) -> Completion:
    result = Completion()
    specs_script = get_specs_script(root)
    if specs_script is None:
        result.unreadable_phases = [p.phase for p in model.phases]
        return result
    for p in model.phases:
        try:
            proc = subprocess.run(
                [sys.executable, str(specs_script), "--root", str(root), "show", p.phase],
                capture_output=True,
                text=True,
                timeout=10,
            )
            if proc.returncode != 0:
                result.unreadable_phases.append(p.phase)
                continue
            phase_data = json.loads(proc.stdout)
            rows = [
                {
                    "phase": p.phase,
                    "task": t.get("id", ""),
                    "title": t.get("title", ""),
                    "status": t.get("status", ""),
                }
                for t in scoped_tasks(p, phase_data.get("tasks", []))
            ]
        except Exception:
            result.unreadable_phases.append(p.phase)
            continue
        open_rows = [r for r in rows if r["status"] != "Done" and phase_data.get("archived") is not True]
        result.done.extend(r for r in rows if r not in open_rows)
        result.incomplete.extend(open_rows)
        if open_rows:
            result.incomplete_phases.append(p.phase)
    return result


def html_problems(name: str, text: str) -> list[dict[str, str]]:
    checks = (
        (SCRIPT_TAG_RE, "security-script-tag", "script tag forbidden"),
        (JAVASCRIPT_URL_RE, "security-javascript-url", "javascript: URI forbidden"),
        (EVENT_HANDLER_RE, "security-event-handler", "inline event handler forbidden"),
        (EXTERNAL_RESOURCE_RE, "security-external-resource", "external stylesheet or script forbidden"),
    )
    problems = [
        {"file": name, "code": code, "message": message}
        for pattern, code, message in checks
        if pattern.search(text)
    ]
    problems.extend(
        {"file": name, "code": "unrendered-field", "message": f"unrendered token: {m.group(0)}"}
        for m in FIELD_RE.finditer(text)
    )
    return problems


def closing_doc_template(name: str) -> str:
    path = Path(__file__).resolve().parents[1] / "assets" / name
    try:
        return path.read_text(encoding="utf-8")
    except OSError:
        fail(f"closing document template missing: {name}", 1)


def closing_doc_problems(sprint_dir: Path, name: str) -> list[dict[str, str]]:
    def problem(code: str, message: str) -> dict[str, str]:
        return {"file": name, "code": code, "message": message}

    path = sprint_dir / name
    if path.is_symlink():
        return [problem("symlinked-doc", f"{name} must be a regular file, not a link")]
    if not path.is_file():
        return [problem("missing-closing-doc", f"{name} missing; run closing-docs")]
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return [problem("unreadable-doc", f"{name} cannot be read as UTF-8 text")]

    template = closing_doc_template(name)
    problems = html_problems(name, text)
    left = [p for p in dict.fromkeys(TEMPLATE_PLACEHOLDER_RE.findall(template)) if p in text]
    if left:
        problems.append(problem("unfilled-placeholder", f"still to be written: {'; '.join(left)}"))
    absent = [s for s in SECTION_ID_RE.findall(template) if f'<section id="{s}">' not in text]
    if absent:
        problems.append(problem("missing-section", f"missing section: {', '.join(absent)}"))
    return problems


def plain_text(value: str) -> str:
    """Escapes a value for HTML so it also cannot match a template field, a placeholder or a safety check."""
    escaped = html.escape(value, quote=True)
    return re.sub(r"[{}\[\]=:]", lambda m: f"&#{ord(m.group(0))};", escaped)


def closing_doc_fields(model: SprintModel, completion: Completion) -> dict[str, str]:
    def table_rows(rows: list[list[str]], columns: int) -> str:
        if not rows:
            return f'            <tr><td colspan="{columns}">None</td></tr>'
        return "\n".join(
            "            <tr>" + "".join(f"<td>{plain_text(cell)}</td>" for cell in row) + "</tr>" for row in rows
        )

    tasks = [*completion.done, *completion.incomplete]
    task_rows = [[t["phase"], t["task"], t["title"], t["status"]] for t in tasks]
    task_rows.extend([phase, "-", "Phase could not be read", "Unknown"] for phase in completion.unreadable_phases)
    values = {
        "sprint_id": model.sprint_id,
        "title": model.title,
        "start_date": model.start_date,
        "end_date": model.end_date,
        "window": window_label(model.start_date, model.end_date),
        "today": datetime.date.today().isoformat(),
        "committed_days": format_days(model.committed_effort),
        "capacity_days": format_days(model.capacity_days),
        "done_count": str(len(completion.done)),
        "open_count": str(len(completion.incomplete)),
    }
    return {
        **{key: plain_text(value) for key, value in values.items()},
        "task_rows": table_rows(task_rows, 4),
        "audit_rows": table_rows([[entry] for entry in model.audit_log], 1),
    }


def cmd_closing_docs(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)
    if sprint_dir.is_symlink() or not safe_relative_path(sprint_dir, sprints):
        fail(f"sprint directory must be a real directory inside sprints/: {sprint_dir.name}", 1)
    model = parse_sprint_md(sprint_dir)
    if model.status not in ("open", "locked"):
        fail(f"sprint {model.sprint_id} is {model.status}; closing documents are for an open or locked sprint", 1)

    completion = sprint_completion(model, root)
    fields = closing_doc_fields(model, completion)
    created: list[str] = []
    kept: list[str] = []
    for name in CLOSING_DOCS:
        path = sprint_dir / name
        if path.exists() or path.is_symlink():
            kept.append(name)
            continue
        write_atomic(path, FIELD_RE.sub(lambda m: fields[m.group(1)], closing_doc_template(name)))
        created.append(name)

    emit({
        "sprint": model.sprint_id,
        "created": created,
        "kept": kept,
        "facts": {
            "title": model.title,
            "planned": {"start": model.start_date, "end": model.end_date},
            "capacity_days": model.capacity_days,
            "committed_days": model.committed_effort,
            "phases": [p.phase for p in model.phases],
            "tasks_done": completion.done,
            "tasks_not_done": completion.incomplete,
            "unreadable_phases": completion.unreadable_phases,
            "audit_log": model.audit_log,
        },
    })


def cmd_close(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)
    model = parse_sprint_md(sprint_dir)

    completion = sprint_completion(model, root)
    unfinished = bool(completion.incomplete or completion.unreadable_phases) and not args.carry_over
    doc_problems = [p for name in CLOSING_DOCS for p in closing_doc_problems(sprint_dir, name)]

    if unfinished or doc_problems:
        err_kwargs: dict[str, Any] = {
            "sprint": model.sprint_id,
            "can_close": False,
            "incomplete_phases": completion.incomplete_phases,
            "incomplete_tasks": completion.incomplete,
            "closing_documents": doc_problems,
        }
        if completion.unreadable_phases:
            err_kwargs["unreadable_phases"] = completion.unreadable_phases
        if unfinished:
            many_left = len(completion.incomplete) > 3 or completion.unreadable_phases
            err_kwargs["recommendation"] = "carry-over" if many_left else "implement"
            message = (
                "unreadable phases in sprint" if completion.unreadable_phases else "incomplete tasks remain in sprint"
            )
        else:
            err_kwargs["recommendation"] = "closing-docs"
            message = "sprint retrospective and minutes of the meeting must be finished before closing"
        fail(message, 1, **err_kwargs)

    now_str = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    outcome = (
        f"Closed sprint with {len(completion.incomplete)} tasks carried over"
        if completion.incomplete
        else "Closed sprint - all deliverables complete"
    )
    audit_entry = f"{now_str}: {outcome} (retrospective and minutes recorded)"

    new_content = render_sprint_markdown(
        model.sprint_id,
        model.title,
        "closed",
        model.start_date,
        model.end_date,
        model.capacity_days,
        model.phases,
        [*model.audit_log, audit_entry],
        model.custom_sections,
        root=root,
    )
    write_atomic(sprint_dir / "sprint.md", new_content)

    emit({
        "sprint": model.sprint_id,
        "status": "closed",
        "carried_over": completion.incomplete if args.carry_over else [],
    })


def parse_range(value: str) -> int:
    match = RANGE_RE.fullmatch(value)
    days = int(match.group(1)) * RANGE_DAYS[match.group(2)] if match else 0
    if not 1 <= days <= MAX_RANGE_DAYS:
        fail(f"invalid --older-than: {value[:20]!r}; use a number and d, w, m or y, such as 1w, 1m, 3m or 1y", 2)
    return days


def closed_at(model: SprintModel) -> datetime.datetime | None:
    for entry in reversed(model.audit_log):
        match = CLOSED_AT_RE.match(entry)
        if match:
            try:
                return datetime.datetime.fromisoformat(f"{match.group(1)} {match.group(2) or '00:00:00'}")
            except ValueError:
                return None
    return None


def git_output(root: Path, *args: str) -> str:
    try:
        proc = subprocess.run(
            ["git", *args], cwd=root, capture_output=True, text=True, errors="surrogateescape", timeout=30,
        )
    except (OSError, subprocess.SubprocessError):
        fail("git did not answer; nothing was deleted", 1)
    if proc.returncode != 0:
        fail("cleanup needs a git repository with at least one commit, because git is the only way to restore", 1)
    return proc.stdout


class GitState:
    """What git could restore under sprints/ and specs/, with paths relative to the workspace root."""

    def __init__(self, root: Path) -> None:
        self.commit = git_output(root, "rev-parse", "--verify", "HEAD").strip()
        prefix = git_output(root, "rev-parse", "--show-prefix").strip()
        folders = [name for name in ("sprints", "specs") if (root / name).is_dir()]
        staged = [line.partition("\t") for line in git_output(root, "ls-files", "-sz", "--", *folders).split("\0") if line]
        self.tracked = {path for _, _, path in staged}
        self.nested = {path for mode, _, path in staged if mode.startswith("160000")}
        self.changed: list[str] = []
        entries = iter(
            git_output(
                root, "status", "--porcelain=v1", "-z", "--ignored", "--untracked-files=all", "--", *folders
            ).split("\0")
        )
        for entry in entries:
            if not entry:
                continue
            paths = [entry[3:]]
            if entry[0] in "RC":
                paths.append(next(entries, ""))
            for path in paths:
                if path.rsplit("/", 1)[-1] in FILE_MANAGER_METADATA:
                    continue
                self.changed.append(path[len(prefix):] if path.startswith(prefix) else "")

    def obstacle(self, folder: str) -> str | None:
        """Why git could not restore the folder after it is deleted, or None when it could."""
        inside = f"{folder}/"
        if any(path.startswith(inside) for path in self.nested):
            return "contains a nested repository"
        changed = "" in self.changed or any(
            path.startswith(inside) or (path.endswith("/") and inside.startswith(path)) for path in self.changed
        )
        if changed or not any(path.startswith(inside) for path in self.tracked):
            return "has files that are not committed to git"
        return None


def claimed_phases(root: Path) -> set[str]:
    script = get_coord_script(root)
    if script is None:
        return set()
    try:
        proc = subprocess.run(
            [sys.executable, str(script), "claims"], cwd=root, capture_output=True, text=True, timeout=10, check=True,
        )
        return {str(claim["phase"]) for claim in json.loads(proc.stdout)["claims"]}
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
        fail("task claims could not be read, so running work cannot be ruled out; nothing was deleted", 1)


def listed_phases(root: Path) -> dict[str, dict[str, Any]]:
    script = get_specs_script(root)
    if script is None:
        fail("specs.py not found, so finished work cannot be recognised; nothing was deleted", 1)
    try:
        proc = subprocess.run(
            [sys.executable, str(script), "--root", str(root), "list", "--json"],
            capture_output=True, text=True, timeout=30, check=True,
        )
        return {p["dir"]: p for p in json.loads(proc.stdout)["phases"]}
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
        fail("specs could not be read; nothing was deleted", 1)


def needed_by(root: Path, unfinished: list[str]) -> dict[str, set[str]]:
    """Maps a phase number to the unfinished phases whose Depends On sections name it."""
    needs: dict[str, set[str]] = {}
    for name in unfinished:
        for path in sorted((root / "specs" / name).glob("*.md")):
            try:
                text = path.read_text(encoding="utf-8")
            except (OSError, UnicodeDecodeError):
                fail(f"specs/{name}/{path.name} cannot be read; nothing was deleted", 1)
            for section in re.findall(r"^## Depends On[^\n]*\n(.*?)(?=^## |\Z)", text, re.MULTILINE | re.DOTALL):
                for number in re.findall(r"\bp-(\d{3})\b", section):
                    needs.setdefault(number, set()).add(name)
    return needs


@dataclass
class CleanupPlan:
    commit: str
    sprints: list[SprintModel]
    phases: dict[str, str]
    phases_of: dict[str, list[str]]
    keep: list[dict[str, Any]]
    not_in_range: list[str]
    not_closed: list[str]
    unassigned: list[str]

    @property
    def token(self) -> str:
        names = [self.commit, *(s.sprint_id for s in self.sprints), *self.phases]
        return f"{zlib.crc32(chr(10).join(names).encode()):08x}"


def plan_cleanup(root: Path, sprints: Path, days: int) -> CleanupPlan:
    now = datetime.datetime.now()
    git = GitState(root)
    if (sprints / CLEANUP_LOG).is_symlink():
        fail(f"sprints/{CLEANUP_LOG} is a link; nothing was deleted", 1)

    models: list[SprintModel] = []
    for entry in sorted(sprints.iterdir()):
        if entry.is_dir() and SPRINT_DIR_RE.match(entry.name) and (entry / "sprint.md").is_file():
            try:
                models.append(parse_sprint_md(entry))
            except (OSError, UnicodeDecodeError):
                fail(f"sprints/{entry.name}/sprint.md cannot be read; nothing was deleted", 1)
    users: dict[str, list[str]] = {}
    for model in models:
        for p in model.phases:
            users.setdefault(p.phase, []).append(model.sprint_id)

    listed = listed_phases(root)
    logged = logged_deletions(sprints)
    on_disk = [name for name, p in listed.items() if not p.get("archived")]
    unfinished = [n for n in on_disk if not listed[n]["total"] or listed[n]["counts"].get("Done", 0) != listed[n]["total"]]
    needs = needed_by(root, unfinished)
    claimed = claimed_phases(root)
    progress_file = root / "specs" / "in-progress.md"
    progress = progress_file.read_text(encoding="utf-8") if progress_file.is_file() else ""

    def phase_reasons(name: str) -> list[str]:
        if not PHASE_RE.match(name):
            return [f"{name[:60]!r} is not a valid spec name"]
        folder = root / "specs" / name
        if folder.is_symlink():
            return [f"{name} is a link"]
        if name not in on_disk:
            gone = not folder.exists() and (name in listed or name in logged)
            return [] if gone else [f"{name} cannot be found"]
        reasons = []
        if name in unfinished:
            reasons.append(f"{name} is not complete")
        if name in claimed:
            reasons.append(f"{name} is claimed by an agent session")
        if re.search(rf"\b{name[:5]}\b", progress):
            reasons.append(f"{name} is listed in specs/in-progress.md")
        waiting = sorted(needs.get(name[2:5], set()) - {name})
        if waiting:
            reasons.append(f"{name} is needed by {', '.join(waiting)}")
        obstacle = git.obstacle(f"specs/{name}")
        if obstacle:
            reasons.append(f"{name} {obstacle}")
        return reasons

    keep: dict[str, list[str]] = {}
    chosen: dict[str, SprintModel] = {}
    not_in_range: list[str] = []
    not_closed: list[str] = []
    for model in models:
        name = model.sprint_id
        if model.status != "closed":
            not_closed.append(name)
            continue
        when = closed_at(model)
        if when is not None and when <= now and now - when < datetime.timedelta(days=days):
            not_in_range.append(name)
            continue
        reasons = []
        if when is None:
            reasons.append("no recorded close time")
        elif when > now:
            reasons.append("its close time is in the future")
        if model.path.is_symlink():
            reasons.append("the sprint directory is a link")
        elif obstacle := git.obstacle(f"sprints/{name}"):
            reasons.append(f"the sprint {obstacle}")
        for p in model.phases:
            reasons.extend(r for r in phase_reasons(p.phase) if r not in reasons)
        if reasons:
            keep[name] = reasons
        else:
            chosen[name] = model

    while True:
        blocked = {
            name: [
                f"{p.phase} is also used by {other}, which stays"
                for p in model.phases for other in users[p.phase] if other not in chosen
            ]
            for name, model in chosen.items()
        }
        blocked = {name: reasons for name, reasons in blocked.items() if reasons}
        if not blocked:
            break
        for name, reasons in blocked.items():
            keep[name] = list(dict.fromkeys(reasons))
            del chosen[name]

    phases_of: dict[str, list[str]] = {}
    phases: dict[str, str] = {}
    for name, model in chosen.items():
        fresh = [p.phase for p in model.phases if p.phase in on_disk and p.phase not in phases]
        phases_of[name] = list(dict.fromkeys(fresh))
        phases.update({phase: str(listed[phase]["title"] or "") for phase in phases_of[name]})

    return CleanupPlan(
        commit=git.commit,
        sprints=list(chosen.values()),
        phases=phases,
        phases_of=phases_of,
        keep=[{"sprint": name, "reasons": keep[name]} for name in sorted(keep)],
        not_in_range=not_in_range,
        not_closed=not_closed,
        unassigned=sorted(name for name in on_disk if name not in users),
    )


def log_deletions(sprints: Path, plan: CleanupPlan, model: SprintModel) -> None:
    log = sprints / CLEANUP_LOG
    text = log.read_text(encoding="utf-8") if log.is_file() else CLEANUP_LOG_HEADER
    if not text.endswith("\n"):
        text += "\n"
    when = closed_at(model)
    closed = when.date().isoformat() if when else "-"
    entries = [("phase", name, plan.phases[name]) for name in plan.phases_of[model.sprint_id]]
    entries.append(("sprint", model.sprint_id, model.title))
    for kind, name, title in entries:
        if re.search(rf"^\| [\d-]+ \| {kind} \| {re.escape(name)} \|.*\| {plan.commit} \|$", text, re.MULTILINE):
            continue
        cell = " ".join(re.sub(r"[\x00-\x1f\x7f-\x9f\u2028\u2029|]", " ", title).split())[:120] or "-"
        text += f"| {datetime.date.today().isoformat()} | {kind} | {name} | {cell} | {closed} | {plan.commit} |\n"
    write_atomic(log, text)


def delete_directory(target: Path, parent: Path) -> None:
    """Moves the directory aside before deleting it, so a failure never leaves half a spec or sprint in place."""
    if target.is_symlink() or target.resolve().parent != parent.resolve():
        raise OSError(f"{parent.name}/{target.name} is not a directory inside {parent.name}/")
    aside = Path(tempfile.mkdtemp(dir=parent, prefix=".cleanup-"))
    try:
        os.rename(target, aside / target.name)
    except OSError:
        aside.rmdir()
        raise
    shutil.rmtree(aside)


def cmd_cleanup(args: argparse.Namespace) -> None:
    days = parse_range(args.older_than)
    if args.apply and not args.plan:
        fail("--apply needs --plan with the id from the dry run that the user confirmed", 2)
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    plan = plan_cleanup(root, sprints, days)
    context = {
        "older_than_days": days,
        "commit": plan.commit,
        "keep": plan.keep,
        "not_in_range": plan.not_in_range,
        "not_closed": plan.not_closed,
        "unassigned": plan.unassigned,
    }

    if not args.apply:
        emit({
            "mode": "dry-run",
            "plan": plan.token,
            "delete": {
                "sprints": [
                    {
                        "sprint": s.sprint_id,
                        "title": s.title,
                        "closed": str(closed_at(s)),
                        "phases": [p.phase for p in s.phases],
                    }
                    for s in plan.sprints
                ],
                "phases": [{"phase": name, "title": title} for name, title in plan.phases.items()],
            },
            **context,
        })
        return

    if args.plan != plan.token:
        fail("the list has changed since the dry run; run it again and confirm the new list", 1, plan=plan.token)

    deleted: dict[str, list[str]] = {"sprints": [], "phases": []}
    try:
        for model in plan.sprints:
            log_deletions(sprints, plan, model)
            for name in plan.phases_of[model.sprint_id]:
                delete_directory(root / "specs" / name, root / "specs")
                deleted["phases"].append(name)
            delete_directory(model.path, sprints)
            deleted["sprints"].append(model.sprint_id)
    except OSError as error:
        fail(
            f"cleanup stopped part-way: {error.strerror or 'a directory changed while it was running'}",
            1,
            deleted=deleted,
            remaining={
                "sprints": [s.sprint_id for s in plan.sprints if s.sprint_id not in deleted["sprints"]],
                "phases": [name for name in plan.phases if name not in deleted["phases"]],
            },
            leftovers=sorted(
                str(path.relative_to(root)) for folder in ("specs", "sprints") for path in (root / folder).glob(".cleanup-*")
            ),
            log=f"sprints/{CLEANUP_LOG}",
            commit=plan.commit,
        )

    emit({
        "mode": "apply",
        "deleted": deleted,
        "log": f"sprints/{CLEANUP_LOG}",
        "restore": f"git checkout {plan.commit} -- <path>",
        **context,
    })


def cmd_list(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_list: list[dict[str, Any]] = []

    for entry in sorted(sprints.iterdir()):
        if entry.is_dir() and SPRINT_DIR_RE.match(entry.name) and (entry / "sprint.md").is_file():
            model = parse_sprint_md(entry)
            sprint_list.append({
                "sprint": model.sprint_id,
                "number": model.number,
                "slug": model.slug,
                "title": model.title,
                "status": model.status,
                "phases_count": len(model.phases),
                "committed_effort": model.committed_effort,
                "capacity_days": model.capacity_days,
            })

    emit({"sprints": sprint_list})


def cmd_show(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)
    model = parse_sprint_md(sprint_dir)

    emit({
        "sprint": model.sprint_id,
        "number": model.number,
        "slug": model.slug,
        "title": model.title,
        "status": model.status,
        "start_date": model.start_date,
        "end_date": model.end_date,
        "capacity_days": model.capacity_days,
        "committed_effort": model.committed_effort,
        "phases": [asdict(p) for p in model.phases],
        "deliverables": model.deliverables,
        "audit_log": model.audit_log,
    })


def cmd_discover(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    capacity_days = float(args.capacity_days) if args.capacity_days is not None else DEFAULT_CAPACITY_DAYS

    specs_script = get_specs_script(root)
    phases_raw: list[dict[str, Any]] = []
    if specs_script:
        try:
            proc = subprocess.run(
                [sys.executable, str(specs_script), "--root", str(root), "list", "--json"],
                capture_output=True,
                text=True,
                timeout=10,
                check=True,
            )
            phases_raw = json.loads(proc.stdout).get("phases", [])
        except Exception:
            pass

    mandatory: list[dict[str, Any]] = []
    recommended: list[dict[str, Any]] = []
    optional: list[dict[str, Any]] = []
    total_effort = 0.0

    for p in phases_raw:
        counts = p.get("counts", {})
        total_tasks = p.get("total", 0)
        done_tasks = counts.get("Done", 0)
        in_progress = counts.get("In Progress", 0)
        blocked = counts.get("Blocked", 0)
        in_review = counts.get("In Review", 0)
        title = p.get("title", "")
        name = p.get("dir", "")

        is_bugfix = "bug fix" in title.lower() or "fix" in name.lower()
        has_active_work = in_progress > 0 or blocked > 0 or in_review > 0
        rem_tasks = max(0, total_tasks - done_tasks)
        if rem_tasks == 0:
            continue

        effort_days = round(max(0.5, rem_tasks * 0.5), 1)
        oversized = effort_days > PHASE_SPLIT_DAYS or rem_tasks > PHASE_SPLIT_TASKS

        item = {
            "phase": name,
            "title": title,
            "remaining_tasks": rem_tasks,
            "estimated_effort_days": effort_days,
            "oversized": oversized,
        }

        if is_bugfix or has_active_work:
            item["reason"] = "hotfix/bugfix" if is_bugfix else "active carry-over"
            mandatory.append(item)
            total_effort += effort_days
        elif len(recommended) < 2:
            recommended.append(item)
            total_effort += effort_days
        else:
            optional.append(item)

    emit({
        "mandatory": mandatory,
        "recommended": recommended,
        "optional": optional,
        "capacity_days": capacity_days,
        "total_estimated_effort": round(total_effort, 1),
        "overloaded": total_effort > capacity_days or (len(mandatory) + len(recommended)) > 3,
    })


def cmd_backlog(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints_dir = find_sprints_dir(root)

    target_sprint_model: SprintModel | None = None

    if args.sprint:
        if "/" in args.sprint or "\\" in args.sprint or ".." in args.sprint:
            fail(f"invalid sprint argument: {args.sprint}", 2)

        matched: Path | None = None
        target_num: str | None = None
        if SPRINT_NUM_RE.match(args.sprint):
            target_num = args.sprint
        elif args.sprint.isdigit():
            target_num = f"{int(args.sprint):03d}"
        elif args.sprint.startswith("s-"):
            rest = args.sprint[2:]
            if SPRINT_NUM_RE.match(rest):
                target_num = rest
            elif rest.partition("-")[0].isdigit():
                target_num = f"{int(rest.partition('-')[0]):03d}"

        if sprints_dir.is_dir():
            for entry in sorted(sprints_dir.iterdir()):
                if entry.is_dir():
                    m = SPRINT_DIR_RE.match(entry.name)
                    if m and (entry.name == args.sprint or (target_num and m.group(1) == target_num)):
                        matched = entry
                        break

        if not matched:
            fail(f"sprint not found: {args.sprint}", 2)

        target_sprint_model = parse_sprint_md(matched)
    else:
        open_or_locked: list[tuple[Path, str]] = []
        if sprints_dir.is_dir():
            for entry in sorted(sprints_dir.iterdir()):
                if entry.is_dir() and SPRINT_DIR_RE.match(entry.name) and (entry / "sprint.md").is_file():
                    try:
                        m = parse_sprint_md(entry)
                        if m.status in ("open", "locked"):
                            open_or_locked.append((entry, m.status))
                    except Exception:
                        pass
        if open_or_locked:
            target_sprint_model = parse_sprint_md(open_or_locked[-1][0])

    if target_sprint_model:
        cap = target_sprint_model.capacity_days
        comm = target_sprint_model.committed_effort
        target_info = {
            "sprint": target_sprint_model.sprint_id,
            "status": target_sprint_model.status,
            "capacity": cap,
            "committed": comm,
            "free": round(max(0.0, cap - comm), 1),
            "can_add": (target_sprint_model.status == "open"),
        }
    else:
        target_info = {
            "sprint": None,
            "status": "none",
            "capacity": 0.0,
            "committed": 0.0,
            "free": 0.0,
            "can_add": False,
        }

    all_sprints: list[SprintModel] = []
    if sprints_dir.is_dir():
        for entry in sorted(sprints_dir.iterdir()):
            if entry.is_dir() and SPRINT_DIR_RE.match(entry.name) and (entry / "sprint.md").is_file():
                try:
                    all_sprints.append(parse_sprint_md(entry))
                except Exception:
                    pass

    target_phase_map: dict[str, PhaseScope] = {}
    if target_sprint_model:
        for p in target_sprint_model.phases:
            target_phase_map[p.phase] = p

    closed_sprint_phase_map: dict[str, str] = {}
    for s in all_sprints:
        if s.status == "closed":
            for p in s.phases:
                closed_sprint_phase_map[p.phase] = s.sprint_id

    coord_script = get_coord_script(root)
    active_claims: set[tuple[str, str]] = set()
    if coord_script:
        try:
            env = {**os.environ}
            proc_coord = subprocess.run(
                [sys.executable, str(coord_script), "overview"],
                capture_output=True,
                text=True,
                timeout=10,
                env=env,
            )
            if proc_coord.returncode == 0:
                c_data = json.loads(proc_coord.stdout)
                for c in c_data.get("claims", []):
                    if not c.get("stale", False):
                        active_claims.add((c.get("phase", ""), c.get("task", "")))
        except Exception:
            pass

    specs_script = get_specs_script(root)
    raw_phases: list[dict[str, Any]] = []
    if specs_script:
        try:
            proc_specs = subprocess.run(
                [sys.executable, str(specs_script), "--root", str(root), "list", "--json"],
                capture_output=True,
                text=True,
                timeout=10,
                check=True,
            )
            raw_phases = json.loads(proc_specs.stdout).get("phases", [])
        except Exception:
            pass

    backlog_phases: list[dict[str, Any]] = []
    flat_tasks: list[dict[str, Any]] = []

    for p_info in raw_phases:
        p_name = p_info.get("dir", "")
        counts = p_info.get("counts", {})
        total_tasks = p_info.get("total", 0)
        done_tasks = counts.get("Done", 0)

        if done_tasks >= total_tasks or total_tasks == 0:
            continue

        in_target = p_name in target_phase_map
        target_scope = target_phase_map.get(p_name)

        source: str
        sprint_ref: str | None = None

        if in_target:
            if target_scope and target_scope.moscow == "Won't Have":
                source = "deferred"
            else:
                tasks_subset = getattr(target_scope, "tasks", []) if target_scope else []
                if not tasks_subset:
                    continue
                source = "outside-subset"
        else:
            is_wont_have = False
            for s in all_sprints:
                for sp in s.phases:
                    if sp.phase == p_name and sp.moscow == "Won't Have":
                        is_wont_have = True
                        break
                if is_wont_have:
                    break
            if is_wont_have:
                source = "deferred"
            elif p_name in closed_sprint_phase_map:
                source = "carry-over"
                sprint_ref = closed_sprint_phase_map[p_name]
            else:
                source = "unscheduled"

        show_tasks: list[dict[str, Any]] = []
        if specs_script:
            try:
                proc_show = subprocess.run(
                    [sys.executable, str(specs_script), "--root", str(root), "show", p_name],
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=True,
                )
                show_data = json.loads(proc_show.stdout)
                show_tasks = show_data.get("tasks", [])
            except Exception:
                pass

        if not show_tasks:
            continue

        task_status_map = {t["id"]: t.get("status", "") for t in show_tasks}
        last_task_id = show_tasks[-1]["id"] if show_tasks else ""

        incomplete_phase_tasks: list[dict[str, Any]] = []

        for t in show_tasks:
            t_id = t["id"]
            t_status = t.get("status", "")
            if t_status == "Done":
                continue

            if in_target and source == "outside-subset":
                tasks_subset = getattr(target_scope, "tasks", []) if target_scope else []
                if t_id in tasks_subset:
                    continue

            blocked_by: list[str] = []
            for dep in (t.get("depends_on") or []):
                for dep_id in re.findall(r"\b(t-\d{3})\b", dep):
                    if dep_id in task_status_map and task_status_map[dep_id] != "Done":
                        if dep_id not in blocked_by:
                            blocked_by.append(dep_id)

            task_obj = {
                "id": t_id,
                "title": t.get("title", ""),
                "status": t_status,
                "type": t.get("type", "New Feature"),
                "blocked_by": blocked_by,
                "affected_paths": t.get("affected_paths") or [],
                "claimed": (p_name, t_id) in active_claims,
                "delivery": (t_id == last_task_id),
            }
            incomplete_phase_tasks.append(task_obj)

            flat_task_obj = dict(task_obj)
            flat_task_obj["phase"] = p_name
            flat_task_obj["source"] = source
            if sprint_ref:
                flat_task_obj["sprint"] = sprint_ref
            flat_tasks.append(flat_task_obj)

        if not incomplete_phase_tasks:
            continue

        rem_count = len(incomplete_phase_tasks)
        effort_days = round(max(0.5, rem_count * 0.5), 1)

        phase_row: dict[str, Any] = {
            "phase": p_name,
            "title": p_info.get("title", ""),
            "source": source,
            "remaining": rem_count,
            "effort": effort_days,
            "tasks": incomplete_phase_tasks,
        }
        if sprint_ref:
            phase_row["sprint"] = sprint_ref

        backlog_phases.append(phase_row)

    source_priority = {
        "carry-over": 0,
        "deferred": 1,
        "outside-subset": 2,
        "unscheduled": 3,
    }

    def parse_phase_num(name: str) -> int:
        m = re.search(r"\d{3}", name)
        return int(m.group(0)) if m else 999

    backlog_phases.sort(key=lambda p: (source_priority.get(p["source"], 99), parse_phase_num(p["phase"]), p["phase"]))

    phase_order_index = {p["phase"]: idx for idx, p in enumerate(backlog_phases)}
    flat_tasks.sort(key=lambda t: (phase_order_index.get(t["phase"], 999), t["id"]))

    scope = args.scope or "all"
    out_obj: dict[str, Any] = {"target": target_info}

    if scope == "specs":
        for p in backlog_phases:
            p.pop("tasks", None)
        out_obj["phases"] = backlog_phases
    elif scope == "tasks":
        out_obj["tasks"] = flat_tasks
    else:
        out_obj["phases"] = backlog_phases
        out_obj["tasks"] = flat_tasks

    emit(out_obj)


def cmd_status(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)
    model = parse_sprint_md(sprint_dir)

    coord_script = get_coord_script(root)
    claims: list[dict[str, Any]] = []
    if coord_script:
        try:
            env = {**os.environ}
            proc = subprocess.run(
                [sys.executable, str(coord_script), "overview"],
                capture_output=True,
                text=True,
                timeout=10,
                check=True,
                env=env,
            )
            claims = json.loads(proc.stdout).get("claims", [])
        except Exception:
            pass

    specs_script = get_specs_script(root)
    remaining_tasks: list[dict[str, Any]] = []
    in_development: list[dict[str, Any]] = []
    warnings: list[str] = []

    for p in model.phases:
        if not specs_script:
            warnings.append(f"specs.py unavailable: could not inspect {p.phase}")
            continue
        try:
            proc = subprocess.run(
                [sys.executable, str(specs_script), "--root", str(root), "show", p.phase],
                capture_output=True,
                text=True,
                timeout=10,
            )
            if proc.returncode != 0:
                warnings.append(f"could not read phase {p.phase}")
                continue
            p_data = json.loads(proc.stdout)
            if p_data.get("archived") is True:
                continue
            for t in scoped_tasks(p, p_data.get("tasks", [])):
                t_id = t.get("id")
                t_status = t.get("status")
                is_claimed = any(c.get("phase") == p.phase and c.get("task") == t_id for c in claims)
                if t_status == "In Progress" or is_claimed:
                    in_development.append({
                        "phase": p.phase,
                        "task": t_id,
                        "title": t.get("title"),
                        "claimed": is_claimed,
                    })
                elif t_status != "Done":
                    remaining_tasks.append({
                        "phase": p.phase,
                        "task": t_id,
                        "title": t.get("title"),
                        "moscow": p.moscow,
                        "rice": p.rice_score,
                        "status": t_status,
                    })
        except Exception:
            warnings.append(f"could not read phase {p.phase}")

    by_moscow: dict[str, list[dict[str, Any]]] = {m: [] for m in VALID_MOSCOW}
    for t in remaining_tasks:
        by_moscow[t["moscow"]].append(t)

    total_rem = len(remaining_tasks)
    seq_hours = total_rem * 3.0
    parallel_hours = max(3.0, (total_rem / 2.0) * 3.0) if total_rem else 0.0

    emit({
        "sprint": model.sprint_id,
        "status": model.status,
        "in_development": in_development,
        "remaining_by_moscow": by_moscow,
        "total_remaining_tasks": total_rem,
        "eta": {
            "sequential_hours": round(seq_hours, 1),
            "sequential_days": round(seq_hours / 6.0, 1),
            "parallel_waves_hours": round(parallel_hours, 1),
            "parallel_waves_days": round(parallel_hours / 6.0, 1),
        },
        "warnings": warnings,
    })


def is_path_overlapping(paths_a: list[str], paths_b: list[str]) -> bool:
    for a in paths_a:
        for b in paths_b:
            if a == b:
                return True
            if a.startswith(b.rstrip("/") + "/") or b.startswith(a.rstrip("/") + "/"):
                return True
            for hot in HOT_FILES:
                if (a == hot or a.endswith("/" + hot)) and (b == hot or b.endswith("/" + hot)):
                    return True
    return False


def cmd_next_work(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)
    model = parse_sprint_md(sprint_dir)

    coord_script = get_coord_script(root)
    claims: list[dict[str, Any]] = []
    if coord_script:
        try:
            env = {**os.environ}
            proc = subprocess.run(
                [sys.executable, str(coord_script), "overview"],
                capture_output=True,
                text=True,
                timeout=10,
                check=True,
                env=env,
            )
            claims = json.loads(proc.stdout).get("claims", [])
        except Exception:
            pass

    claimed_task_keys = {f"{c.get('phase')}::{c.get('task')}" for c in claims}

    specs_script = get_specs_script(root)
    if not specs_script:
        fail("specs.py script unavailable", 1)

    running_paths: list[str] = []
    tasks_by_phase: dict[str, list[dict[str, Any]]] = {}
    warnings: list[str] = []

    for p in model.phases:
        try:
            proc = subprocess.run(
                [sys.executable, str(specs_script), "--root", str(root), "show", p.phase],
                capture_output=True,
                text=True,
                timeout=10,
            )
            if proc.returncode != 0:
                warnings.append(f"could not read phase {p.phase}")
                continue
            p_data = json.loads(proc.stdout)
            if p_data.get("archived") is True:
                continue
            t_list = scoped_tasks(p, p_data.get("tasks", []))
            tasks_by_phase[p.phase] = t_list
            for t in t_list:
                key = f"{p.phase}::{t.get('id')}"
                if t.get("status") == "In Progress" or key in claimed_task_keys:
                    running_paths.extend(t.get("affected_paths") or [])
        except Exception:
            warnings.append(f"could not read phase {p.phase}")

    sorted_phases = sorted(
        model.phases,
        key=lambda x: (VALID_MOSCOW.index(x.moscow) if x.moscow in VALID_MOSCOW else 99, -x.rice_score),
    )

    chosen_phase: str | None = None
    chosen_task: dict[str, Any] | None = None
    parallel_candidates: list[dict[str, Any]] = []

    for p in sorted_phases:
        t_list = tasks_by_phase.get(p.phase, [])
        for t in t_list:
            t_id = t.get("id")
            key = f"{p.phase}::{t_id}"
            if t.get("status") != "Pending" and t.get("status") != "In Progress":
                continue
            if key in claimed_task_keys or t.get("status") == "In Progress":
                continue

            paths = t.get("affected_paths") or []
            if running_paths and is_path_overlapping(paths, running_paths):
                continue

            if chosen_task is None:
                chosen_phase = p.phase
                chosen_task = t
            else:
                chosen_paths = chosen_task.get("affected_paths") or []
                if not is_path_overlapping(paths, chosen_paths):
                    parallel_candidates.append({"phase": p.phase, "task": t_id, "title": t.get("title")})

    emit({
        "sprint": model.sprint_id,
        "next_phase": chosen_phase,
        "next_task": chosen_task.get("id") if chosen_task else None,
        "task": chosen_task,
        "parallel_candidates": parallel_candidates,
        "warnings": warnings,
    })


def cmd_lint(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)
    sprint_dir, _ = resolve_sprint_dir(sprints, args.sprint)

    problems: list[dict[str, str]] = []
    sprint_file = sprint_dir / "sprint.md"
    if not sprint_file.is_file():
        problems.append({"file": "sprint.md", "code": "missing-file", "message": "sprint.md does not exist"})
    else:
        content = sprint_file.read_text(encoding="utf-8")
        required_sections = ("## Metadata", "## Deliverables", "## Prioritized Scope", "## Lock & Audit Log")
        for sec in required_sections:
            if sec not in content and "## Scope" not in content:
                problems.append({"file": "sprint.md", "code": "missing-section", "message": f"missing section: {sec}"})
        for m in FIELD_RE.finditer(content):
            problems.append({"file": "sprint.md", "code": "unrendered-field", "message": f"unrendered token: {m.group(0)}"})
        for tok in ("[Creation Timestamp]", "[Committed Days]", "[Total Phases Count]", "[Total Tasks Count]"):
            if tok in content:
                problems.append({
                    "file": "sprint.md",
                    "code": "unrendered-template-token",
                    "message": f"unrendered template token: {tok}",
                })

        try:
            model = parse_sprint_md(sprint_dir)
            specs_script = get_specs_script(root)
            completed_md = root / "specs" / "compiled" / "completed.md"
            completed_text = completed_md.read_text(encoding="utf-8") if completed_md.is_file() else ""

            for p in model.phases:
                phase_dir = root / "specs" / p.phase
                is_on_disk = phase_dir.is_dir()
                is_archived = bool(re.search(rf"^##\s+{re.escape(p.phase)}:", completed_text, re.MULTILINE))
                if not is_on_disk and not is_archived:
                    problems.append({
                        "file": "sprint.md",
                        "code": "broken-spec-link",
                        "message": f"phase {p.phase} is neither on disk nor archived in completed.md",
                    })

                if not p.tasks:
                    continue
                known_task_ids: set[str] = set()
                if specs_script:
                    try:
                        proc = subprocess.run(
                            [sys.executable, str(specs_script), "--root", str(root), "show", p.phase],
                            capture_output=True,
                            text=True,
                            timeout=10,
                        )
                        if proc.returncode == 0:
                            known_task_ids = {t["id"] for t in json.loads(proc.stdout).get("tasks", [])}
                    except Exception:
                        pass
                if not known_task_ids and is_on_disk:
                    known_task_ids = {f.stem for f in phase_dir.glob("t-*.md")}
                for tid in p.tasks:
                    if tid not in known_task_ids:
                        problems.append({
                            "file": "sprint.md",
                            "code": "subset-unknown-task",
                            "message": f"task {tid} does not exist in phase {p.phase}",
                        })
        except Exception:
            pass

    for doc in HTML_DOCS:
        doc_path = sprint_dir / doc
        if not doc_path.is_file():
            problems.append({"file": doc, "code": "missing-html", "message": f"{doc} missing"})
            continue
        problems.extend(html_problems(doc, doc_path.read_text(encoding="utf-8")))

    sprint_text = sprint_file.read_text(encoding="utf-8") if sprint_file.is_file() else ""
    for doc in CLOSING_DOCS:
        if f"(./{doc})" in sprint_text or (sprint_dir / doc).exists() or (sprint_dir / doc).is_symlink():
            problems.extend(closing_doc_problems(sprint_dir, doc))

    ok = len(problems) == 0
    if not ok:
        fail("lint failed", 1, sprint=sprint_dir.name, ok=False, problems=problems)
    emit({"sprint": sprint_dir.name, "ok": True, "problems": []})


def cmd_commands(args: argparse.Namespace) -> None:
    root = find_workspace_root(args.root)
    sprints = find_sprints_dir(root)

    statuses = [
        parse_sprint_md(entry).status
        for entry in sprints.iterdir()
        if entry.is_dir() and SPRINT_DIR_RE.match(entry.name) and (entry / "sprint.md").is_file()
    ]
    active_status = next((status for status in statuses if status in ("open", "locked")), None)
    has_closed = "closed" in statuses

    catalog = [
        {
            "command": "/pm-new-sprint",
            "title": "Create New Sprint",
            "description": "Scaffolds new 2-week sprint with RICE and MoSCoW prioritization",
            "usable": active_status is None,
            "reason": "An active sprint is currently open or locked" if active_status else "Ready to plan new sprint",
        },
        {
            "command": "/pm-sprint-explain",
            "title": "Explain Sprint",
            "description": "Briefly walks through sprint goals, priorities, and deliverables",
            "usable": active_status is not None,
            "reason": "Sprint available to explain" if active_status else "No active sprint",
        },
        {
            "command": "/pm-sprint-lock",
            "title": "Lock Sprint Scope",
            "description": "Locks sprint to prevent mid-flight scope creep",
            "usable": active_status == "open",
            "reason": "Sprint is open and ready to lock" if active_status == "open" else "Sprint is not in open status",
        },
        {
            "command": "/pm-sprint-unlock",
            "title": "Unlock Sprint Scope",
            "description": "Unlocks locked sprint with explicit confirmation and reason",
            "usable": active_status == "locked",
            "reason": "Sprint is locked" if active_status == "locked" else "Sprint is not locked",
        },
        {
            "command": "/pm-sprint-close",
            "title": "Close Sprint",
            "description": "Holds the closing meeting, writes the retrospective and minutes, and closes the sprint",
            "usable": active_status is not None,
            "reason": "Sprint available to close" if active_status else "No active sprint",
        },
        {
            "command": "/pm-sprint-implement",
            "title": "Implement Sprint",
            "description": "Executes full sprint work across non-colliding parallel waves",
            "usable": active_status is not None,
            "reason": "Sprint ready for implementation" if active_status else "No active sprint",
        },
        {
            "command": "/pm-sprint-status",
            "title": "Sprint Status",
            "description": "Shows real-time progress, claims, blockers, and ETA",
            "usable": active_status is not None,
            "reason": "Sprint status available" if active_status else "No active sprint",
        },
        {
            "command": "/pm-sprint-list",
            "title": "List Sprints",
            "description": "Lists all active, planned, and closed sprints",
            "usable": True,
            "reason": "Always available",
        },
        {
            "command": "/pm-sprint-cleanup",
            "title": "Clean Up Old Sprints",
            "description": "Deletes completed sprints and their specs that were closed at least a chosen time ago, after confirmation",
            "usable": has_closed,
            "reason": "Closed sprints available to clean up" if has_closed else "No closed sprint",
        },
        {
            "command": "/pm-commands",
            "title": "Sprint Commands Catalog",
            "description": "Lists all /pm-* commands and their availability",
            "usable": True,
            "reason": "Always available",
        },
        {
            "command": "/pm-backlogs",
            "title": "Scan and Manage Backlogs",
            "description": "Scans unscheduled specs and tasks, guiding scope selection and sprint planning",
            "usable": True,
            "reason": "Always available to scan; folding requires an open sprint" if active_status != "open" else "Ready to scan or fold into active sprint",
        },
    ]

    emit({"active_status": active_status, "commands": catalog})


class JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:
        fail(message, 2)


def build_parser() -> argparse.ArgumentParser:
    parser = JsonArgumentParser(description="Deterministic Sprint Engine")
    parser.add_argument("--root", help="workspace root containing specs/ and sprints/")
    sub = parser.add_subparsers(dest="command", required=True, parser_class=JsonArgumentParser)

    sub.add_parser("next-sprint")
    res = sub.add_parser("resolve")
    res.add_argument("sprint", nargs="?")

    create = sub.add_parser("create")
    create.add_argument("--title", required=True)
    create.add_argument("--slug")
    create.add_argument("--status", default="open")
    create.add_argument("--start")
    create.add_argument("--end")
    create.add_argument("--capacity-days", type=float, default=DEFAULT_CAPACITY_DAYS)
    create.add_argument("--phase")
    create.add_argument("--moscow")
    create.add_argument("--reach", type=float)
    create.add_argument("--impact", type=float)
    create.add_argument("--confidence", type=float)
    create.add_argument("--effort", type=float)

    add_phase = sub.add_parser("add-phase")
    add_phase.add_argument("sprint")
    add_phase.add_argument("phase")
    add_phase.add_argument("--tasks", nargs="+")
    add_phase.add_argument("--with-deps", action="store_true")
    add_phase.add_argument("--moscow")
    add_phase.add_argument("--reach", type=float)
    add_phase.add_argument("--impact", type=float)
    add_phase.add_argument("--confidence", type=float)
    add_phase.add_argument("--effort", type=float)
    add_phase.add_argument("--hotfix", action="store_true")
    add_phase.add_argument("--reason")

    lock = sub.add_parser("lock")
    lock.add_argument("sprint")
    lock.add_argument("--reason")

    unlock = sub.add_parser("unlock")
    unlock.add_argument("sprint")
    unlock.add_argument("--confirm", action="store_true")
    unlock.add_argument("--reason")

    closing_docs = sub.add_parser("closing-docs")
    closing_docs.add_argument("sprint")

    close = sub.add_parser("close")
    close.add_argument("sprint")
    close.add_argument("--carry-over", action="store_true")

    cleanup = sub.add_parser("cleanup")
    cleanup.add_argument("--older-than", required=True)
    cleanup.add_argument("--apply", action="store_true")
    cleanup.add_argument("--plan")

    sub.add_parser("list")
    show = sub.add_parser("show")
    show.add_argument("sprint")

    discover = sub.add_parser("discover")
    discover.add_argument("--capacity-days", type=float, default=DEFAULT_CAPACITY_DAYS)

    backlog = sub.add_parser("backlog")
    backlog.add_argument("--scope", choices=["specs", "tasks", "all"], default="all")
    backlog.add_argument("--sprint")

    status = sub.add_parser("status")
    status.add_argument("sprint", nargs="?")

    next_work = sub.add_parser("next-work")
    next_work.add_argument("sprint", nargs="?")

    lint = sub.add_parser("lint")
    lint.add_argument("sprint")

    sub.add_parser("commands")

    return parser


def _resolve_tandem_binary() -> str | None:
    import os
    import shutil
    for var in ("TANDEM_SELF", "TANDEM_BIN"):
        val = os.environ.get(var, "").strip()
        if val and Path(val).is_file():
            return val
    state_home = os.environ.get("XDG_STATE_HOME", "").strip()
    base_state = Path(state_home) if state_home else Path.home() / ".local" / "state"
    bin_name = "tandem.exe" if sys.platform == "win32" else "tandem"
    candidate = base_state / "tandem" / "bin" / "current" / "tandem" / bin_name
    if candidate.is_file():
        return str(candidate)
    return shutil.which("tandem")


def _uses_store_authority(argv: list[str]) -> bool:
    import os
    if os.environ.get("TANDEM_AUTHORITY", "").strip().lower() == "store":
        return True
    root: Path | None = None
    for i, token in enumerate(argv):
        if token == "--root" and i + 1 < len(argv):
            root = Path(argv[i + 1])
            break
        if token.startswith("--root="):
            root = Path(token.split("=", 1)[1])
            break
    if root is None:
        here = Path.cwd().resolve()
        for candidate in (here, *here.parents):
            if (candidate / ".factory").is_dir():
                root = candidate
                break
    if root is None:
        return False
    marker = root / ".factory" / "workspace.json"
    if marker.is_file():
        try:
            data = json.loads(marker.read_text(encoding="utf-8"))
            if isinstance(data, dict) and data.get("authority") == "store":
                return True
        except (OSError, ValueError):
            pass
    return False


def main() -> None:
    argv = sys.argv[1:]
    if _uses_store_authority(argv):
        tandem = _resolve_tandem_binary()
        if not tandem:
            fail("tandem is required in store mode; install tandem or run ./run.sh", 2)
        proc = subprocess.run([tandem, "sprint", *argv], check=False)
        sys.exit(proc.returncode)
    parser = build_parser()
    args = parser.parse_args()
    dispatch = {
        "next-sprint": cmd_next_sprint,
        "resolve": cmd_resolve,
        "create": cmd_create,
        "add-phase": cmd_add_phase,
        "lock": cmd_lock,
        "unlock": cmd_unlock,
        "closing-docs": cmd_closing_docs,
        "close": cmd_close,
        "cleanup": cmd_cleanup,
        "list": cmd_list,
        "show": cmd_show,
        "discover": cmd_discover,
        "backlog": cmd_backlog,
        "status": cmd_status,
        "next-work": cmd_next_work,
        "lint": cmd_lint,
        "commands": cmd_commands,
    }
    dispatch[args.command](args)


if __name__ == "__main__":
    main()
