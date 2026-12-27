---
name: specs-planner
description: Use when the user asks to create implementation plans, start a new phase, break down work into /specs/ tasks, or invoke /spec-plan, /spec-planner, /spec-planning, or /specs-planner. Captures branch strategy, repo-scoped p-### phase directories, t-### task files, involved repositories, requirement type, codebase structure, STRIDE threat modeling where applicable, UI mockups for frontend/UI work, existing implementation patterns, regression gates, task files, delivery gates, PR review loops, pipeline loops, cleanup, and merge readiness.
---

# Specs Planner

This skill ensures that all implementation plans and tasks are documented uniformly within the `/specs/` directory.

## Directory Structure

All plans must follow this hierarchy:
- `specs/p-###-[repo-slug]/impl.md`: The master plan for a single-repository phase.
- `specs/p-###-multi/impl.md`: The master plan for a multi-repository phase.
- `specs/p-###-[repo-slug]/t-###.md`: Individual task breakdowns.

## Workflows

### 0. Choose Branches Before Planning
Before creating or updating a phase, determine the branch strategy with the user.

1. Inspect existing branch names, recent spec files, and knowledgebase notes for the repository's branch naming pattern.
2. Suggest a working branch name that follows the observed pattern. If no pattern is clear, suggest `<type>/<short-description>` using a type such as `feature`, `bugfix`, `hotfix`, `refactor`, `chore`, `docs`, or `test`.
3. Ask the user to choose what branch to work on. Present the suggested branch name and allow the user to enter a different branch name.
4. Ask the user to choose which branch the work should merge into. Suggest the repository's primary branch, preferring `main`, then `trunk`, then `master`, then the configured default branch. Allow the user to enter a different target branch.
5. Learn the selected branch naming pattern for future planning by recording it in the generated `impl.md`. If the repository has `knowledgebase/context-history/` or `knowledgebase/guidelines/`, add or update a concise branch naming note there as well.

### 0b. Unattended Mode
Unattended mode applies only when the caller states it explicitly (for example `/idea --auto`).
In unattended mode:
1. Do not ask the user anything. Use the value you would have suggested for the working branch and the merge target.
2. Do not add the phase to a sprint and do not invoke `/pm-new-sprint`. Leave new phases in the backlog.
3. If something is ambiguous enough to change scope, do not guess: add it to "Open Questions" in `impl.md`, mark the affected task `Blocked`, and continue.
4. List every default you took under "Decisions Taken Unattended" in `impl.md`.
Everything else in this skill applies unchanged.

### 1. Inspect The Existing Codebase
Before creating or changing implementation tasks, inspect the current codebase so the plan follows the project's real structure and patterns.

1. Read the repository overview files, such as `README.md`, `AGENTS.md`, `WORKFLOW.md`, and relevant `knowledgebase/` entries when they exist.
2. Inspect the directories, modules, tests, routes, models, components, services, and configuration files related to the requested work.
3. Identify existing implementation patterns that should guide the change, including naming, layering, validation, error handling, dependency use, test style, and documentation style.
4. Include a code structure or directory structure diagram in the plan. Use a fenced `text`, Mermaid, PlantUML, or similar diagram format that makes the relevant files and relationships easy to scan.
5. Record the existing code paths and patterns each task should follow. If the affected area cannot be determined from the request, note the assumption or ask the user before planning risky work.

### 2. Identify Repository Scope And Phase Name
Before creating or changing a phase, determine which repositories are involved and use them in the phase naming and `impl.md` metadata.

1. Inspect the current repository name, linked codebases, relevant paths, and user request to identify every repository involved.
2. For single-repository work, name the phase directory `p-###-[name-of-repo]`, where `[name-of-repo]` is a lowercase repo slug derived from the repository name.
3. For multi-repository work, name the phase directory `p-###-multi`.
4. Record all involved repositories in `impl.md` under **Repository Scope**, including each repo's role in the phase.
5. Strictly enforce project boundaries: the workspace belongs to a specific project only. Only include the current repository and repositories explicitly linked under `codebase-symlinks/`. Never include unlinked sibling or parent projects in phase scopes or tasks.
6. Do not use legacy `phase-XXX` directory names for new phases. Existing legacy directories may be read for context only.

### 3. Classify Requirements
Classify every implementation requirement before tasking it:

- `New Feature`: adds a capability or behavior that does not currently exist.
- `Enhancement`: improves, extends, optimizes, or refines existing behavior without changing its core intent.
- `Bug Fix`: corrects broken, unintended, inconsistent, insecure, or regressed behavior.

Use the classification to choose branch type, testing strategy, regression coverage, rollout notes, and review focus. When a task contains mixed work, split it or clearly label the primary classification and any secondary impacts.

### 3b. Threat Model With STRIDE (Where Applicable)
Before tasking, decide whether the phase needs a STRIDE threat model and record the result in the `## Threat Model (STRIDE)` section of `impl.md`.

**When STRIDE applies**: the phase adds or changes authentication or session identity, authorization or privileges, public or internal APIs, IPC or webhooks, user-controlled input or file paths, subprocess or shell execution, persisted secrets, state, or audit logs, third-party integrations, multi-agent trust boundaries, or resource and rate limits.

**When `N/A` applies**: the phase has no trust boundary, input, auth, data-store, privilege, execution, or resource-limit surface, for example docs or copy, comments, visual-only styling, or an internal refactor that adds no new input, permission, persisted state, or execution path. Replace the whole section with one line: `N/A — <rationale>`. A bare `N/A` is not enough.

When STRIDE applies:
1. Fill **Applicability** and **Trust Boundaries & Data Flows**: the actors, components, and data that cross each boundary the phase touches.
2. Walk every category against those boundaries and fill its table row with the concrete threat, the mitigation, and the owning `t-###` with its sad-path test. Mark a single category `N/A` with a reason when it truly does not apply.
   - **Spoofing** (Authentication): a caller, session, or identity is impersonated. Mitigate with strong authentication, verified caller identity, and token or session binding.
   - **Tampering** (Integrity): data, config, argv, or paths are modified without authorization. Mitigate with input and schema validation, canonical path containment, integrity checks, and atomic writes.
   - **Repudiation** (Non-repudiation): actions cannot be attributed or security events are silenced. Mitigate with append-only or tamper-evident audit logs recording actor, timestamp, and correlation ID.
   - **Information Disclosure** (Confidentiality): PII, secrets, internal IDs, prompts, or stack traces leak. Mitigate with redaction, environment scrubbing, hashed public identifiers (`knowledgebase/guidelines/security.md`), least-privilege file modes such as `0o600`, and sanitized errors.
   - **Denial of Service** (Availability): unbounded inputs, processes, locks, or queues exhaust resources. Mitigate with size and depth caps, timeouts, rate limits, non-blocking I/O, and bounded concurrency.
   - **Elevation of Privilege** (Authorization): RBAC or IDOR checks are bypassed or an isolation boundary is escaped. Mitigate with fail-closed authorization enforced at the core or backend boundary and least privilege.
3. Turn every mitigation into work: an objective in the owning task, an entry in that task's `## Security` (`STRIDE threat model reviewed` checkbox and **STRIDE Mitigations & Sad-Path Tests**), and a malicious-input or abuse-case test drawn from `knowledgebase/best-practices/malicious-payloads.md` when it exists.
4. For tasks with no security surface, tick the STRIDE checkbox with its `N/A` wording and write `N/A` in **STRIDE Mitigations & Sad-Path Tests**.

### 4. Add UI Mockups For Frontend/UI Work
When a phase or task creates or changes user-facing frontend/UI behavior, include UI mockups before implementation tasking is finalized.

1. Identify whether the requested work touches screens, flows, components, content hierarchy, navigation, forms, tables, dashboards, visual states, responsive layout, accessibility affordances, or interaction behavior.
2. If frontend/UI work is involved, add a **UI Mockups** section to `impl.md` and every affected task file. Backend-only, infrastructure-only, docs-only, and internal tooling tasks may mark this section `N/A`.
3. Keep mockups low-fidelity but implementation-useful. Use fenced `text`, Mermaid, or another readable diagram format to show layout, major regions, hierarchy, flows, states, and responsive differences.
4. Include the expected states relevant to the task, such as loading, empty, error, success, disabled, validation, permissions, and destructive-confirmation states.
5. Include mobile and desktop variations when the feature must be responsive.
6. Add notes for accessibility and interaction requirements when they affect implementation, such as focus order, keyboard behavior, labels, contrast, reduced motion, or screen-reader text.
7. If visual requirements are uncertain, document assumptions in the mockup section instead of leaving the UI undefined.

### 4b. Check Active & Planned Work
Before breaking work into tasks, make sure the plan does not conflict with work already running or planned.
1. Run `python3 .agents/skills/agent-coordination/scripts/coord.py overview` and read running sessions, open claims, and open queries.
2. Read in-progress work (`tandem spec in-progress`) and the `Pending`, `In Progress`, and `Blocked` tasks across stored specs (`tandem spec list` / `spec_list`).
3. Compare each new task's **Affected Paths** with the paths of claimed and planned tasks. On overlap, either sequence the tasks with **Depends On** or ask the user.
4. If `coord.py` is unavailable or fails, say so and rely on `tandem spec in-progress` (or `specs/in-progress.md` in folder mode) and the specs only.

### 4c. Sprint Sizing & Sprint Integration
Before finalizing a new phase, evaluate sprint sizing and alignment with active sprints:
1. **Capacity Sizing**: Apply two limits. A single phase above `5.0` effort-days or `12` implementation tasks (`oversized` in `sprints.py discover`) is split into smaller phases. Work that approaches or exceeds the 2-week sprint capacity (`10.0` effort-days or `15` implementation tasks) is its own sprint or more: split the work into multiple cohesive `p-###-*` spec phases and invoke `/pm-new-sprint` to package them into a new sprint (with RICE, MoSCoW, `sprint.md`, and BRD/FRD/FSD HTML deliverables).
2. **Active Sprint Assignment**: When the work is sized appropriately for a single phase, check for an active sprint via `python3 .agents/skills/pm-new-sprint/scripts/sprints.py resolve`:
   - If an active sprint is `open`, ask the user whether to add the new spec phase to the sprint using `sprints.py add-phase` (with RICE and MoSCoW priority, subject to sprint capacity overload checks) or keep it in the product backlog.
   - If an active sprint is `locked`, inform the user that no new phase can be added until the next sprint opens unless this phase is an emergency `hotfix` (`sprints.py add-phase --hotfix --reason "<reason>"`).
3. If `sprints.py` is unavailable or no `sprints/` directory exists, proceed with normal standalone spec planning.

### 4d. Fresh Start
Every phase begins by proving that the project builds from nothing. `specs.py new-phase` adds this as task `t-001`, and no other task of the phase can start before it is `Done`.

1. Local development only. Planning never deletes anything: the task runs when development starts (`/spec-implement`).
2. For every repository in Repository Scope, run `python3 .agents/skills/spec-planner/scripts/fresh_start.py --root <checkout> scan` and check the listed projects and steps. If the repository needs other build or test commands, plan a committed `.fresh-start.json` (see `knowledgebase/guidelines/fresh-start.md`).
3. The script deletes build output, dependencies (npm, Composer, Cargo, Python and similar) and this project's own Docker containers, networks and built images, then installs, builds and tests. It keeps Docker volumes, `.env` files, shared download caches and every other project.
4. Leave the task out only when the user asks or the phase has nothing to build, with `new-phase --no-fresh-start "<reason>"`. The reason is recorded in `impl.md`.

### 5. Creating a New Phase
When a user asks to "create a plan" for a new milestone:
1. Identify the next phase number: `python3 .agents/skills/spec-planner/scripts/specs.py next-phase` (it counts `p-###-*` and legacy `phase-XXX` directories).
2. Complete **Choose Branches Before Planning**.
3. Complete **Inspect The Existing Codebase**.
4. Complete **Identify Repository Scope And Phase Name**.
5. Complete **Classify Requirements**.
5b. Complete **Threat Model With STRIDE (Where Applicable)**.
6. Complete **Add UI Mockups For Frontend/UI Work**.
6b. Complete **Check Active & Planned Work**.
6c. Complete **Sprint Sizing & Sprint Integration**: if oversized, split into multiple cohesive phases and invoke `/pm-new-sprint`. If fitting into an active open sprint, run `sprints.py add-phase`. If active sprint is locked, require `--hotfix` and reason or defer to next sprint.
7. Break the milestone into implementation tasks.
8. Create the phase with its first task (fresh start) and its final delivery task from the templates:
   `python3 .agents/skills/spec-planner/scripts/specs.py new-phase (--repo <repo-slug> | --multi) --title "<phase title>" --branch <working-branch> --target <merge-branch> [--pattern "<branch pattern>"] [--pattern-source "<source>"] [--no-fresh-start "<reason>"]`
   It writes `specs/p-###-[repo-or-multi]/impl.md` from `assets/impl.md`, the fresh start task `t-001.md` from `assets/fresh-start-task.md`, and the delivery task `t-002.md` from `assets/delivery-task.md`, with the numbers, branches, and scope filled in.
9. Add each implementation task: `python3 .agents/skills/spec-planner/scripts/specs.py new-task <phase> --title "<title>" --type "<New Feature|Enhancement|Bug Fix>" [--depends t-###…] [--paths <path>…]`. It renders `assets/task.md`, inserts the task before the delivery task, renumbers the delivery task so it stays last, and updates the `impl.md` Timeline and Tasks lists.
10. Fill every `[...]` placeholder in `impl.md` and the task files with the real plan content (description, classification, knowledge references, codebase guide, structure diagram, STRIDE threat model, UI mockups, objectives, and the rest). Leave nothing in brackets.
11. Generate the plan's parallelism: `python3 .agents/skills/spec-planner/scripts/specs.py waves <phase> --write` fills the `## Parallel Waves` section of `impl.md` from each task's `## Depends On` and `## Affected Paths`. Re-run it whenever tasks, dependencies, or paths change.
12. Run `python3 .agents/skills/spec-planner/scripts/specs.py lint <phase>` and fix every reported problem (missing sections, unfilled placeholders, status or title disagreement between `impl.md` and the task files, delivery task not last) until it reports `"ok": true`.
13. Update `GEMINI.md` to point to the new active phase when that file exists.

If `specs.py` or its `assets/` are unavailable or fail, say so and do the same work by hand: copy the files in `assets/` (or the templates under **Templates**), replace each `{{field}}` yourself, keep the fresh start first and the delivery task last, and keep `impl.md` in sync.

### 6. Adding a Task to an Existing Phase
When a user asks to "add a task" or "break down" part of a phase:
1. Identify the active phase directory: `python3 .agents/skills/spec-planner/scripts/specs.py resolve [<phase>]`.
2. If the phase does not already record working branch, merge target, and branch naming pattern, complete **Choose Branches Before Planning** and update `impl.md`.
3. If the phase does not already record repository scope, complete **Identify Repository Scope And Phase Name** and update `impl.md`.
4. Inspect the existing codebase area affected by the new task and update the phase's code structure diagram or existing pattern notes when needed.
5. Classify the new requirement as `New Feature`, `Enhancement`, or `Bug Fix`.
5b. Complete **Threat Model With STRIDE (Where Applicable)** for the new task: add its threats and mitigations to the phase's `## Threat Model (STRIDE)` (or record `N/A — <rationale>` when the phase has none yet) and fill the task's STRIDE items under `## Security`.
6. Complete **Add UI Mockups For Frontend/UI Work** for any frontend/UI tasks.
7. Create each task with `specs.py new-task` (see Workflow 5, step 9). The script picks the next task number, inserts the task before the final delivery task, renumbers the delivery task, and updates the `impl.md` Timeline and Tasks lists.
8. Fill the task's `[...]` placeholders, run `specs.py waves <phase> --write` to refresh the `## Parallel Waves` section, then run `specs.py lint <phase>` until it reports `"ok": true`.

If the script is unavailable, fall back to the manual steps: determine the next `t-###` number, copy `assets/task.md`, insert the task before the delivery task, renumber the delivery task, and update the `impl.md` task lists.

## Templates

The templates live in `assets/` next to this file. `specs.py` renders them; they can also be copied by hand when the script is unavailable.

| File | Creates | Script-filled fields (`{{field}}`) |
|---|---|---|
| `assets/impl.md` | `impl.md` (Implementation Plan, including the generated `## Parallel Waves` section) | `title`, `branch`, `target`, `pattern`, `pattern_source`, `phase_dir`, `scope_type`, `primary_repo`, `timeline`, `tasks` |
| `assets/task.md` | `t-###.md` (Task) | `task_id`, `title`, `type`, `paths`, `depends`, `branch`, `target` |
| `assets/fresh-start-task.md` | the first task, which cleans, rebuilds and tests | `task_id`, `branch`, `target` |
| `assets/delivery-task.md` | the final delivery task | `task_id`, `branch`, `target` |

Everything else in a template is a `[...]` placeholder for the agent to replace with real content. `specs.py lint` fails while a placeholder or a `{{field}}` is left in a phase file.

Every task file includes `## Affected Paths` and `## Depends On` so overlapping work can be detected. Every phase plan includes Branch Strategy, Repository Scope, Code Structure Diagram, Timeline, and Tasks. `assets/impl.md` also scaffolds `## Threat Model (STRIDE)` (applicability, trust boundaries, and one row per S/T/R/I/D/E category), and `assets/task.md` adds a STRIDE review checkbox and **STRIDE Mitigations & Sad-Path Tests** under `## Security`; `specs.py lint` flags them while unfilled, and `specs.py show` returns the section as `threat_model`. Phases planned before the section existed are not required to add it. The delivery task always comes last and, when the agent workspace itself is a git repository, also delivers the workspace changes.

## Mandates
- **Script-First**: Create phases and tasks with `specs.py new-phase` / `new-task` and finish with `specs.py lint`, falling back to the `assets/` templates by hand only when the script is unavailable.
- **Zero-Padding**: Always use 3 digits for phases and tasks (e.g., `p-001-my-repo`, `p-002-multi`, `t-005.md`).
- **Phase Directory Naming**: New phase directories MUST use `p-###-[name-of-repo]` for single-repo work and `p-###-multi` for multi-repo work. Do not create new `phase-XXX` directories.
- **Task File Naming**: New task files MUST use `t-###.md`. Do not create new `task-YYY.md` files.
- **Repository Scope**: Every `impl.md` MUST include the repositories involved and each repository's role in the phase.
- **Sync**: Every new task MUST be reflected in the corresponding `impl.md`.
- **Validation**: Ensure directories exist before writing files.
- **Branch Choice**: Always ask the user to choose the working branch and merge target before creating or updating implementation tasks. Suggest values, but allow user-entered branch names, except in Unattended Mode, where the suggested values are used and recorded.
- **Branch Pattern Learning**: Always capture the chosen branch naming pattern in `impl.md`, and update a concise knowledgebase note when a knowledgebase exists.
- **Codebase First**: Always inspect the existing codebase and use its structure, patterns, tests, and conventions as the guide for implementation tasks.
- **Structure Diagram**: Every phase plan and code-changing task MUST include a code structure or directory structure diagram in fenced `text`, Mermaid, PlantUML, or similar diagram form.
- **UI Mockups**: Frontend/UI phases and tasks MUST include low-fidelity UI mockups covering primary screens or components, responsive variants, important states, interaction notes, and accessibility notes. Non-UI work may mark UI mockups as `N/A`.
- **Requirement Classification**: Every code-changing task MUST classify its requirement as `New Feature`, `Enhancement`, or `Bug Fix`, with a short rationale and regression risk.
- **No Regressions**: Development tasks MUST identify affected existing behavior and require tests or validation that prove the change does not introduce regressions.
- **Active Work Check**: Always complete **Check Active & Planned Work** before tasking, and give every code-changing task `## Affected Paths` and `## Depends On`.
- **Fresh Start First**: The first task in every new phase MUST be the fresh start, and it MUST pass before any other task starts. Use `fresh_start.py`; never replace it with `docker system prune` or `git clean -X`. Phases planned before this rule are not required to add it.
- **Delivery Task Last**: The final task in every phase MUST be the delivery task: commit > create PR > code review and remediation loop until review passes > pipeline wait and fix loop until pipelines pass > merge PR.
- **Workspace Is Delivered Too (folder mode only)**: In folder mode, when the agent workspace is itself a git repository, the delivery task commits (and, when it has a remote, PRs and merges) the workspace's own changes. In store mode (`.factory/workspace.json` sets `"authority": "store"`), specs, sprints, and knowledgebase notes live in the shared workspace store (`tandem spec`, `tandem sprint`, `tandem kb`) with immutable revision history — never commit `specs/`, `sprints/`, or `knowledgebase/` directly to git.
- **Test-First**: A task is not "Pending → In Progress → Done" without its unit tests written *before* implementation code and passing before the task is marked complete.
- **Threat Modeling (STRIDE)**: Every new phase MUST complete **Threat Model With STRIDE (Where Applicable)** before tasking: model all six categories against the phase's trust boundaries and turn each mitigation into task objectives, `## Security` items, and sad-path tests, or record `N/A — <rationale>` when the phase has no security surface.
- **Security Gate**: A task involving code changes MUST be security audited, with the audit passing, before it can be marked complete. Use the `security-auditor` agent or `security-review` skill for the audit.
- **Knowledge Loop**: Every task MUST record which `knowledgebase/` references were consulted going in, and what (if anything) should be added back to `knowledgebase/best-practices/` coming out.
- **Review Cleanup**: The final delivery task's code review phase MUST include a cleanup pass (`/code-cleanup --diff <merge-target>`) that removes unnecessary comments, favors self-documenting code, and permits documentation-generator comments when they add value.
- **Test Cleanup**: The final delivery task MUST run `/cleanup-tests` on the tests added or changed in the phase (`git diff <merge-target>`), apply its cleanup and missing coverage, and keep relevant suites green before committing.
- **Sprint Sizing & Governance**: Split a phase above 5.0 effort-days or 12 implementation tasks into multiple cohesive phases. When the work fills a sprint (10.0 effort-days or 15 implementation tasks), package the phases with `/pm-new-sprint`. Integrate phases into active sprints with `sprints.py add-phase`, respecting locked sprint gates unless an emergency `--hotfix` is justified. In Unattended Mode, leave new phases in the backlog and do not invoke `/pm-new-sprint`.

## Store Access

- **CLI**: `tandem spec new-phase | new-task | write | lint | waves`
- **MCP**: `spec_new`, `spec_write`, `spec_lint`, `spec_list`, `spec_read`
- **Concurrency & Unavailable Store**: Pass `base_revision` on writes and re-read on conflict. Do not write or commit files under `specs/` or `sprints/` directly in store mode; if the store is unavailable, run `tandem store status` and report the error to the user.
