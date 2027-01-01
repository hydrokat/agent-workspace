# Changelog

## [Unreleased]

## [2.11.0] — 2027-01-01

Adds Ideas and Feasibility tabs to tandem mode (`p-080`). **Version impact: Minor.**

### Added

- **Ideas and Feasibility tabs in tandem mode (Version impact: Minor)**: the Specs, Tasks & Sprints window lists ideas and feasibility reports from the workspace store. Both can be read, commented on, edited and deleted; a delete asks first. `/idea` records the idea there and links its report, and `foundry_idea_update` takes `feasibility_path`.

## [2.10.0] — 2026-12-31

Gets a stuck Foundry sprint moving: merges made anywhere finish their tasks, `[APPROVE]` and `[MERGE]` work when you work alone, auto-merge runs in the dashboard, and a sprint can be cancelled (`p-073`). **Version impact: Minor.**

### Added

- **`/cancel-sprint` (Version impact: Minor)**: ends a sprint that is running, verifying or cleaning up, paused or not. After you type `CONFIRM`, it stops the sprint's agents, returns unfinished tasks to the queue (also in their task files), dismisses its questions and leaves the Foundry idle. Branches, worktrees and open requests are kept and listed. Only you can run it.

### Changed

- **Auto-merge now works in the Foundry dashboard (Version impact: Minor)**: it ran only on the older `serve` screen. If `auto_merge` is on and confirmed, the dashboard now merges every request that passes all checks without asking. Turn it off in `Settings` if you do not want that. The `PRS` tab shows what the forge last said about each request.

### Fixed

- **A request merged outside the Foundry left its sprint unfinished**: its task is now marked merged, also when it was merged while the Foundry was still reviewing it or waiting for CI.
- **`[MERGE]` was refused for your own pull request**: `[APPROVE]` now records your review of the current commit, which is what `[MERGE]` and `/merge` read. Over open findings of the reviewer it asks first.
- **`[MERGE]` marked the request merged but not its task.**
- **Approve, merge and other button results showed only on the Settings tab**: every result is now in Logs.
- **Two dashboards could try to merge the same request twice** with auto-merge on. This needs both, and the store service, to run this release.
- **A merge set stopped after its first request** while GitHub was still working out whether the next one merges: it now waits a few seconds.
- **A confirmation dialog over an open document could not be answered.**

### Security

- **Auto-merge holds (Version impact: Minor)**: it merges only requests of the running sprint, and never a commit that a cancelled sprint left open, also when the sprint is built again. A question an agent has only suggested an answer to still holds the merge. Agents can no longer resolve or delete a question that holds a merge, or set a task to `MERGE_READY` or `MERGED` through the MCP tools.
- **Dashboard settings from an agent's terminal**: turning auto-merge on, other settings, pausing and task status changes are refused and recorded, as commands already were.
- **`[APPROVE]`** asks before it approves a commit the screen has not shown or nothing has reviewed.

## [2.9.1] — 2026-12-31

Lets you choose an idea's direction and answer questions in the Foundry dashboard (`p-072`). **Version impact: Patch.**

### Fixed

- **No way to choose an idea's direction in the Foundry dashboard (Version impact: Patch)**: an assessed idea's options are now listed in the Inbox. A number or a click picks one, and `Enter` confirms it. `/choose [I#n] <number>` does the same from the Command Pane, and the log says when an idea is waiting.
- **Answers in Queries had no effect (Version impact: Patch)**: an answer now unblocks its task, and answering the sprint question starts the build. Questions show their full text and up to nine options. A `/build` question that an agent had answered can be answered by you.
- **Plans were hard to read in the log (Version impact: Patch)**: replies with several lines now show one log line for each.

## [2.9.0] — 2026-12-30

Adds a window that shows one spec, task, sprint or idea in full, to read, comment on and edit (`p-071`, PR #128). **Version impact: Minor.**

### Added

- **Reading window (Version impact: Minor)**: `Enter`, or a click on the selected row, opens a spec, task, sprint or idea in a window with its whole text, wrapped and scrollable. In the Foundry it opens from the Inbox, Sprints, Specs and Tasks tabs; in tandem mode from the Specs, Tasks & Sprints browser. `c` comments and `e` edits, both with several lines and paste, and `Ctrl+S` saves.
  - A save is refused when the text changed since it was opened. The draft is kept, `Ctrl+R` shows the newer text, and only a confirmed second save replaces it.
  - Leaving with unsaved changes asks first. Changing a spec that was already reviewed, or commenting on it, warns that it may need `/plan` again.
  - A text with hidden secrets or control characters is read-only here, so a save can't replace what is hidden. A task without a document can only have its title edited.

### Changed

- **`Enter` on a Foundry task opens it (Version impact: Minor)**: it no longer changes the task's status. `c` and `[CYCLE]` still do.
- **Pasting in the Foundry dashboard (Version impact: Patch)**: pasted text only goes to an open input and no longer triggers shortcuts. A pasted line break no longer submits the input.

### Fixed

- **Foundry lists did not scroll (Version impact: Patch)**: the Inbox, Sprints, Specs and Tasks lists now follow the selection, which stops at the last row. Specs and Sprints rows can be selected, and with a repo scope set, `[FILTER TASKS →]` and the selection match the spec shown.
- **Clipped text in the Specs, Tasks & Sprints browser (Version impact: Patch)**: the detail pane wraps long lines.

## [2.8.2] — 2026-12-30

Fixes ideas that could not be saved and agent logs that were cut off (`p-070`, PR #126). **Version impact: Patch.**

### Fixed

- **Ideas could not be saved (Version impact: Patch)**: since `v2.8.0`, `foundry_idea_create`, `/idea` and every edit or comment in the Inbox failed with "Found field 'comments', but no such field exists for table 'idea'", because the database schema lacked the field. It is now defined, and ideas saved before `v2.8.0` load as they are. A new test saves every record type in the real database, so a field missing from the schema fails in CI. Quit and reopen a running session to pick up the fix.
- **Agent logs were cut off (Version impact: Patch)**: long messages now wrap under their own start, or under the labels in a narrow pane. The log scrolls row by row, and stays where it is when new entries arrive while you are scrolled back.

## [2.8.1] — 2026-12-30

Fixes the Foundry dashboard refusing the user's own commands (`p-069`, PR #124). **Version impact: Patch.**

### Fixed

- **Foundry dashboard refused the user's commands (Version impact: Patch)**: the session was created with the Guildmaster, so its agent variables (`TANDEM_ROLE`, `TANDEM_SESSION_ID`, `TANDEM_CLI`, `TANDEM_COORD_DIR`) reached the dashboard pane, which answered `/retry` and other user-only commands with "This is an agent's terminal". The variables are now set on the Guildmaster's pane only, and restarting one of tandem's own panes no longer marks it as an agent. Quit and reopen a running Foundry session to pick up the fix.
- **Command replies hidden by the repo scope (Version impact: Patch)**: what you type in the Command Pane, its replies and its errors now show in Logs whatever the repo scope.

## [2.8.0] — 2026-12-29

Adds an always-visible Foundry Command Pane below Agent Logs, an Ideas Inbox view with comment support, a non-task dispatch guard, and Guildmaster-managed spawn/despawn lifecycle during `/build` (`p-068`, PR #122). **Version impact: Minor.**

### Added

- **Foundry Command Pane (Version impact: Minor)**: adds `command_pane.rs` directly below Agent Logs (`FocusZone::Command`, `/` or click to focus, `↑`/`↓` redacted history up to 50 commands, `MAX_CMD_CHARS = 2_000`, control-char stripping, `Ctrl+g` passthrough, panic-safe overlapping `in_flight` tracking) wired asynchronously to `Executor` with non-blocking snapshot-scoped `/merge` checks and explicit refusal on unconditional `/force-merge`.
- **Ideas Inbox View & `foundry_idea_comment` (Version impact: Minor)**: adds `FoundryTab::Inbox` (`INBOX`, hotkey `i`/`7`), `Inbox` burger menu item with badge, `views/inbox.rs` (filters, create/edit/comment/retry, target-pinned `CONFIRM`-gated delete blocking mouse retargeting), `[RETRY ASSESSMENT]` positioned above body/comments in `inspector.rs`, backward-compatible `#[serde(default)] comments` on `IdeaRecord` with length/count caps and scrubbing, and the `foundry_idea_comment` MCP tool deriving `author` strictly from session `actor`.

### Fixed

- **Non-task dispatch guard (Version impact: Patch)**: `foundry_agent_dispatch` now rejects missing / `idea-*` IDs with `error: "not_a_task"` and non-`Queued` tasks with `error: "task_not_queued"` instead of wedging slots in `WORKING`. Updates `templates/skills/foundry-orchestrator/SKILL.md` to direct idea retries to `/retry I#n` or the `INBOX` tab.
- **Guildmaster `/build` staffing & supervisor invariants (Version impact: Patch)**: honors `auto_assign` in `SupervisorConfig`, unifies `launch_task` and `dispatch_spawned_slots` (enforcing `ExecutingSprint | HotfixPreempt`, hotfix sprint match, `coders` cap, `rebase_after_hotfix`, and `paths_overlap`), requeues orphaned `Coding` tasks after force-despawn checkpoints, guards `Working | PausedHotfix` and task-assigned `WakingUp` slots against non-forced despawn, and restricts `force: true` despawn to `ActorKind::User`.
- **Atomic idea writes & input safety (Version impact: Patch)**: serializes idea creation with `write_guard()` and propagates DB list errors instead of overwriting `idea-1`; switches idea updates/comments to atomic `repo.update`; ignores `Ctrl`/`Alt` character chords in Command Pane and Inbox inputs; and syncs/clears stale Inbox selection on tab changes.

## [2.7.0] — 2026-12-29

Turns the Foundry floor into a living cave fortress, and lets the Foundry staff itself within the agent limit (`p-067`). **Version impact: Minor.**

### Added

- **Cave fortress (Version impact: Minor)**: draws the Foundry floor as six caverns joined by tunnels under a surface with a gate, in all four themes and with `TANDEM_ASCII=1`. Panes too small for it keep the six boxes.
- **Agents live on the map (Version impact: Minor)**: idle agents walk out to the surface and wait there with their idle time, walk back in when given a task, and are despawned after more than 10 idle minutes. New and called-back agents walk in from the surface. Reduced motion skips the walking.
- **Staffing within the limit (Version impact: Minor)**: a task takes an idle agent with its role, else calls back a despawned one, else spawns one while fewer than `max_workers` are working, else waits. `foundry_agent_spawn` and `foundry_agent_dispatch` follow the same rules and answer `max_workers_reached`, `agent_available`, `busy` or `dismissed` when they refuse. Roster changes are compare-and-set, so separate processes cannot exceed the limit.

### Changed

- **The Guildmaster (Version impact: Patch)**: the Foundry's Orchestrator, formerly titled "High Thane", is now called the Guildmaster in the dashboard, pane titles, docs and skills. Ids, settings keys and `TANDEM_ROLE` keep the name `orchestrator`, and Factory Mode is unchanged.

### Fixed

- **Tasks no longer fail for want of an agent (Version impact: Patch)**: a delivery without a reviewer or integrator slot now gets one, or waits, instead of failing with "There is no reviewer slot".
- **Reviews that start together (Version impact: Patch)**: the Foundry runs one git command on its worktree records at a time. Two at once could stop a delivery with "failed to read .git/worktrees/…/commondir".
- **A planner at work is never taken for idle (Version impact: Patch)**: the planner takes and gives back its slot under the same lock as the idle check.

## [2.6.0] — 2026-12-29

Delivers Foundry UX polish, delegated `/idea` orchestration, Dwarven agent naming, animated corridor movement, live PR Approve/Merge/link actions, clickable token quota breakdown, Settings system controls (`Save`, `CONFIRM`-gated `Update`, `Save & Quit`), restores `tandem-macos` as a required release gate (`p-066`), and fixes the `AgyRunner` tree-guard race during delivery cleanup. **Version impact: Minor.**

### Added

- **Delegated `/idea` orchestration and Dwarven naming (Version impact: Minor)**: Foundry `/idea` now spawns a dedicated `planner` worker in `ARCHIVES` instead of running inline in the orchestrator; reserves slot 0 / `"orchestrator"` / `"0"` and deduplicates cleaned `task_id` in `mcp/foundry_agents.rs`; adds a cross-platform 24-name Dwarven pool (`DWARF_NAMES`, `sanitize_dwarf_name`, `allocate_unique_dwarf_name`); and records orchestrator-actor-gated MCP activity (`record_orchestrator_activity`) so the fortress reflects live orchestrator work.
- **Responsive burger menu and animated 6-room fortress (Version impact: Minor)**: replaces inline topbar tabs with a responsive `[☰ MENU (N)]` trigger opening centered `MenuModal` (`m` hotkey, `1`–`6` preserved), and adds corridor waypoints (`pathfind.rs`) with bounded `Floor6Animator` movement across rooms (8-cell trail cap, honoring `TANDEM_REDUCED_MOTION=1` and `TANDEM_ASCII=1`).
- **Live PR actions and browser links (Version impact: Minor)**: adds a clickable `#<num> ↗` PR link (`'o'` hotkey) validated with strict host, shape, and traversal guards in `ui/link.rs`; wires dashboard Approve, Merge, and Merge-Set actions to live `ActorKind::User` execution with `AGENT_ENV_VARS` checks, pre-merge audit, all-or-nothing merge-set pre-validation, and no silent force-merge.
- **Token quota breakdown and Settings system actions (Version impact: Minor)**: makes Telemetry `TOK` clickable (`'t'` hotkey) to open scrollable `QuotaModal` backed by pure `quota_breakdown` (zero secret reads, `RedactContext::from_env()`). Adds Settings `SYSTEM` controls for **Save**, **`CONFIRM`-gated Update** (via symlink-safe `ui::link::run_workspace_update_check` with no shell and 60s timeout), and **Save & Quit**.

### Fixed

- **`AgyRunner` tree-guard race during delivery cleanup (Version impact: Patch)**: splits store-state `active_exclusions` from filesystem enumeration (`watched_trees`) in `installed.rs` and re-evaluates exclusions in `Driver::check_watched` (`sidecar.rs`) across `Coding | PrOpen | InReview | WaitingCi | Remediating` and `HotfixPreempt`. Scopes review exemptions strictly to `PrState::Open` `review/pr-<N>` checkouts, validates coding `worktree_path` (absolute, non-symlink directory under `worktrees/` or `worktrees/coding/`), audits `delivery.review_cleanup_failed` on `git.remove` errors, and keeps idle worktrees, config files, and the reviewer's own `req.cwd` guarded against edits, `.git` removal, and deletion (#119).
- **Release gate restored (Version impact: Patch)**: restores `"tandem-macos"` to required `ci-check` jobs in `.github/workflows/release.yml`.

## [2.5.0] — 2026-12-29

Completes the switch-over of Foundry planning, review, drift checks, `init`, and `doctor` to the shared tandem SurrealDB store, adds server-side atomic CAS on `RemoteDb` document writes, and hardens workspace migration and branch import (`p-054`). **Version impact: Minor.**

### Added

- **Foundry on stored documents (Version impact: Minor)**: routes `MarkdownSync::sync_all`, `write_back_checklist_and_status`, `stored_plan_hashes`, `stored_plan_revisions`, `read_doc_text`, `spec_dirs_with_prefix`, and `spec_tasks_auto` through `DocumentStore` when `workspace_meta.authority == store`. Updates `plan_review.rs` (including temp-dir linting), `build_gate.rs`, `kb_resolver.rs`, `manifest.rs` (`parse_manifest`), and `intake.rs` (`next_phase`) so planning, review, revision recording, drift checks, and aggregate sprint progress write-back run without `specs/` or `sprints/` on disk.
- **`init` and `doctor` start new workspaces on the store (Version impact: Minor)**: defaults fresh workspaces to store authority (`.agent-workspace/manifest.json` and `.factory/workspace.json`), writes root `.gitignore` before creating `.factory/`, seeds starter docs under `.agent-workspace/seed/` for one-time import on first `StoreService::start` (`bootstrap_seed_if_declared`), preserves folder mode when `specs/` already exists or `authority: 'files'` is set, and reports last backup and pending seed status in `doctor`.
- **Hardened migration and branch import (Version impact: Minor)**: adds `tandem store restore <path> --verify-only` (`test_restore_backup` with RAII cleanup and engine lock wait), `tandem store import --all-branches` (`import_all_branches` using `ExpectedRevision::CreateOnly`, secret refusal, cross-branch collision detection, and branch/commit metadata), and `tandem store authority <store|files>` (human-caller guarded). Blocks migration on active sessions, corrupt session JSON, open claims, main branch checked out in another worktree, `branch-check` issues (incl. `other_project_branches`), and missing backup paths. Adds `undoStoreMigration` with atomic manifest/workspace rollback.
- **Mode-switch proof (Version impact: Patch)**: adds a real `StoreService` test in `test_mode_switch.rs` verifying byte-for-byte export equality across running, cleanly stopped, and `SIGKILL`-recovered services plus concurrent write conflict rejection, and runs it in an isolated CI step (`Mode switch preserves workspace state`).

### Fixed

- **Server-side atomic CAS for `RemoteDb` document writes (Version impact: Patch)**: adds `FoundryDb::apply_checked` and `WireCas` checks on `Request::DbApply` so `StoreService` validates expected document revisions and applies batches atomically under its shared `write_guard()`, closing a cross-client TOCTOU window caught by `test_mode_switch`.
- **Fail-closed store authority checks (Version impact: Patch)**: propagates DB/IPC errors from `is_store_authority()`, `open_questions_auto()`, `plan_hash_auto()`, and `next_phase()` instead of silently falling back to disk mode; keeps tombstones out of `check_all_branches` `missing` findings; refuses docs with `secret_hints` on branch import; and closes `db`/sockets cleanly on seed bootstrap errors.

## [2.4.0] — 2026-12-28

Hardens the Foundry end-to-end: runtime and dashboard wiring, Gemini provider settings, quota fallback, and cost tracking, a strictly user-confirmed MCP live merge gate, CI-gated releases with SHA-pinned actions, and full security review remediation (`p-065`). **Version impact: Minor.**

### Added

- **Gemini provider settings and routing (Version impact: Minor)**: adds `gemini_sdk_enabled` and `agy_enabled` (both off by default) and keychain-backed `GeminiKey` input under `Settings -> PROVIDERS`. Splits `agy_quota` from `agy_rate_limit`, switches non-planner runs from SDK to `agy` on quota exhaustion (unconditionally clearing `resume`), and excludes `opencode` from allowed CLIs.
- **Gemini cost tracking (Version impact: Minor)**: adds dated rates (`prices.rs`), `[[gemini_prices]]` overrides in `.factory/config.toml` with Gregorian calendar and finite-range validation, optional `route`, `cost_source`, and `price_checked_on` fields on `worker_run` and `token_ledger`, and sprint cost breakdowns in the dashboard footer (`Claude $X.XX | Gemini ~$Y.YY (estimate) | agy: Google plan` or `cost unknown`).
- **CI-gated releases and sidecar packaging (Version impact: Minor)**: adds PR-only concurrency cancellation in `ci.yml`, a read-only paginated `github-actions` `ci-check` gate in `release.yml` on the exact tagged commit, SHA-pinned third-party GitHub Actions across all workflows, and ships both Foundry sidecars in `package.json`.

### Security

- **MCP live merge gate and RBAC hardening (Version impact: Minor)**: removes `ci_status`/`review_status` spoofing from `foundry_pr_update`; routes `foundry_pr_approve`, `foundry_pr_merge` (keeping `force` merge strictly user-confirmed with `ack`), and `foundry_pr_merge_set` through `LiveMergeGate`, `ActorKind::User`, `AGENT_ENV_VARS` checks, `ChangesRequested` precedence, draft/closed refusal, pre-merge fail-closed audits, and `MergeGateEvidence`/`ForceMergeAck`. Moves mutating activity/query/PR/repo tools to `OrchestratorOrUser`.
- **Independent security audit remediation (Version impact: Patch)**: remediates all 3 High, 7 Medium, and 7 Low findings (see `docs/foundry-security-review.md`), including `HARDENED_GIT_BASE` with stripped `GIT_CONFIG_*` env vars (leaving `push`/`fetch` transport unrestricted), `RunGuard` for Claude and Antigravity SDK runs, `RedactContext` key injection, symlink guards on `clear_factory_logs` and `link_codebase_repo`, expanded `tree_guard` coverage, and keychain escaping.

### Fixed

- **Runtime and dashboard wiring (Version impact: Patch)**: `serve_dashboard` now starts the supervisor and poller, discovers real branches (with `UNKNOWN` CI default) for linked repos, reports failures atomically with redaction, dispatches only `Queued` tasks within `max_workers`, and checks `SlotStatus::WakingUp` inside `repo.update`.
- **Shipped-phase cleanup (Version impact: Patch)**: audited all 38 `In Review` tasks across prior phases (logging 18 backlog gaps outside `p-065`), removed 18 narration comments from shipped tests, and strengthened P0 policy, merge-gate, and `pushRemote` tests.

## [2.3.1] — 2026-12-28

Security fix: isolates Foundry host checks inside an OS sandbox (`sandbox-exec` on macOS, `bwrap` on Linux) with outbound network off by default. **Version impact: Patch.**

### Fixed

- **Foundry host check isolation (Security, Version impact: Patch)**: host checks defined in `.factory/checks.toml` now run inside `sandbox-exec` (macOS) or `bwrap` (Linux) via the new `checks_sandbox` module. Checks can write only to the worktree, a private temp folder, and named build caches (`~/.cargo`, `~/.npm`, `~/.cache/{pip,go-build,yarn,pnpm}`); `.factory`, `.git`, and the shared git dir stay read-only; the rest of `HOME` (including `~/.ssh`, `~/.config/gh`, and `~/.cargo/credentials{,.toml}`), macOS keychain Mach services, and Unix domain sockets are blocked. Outbound network is off by default (loopback allowed); opt in with `network = true` in `.factory/checks.toml` only when needed. Each run records `sandboxed`, `sandbox`, and `network` in `sandbox.log` and the `delivery.checks` audit event; sandbox-denial failures include a `[sandbox]` hint; timeouts kill the entire process group. When no working sandbox exists on a host, checks run unsandboxed with a `StatusNote` warning card and audit flag rather than blocking. Note: `v1.35.0`–`v2.3.0` ran host checks unsandboxed; the staging probe and deprecated Factory Mode still do.

## [2.3.0] — 2026-12-27

Adds Foundry CLI Orchestrator mode (`./run.sh --foundry`), the 62-tool Foundry MCP control plane, KB/spec/sprint CRUD skills (`/kb-add`, `/kb-ask`, `/kb-forget`, `/tandem-mode`, `/foundry-orchestrator`, `/build`), the redesigned 6-room Foundry Ratatui dashboard with 3-way MCP/mouse/keyboard sync, and the Tandem-mode **Specs & Sprints** browser window with review comments and a sidebar separator. **Version impact: Minor.**

### Added

- **Foundry CLI Orchestrator mode and skills (Version impact: Minor)**: `./run.sh --foundry` opens a 2-pane tmux session with a native Orchestrator CLI (`agy`, `claude`, or `opencode`, with model picker) on the left and the live Foundry dashboard on the right, switching focus with `Ctrl+g` (auto-zooming below 110 columns). Added `/foundry-orchestrator`, `/build`, and Foundry mode detection + Idea → Sprint → Specs → Tasks rolldown in `/idea`.
- **Full Foundry MCP control plane and SurrealDB v4 schema (Version impact: Minor)**: added `repo` and `foundry_tui_state` tables, `QuestionStatus::Processing`, cross-repo/room metadata, declarative `ToolPolicy` enforcement, `link_codebase_repo`, and MCP tools covering agents, ideas, tasks, queries, activities, repos, PRs (including coordinated merge sets and diffs), and TUI state.
- **KB, spec, sprint CRUD MCP tools and skills (Version impact: Minor)**: added `kb_list`, `kb_delete` (with `--section`/`--reason`), `spec_show`, `spec_waves`, `spec_delete`, `sprint_list`, `sprint_show`, `sprint_update`, `sprint_delete`, and `tandem_mode_switch`. Added `/kb-add`, `/kb-ask`, `/kb-forget`, and `/tandem-mode`; retired `/knowledge`.
- **Redesigned 6-room Foundry dashboard (Version impact: Minor)**: Topbar with `REPO:` scoping, `[1] FORTRESS`–`[6] PRS` tabs, `QUERIES` badge, `[RUNNING]/[PAUSED]`, and `[⚙ SETTINGS]`; 6-room floor (`FORGE`, `WORKSHOP`, `ARCHIVES`, `TAVERN`, `DEPOT`, `BASTION`) with `X-REPO SYNC CORRIDOR`; bounded redacted logs; non-blocking host CPU/RAM telemetry; contextual inspector with redacted PR diff preview; 4 themes (`foundry`, `phosphor`, `ice`, `crimson`); `CONFIRM`-gated `auto_merge` and `reset_factory`; and seamless 3-way MCP/mouse/keyboard sync.
- **Tandem-mode Specs & Sprints browser window (Version impact: Minor)**: added a non-selectable sidebar separator between `+ Add agent` and `⇅ Pull Requests`, and a `▤ Specs & Sprints` button right below `⇅ Pull Requests` opening `tandem planning` with `Sprints`/`Specs`/`Tasks` tabs, markdown detail viewer, and inline review comments appended under `## Review Comments` in both store and folder modes.

## [2.2.0] — 2026-12-27

Fixes workspaces that moved to the database: the status pane works again, and package knowledgebase updates arrive through `/workspace-sync`. Every new phase now starts from a clean build. In a workspace that uses the database, run `update` and then type `/workspace-sync`; the first time, every package note waits once. The `MarkdownSync` removal announced for `2.1.0` is still not in this release. **Version impact: Minor.**

### Added

- **Every new phase starts from a clean, fresh build (Version impact: Minor)**: `/spec-planner` adds a first task that deletes build output, dependencies (npm, Composer, Cargo, Python and others) and the project's own Docker containers, networks and built images, then installs, builds and runs the tests. No other task can start until it passes. It is for local development only, and keeps Docker volumes, `.env` files, shared download caches and other projects. Phases you already planned are unchanged. See `knowledgebase/guidelines/fresh-start.md`.
- **Knowledgebase updates reach a migrated workspace through `/workspace-sync` (Version impact: Minor)**: `update` now writes only the package notes that are new or changed since your last sync, and tells you how many are waiting; `./run.sh` and `doctor` remind you too. When you type `/workspace-sync`, the agent stores them with the new MCP tool `kb_sync`, asks about notes you edited, compares every note with its file, and deletes the folder. Before, `update` wrote the whole folder again every time and agents kept reading the old notes. See `docs/workspace-store.md`.

### Fixed

- **The status pane and tandem-web were empty in a migrated workspace (Version impact: Patch)**: specs, sprints, tasks and active work still came from the folders that the migration removes. They now come from the database and show the same as before. If the database does not answer, the last data stays, with the time it is from.
- **`update` created `specs/`, `sprints/` and `knowledgebase/` again after a migration, and `doctor` failed without them (Version impact: Patch)**.
- **A second `update --migrate-store` could replace notes in the database (Version impact: Patch)**: it imported the starter files that `update` had written over the notes of the same name; the old text was left only in their history. In a migrated workspace it now changes nothing.
- **A migration could leave its changes uncommitted (Version impact: Patch)**: when git already ignored `specs/`, `sprints/` or `knowledgebase/`, nothing was added to the commit.
- **`tandem store check --all-branches` took minutes in a workspace with many documents (Version impact: Patch)**: it read the whole history again for every document. It now reads the history, and each file version, once.
- **MCP answers blanked some note names (Version impact: Patch)**: a long name of only lowercase letters, such as `knowledgebase/guidelines/security.md`, was taken for a secret, so the agent could not open the note it had found.
- **`update --migrate-store` needed `tandem` on the `PATH` (Version impact: Patch)**: it now uses the release that belongs to the package, and says so when tandem cannot be started.
- **`update` deleted your own skills (Version impact: Patch)**: every skill folder the package does not ship, and every extra file inside a shipped skill, was removed without a backup, including skills added with `npx skills add`. `update` now removes only what it installed earlier and no longer ships, and saves a file you edited as `.bak` first. If a shipped skill has the name of one of yours, yours stays. `init --force` keeps the list this depends on, and `doctor` accepts your own skills. The first update to this version is already protected.
- **Tandem could not start from a deeply nested folder (Version impact: Patch)**: every key binding holds the full path to tandem and to your workspace, and together they could be longer than tmux accepts ("command too long"). They are now sent in parts.
- **`tandem spec edit` started the workspace database only to refuse an agent (Version impact: Patch)**: the database then ran for ten more minutes. It now refuses before it starts the database.

## [2.1.0] — 2026-12-27

Adds `./run.sh --tandem` and a Foundry tutorial with a recording, and fixes what the first live Foundry runs showed. The full `MarkdownSync` removal and automatic folder deletion that the 2.0.0 notes announced for `2.1.0` are **not** in this release; they move to a later one. **Version impact: Minor.**

### Added

- **`./run.sh --tandem` (Version impact: Minor)**: starts tandem mode, the default, by name. It overrides a mode set in the environment, and is refused together with `--foundry` or `--factory`.
- **A step-by-step Foundry tutorial in the README**: from the first launch to a merged pull request, with every command, key and setting, and a recording of a real run. A test fails when a command or setting is missing from it.

### Fixed

- **`./run.sh --foundry` opened with the keyboard in the status window (Version impact: Patch)**: what you typed never reached the chat until you clicked it. The dashboard now has the keyboard from the start.
- **A long feasibility card hid its own title and verdict (Version impact: Patch)**: on an ordinary terminal the risks pushed them off the top of the Foundry's chat. The risks now take only the space that is left, and the rest is in the report.
- **The Foundry's chat said nothing while a plan was being written (Version impact: Patch)**: "planning p-001" only appeared once the plan was ready. The chat now shows the idea being planned, as it does for one being assessed.
- **`/activity` listed a finished planner without a name (Version impact: Patch)**.
- **`agy` could be reported as not installed while it was updating itself (Version impact: Patch)**: on Linux, a Foundry run on your `agy` login was then refused. The check now tries again for a moment.
- **`agent-workspace doctor` could lose the end of its report (Version impact: Patch)**: on Linux, when its output went to a slow pipe, a failing check could be missing from it.
- **The Foundry's planner lost a try to a command tandem refuses (Version impact: Patch)**: its playbook now says which characters a command may not have.

## [2.0.0] — 2026-12-26

Introduces the shared workspace store (embedded SurrealDB 4.1.0 with immutable revisions, BM25 knowledge search, CLI commands, and a zero-dependency stdio MCP server), with opt-in workspace migration via `agent-workspace update --migrate-store`. Full `MarkdownSync` removal and automatic folder deletion remain scheduled for `2.1.0`. **Version impact: Major.**

### Added

- **Shared workspace store (`tandem store`)**: Schema v3 (`document`, `document_revision`, `workspace_meta`, `kb_chunk`, `doc_link`), compare-and-swap writes with immutable history, single-owner Unix socket service with host/worker token separation, `RemoteDb` client, SHA-256 backup/verified-restore/export/verify/import/reindex, and read-only `tandem store check --all-branches`.
- **Planning and knowledge CLIs**: `tandem spec`, `tandem sprint` (including HTML escaping, close, and backup-gated cleanup), and `tandem kb` with BM25 full-text search, link graph, redaction, and `specs.py`/`sprints.py` forwarding in store mode.
- **Zero-dependency MCP server (`tandem mcp`)**: Newline-delimited JSON-RPC 2.0 server over stdio exposing 12 strictly typed tools and paged `tandem:///` resources, silent `./run.sh mcp` fast-path, and non-destructive project-level config registration for Claude (`.mcp.json`), Codex (`.codex/config.toml`), Antigravity (`.agents/mcp_config.json`), and opencode (`opencode.json`).
- **Store-backed resolver, migration, and docs**: `KbResolver::resolve_with_store`, `MarkdownSync::write_back_to_store`, `handoff::export_specs_to_store`, `sources::specs::load_phases_from_store`, `src/core/store-migration.js` (`agent-workspace update --migrate-store [--dry-run]`), `docs/workspace-store.md`, and updated skill/agent store-access guidance.

### Fixed

- **CLI flag wiring**: Wired `--migrate-store` in `src/cli.js` and made `update --migrate-store --dry-run` run precondition checks only without mutating files.

## [1.37.0] — 2026-12-25

Foundry roles can run on Gemini, and the Foundry can merge what passed everything, if you allow it. **Version impact: Minor.**

### Added

- **Gemini roles in the Foundry (Version impact: Minor)**: give any role a Gemini model in `/settings`. With a Gemini API key it runs on Google's Antigravity SDK; without one, or when the key is rejected, coders and reviewers run on your own `agy` login. The planner needs a key. What is missing (uv, Python, the SDK, `agy`) is installed from its official source when the Foundry starts, about 300 MB, on macOS and Linux only. `tandem agent-setup --antigravity` tries a failed install again. See [docs/foundry.md](docs/foundry.md#gemini-roles).
- **Gemini API key in `/settings` (Version impact: Minor)**: saved in the macOS keychain, never in a file, and shown only as set or not set. `GEMINI_API_KEY` still works, and is the way on Linux.
- **What `agy` may do, `agy_permissions` (Version impact: Minor)**: `sandboxed` by default. `auto` and `skip` can change files outside the worktree, so each needs your typed confirmation.
- **Auto-merge, `auto_merge` (Version impact: Minor)**: off by default. Once you turn it on in `/settings` and confirm it, the Foundry merges its own requests when the review has passed and every CI check is green on the reviewed commit. Anything else still waits for you, with the reason. See [docs/foundry.md](docs/foundry.md#auto-merge).

### Fixed

- **A coder whose first run fails (Version impact: Patch)**: its task stayed in `CODING` with no agent until the Foundry was restarted. It now asks you, with the reason, and can try again.

## [1.36.0] — 2026-12-25

Every packaged agent and default moves to a current model. **Version impact: Minor.**

### Changed

- **Current models for every packaged agent (Version impact: Minor)**: Claude and opencode agents move to Opus 5.6, Sonnet 5.6 and Haiku 5.5, and Codex agents to `gpt-6.2-sol`, `gpt-6.1-terra` (needs Codex CLI 0.159.0 or later) and `gpt-6-luna`. Antigravity agents get the `pro` or `flash` tier instead of a model id. `code-reviewer` moves up to Opus. Run `update` to get them; files you edited keep a `.bak`. Claude Opus 5.6 has data retention requirements, so an organization with zero data retention may need Opus 5.5.
- **Current default models in Factory Mode and the Foundry (Version impact: Minor)**: the Foundry plans with Opus 5.6 and codes with Sonnet 5.6. Factory Mode uses Haiku 5.5, Sonnet 5.6 and Opus 5.6 for Claude, and Gemini Helium and Gemini Carbon (paid Google plans) for Antigravity. Models set in `.factory/config.toml` are kept. A workspace with saved Factory settings keeps every model in them, the old defaults included; change one with, for example, `tandem factory models choose --cli claude --tier standard --model claude-sonnet-5-6`.

### Fixed

- **Factory Mode model check (Version impact: Patch)**: a model from another family is no longer reported as a newer version, such as Claude Opus for Gemini Helium. When a saved model no longer exists, the check now recommends the current default, then a model from the same vendor.

## [1.35.0] — 2026-12-25

The Foundry takes an idea to a merged, verified pull request. **Version impact: Minor.**

### Deprecated

- **Factory Mode (Version impact: Minor)**: Factory Mode is deprecated in favour of the Foundry (`./run.sh foundry`). It keeps working, and it will be removed only after the Foundry takes an idea to a merged pull request, and only in a major version. People at a terminal see a one-line notice on `./run.sh --factory`, `tandem --factory` and `tandem factory …`, and in the TUI Factory tab and the tandem-web Factory section; agents, scripts and `--json` output see no change. `--help`, the shipped `factory-*` skills, the `idea` skill's `--factory` and the workspace template's Factory Mode rule say "deprecated".
- **Docs**: the Foundry is run with `./run.sh foundry`, since `run.sh` puts no `tandem` command on the `PATH`.

### Changed

- **`run.sh` downloads tandem and never builds it on its own (Version impact: Minor)**: a failed or broken download is retried once and then stops with exit 4; edited sources print a note instead of starting a build, so use `TANDEM_RUNTIME=source` to build them. Bun is checked (`TANDEM_MIN_BUN`) and installed from bun.com after asking, `tandem agent-setup` runs after the checks, `--fetch-only` downloads without launching, and `npx hydrokat/agent-workspace update` uses it. The minimum Claude Code is now 2.1.355. Nothing is installed from inside an agent session.

### Added

- **One `tandem` executable with the Foundry's agent script (Version impact: Minor)**: release binaries hold the script; `tandem agent-setup` installs the locked packages from npm (Bun from bun.com, Claude Code your own) and `tandem self-check` reports each part. The Agent SDK is not in the release archives. Claude Code older than `TANDEM_MIN_CLAUDE` is refused with a hint. See [docs/foundry.md](docs/foundry.md#the-agents-parts).
- **Foundry merge-ability badges, pull request list and Activity panel (Version impact: Minor)**: every open request shows a badge from the same verdict `/merge` uses, the strip counts the ones ready to merge, `/prs` (`p`) lists them with a Merge button that only opens the `/merge` check, ready cards carry the same button, and `/activity` (`a`) shows running agents' tool calls, CI jobs and the host's recent forge actions. New `ci_poll_secs` setting (30, 15 to 600). See [docs/foundry.md](docs/foundry.md#merge-ability-and-activity).
- **Foundry `/hotfix` runs end to end (Version impact: Minor)**: it commits each running task's unfinished work (`wip: preempt checkpoint`), pauses the sprint, and takes every worker for a one-task hotfix on its own branch, through the same checks, review, CI, `/merge`, staging and cleanup. After cleanup the sprint resumes, and paused tasks that were not yet pushed are rebased onto the local base branch; a conflict goes to the coder. See [docs/foundry.md](docs/foundry.md#hotfixes).
- **Foundry settings in `.factory/config.toml` (Version impact: Minor)**: worker limit, token budget, review and CI-fix caps, forge, base branch, required-checks file and the staging check, written with commented defaults on first start (owner-only) and validated on every start: unknown keys, out-of-range values, symlinks and files over 64 KiB are refused with the key named. See [docs/foundry.md](docs/foundry.md#settings).

- **Foundry agent runs (Internal)**: Foundry workers run through `tandem-agent` instead of a Claude Code session started by tandem. Each run gets an allowlisted environment with no forge token, no SSH agent and an empty `gh`/`glab` config, and every tool call that is not a plain read is checked by tandem: writes stay inside the task's worktree and never touch `.claude`, `.git`, `.factory` or `.mcp.json`, and commands that push, change remotes, run `gh` or `glab`, or delete the worktree are refused. Runs are stopped at their deadline or token budget, end `SUCCESS`, `FAILED` or `PREEMPTED`, write one token ledger row per model, and log to `.factory/logs/<run>.ndjson` (owner-only, redacted). A decision the agent needs becomes a question in the inbox. See [docs/foundry.md](docs/foundry.md#agent-runs).
- **Foundry idea intake (Version impact: Minor)**: In the `tandem foundry` dashboard, an idea (plain text, or `/idea <text>`) is numbered `I#n`, queued and assessed by the planner one at a time. Its feasibility card shows the verdict, the effort, the risks and the approaches with the recommended one first, read only from the report's fixed parts; a report that cannot be read raises an alert, and `/retry I#n` assesses the idea again. A number on an empty line picks a direction: only you can pick, the pick is audited with the option's text, the last option rejects the idea, and any other reserves the next phase id and starts planning. Text typed while a card waits is a note on the idea. See [docs/foundry.md](docs/foundry.md#ideas).
- **Foundry starts tasks (Version impact: Minor)**: while a sprint is executing, the dashboard hands ready tasks (dependencies merged, paths free) to idle coder slots, several at once up to `max_workers`, never two on overlapping paths. Each task gets its own worktree, `.factory/worktrees/coding/<sprint>-<task>` on `foundry/sprint-<sprint>/<task>`. Heartbeats show on the slot, and usage reaches the token ledger. Quitting the dashboard stops coders through a checkpoint. A task whose worktree cannot be cut is failed and its slot freed. See [docs/foundry.md](docs/foundry.md#starting-tasks).
- **Foundry delivery loop (Version impact: Minor)**: a task whose coder finishes is taken to a pull request that is ready to merge, and stops there; nothing is merged without your `/merge`. The host runs the confirmed checks in `.factory/checks.toml` (argument lists, `confirmed_by` set) before every push, then pushes the task's `foundry/` branch and opens the pull request. A reviewer agent reviews the pushed commit in a read-only checkout, and only its verdict on that commit counts. Requested changes are posted on the pull request and fixed by the coder; red CI's log goes to the coder; then the loop runs again. Green CI on the reviewed commit marks the task ready to merge and posts a card. After `review_cycle_cap` review fixes or `ci_fix_cap` check or CI fixes, or on anything else that stops the loop, the task waits on an escalated question with its slots freed. The `/build` reply now says that the Foundry opens and fixes the pull requests and that each merge waits for you. See [docs/foundry.md](docs/foundry.md#from-a-finished-task-to-a-pull-request).
- **Foundry staging gate (Version impact: Minor)**: when every task of a sprint is merged, the Foundry moves to `VERIFYING`. It waits for the `[staging]` deploy workflow on the base branch, then probes staging with a fixed `curl` against `health_url` (http or https only) or with `probe_argv` once you have allowed it. A healthy deploy records the staging URL and moves to `CLEANUP`. A failure adds a `T-DEPLOY-FIX-N` task through `specs.py new-task`, with the redacted log in its description, and sends the sprint back to work. The fourth failure asks you instead. Without a `[staging]` table the gate is skipped and the chat says so. Every check is a `deploy_run` record. See [docs/foundry.md](docs/foundry.md#verifying-staging).
- **Foundry `/settings` (Version impact: Minor)**: the Claude sign-in, each role's model, worker count, token budget and review and CI caps, written to `.factory/config.toml` (new `sign_in` and `[models]` keys). Claude login starts no agent until you confirm it. See [docs/foundry.md](docs/foundry.md#settings).
- **Factory Mode data is imported on the first Foundry start (Version impact: Minor)**: ideas, runs, open questions and the worker limit, with confirmed check commands proposed in `.factory/checks.toml` for you to confirm. Approvals are never imported. See [docs/foundry.md](docs/foundry.md#coming-from-factory-mode).
- **`./run.sh --foundry` (Version impact: Minor)**: `tandem --foundry` opens a tandem session whose main window runs the Foundry dashboard. Conflicts with a running tandem or Factory session ask first, with Cancel as the default. See [docs/foundry.md](docs/foundry.md#foundry-sessions).
- **Foundry dashboard commands and banner (Version impact: Minor)**: the oldest open question is pinned above the chat. `/status`, `/logs <slot>` and `/abort` are new; `/abort` needs `yes` typed, drops an unapproved plan or pauses a sprint until `/build`. Dwarves show a status glyph and an `@P1`/`@A1`/`@R1` label, `TANDEM_ASCII=1` uses plain characters, and the token bar turns red at 95%. See [docs/foundry.md](docs/foundry.md#commands).
- **`/merge` in the Foundry dashboard (Version impact: Minor)**: `/merge <#pr|!mr>` is the only way a Foundry request is merged. It checks the request live on the forge: review of its current commit, CI on that commit, conflicts, draft and branch protection. A ready request merges on Enter, tied to the checked commit; a new commit since the check merges nothing and checks again. A request that is not ready lists its reasons and offers only the steps that fit: wait for CI (a card says when it finishes, it never merges by itself, and it ends after 6 hours), fix it (the redacted CI log or the review's findings go to the coder, with one audited extra cycle past the CI-fix cap), run the review again, re-run failed CI jobs, or merge anyway after typing `MERGE`. A blocked request (conflicts, draft, protection, closed) is never merged from the dialog. `/force-merge` is kept as an alias that goes straight to the risks.
- **Foundry cleanup and crash recovery (Version impact: Minor)**: cleanup now works on the worktrees and branches the Foundry creates (`coding/<sprint>-<task>`, `review/pr-<n>`, `foundry/sprint-<sprint>/<task>`); before this it refused their names and cleaned nothing. It runs by itself in `CLEANUP`. It keeps the base branch and any branch with an open pull request, even under a waived gate, and lists every removal in the audit log. A worktree or uncommitted change left behind keeps the Foundry in `CLEANUP`, with a question for you. When the dashboard starts, it frees the slots a crashed run held, never signalling their recorded process ids. It closes started runs as `PREEMPTED` or `FAILED` and puts in-flight tasks back in the queue, with their work checkpointed. It removes orphaned worktrees that hold nothing, and keeps and asks about those that hold work. A task whose worktree is gone is reopened from its branch.
- **Foundry escalation policy (Version impact: Minor)**: every Foundry agent's prompt, the planner's included, says what it fixes on its own (build, lint, test, review, conflict, CI and staging-configuration failures) and what it must ask about. It asks about destructive schema or data changes (`DESTRUCTIVE`), authentication or security boundaries, breaking APIs and paid dependencies (`CRITICAL`), and contradictory business rules (`ESCALATED`). A question blocks only its task and frees its slot. An `ESCALATED` question is tried against the knowledgebase first (cached and audited); a `DESTRUCTIVE` or `CRITICAL` one always waits for you. An answer puts the task back in its worktree with the answer in the next prompt; a dismissed question fails the task; agents can do neither. Questions keep at most nine options of 200 characters. See [docs/foundry.md](docs/foundry.md#agent-runs).
- **Foundry forge client (Internal)**: one client for GitHub (`gh`) and GitLab (`glab`) with a scriptable mock, all three held to one contract suite. It pushes `foundry/…` branches only (`HEAD:refs/heads/…` to `origin`, never forced), opens requests, fetches a request's head for review, posts reviews as comments, and lists, re-runs and reads the logs of CI jobs. It also reads merge state (conflicts, draft, protection, review), merges only through the gated merge bound to the reviewed commit (a protection refusal is never retried with an admin override), and reads a deploy workflow's latest run. Posted text is redacted and capped at 64 KiB; CI logs are redacted and cut to their last 256 KiB.
- **Foundry git manager (Internal)**: the Foundry's git runs with the repository's hooks, `core.fsmonitor` and local-file remotes turned off. It owns coding worktrees (`.factory/worktrees/coding/`, on `foundry/sprint-<id>/<task>` or `foundry/hotfix-<id>/<task>`) and read-only review worktrees detached at a pull request's head (`review/pr-<n>`). It makes WIP checkpoint commits with `--no-verify`, and a rebase that conflicts is aborted with the files listed. Removal, prune and branch deletion are limited to `foundry/…` branches. The Foundry's branch rule moved out of the shared git broker; Factory Mode's git is unchanged. See [docs/foundry.md](docs/foundry.md#worktrees-and-branches).
- **Foundry build gate (Version impact: Minor)**: `/build` starts only the plan version you reviewed. A plan file (`impl.md`, `t-###.md`, `tasks.json`) edited, added or removed since review is refused with the files listed, and `/plan` records the plan as reviewed again. A plan in no sprint gets a yes/no question first: add it to the open sprint (with the capacity it would use) or create a one-phase sprint. On yes, tandem runs `sprints.py` with a fixed argv and imports the result, and it undoes the change if the build cannot start. A locked sprint is refused with the reason. See [docs/foundry.md](docs/foundry.md#building-a-reviewed-plan).
- **Foundry plan review (Version impact: Minor)**: After a pick, the planner writes the phase and its `tasks.json` task manifest with the new `foundry-planner` skill. tandem lints the phase, checks the manifest against the task files (no unknown fields, at most 200 tasks and 256 KiB, matching titles, paths, dependencies and verify commands, no path outside the repository, no cycle) and syncs it before the plan's card appears with the tasks added, removed or changed since the last review. `/revise <note>` sends the plan back (five times at most, then a question asks how to go on) and `/reject` drops it with its idea; both are yours alone and audited with a hash of the plan. The planner's Open Questions become questions in your inbox. See [docs/foundry.md](docs/foundry.md#plan-review).
- **Foundry planner (Internal)**: The Foundry's planner agent assesses an idea, plans it and revises the plan, one run at a time in the workspace root. It writes only under `specs/` and `sprints/` (and does not start when either is a link), runs only `specs.py`, `sprints.py` and `locate.py` as plain commands, and gets the idea with secrets redacted. A `git status` check after each run fails it on any change elsewhere and lists the files, without undoing them. The dashboard starts it for ideas. See [docs/foundry.md](docs/foundry.md#the-planner).
- **Foundry agent worker (Internal)**: `tandem/sidecar/` holds `tandem-agent`, a Bun program on the official TypeScript Agent SDK (pinned to `0.3.355`) that runs one agent per run and streams it to tandem as JSON lines. Requests are validated strictly, unattended permission modes are refused, every tool call except reads is answered by tandem, even one the target repository's own settings allow (denied after 30 s), file writes outside the run's paths or into `.claude`, `.git` or `.mcp.json` are refused, Bash runs sandboxed on macOS and Linux, forge tokens and the SSH agent never reach the agent, and the agent cannot push or run `gh` or `glab`. CI type-checks and tests it.

### Changed

- **Foundry dashboard budget (Version impact: Minor)**: the footer's ceiling is now `token_budget` in `.factory/config.toml` (500 000 by default), so a warning shows without setting anything. An existing `.factory/budget.toml` `token_limit` is copied into the new file once and then no longer read.
- **Foundry store version 2 (Version impact: Minor)**: `.factory/state.db` now records its layout version and is upgraded in place, in one transaction, the first time it is opened; a store that cannot be upgraded is left as it was. Task statuses follow the delivery loop (`QUEUED`, `CODING`, `PR_OPEN`, `IN_REVIEW`, `REMEDIATING`, `WAITING_CI`, `MERGE_READY`, `MERGED`, `BLOCKED_USER`, `FAILED`), agent slots carry a delivery role, questions a severity, and new tables hold the token ledger, review rounds, staging deploys and ideas. The database refuses any status outside these lists. An agent reporting a task done now leaves it coding until its pull request is opened. See [docs/foundry.md](docs/foundry.md#where-the-data-lives).
- **Foundry worker store access (Internal)**: `tandem foundry act` now reads `TANDEM_RUN_SOCKET` and `TANDEM_RUN_TOKEN` instead of `TANDEM_FOUNDRY_SOCKET` and `TANDEM_FOUNDRY_TOKEN`. tandem sets them for its own workers.
- **Internal**: Foundry code moved from `tandem/src/factory/` and `tandem/src/foundry_tui/` into `tandem/src/foundry/`, so Factory Mode can later be removed by deleting `src/factory/`.

### Fixed

- **Foundry questions (Version impact: Patch)**: a task waiting on an open question stays `BLOCKED_USER` when its Markdown is read again, instead of going back to the queue before the question is answered.
- **`gh` and `glab` runs (Version impact: Patch)**: a run is retried briefly when Linux reports the program busy (`ETXTBSY`), which happens when the file was just written or replaced, so it no longer fails as "could not be run".

## [1.34.0] — 2026-12-24

### Added

- **Sprint retrospective and minutes of the meeting (`p-046`, Version impact: Minor)**: `/pm-sprint-close` now holds a closing meeting between the team roles (project manager, business analyst, tech lead, developer, QA, and others by the work done), each run as its own agent where the CLI allows it. The project manager writes `sprint-retrospective.html` and `minutes-of-the-meeting.html`. The new `sprints.py closing-docs` creates both with the facts of the sprint filled in.
- **`/pm-sprint-cleanup`**: deletes completed sprints and their specs that were closed at least 1 week, 1 month, 3 months, 1 year, or a custom time ago. It shows a dry run, asks once, deletes, and reports. Anything incomplete, claimed, in progress, needed by unfinished work, shared with a sprint that stays, or not committed to git is kept, with the reason. `sprints/cleanup-log.md` names the commit to restore each entry from, and sprint and phase numbers in it are never used again.

### Changed

- **Sprints hold 10 effort-days over 2 weeks**, instead of 5 over 1 week. A sprint still holds at most 3 phases and 15 tasks, and a single phase above 5 days or 12 tasks is still split. Existing sprints keep the limit and dates in their `sprint.md`.
- **`sprints.py close` refuses to close a sprint** until its retrospective and minutes are finished, also with `--carry-over`. Sprints that are already closed are not affected.
- `sprints.py create` rejects a `--start` or `--end` that is not a `YYYY-MM-DD` date.

## [1.33.0] — 2026-12-12

### Added

- **`tandem foundry` dashboard (Version impact: Minor)**: a terminal dashboard for the Foundry, with a chat and question inbox, `/plan`, `/build`, `/hotfix`, `/force-merge`, `/inspect`, `/wake` and `/dismiss`, an animated dwarf fortress showing every agent slot with its technical role, a pull and merge request strip, a token footer with an 80% warning, and a redacted worker log viewer. Idle and dismissed dwarves play TOML activity scripts from `.factory/idle-activities/` that use no tokens. The dashboard does not start agents yet. See [docs/foundry.md](docs/foundry.md).
- **Foundry reads GitHub and GitLab, and gates merges (Version impact: Minor)**: `tandem prs list` and the Foundry poller now handle GitLab merge requests and pipelines through `glab` as well as GitHub through `gh`; the provider is read from the `origin` remote (set `TANDEM_GITLAB_HOSTS` for self-hosted GitLab). The Foundry integrator merges automatically only when review is finished with no open issue, CI is green on the head commit and staging has passed or is not configured; only the user can force a merge, naming the gates they are skipping. A new optional `staging` setting runs a bounded smoke test (no shell, 1 to 300 seconds) and records the result. `glab` was tested against stubs only.

## [1.32.1] — 2026-12-11

### Changed

- **Factory agents run in auto mode, Orchestrator included (Version impact: Patch)**: Claude workers and the Orchestrator now start in Claude Code's `auto` permission mode, so you no longer approve their tools one by one. The `opencode` Orchestrator now runs with `--auto`, as its workers already did. Read-only stages are held read-only by denying edits to their worktree instead of by `plan` mode, and the Orchestrator cannot edit `.agents`, `.claude`, or `.agent-workspace`. When `auto` is unavailable, the transcript says so.

## [1.32.0] — 2026-12-11

### Added

- **tandem's own Claude Orchestrator chat (`p-037`, Version impact: Minor)**: the Claude Orchestrator now runs in `tandem factory orchestrator-chat`, with a transcript, token and cost totals, and resume. Reading inside the workspace and a short list of workspace scripts run without asking; every other tool waits for you to allow once, allow for the session, or deny. Only a user can answer, and "always" never covers writes to workspace configuration or commands outside the sandbox.
- **Web parity for Claude agents**: `tandem-web` shows agent state and cost, sends message, interrupt, stop, and relaunch, answers Orchestrator permission requests from a chat panel on the idea page, and sets the Claude auth mode. It shows where an API key is found, never the key.
- **Commands**: `tandem factory agent status`, `tandem factory agent control`, `tandem factory orchestrator transcript`, and `tandem factory settings key-status`.

### Changed

- **Claude Orchestrators are no longer the interactive `claude` CLI**: they run in tandem's chat, so CLI slash commands and its permission screens are not available there. `/idea` and other workspace skills still work. `opencode` is unchanged.
- **Claude auth mode covers the Orchestrator too**: it uses the same setting as workers, so every sign-in risk check judges that setting rather than the CLI's own login.

### Known limitations

- Starting a second idea from inside an Orchestrator chat keeps that chat listed under the first idea.

## [1.31.1] — 2026-12-11

### Fixed
- **Claude workers could fail during a quiet stretch (Version impact: Patch)**: the `claude-agent-sdk` crate ended the session after 30 s without output from the CLI. tandem now speaks stream-json to the `claude` CLI itself (`factory/sdk/claude_sdk.rs`), and the `claude-agent-sdk` and `tokio` dependencies are removed.
- **Interrupt did nothing**: it was sent in a shape the CLI ignores, so it also never enforced the time limit gracefully. An interrupt with no turn running is now ignored.
- **A message sent during a turn could be lost**: the agent host now waits briefly for a queued follow-up turn before finishing, and no longer adds the CLI's running cost total once per turn.
- **Commands could reach the wrong session**: the control inbox is cleared at launch and when a session ends, and messages or interrupts for a finished or unresponsive agent are refused with a prompt to relaunch.
- **Stop could lose the final status**: closing a session now takes at most 1.5 s, inside the 3 s that Stop waits.
- **Sign-in risk was judged on the wrong login**: starting an idea is judged on the CLI's own sign-in, which the Orchestrator uses; worker screens are judged on the Claude auth mode; Settings and `factory login risk` show whichever still needs confirming.

## [1.31.0] — 2026-12-10

### Added
- **Factory Mode Claude workers through the Claude Agent SDK (`p-036`, Version impact: Minor)**: Claude Factory workers now run inside a hidden `tandem factory agent-host --job <dir>` that drives the official `claude` CLI through the pinned `claude-agent-sdk =0.1.1` crate, in the same detached tmux pane (`@tandem_runtime=sdk`). The host re-validates `host.json` and writes `status.json` (0o600, 5 s heartbeat, stale after 20 s) and a sanitized, redacted `transcript.jsonl` (8 MiB, rotated once). It takes `message`/`interrupt`/`stop` commands from a bounded `control/` inbox, enforces the stage time limit, and exits `0` completed / `2` failed / `3` stopped / `4` invalid config. Runs now record measured Claude cost and tokens (`job.usage`), and relaunch resumes the previous SDK session. opencode workers and every Orchestrator stay interactive panes.
- **Claude auth mode for Factory workers**: Settings ▸ Factory ▸ *Claude auth mode* chooses Subscription (default) or API key. In API-key mode the key is read at start from an env var (`claude_api_key_env`, default `ANTHROPIC_API_KEY`), the tandem tmux session env, or the macOS keychain (`claude_api_key_keychain_service`, default `tandem-anthropic-api-key`). It is never stored, shown, or passed on argv. Subscription sessions refuse to start when the host env carries key variables, and both modes fail closed if the CLI reports a different `apiKeySource`. Risk confirmation for Claude workers follows the chosen mode (`acknowledge-risk claude --method api-key` works without an interactive sign-in). `tandem factory login status` reports `claude_auth`.
- **SDK agent status and control in the TUI**: The Agents view shows SDK state (including `stale`), a COST column (≥ 110 columns), and a detail strip (auth mode, session, turns, tokens, last tool), and adds `i` to interrupt (with `y` to confirm). The Run Monitor shows cost and an SDK detail line. Message, stop, and relaunch go through the control inbox for SDK agents. New `agent.control` (actor, action, message length only) and `agent.sdk_session` (started/finished) audit events.

### Fixed
- **Measured Claude cost could be lost on fast hosts**: the worker watcher now waits up to 10 s for the SDK agent host to record its final usage after `result.json` appears.

### Changed
- **Gemini (`agy`) disabled in Factory Mode for now**: `FACTORY_ENABLED_CLIS = ["claude", "opencode"]` (`tandem/src/factory/providers.rs`, mirrored in tandem-web). `agy` is shown as disabled in the pickers and refused, fail closed and with a reason, as Orchestrator, worker, `default_worker_cli`, routing candidate, relaunch, or resume. Saved values are reported, not rewritten. Tandem mode keeps `agy`.

## [1.30.1] — 2026-12-02

### Fixed
- **`update`/`init` did not install `default-delivery.yaml`, breaking the tandem source build**: The runtime installer copied only `.rs` files from `tandem/src`, but `factory/workflow/mod.rs` embeds `default-delivery.yaml` with `include_str!`, so a freshly installed or updated workspace failed with `couldn't read src/factory/workflow/default-delivery.yaml` and `could not compile tandem (lib)`. The installer now also copies `.yaml` files under `tandem/src`. Workspaces already hit by this recover by re-running `agent-workspace update`.

## [1.30.0] — 2026-12-01

### Added
- **Pull Requests view in tandem TUI and tandem-web (`p-035`, Version impact: Minor)**: A "Pull Requests" item in the TUI sidebar opens a dedicated `prs` tmux window, and a "Pull Requests" item in the web sidebar (desktop) and workspace drawer (mobile) opens the same view in the browser. Both show the workspace repository and every linked codebase as tabs, an Open / Closed filter (Closed includes merged), and GitHub-style rows (`#N · author opened … · ✓/✗ checks`). Selecting a repository tab or a row (click, tap, Enter) opens the PR in the browser. A repository with no PRs, no GitHub remote, or an unavailable or unauthenticated `gh` shows "Your repository does not have PRs or your CLI is not yet configured."
- **`tandem prs list [--state open|closed] [--repo <name>] [--json]`**: New core command shared by both views. It runs `gh pr list` per repository (10 s timeout, 2 MiB output cap, at most 4 repositories in flight, `--limit 50`), reduces check rollups to `passed/total`, drops any PR whose URL is not `https://<host>/<owner>/<repo>/pull/<n>`, and reports failures only as coarse reason codes, never raw `gh` output or absolute paths. Web route: `GET /api/workspaces/:id/pull-requests?state=open|closed` behind the existing auth gate.
- **`ui::link::open_pr_url`**: Opens only `https://…/pull/<n>` URLs; the existing repo-link opener is unchanged.

### Fixed
- **`./run.sh` ran a stale tandem after local source edits (`p-035`)**: A cached source build or release binary was reused whenever its `--version` matched `Cargo.toml`, so edits under `tandem/src` without a version bump never ran. `run.sh` now fingerprints `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `build.rs` and `src/**`: a source build rebuilds incrementally (no prompt) when the fingerprint changes, and in `auto` mode a release binary is replaced by a source build when its sources were edited (`runtime: source (local tandem sources changed)`). The first source build still asks, `TANDEM_RUNTIME=binary` and `--check` are unchanged, and a missing, empty or corrupt fingerprint counts as changed for source builds (for a release binary, a missing file is first use and is recorded; a corrupt one counts as changed). Launch-time release updates were already in place (`--no-update`, `TANDEM_AUTO_UPDATE=0`) and are untouched.

## [1.29.0] — 2026-11-29

### Added
- **STRIDE threat modeling in `spec-planner` (`p-034`, Version impact: Minor)**: New Workflow 3b *Threat Model With STRIDE (Where Applicable)* in `spec-planner` `SKILL.md`, with an applicability rule (auth/identity, authorization, APIs/IPC/webhooks, user input and file paths, subprocess execution, secrets/state/audit logs, third-party integrations, multi-agent trust boundaries, resource limits) versus an explicit one-line `N/A — <rationale>`, guidance for all six categories (Spoofing, Tampering, Repudiation, Information Disclosure, Denial of Service, Elevation of Privilege), Workflow 5/6 step `5b`, and a **Threat Modeling (STRIDE)** mandate. `assets/impl.md` scaffolds `## Threat Model (STRIDE)` (applicability, trust boundaries, one S/T/R/I/D/E row each) before `## UI Mockups`; `assets/task.md` adds a STRIDE review checkbox and **STRIDE Mitigations & Sad-Path Tests** under `## Security`. `specs.py lint` flags unfilled STRIDE placeholders and `specs.py show` returns a `threat_model` excerpt (control characters stripped, capped at 1200 chars, `null` when absent). Phases planned before this release lint unchanged.

## [1.28.0] — 2026-11-26

### Fixed
- **Detached Factory worker launch & TUI-managed panes (`p-033`)**: `worker::launch` now passes `-d` to `tmux new-window` so spawning a worker no longer steals active focus out of `tandem:main` into a full-screen window. `Layout` (`refresh`, `add_agent`, `step`, `show_pane_with`, `selected_and_size`, `select_agent`, `apply_grid_selection`, `close_agent`, `reset_ui`) and `SidebarApp` treat `factory-worker` panes (`@tandem_kind = "factory-worker"`) as first-class manageable panes swapped/gridded inside `tandem:main` (keeping only `login` panes on `select-window`), and `prepare_pane_removal` swaps in another hidden agent or respawns a placeholder before `worker::finish` or `team::terminate_agent` tears down a visible worker pane. Guarded `r`/`x`/`Delete` shortcuts in `SidebarApp` ignore `is_worker` rows to preserve Team Guardrails.

### Added
- **Role/Task categorization in Sidebar and Factory Agents (`p-033`)**: Added `AgentCategory` and `categorize_agent` (`Planning & Research`, `Implementers`, `Review & QA`, `Ops & Other`) in `tmux::tabs`, grouping `factory-worker` panes under their role/stage heading in Factory Sidebar (`stage·attempt(run)`) and adding sortable category dividers plus a `RoleFilter` cycle (`c` / `c role: ... ▾`) inside the `FactoryAgents` view.
- **Configured model freshness verification, interactive picker & persisted decisions (`p-033`)**: Added `verify_configured_models` (checking live CLI catalogs with alias-aware handling for Claude and SHA-256 `available_signature` suppression), `ModelDecision` (`updated`/`kept`) in `FactorySettings` (`settings.json`), `apply_model_decision` (user-only, audited), and `tandem factory models check|choose`. Factory TUI (`StatusApp`) runs a non-blocking startup model check, displays a clickable yellow `ModelOutdatedBanner` (`M`), opens the interactive `ModelUpdatePicker` modal, and surfaces `[missing]`/`[outdated]` badges and `u check models` in `SettingsTab`.

## [1.27.1] — 2026-11-25

### Fixed
- **Claude `'Session ID is already in use'` on resume, restart, and idea reopen (`p-032`, Version impact: Patch)**: `agent_launch` now rotates `spec.conversation` to a fresh UUID whenever `!reopen` for `claude`, preventing `--session-id` from reusing an unresumable or stale UUID across `tandem restart` (`Ctrl+Alt+r`), `tandem start --resume`, `restart_stale`, and blank relaunches. `add_agent` checks live tmux agent panes for conversation UUID collisions, clears colliding IDs so a fresh UUID is generated, passes `resume = indexed.conversation.is_some()` instead of hardcoding `false`, and returns the launched `AgentSpec`. `resume_specs_for`, `start`, `restart`, and `restart_stale` deduplicate conversation UUIDs across panes; `claude_transcript_exists` adds bounded stat-only nested lookup inside `~/.claude/projects`; and Factory Mode `resume_idea_cmd` revives dead panes and syncs any rotated conversation UUID back to the idea via `Command::BindOrchestrator`.

## [1.27.0] — 2026-11-23

### Added
- **Target repository recommendation & Gate 2 confirmation (`p-031` / `s-023`, Version impact: Minor)**: When 2+ git repositories are linked under `codebase-symlinks/`, the Orchestrator recommends one target repository with its reasons (`tandem factory idea target-recommend`, `factory.py target-recommend`, and `idea.target_recommended` event); multi-repo ideas are advised to split into one idea per repo (one repo per run). `tandem factory idea show --json` exposes `target_choices` (`repos`, `required`) and `target_recommendation` (including `stale`). Gate 2 requires choosing a target in the TUI (`ConfirmReady` `t` target picker) and `tandem-web` (`ReadyDialog` target select), while CLI `idea ready` accepts optional `--target` / `--accept-recommended-target`. Added `POST /api/workspaces/[workspaceId]/factory/runs/[runId]/target` (token-guarded) and a paused-run target picker in `tandem-web`.

### Changed
- **Recommended-first target pause fallback (`p-031` / `s-023`)**: CLI runs started in a 2+ repo workspace without `--target` pause listing the non-stale recommended repository first in both the pause reason (`choose a target repository: … (recommended: X — …)`) and `action_commands`; TUI and `tandem-web` pause pickers pre-select the recommended repo and display its rationale.

## [1.26.0] — 2026-11-23

### Changed: Factory Mode is interactive-only; the headless design is removed (`p-030` / `s-022`)
- **Interactive workers only**: Every worker stage and the Orchestrator run as interactive CLIs in their own tmux pane. The runner has one routing path and one usage path; the executor refuses to start a worker without a reachable tandem tmux session and pauses the run with `tmux is required for Factory workers`. Source guards (`tos_guard.rs`) fail on `-p`/`--print`/`--output-format`/`stream-json`/`--bare`/`opencode run` argv and on any reintroduced headless symbol; a real-tmux E2E proves one pane per agent stage and no headless flag. The demo stage's Chrome screenshots are unchanged.
- **Gate 2 estimate**: the cost estimate now routes over the known CLIs with the interactive route instead of consented provider gates; `allowed_models` is enforced in the interactive tier fallback.

### Added: Warning and confirmation for risky sign-in methods (`p-030` / `s-022`)
- **Risk check**: `tandem factory login risk [--json]` classifies each signed-in CLI's method against the provider terms (`not-allowed`, `unclear`, no verified row, undetectable method, or expired terms are risky); `login status --json` gains additive `risk` and `verdict` fields.
- **User decides**: `tandem factory login acknowledge-risk <cli> --method <m> --confirm <cli>` (user-only; agents are refused with exit `3`) records one `auth.risk_acknowledged` event per CLI and method; it lapses when terms are re-verified or expire, or when the method changes.
- **Where it shows**: a typed-confirmation dialog in the TUI and `tandem-web` (`GET /factory/login/risk`, `POST /factory/login/risk/acknowledge`), risk badges under Agents & sign-in, a blocked Start in the new-idea flow until confirmed, warnings in the assignment editors and the Gate 2 dialog. The broker executor, `idea start`/`resume`, and `agent relaunch` refuse an unconfirmed risky CLI (stage pauses with the exact command).

### Removed: Headless provider consent gate (`p-030` / `s-022`)
- `HeadlessAdapter`/`HeadlessRequest`/`build_headless_argv` (`claude -p`, `agy --print`), `spawn_provider` and the broker spawn module, `routing::route`, `tandem factory provider status|consent|revoke`, `FactorySettings.provider_gates`, the Settings Providers rows and consent/revoke modals, and the `tandem-web` providers route, gateway method, hook state, and "Providers (reference terms)" section. A legacy `provider_gates` key in an existing `settings.json` still loads and is dropped on the next save; old `provider.consented`/`provider.revoked` events remain readable in the log. Worker env allow-listing and worktree validation moved to `factory::worker::env`.


### Added: Interactive mode-switch prompt when Factory or Tandem is already active (`p-029` / `s-021`)
- **Interactive mode-conflict prompt**: Attempting to launch Factory Mode (`./run.sh --factory` / `tandem --factory`) while a normal Tandem session is active—or symmetrically launching normal Tandem while Factory Mode is active—on an interactive terminal now prompts `[T]erminate <running> (saving state) and launch <target>`, `[l]aunch <running> to terminate it manually`, or `[q]uit`.
- **Safe save-and-switch & attach isolation**: Terminating saves the active session's agents to its mode-specific state file (`tandem-session.json` or `tandem-session-factory.json`), removes the registry entry, kills the tmux session (including zero-agent sessions cleanly), and launches the target mode. Attaching or cancelling preserves the running session's mode configuration, and non-TTY invocations still print the mismatch message and exit with code `2`.

## [1.25.0] — 2026-11-21

### Added: Factory kanban board, global Agents view, and description at idea creation (`p-027` / `s-020`)
- **Board moves in core**: `factory/board.rs` (`legal_moves`) computes the moves each idea offers (`ready` for Gate 2, `revoke_ready`, `cancel`) and a parity test checks every move against the state machine. `IdeaCard.moves`, `FactorySummary.columns`, and `FactorySummary.agents_active` are additive snapshot fields.
- **Kanban in the TUI and `tandem-web`**: Columns per idea state with guarded moves. The TUI adds `h/l`, `j/k`, `m` (move picker), `v` (board or list), and `g` (Agents); below 110 columns it shows the focused column as a list. `tandem-web` adds drag-and-drop to legal columns, a keyboard `Move to...` menu, a `Board | List` toggle, and `POST /factory/ideas/:id/cancel`. Gate 2 and revoke still go through their existing confirmation; cancel asks first.
- **Agents across ideas**: `tandem factory agent list --all [--active]`, a TUI Agents view (`g`), a `tandem-web` `Ideas | Agents` switch with `GET /factory/agents`, and a `Factory (N)` tab title. Actions reuse the per-run team guards. The Run Monitor's team formatting is shared.
- **Description at creation**: `tandem factory idea start` accepts `--text-file` and `--text-stdin`, the TUI modal gains Title and Description steps, and the web dialog a description field. `factory.py ensure-idea` keeps a user-written description on an unstarted Inbox idea instead of creating a second one.
- **Tests and docs**: a real-tmux E2E (`test_factory_ui_e2e.rs`), README walkthrough and key tables, and the `ui-state-rules-in-core` knowledgebase note.

### Added: Factory Mode `/idea` skill integration (`p-028` / `s-019`)
- **Orchestrator-driven idea creation & pane binding**: `tandem factory idea new` now supports `--start-discovery`, `--bind-current`, `--cli`, `--model`, and `--conversation` so an Orchestrator session can create a new Factory idea in `Ideation`, bind `Idea.orchestrator`, and update `@tandem_idea` on the calling tmux pane. Added `tandem factory idea current [--json]` to resolve the calling pane's live `@tandem_idea` before falling back to `TANDEM_FACTORY_IDEA`. Storing a `feasibility` artifact on an `Inbox` idea now automatically emits `IdeaDiscoveryStarted` (`Inbox` -> `Ideation`).
- **`factory.py` wrapper enhancements**: Added `--idea <id>` override, `factory.py new`, and `factory.py ensure-idea` (which reuses a bound blank `Inbox` placeholder via `describe` or creates and binds a new Factory idea via `new --start-discovery --bind-current`), plus live `@tandem_idea` pane lookup when `TMUX_PANE` is set.
- **Factory-aware `/idea` skill and `idea.py` helpers**: Added `idea.py mode [--factory]` (auto-detecting Factory Mode via `--factory`, `TANDEM_FACTORY=1`, `TANDEM_ROLE=orchestrator`, `TANDEM_FACTORY_IDEA`, or `tandem factory status --json`), `idea.py factory-map` (mapping `/feasibility` verdicts and effort/unknowns to Factory `FeasibilityVerdict` and `Risk`), and `idea.py result --idea <id>`. In Factory Mode, `/idea` drives the idea through `ensure-idea`, `/feasibility --save`, `factory.py feasibility`, `idea.py gate` / `factory.py assume`, `factory.py select-direction` (Gate 1), and the 5-section `factory.py plan`, stopping at user-only Gate 2 (`Planning`).

## [1.24.0] — 2026-11-21

### Added: Watch-mode testing guideline and `watch.py` (`p-026` / `s-018`)
- **Guideline**: `watch-mode-testing.md` (package template and workspace) tells agents to keep one background watcher per suite during development, wait for its re-run, read failures only, and run full suites only at gates.
- **`watch.py`**: `test-failures/scripts/watch.py` (`start`, `wait`, `results`, `status`, `stop`) wraps bacon, `node --test --watch`, `bun test --watch`, vitest, jest, phpunit-watcher, and ptw, with runner auto-detection and failures-only output. Agent rules, `spec-implement`, `pm-sprint-implement`, and the Factory implementer and test-engineer playbooks point at it.
- **Dogfooding**: `tandem/bacon.toml` (`test` and `clippy` jobs, `.bacon-locations` export), `npm run test:watch` (root) and `bun run test:watch` (`tandem-web`), and `.gitignore` entries for watcher output. `npm test`, `cargo test`, `bun test`, and CI are unchanged.

## [1.23.0] — 2026-11-21

### Added: Cost-aware model routing for the interactive team (`p-025` / `s-018`)
- **Live model catalog**: `tandem factory models --cli <claude|agy|opencode> [--refresh] [--json]` now returns `tier` (Economy, Standard, Premium), `cost_rank`, `cost_basis` (`price_table`, `free_tier`, `heuristic`), `allowed`, and `source` (`live`, `cache`, `fallback`) alongside the existing `id` and `label`. Results are cached for 10 minutes in a private, symlink-refused file, filtered by `allowed_models` and `validate_model_for_cli`, and fall back to `model_tiers` when a CLI fails or is signed out. The pinned tier models always join the discovered list, and `max_cost_usd` stays unenforced.
- **Least-cost capable defaults**: When neither the user nor the Orchestrator chose, a stage's default CLI and model is now the cheapest allowed model whose tier is at least the stage floor, the slice `complexity` (`low|medium|high`), and any `required_tier`, among signed-in CLIs. `default_worker_cli` is honored first, review avoids the develop model, and the idea's orchestrator CLI is no longer preferred. `tandem factory models recommend --run <r> --stage <s>` and `factory.py recommend` expose it. `slices.json` accepts optional `complexity`, `required_tier`, and `model_rationale`; older files remain valid.
- **Relaunch escalation and provenance**: Relaunching a failed job with a default assignment moves it up one tier (cheapest next model). User and Orchestrator assignments are never changed. The choice (`required_tier`, `selected_tier`, `cost_basis`, `candidates`, `rationale`, `source`) is recorded in `assignments.json` and `job.started`, and shown in the TUI team view and assignment modal and in the `tandem-web` team panel and assignment editor (with a **Use recommendation** button).
- **Robustness**: A failing CLI's model list is retried at most once a minute, escalation applies once per failure (a relaunch does not escalate again), and `assignments.json` updates are serialized with a per-run lock. The plain-text output of `tandem factory models` now has six tab-separated columns (`id`, `label`, `tier`, `cost_rank`, `allowed`, `source`); `--json` keeps every previous field.
- **Skills and tests**: `factory-orchestrator` (`factory.py recommend`) and `factory-planner` (per-slice `complexity`) guidance, a real-tmux E2E (`test_factory_cost_routing_e2e.rs`) with routed stub CLIs, and golden-fixture updates for the new source file.

### Added: `cleanup-tests` skill (`p-025` / `s-018`)
- **`cleanup-tests` skill**: Added `templates/skills/cleanup-tests/` with `SKILL.md` (verbatim user text) and `agents/openai.yaml`. Invocable as `/cleanup-tests [paths]` in Claude, Antigravity, Codex, and opencode. The skill audits, cleans up, and strengthens automated tests across seven coverage categories (happy paths, sad paths, edge cases, security/malicious paths, error handling, data-leakage prevention, input validation, authorization/data isolation, and regression coverage) with a seven-step execution workflow and a mandatory test-integrity rule set.
- **Delivery-task integration**: `templates/skills/spec-planner/assets/delivery-task.md` now includes a `/cleanup-tests` objective immediately after `/code-cleanup --diff {{target}}`, so every phase planned after this release runs test cleanup before committing. `templates/skills/spec-planner/SKILL.md` adds a matching **Test Cleanup** mandate beside **Review Cleanup**.

## [1.22.0] — 2026-11-20

### Added & Changed: Factory Mode Interactive Team (`p-024` / `s-017`)
- **CLI-native sign-in UI**: Added `factory/login.rs` (`tandem factory login status|open`), Settings **Agents & sign-in** views in TUI and `tandem-web`, and isolated `@tandem_role=login` tmux panes with `interactive_ready` checks replacing headless consent UI.
- **Guarded tmux worker & interactive execution**: Added `factory/worker/` (`launch`, `watch`, `finish`, `find_orphaned_worker_panes`) and strict `PaneKind::FactoryWorker` guards failing closed on non-worker/login panes; swapped `BrokerExecutor` agent execution to interactive tmux panes (`claude`, `agy`, `opencode`), recording `"cost: not tracked"` while preserving duration and retry budget enforcement.
- **Orchestrator team control & assignment precedence**: Added `factory/team.rs` (`tandem factory agent assign|list|send|capture|terminate|relaunch`) enforcing `user > orchestrator > default` in `assignments.json`, Claude worktree `Stop` hooks (`activity.json`), `team_watch.py`, and updated `factory-*` interactive playbooks.
- **Team UI & documentation**: Added Run Monitor **Team** view and **Stage Assignments** modal/editor in TUI and `tandem-web` (`TeamPanel`, `AssignmentEditor`, `IdeaCard` team/sign-in badges), added the README login-choice notice and provider-terms links, and added the real-tmux E2E test (`test_factory_interactive_team_e2e.rs`).

## [1.21.0] — 2026-11-20

### Added & Fixed: Dedicated Factory TUI, Full Mouse Support, and 3-CLI Orchestrator Selection (`p-023` / `s-016`)
- **Launch & add-agent decoupling**: `./run.sh --factory` skips the old Tandem planner/implementer wizard and opens directly in a Factory-first session, while `tandem add-agent` in Factory Mode restricts selection to the `orchestrator` role. Normal Tandem Mode (`./run.sh` without `--factory`) is unchanged.
- **Dedicated Factory-first TUI shell & sidebar**: Factory sessions render a 4-tab status bar (`Factory | Queries | Web | Settings`) defaulting to `Factory`, a taller Factory status pane, and a Factory-native sidebar (`[+ New Idea]`, `ORCHESTRATORS`, `ACTIVE RUNS`) wired through `ui_intent.rs`.
- **Full mouse support across Factory views & settings**: Added `ui/hits.rs` deterministic hit-region tracking with left-click and scroll-wheel interaction across the Factory Board, New Idea modal, Idea Detail, Run Monitor (Stage Detail, Logs, Consent, Target Picker, Checks, Evidence), Audit Trail, and Factory Settings (including edit, consent, and revoke modals).
- **3-CLI orchestrator selection (`claude`, `agy`, `opencode`)**: Supported all three installed CLIs and live model discovery (`tandem factory models --cli <cli> --json`, `validate_model_for_cli`, and `GET /api/workspaces/[workspaceId]/factory/models`) across the TUI New Idea modal, `tandem factory idea start`, and `tandem-web`'s `NewIdeaDialog`.
- **Permanent real-launch & mouse E2E gate**: Added `tandem/tests/test_factory_launch_and_mouse.rs` to guard Factory launch decoupling, dedicated tab/sidebar layout, mouse interactions, and 3-CLI orchestrator selection.

## [1.20.0] — 2026-11-19

### Added: Factory Mode pilot hardening (`p-019`)
- **Automated acceptance & E2E verification**: Added deterministic stub provider fixtures (`test/fixtures/factory/stub-provider/`) and end-to-end / acceptance test suites (`test_factory_e2e`, `test_factory_acceptance`) proving the 7-step idea-to-PR workflow and all five acceptance criteria.
- **Crash recovery & `tandem factory doctor`**: Added `tandem factory doctor [--fix] [--json]` with safe startup auto-repairs (stale `.runner.lock`, materialized drift rebuild, interrupted jobs with `result.json` reuse) and guarded `--fix` cleanup for clean orphan worktrees (requiring typed `<run-id>` confirmation; orphan branches are never deleted).
- **Log segmentation, budgets & `tandem factory report`**: Added 16 MiB segmented event logs (`events-NNNN.jsonl`) with rebuildable `events.index` O(1) lookups, materialized-only snapshot refresh, 30-day `Archived` filter + 200-card paging in the Factory tab, and `tandem factory report [--json | --markdown]`.
- **User guide, governance stance & non-goals**: Added the complete Factory Mode (experimental) guide, pause-reason resolution table, troubleshooting, 6 non-goals, known limits, and data-handling summary in `README.md` and `tandem/README.md`.

## [1.19.0] — 2026-11-19

### Added: Factory Mode governance (`p-018`)
- **Settings, budgets & usage telemetry**: Added `tandem factory settings get|set` (with valid bounds and workflow tightening enforcement), `tandem factory run budget`, and `tandem factory run usage` (`actual`, `estimated`, `unknown` cost basis, rework signals, and explicit reporting when a cost cap is not enforceable for a provider).
- **Secret redaction, permissions & Gate 3 approvals**: Added `tandem factory redact test` (masking secrets in exported artifacts and audit summaries while keeping screenshots and raw local logs local), `tandem factory permissions allow|deny|show`, and one-time Gate 3 approvals via `tandem factory run approve` with deploy preconditions.
- **Audit timeline, data visibility & approval boundary**: Added `tandem factory audit` (including redacted `--markdown` and `--json` exports), `tandem factory audit verify` (SHA-256 `prev` hash-chain verification), and `tandem factory run data` (sent vs. readable scope and default exclusions). Hardened the user-only approval boundary with five defence-in-depth measures (terminal check, tmux `@tandem_role` pane check, derived surface, `approval_grace_secs` undo window, and audit log) and **removed `--via`** from the CLI.

## [1.18.0] — 2026-11-18

### Added: Factory Mode quality path (`p-017`)
- **User-confirmed check commands**: Added `tandem factory checks discover|set|show` (user-only `set`, refusing agent environments with exit code `3`) and direct `test`/`lint` execution in the `test` stage without an LLM agent.
- **Stage contracts, scope check & review loop**: Enforced stage contracts for `create-tests`, `develop`, `test`, `review`, and conditional `demo` (`ui_changed`), slice-scoped diff verification blocking protected paths (`.agent-workspace/`, `workflows/`, `.github/workflows/`, `.git/hooks/`, `.githooks/`, `checks.json`), and bounded `develop` → `test` → `review` fix rounds up to `max_review_rounds`.
- **Evidence bundle, GitHub pull requests & handoff**: Added `tandem factory run evidence|prs|export-specs`, workflow `produces` completeness checks (keeping raw logs and screenshots local until `p-018`), and single-PR-per-run GitHub creation via `gh` with strict non-merge, non-approve, non-force-push, and protected-branch guards.

## [1.17.0] — 2026-11-18

### Added: Factory Mode execution (`p-016`)
- **Provider gate & consent**: Five-condition headless execution gate (`verified terms`, `not expired`, `explicit user consent`, `matches the current terms`, `gate is open`), `tandem factory provider status|consent|revoke`, and zero-credential handling.
- **Headless runner, model routing & `plan` stage**: Workspace runner lock, `economy`/`standard`/`premium` tier routing, job directory layout (`state`, `input.json`, `prompt.md`, `result.json`, `log.txt`), retry new-hypothesis rule, and `plan` stage contract (`slices.json`).
- **Isolated run worktrees & controls**: `worktrees/factory-<run-id>` on `feat/<idea-id>-<slug>`, `tandem factory run target|pause|resume|retry|cancel|cleanup|log`, and `action_commands` surfacing for blocked runs.

### Added: Specialist agents & marketing/design skills (`p-020`)
- **5 specialist agent templates**: Added `devops-engineer`, `marketing-executive`, `design-executive`, `research-agent`, and `customer-support` with provider model mappings (`src/data/models.json`, `templates/AGENTS.md`) and orchestrator/spec-implement routing.
- **6 bundled marketing & design skills**: Added `ui-ux-pro-max`, `marketing-plan`, `pricing`, `sales-enablement`, `social`, and `offers` under `templates/skills/` with `agents/openai.yaml` and structured `assets/` templates; refreshed `init-file-tree.json`, `npm-pack-files.json`, and `manifest.json` golden snapshots.

### Added: Factory Mode workflow engine (`p-015`)
- **Workflow parser, schema & validator (`W001`–`W013`)**: Bounded YAML subset parser, strict vocabularies, `tandem factory workflow validate|list|default`, and user-owned `workflows/default-delivery.yaml` installed by `init`/`update`/`doctor`.
- **Runs, pure scheduler & dry-run simulator**: `tandem factory run create|show|list|withdraw|simulate` with verified plan snapshots, byte-identical `runs/<run-id>/workflow.yaml`, stage event folding, and `FakeExecutor` dry-run traces.
- **TUI & `tandem-web` workflow selection & run timeline**: Workflow selector + deploy toggle in mark-ready confirmation, stage progress strips/timelines, and queued-run withdrawal.

### Added: Factory Mode ideation (`p-014`)
- **Orchestrator role & lifecycle**: Factory sessions use `orchestrator` panes bound to ideas (`TANDEM_FACTORY_IDEA`, `@tandem_idea`) with `tandem factory idea start` / `resume` and durable conversation sync.
- **Ideation artifacts & Gate 1**: Versioned, SHA-256-verified `feasibility` and `plan` artifacts (`artifact put` / `show`), required 5-section plan validation, assumptions (`idea assume`), and Gate 1 (`idea select-direction`).
- **Pending-question queue**: Per-idea `idea:<id>` query counts (`blockers`, `needs_you`) and `question check` ceiling (`5`).
- **Gate 2 (`ready-for-development`) & UI**: User-only `idea ready` / `revoke-ready` freezing `plan-snapshot.md` (with tamper detection), `factory-orchestrator` skill + `factory.py`, TUI Factory detail/reader/approval flows, and `tandem-web` Factory API + board/detail views.

## [1.16.0] — 2026-11-16

### Added: Factory Mode foundations (`./run.sh --factory`)

- **`--factory` launch flag and mode isolation**: `./run.sh --factory` and `tandem --factory` mark the session (`TANDEM_FACTORY=1`, `factory: true` in `workspaces.json`), isolate saved state to `.agent-workspace/tandem-session-factory.json`, and exit `2` with a clear message if the workspace is already running in the other mode. Normal-mode behaviour is unchanged.
- **Factory domain model, state machine, and event-sourced store**: Added `tandem::factory` (`ids`, `model`, `machine`, `events`, `store`) with validated `i-`/`r-` identifiers, the 9-state idea lifecycle with Gate 1/Gate 2 guards, an append-only `events.jsonl` log with `0700`/`0600` permissions and symlink refusal, materialized `ideas/<id>.json` files, `rebuild`, and a `tos_guard` check ensuring `src/factory/` spawns no processes.
- **`tandem factory` JSON CLI**: Added `status`, `idea new` (`--text` / `--text-file`), `idea list`, `idea show`, `events`, and `rebuild` subcommands with exit codes `0`/`1`/`2`/`3`.
- **Snapshot `factory` block and Status window Factory tab**: `tandem snapshot --json` emits an optional `factory` block in Factory Mode (omitted in normal mode), and the Status window adds an eighth **Factory** tab (`Alt+f` / `8`) with a responsive read-only ideas board.

## [1.15.2] — 2026-11-16

### Fixed: `sprints.py` metadata accuracy (Total Tasks, creation timestamp, and quarter-day precision)

- **Accurate Total Tasks count**: `render_sprint_markdown` now counts actual tasks across subsets and whole phases on disk (excluding `Won't Have` rows and returning `0` for archived phases or `root=None`), replacing the `len(phases) * 3` placeholder.
- **Filled no-phase sprint creation**: `sprints.py create` without `--phase` now substitutes `[Creation Timestamp]`, `[Committed Days]`, `[Total Phases Count]`, and `[Total Tasks Count]` with real values so the first audit entry never retains template tokens. `sprints.py lint` now flags any leftover template tokens (`unrendered-template-token`).
- **Two-decimal day formatting**: Added `format_days` so `AI-Assisted Capacity Limit` and `Committed Capacity` preserve quarter-day values (e.g. `4.25 Days`) while keeping whole/tenth values unchanged (`5.0 Days`, `4.2 Days`).

## [1.15.1] — 2026-11-11

### Fixed: tandem-web performance, terminal latency, and workspace switching

- **One snapshot watcher per workspace**: `tandem snapshot --json --watch [--interval-ms N]` streams compact NDJSON and prints a frame only when something other than the clock changed, with a heartbeat line after 5 s of silence. A snapshot tick now makes at most 2 tmux calls and no longer rewrites `tandem.tmux.conf`. One-shot `tandem snapshot --json` is compact by default; `--pretty` restores indentation. The payload gains an optional `window` size.
- **Shared `SnapshotBroker` in tandem-web**: every browser tab shares one watcher per workspace, which stops 10 s after the last viewer leaves. The stream no longer leaks pollers when a client disconnects early, sends change-only frames with keep-alive comments, and the browser pauses the stream while the tab is hidden. `GET /api/system/diagnostics` (authenticated) reports broker, terminal, and memory statistics.
- **Terminal proxy hardening**: explicit WebSocket options, a capped pre-connect queue (overflow closes with 1013), 1011 and 1000 close codes, gzip for the `ttyd` page, and abort propagation to upstream requests. A latency test holds proxy overhead under 15 ms p95.
- **Host-safe terminal sizing**: the web terminal attaches with `tmux attach -f ignore-size` (Mirror host, default) so it cannot resize the host window; Fit screen keeps the compact layout for phones. Each `ttyd` gets a random credential, so the dashboard token is no longer in process arguments.
- **`ttyd` lifecycle**: PIDs are recorded in `web-ttyd-pids.json` and orphans are reaped, after a command-name check, on daemon start. A `ttyd` with no clients for 5 minutes stops. Shutdown on `SIGTERM`, `SIGINT`, `SIGHUP`, and fatal errors stops every `ttyd` and watcher once.
- **Terminal panel**: Mirror/Fit radiogroup with a confirmation for Fit, full-height layout, font fitting, and render isolation from snapshot updates.
- **Content-addressed install**: the installed `tandem-web-core-service` source and build are stamped with a SHA-256 of the source tree (`.tandem-source-hash`, `.next/TANDEM_SOURCE_HASH`). A source change at the same version now triggers a re-copy, a rebuild, and a daemon restart. Rust and Node use the same algorithm, checked against a shared fixture.
- **Workspace switching**: stopped workspaces show as stopped and cannot be selected, a vanished selection shows a banner instead of silently switching, and stale poll responses are dropped.

## [1.15.0] — 2026-11-11

### Added: opencode support (provider outputs, AI CLI updates, tandem panes)

- **opencode as a fourth provider** (opencode v2, `@opencode/cli`): `init --providers opencode` and `update` write one agent per role to `.opencode/agents/` (`mode: subagent`, `model: provider/model`, no `tools`). opencode already reads `AGENTS.md` and `.agents/skills/`, so no `OPENCODE.md` link and no skill copy are created. Defaults mirror the Claude models under `anthropic/` (for example `anthropic/claude-opus-4-7`); the `AGENTS.md` model table gained an opencode column. `doctor` checks the files, their models, and `mode: subagent`.
- **Your own `.opencode/` content is safe**: `update` replaces or prunes only the agent files it generated itself (tracked in the manifest) and never touches directories, your own agents, `.opencode/skills/`, `opencode.json`, or plugins. `/workspace-cleanup` treats `.opencode/` as user-owned.
- **`agent-workspace update` updates opencode** when it is a configured provider: npm (`npm install -g @opencode/cli@latest`) and Homebrew (`brew upgrade anomalyco/tap/opencode-v2`) installs get their own command; a script install gets the command printed, never run. `opencode upgrade` is deliberately not used (its non-interactive behaviour is unverified).
- **tandem can launch opencode agents**: the wizard offers `opencode` when it is installed, lists models from `opencode models` (or accepts a typed `provider/model[#variant]`), passes the model through `OPENCODE_CONFIG_CONTENT` (the full opencode TUI has no `--model` flag), and adds `--auto` only if you accept the permissions warning. The quota bar shows `opencode: quota not available`.
- **`run.sh` treats opencode as optional**: checked only when already installed, never installed by `run.sh`, counted as an AI CLI. Below `TANDEM_MIN_OPENCODE` (2.2.7, so opencode v1 too) it is skipped with an optional update prompt and never stops the launch.
- **Known limits**: tandem does not resume opencode conversations (a restart starts a fresh opencode session; the session-id shape is not verified yet) and shows no opencode quota. Wizard screens now list `opencode  (not installed)` on hosts without it.
- Verified against opencode 2.2.7 (`knowledgebase/context-history/opencode-cli-surface.md` in the workspace repo).

### Added: `/symlink` skill

- **`/symlink [path] [--name <name>]`**: links one directory into `codebase-symlinks/` with a relative symlink and refreshes `knowledgebase/context-history/codebase-map.md`, so a codebase can be linked after `init` without re-running the sibling picker. With no path it lists sibling directories and whether each is linked. `scripts/symlink.py` refuses missing paths, files, the workspace itself, its parents (symlink loops), directories already inside the workspace, invalid names, and name clashes, and never replaces an existing link. Supports `--dry-run`.

## [1.14.2] — 2026-11-09

### Fixed: stale `tandem-web-core-service` daemon & source on update (`Press ⏎ to Reconnect`)

- **Stale `tandem-web-core-service` version stamp in `ensure_web_dir`**: Previously, when `~/.local/state/tandem/tandem-web-core-service` had an older `.tandem-version` stamp, `ensure_web_dir` overwrote `.tandem-version` with the new version without copying updated `tandem-web` source or invalidating `.next`, leaving the old `node:http` `server.ts` active and causing the browser terminal WebSocket handshake to fail with `Press ⏎ to Reconnect`. `ensure_web_dir` now refreshes `tandem-web-core-service` from the bundled runtime copy (`bin/current/tandem/tandem-web`) or workspace symlink, clears stale `.next` builds, and refuses to overwrite a mismatched version stamp when no fresh source is available.
- **Bundled `tandem-web` in release archives**: `tandem/packaging/build.sh` now packages `tandem/tandem-web` alongside the `tandem` binary in release archives so `run.sh --fetch-runtime` and binary installations always carry the matching `tandem-web` source.
- **Automatic `tandem-web-core-service` refresh and daemon restart on update**: `agent-workspace update`, `agent-workspace init`, `agent-workspace web`, and `tandem status` now track the running daemon version (`tandem-web.version`), refresh `tandem-web-core-service` source on version changes, rebuild `.next`, and restart any stale running `tandem-web` daemon automatically.
- **Explicit `tmux` binary resolution & PATH in `TtydProcessAdapter`**: Added `findTmuxBinary` and enriched `PATH`/`TERM` when spawning `ttyd` so `tmux` attachment succeeds even when `tandem-web` is launched with a minimal daemon environment.

## [1.14.1] — 2026-11-09

### Fixed: web Interact reconnect loop, production Next.js build, and mobile quota overlap

- **Interact showed only `Press ⏎ to Reconnect`**: Bun's `node:http` server never delivers writes on upgraded sockets, so the `ttyd` websocket handshake could not complete through the single-port proxy. `tandem-web/server.ts` now fronts everything with `Bun.serve`, bridges the terminal websocket (injecting the ttyd credential and echoing the `tty` subprotocol) and relays all other requests to the in-process Next.js handler on a loopback port.
- **Next.js did not run in production mode**: the daemon was launched without `NODE_ENV`, so `server.ts` started Next in dev mode. Both the Rust daemon and the `agent-workspace web` launcher now set `NODE_ENV=production`, and `server.ts` only enters dev mode when `NODE_ENV=development` or `TANDEM_WEB_DEV=1`.
- **Quota bar hidden behind the bottom navigation on mobile**: the shell now reserves the bottom-nav height (plus the safe-area inset) so the quota footer stays visible, and uses dynamic viewport height.
- **Orphaned ttyd processes**: the core service now stops its `ttyd` children on `SIGTERM`/`SIGINT`.

## [1.14.0] — 2026-11-09

### Fixed: terminal attach stream and multi-process ttyd session pool

- **Shared TTYD Session Pool across Processes**: Stored active `ttyd` sessions and in-flight start promises on `globalThis.__TANDEM_TTYD_STORE__` so that Next.js Webpack API route chunks and the standalone Bun/Node proxy server (`server.ts`) share the exact same loopback session state without missing session records.
- **On-Demand Terminal Startup in Core Proxy**: The HTTP reverse proxy and WebSocket upgrade handler in `server.ts` now automatically invoke `ensureSession` to spawn `ttyd` on demand for the requested workspace, preventing `503 Terminal is not running for this workspace` when attaching directly or navigating from the web UI.
- **Socket Listen Readiness Gate**: Added `waitForPortReady` to wait until `ttyd` has bound and opened its loopback port before resolving startup, preventing `502 Bad Gateway (ECONNREFUSED)` race conditions during initial attachment.
- **Automatic ttyd Detection & macOS Brew Auto-Install**: Added `findTtydBinary` with standard binary lookup paths (`/opt/homebrew/bin`, `/usr/local/bin`, `PATH`), actionable error messaging when `ttyd` is missing, and automated `brew install ttyd` in `start_daemon` when `ttyd_enabled` is active on macOS.
- **Terminal Panel Connection & Error States**: Updated `TerminalAttachPanel` to display an inline connection loader and error screen with a `Retry` action rather than mounting a broken iframe upon attachment failures.
- **Fallback Workspace Resolution**: `FileWorkspaceRegistry.findById` now resolves `"tandem-default"` and omitted workspace parameters to the primary active workspace, preventing 404 errors during initial load.

## [1.13.0] — 2026-11-09

### Added: tandem-web-core-service, per-agent Interact, single-port proxy, and PWA (Phase p-010)

- **Per-Agent ToS-Safe Interact Button**: Added an `Interact` button to live agent cards in `tandem-web` that focuses the target agent's pane via `tandem show <pane_id>` and streams the genuine agent CLI PTY session over `ttyd` directly into the web UI without wrapping or invoking prohibited tmux commands (`send-keys`, `capture-pane`, `pipe-pane`). Mobile modifier bar dispatches client-side keyboard events directly into the terminal iframe.
- **tandem-web-core-service Host Singleton**: Promoted `tandem-web` to a single host daemon (`tandem-web-core-service`) managing all workspace sessions across the host machine over one shared URL and port (`http://<bind_ip>:<port>`). First-time setup explicitly informs the user during dependency installation.
- **Single-Port Reverse Proxy**: Custom HTTP and WebSocket upgrade proxy (`tandem-web/server.ts`) multiplexing Next.js BFF routes and `/api/workspaces/:id/terminal/pty/*` ephemeral loopback `ttyd` streams (`127.0.0.1:<ephemeral_port>`) under `TokenGuard` authentication on a single origin and port.
- **PWA with QR Scanner & Host IP Reconfiguration**: Standalone PWA manifest and service worker shell with offline host reconfiguration banner, `HostConnectionDialog` with saved host history, and dual-mode `QrScannerView` supporting universal camera capture over HTTP as well as `BarcodeDetector` over Secure Contexts.
- **Deep-Linked Workspace Switching**: Per-workspace QR codes append `&workspace=<socket>` so scanning any session deep-links directly into that workspace within the shared UI, with `authGate` preserving `?workspace=` across token-to-cookie exchanges.
- **Auto-Install & Build on Enable**: When enabling web in tandem, everything needed to run (bun, packages, and Next.js production build) is automatically built and installed, with the TUI consent modal making the user aware and asking for agreement before setup begins.

### Fixed

- **Start failure when tandem-web is not built**: `start_daemon` now automatically checks if the production bundle is built and invokes `bun run build` (and `bun install` if needed) rather than failing with an error directing the user to run manual CLI commands.
- **Cargo fmt compliance**: Resolved rustfmt line-wrapping violation in `web_manager.rs`.
- **Connect row retry**: Activating the Connect row in an error state now triggers a build and start retry.

## [1.12.0] — 2026-11-08

### Added: dependency check when enabling tandem-web

- Enabling tandem-web (the tandem **Web** tab, `./run.sh --web` and `agent-workspace web`) now checks that **bun runs on the current host** (not just that a file named `bun` exists) and, when the terminal feature is on, whether `ttyd` is installed.
- If bun is missing, tandem **asks**: *Let tandem install* or *I'll install it myself*. Installing generates a platform script from the official bun guide (`curl -fsSL https://bun.com/install | bash` on macOS/Linux, the PowerShell one-liner on Windows), saves it as `install-web-deps.sh` / `.ps1` in the state directory, shows its path, runs it (in the background in the TUI, with progress and errors shown in the pane), and verifies bun works before enabling. Choosing to install it yourself keeps the script for review and lists the commands. Scripts never use `sudo`.
- Platform handling: Linux glibc/musl and x64/arm64, macOS 13+, Windows. Missing `curl`/`unzip` and unsupported platforms or hosts (old macOS, x64 CPU without SSE4.2, no official build) are explained with the right package-manager command instead of an install that cannot work. `ttyd` is auto-installed only via Homebrew on macOS and is otherwise manual; it never blocks enabling.
- New flags for `agent-workspace web`: `--yes` installs without asking, `--no-install-deps` never installs. `run.sh` passes them from its own `--yes` / `--no` modes and no longer downloads bun itself (it used the legacy `bun.sh` URL).
- After an install, tandem finds bun in `$BUN_INSTALL/bin` or `~/.bun/bin` without requiring a PATH change, in both the Node launcher and the TUI.
- The Node and Rust planners are pinned to each other by a shared 16-case fixture (`tandem/tests/fixtures/parity/web-deps.json`).

### Fixed

- **The web CLI tests could stop a real tandem-web.** `test/web.test.js` ran `web --status` and `web --stop` against the real state directory, so with a server running two tests failed and `--stop` terminated the server and rewrote its config. They now use a throwaway state directory, with a regression test (`test/web-hermetic.test.js`).
- tandem no longer panics when the status pane is narrower than 2 columns (summary line width underflow).

## [1.11.1] — 2026-11-08

### Fixed

- **`./run.sh --web` silently did nothing in a normal workspace.** `init` does not ship `tandem-web`, and `run.sh` returned early when the folder was missing. It now installs `tandem-web` on first use: the bundled source is copied once into the state directory (`~/.local/state/tandem/tandem-web`, stamped with the package version and refreshed after an upgrade), then dependencies are installed and the app is built only if missing. Without a local CLI, `run.sh` launches through `npx --yes <TANDEM_UPDATE_SPEC> web` (spec validated). Missing `npx` or Node.js, an invalid spec, and a declined `bun` install each print a message instead of doing nothing.
- The tandem Web tab now finds the installed copy as well as a `tandem-web` folder in the workspace, and says when it is not installed, not built, or from an older version, with the command to run (`agent-workspace web`).

### Added (tests)

- `test/run-sh-web.test.js`: end to end `./run.sh --web` with stub `bun`, `curl` and `npx` covering fresh install, partial installs, idempotence, version change, failures, bun missing/declined/accepted, and the init-style workspace.
- Resolver and install unit tests (`test/web-launch.test.js`) and `tandem/tests/test_web_consent.rs`: the TUI first-time prompt says additional dependencies may be installed, nothing runs before consent, declining is asked again, consent is remembered across restarts, plus the Rust resolver and its error messages.

### Fixed

- **Test suite no longer scaffolds workspace files into the repository.** `test/baseline.test.js` launched the repo's own `run.sh` with updates enabled. In a checkout that has a `.agent-workspace/manifest.json`, and once a newer release is published, `run.sh` ran `npx agent-workspace update` in the current directory, creating `AGENTS.md`, `.agents/`, `specs/`, `sprints/`, `knowledgebase/` and `WORKFLOW.md`, and then made the `bad-runtime` scenario exit 1 instead of 4. `run.sh` is now started through a shared helper (`runRunSh`) that sets `TANDEM_SKIP_UPDATE=1` and uses a throwaway working directory, with a regression test (`test/run-sh-hermetic.test.js`) that proves it. Baseline scenarios also no longer hit the network.

## [1.11.0] — 2026-11-08

### Added: Web pane in tandem (Phase p-009)

- New **Web** status tab (key `6`; **Settings is now tab `7`**) that owns all `tandem-web` configuration, moved out of Settings: Enable/disable with the first-time dependency consent, live status (Running / Starting / Error), Bind IP and source, **Port** (editable, 1024-65535), **Terminal** (`ttyd`) toggle, **Token** (masked, show/hide), **Connect** and **Regenerate token** (with confirmation).
- **QR overlay:** the Connect row opens a full QR code for the access URL (black on white, readable on any terminal theme). It never prints the token as text. If the pane is too small it reports the size it needs; loopback binds explain that a VPN or LAN IP is required.
- Changing the bind IP, port, terminal toggle or token while the server is running now **restarts it**, so the change takes effect. Before, the running server was left untouched.
- Start failures (for example "tandem-web is not built") are **shown in the pane** instead of being silently dropped.
- Settings tab now has only the grid options, the Quit button and Reset UI (Reset UI is now visible at the default pane height). `tandem focus settings` selects tab `7`.
- Number-key hint in the footer and help window corrected to `1-7`. Golden snapshots for the tab bar, footer and key help were regenerated for the extra tab; no other lines changed.
- New dependency: `qrcodegen` 1.8 (no transitive dependencies).

### Fixed

- Settings-tab Changed events no longer start or stop the web daemon as a side effect.

### Added: Quit button (Phase p-008)

- **Quit button in tandem Settings tab**: Added a `[ Quit… ]` button on body row 0 of the tandem Settings tab beside the `Grid layout` header. Activating via Enter, Space, or left click opens the exit menu (save and exit, detach, update tandem, discard, cancel), providing full keyboard and mouse parity with `Ctrl+Alt+x` directly inside the Settings tab.

## [1.10.0] — 2026-11-08

### Security and reliability fixes for `tandem-web` (found in post-merge review of #39)

- **Authentication was never enforced.** The auth gate lived in `src/proxy.ts`, which Next 15 does not load; it is now `src/middleware.ts`. The gate fails closed: with no `TANDEM_AUTH_TOKEN` configured the server returns 503 instead of serving. Unauthenticated pages return 401 instead of redirecting to a nonexistent `/login`. Token comparison is constant-time and edge-runtime safe.
- **Bind address was ignored.** `next start` does not read `HOSTNAME`, so the dashboard listened on all interfaces. Both launchers now pass `-H <ip> -p <port>` and refuse wildcard addresses.
- **`agent-workspace web` did not pass the auth token** to the server and generated tokens with `Math.random`. It now uses `crypto.randomBytes` (`tandem_<32 hex>`, shared with the Rust launcher), passes `TANDEM_AUTH_TOKEN`, and regenerates weak tokens found in an existing `web-config.json`.
- **Optional `ttyd` terminal had no credentials.** It now requires a credential, refuses wildcard binds, and starts with `-c tandem:<token>`.
- Action arguments beginning with `-` are rejected (CLI flag injection).
- **tandem-web could not build from a clean install:** `autoprefixer` was missing from `package.json` and the home page referenced `window` during prerender. Both fixed.
- **Nothing ever installed or built tandem-web.** `agent-workspace web` now runs `bun install --frozen-lockfile` and `bun run build` on first use; the TUI toggle reports a clear error if the build is missing.
- Removed unused duplicate `infrastructure/gateway` and `infrastructure/registry` modules and the committed `tsconfig.tsbuildinfo`.

### Fixed: sidebar panic on narrow widths

- The tandem sidebar sliced rendered text by byte length, which panics when a row contains a multi-byte glyph (`▶`, `☑`, `↗`) and the pane is narrow. The compact brand (`▶tdm 1.10 ↗`) triggered it as soon as the minor version reached two digits. All five render sites now truncate on character boundaries by display width.

### Connect from your phone with a QR code

- `agent-workspace web` (start, already-running, and `--status`) prints the access URL and a terminal QR code. Scanning it opens the dashboard and exchanges the one-time `?token=` for an HttpOnly cookie. Loopback binds print a hint to use `--bind <vpn-or-lan-ip>` instead. Suppress with `--no-qr`.
- New dependency: `qrcode-terminal@0.12.0` (loaded lazily; the URL is still printed if it is unavailable).
- The tandem Settings tab points at `agent-workspace web --status` for the QR code.

### Remote Multi-Workspace Web Interface (`tandem-web`) (Phase p-007)

- **Remote Multi-Workspace Web Dashboard (`tandem-web`)**:
  - Web dashboard built with Bun, Next.js (App Router), Tailwind CSS, and shadcn/ui.
  - Multi-workspace switcher: discover, monitor, and switch across running `tandem` workspaces from phone or browser.
  - Responsive ergonomics: sticky 5-tab thumb-zone bottom navigation bar on phone (`<768px`) with `44px` minimum touch targets; persistent split-pane sidebar on tablet and desktop (`≥768px`).
  - Real-time updates: live Status, Sprint, Spec, Task, and Quota metrics streamed via Server-Sent Events (SSE).
  - 100% ToS Air-Gap: zero network imports or shell strings in the `tandem` Rust crate (`tests/tos_guard.rs` clean); agent controls (`Focus`, `Toggle Grid`, `Restart`, `Close`, `Equalize`, `Reset UI`) invoke existing allow-listed CLI subcommands with zero scraping or keystroke injection into AI panes.
  - Touch-first Queries inbox: answer agent questions (`coord.py ask`) from your phone with one-tap quick-option chips or freeform text.
  - Optional `ttyd` terminal attachment: attach directly to the workspace tmux session with a touch-friendly modifier toolbar (`Opt`/`Alt`, `Ctrl`, `Esc`, `Tab`, arrows, and tandem shortcuts).
  - Settings Tab integration: Remote Web toggle in TUI Tab 6 Settings with first-time dependency consent modal, IP discovery, and network source badges (`tailscale`, `wireguard`, `zerotier`, `vpn`, `lan`, `localhost`).
  - Strict security guardrails: opaque `tandem-<10-hex-hash>` routing, timing-safe CSPRNG token authentication, blocked `0.0.0.0` wildcard binding, and comprehensive 8-category OWASP security test suite.
  - CLI entrypoints: `./run.sh --web [--bind <ip>] [--port <port>]` and `agent-workspace web [--status] [--stop] [--list-ips]`.
- `AGENTS.md` template (Branch Protection): worktrees must be created inside the `worktrees/` directory at the workspace root, created first if missing.

## [1.9.4] — 2026-11-08

### Changed

- `--fresh` now ends a tandem session that is already running for the workspace and starts from a clean state, instead of refusing (1.9.3) or attaching to it (1.9.2 and earlier). `./run.sh --fresh` asks first (skip with `--yes`), then ends the session, clears the coordination directory and discards the saved session. Declining leaves everything untouched (exit 2).

## [1.9.3] — 2026-11-08

### Fixed

- `--fresh` no longer silently attaches to a tandem session that is already running (which showed the old layout and dead panes instead of a fresh state). tandem now exits with code 2 and asks you to quit the running session first.
- `./run.sh --fresh` now detects a running session even when the coordination directory does not exist yet, and compares workspace paths by their real path so symlinked or `/private` path forms are recognised.

## [1.9.2] — 2026-11-08

### Fixed

- `./run.sh --fresh` now starts tandem on a fully fresh state: besides clearing the coordination directory, tandem deletes the saved session (`.agent-workspace/tandem-session.json`), so a later plain `./run.sh` no longer offers to resume the discarded session.

## [1.9.1] — 2026-11-08

### Fixed

- `run.sh --fresh --check` no longer creates the coordination directory when it is missing; `--check` now makes no changes, as it reports.

## [1.9.0] — 2026-11-08

### Responsive UI, Sidebar & Multi-Agent Grid (Phase p-006)

- **Dedicated Agent Sidebar (`tandem sidebar`):** Replaces the previous rigid 2-column layout with a left sidebar displaying running agents categorized by role (Planners, Implementers), active conversation status badges (`▶` focused, `●` running, `○` stashed, `✕` exited), question badges, and quick actions (`+ Add agent`, `? Help`).
- **Multi-Agent Grid View in Main Window:** Select and tile multiple agents simultaneously in the main area.
  - Press `Enter` on a sidebar row to show the agent alone.
  - Press `Space` or `Shift+Click` / `Opt+Click` to toggle agents in and out of the multi-agent grid.
  - Overflow scrollbar (`gridbar`): automatically displays a vertical scrollbar when selected agents exceed visible grid cells; page with `Opt+PgUp` / `Opt+PgDn` or mouse wheel.
- **Responsive Terminal Breakpoints:** Layouts adapt dynamically to terminal geometry:
  - **Wide (≥120 cols):** Full sidebar with brand line, role sections, and multi-column grid.
  - **Medium (80–119 cols):** Compact 14-col sidebar with glyphs and 4-character truncated agent names.
  - **Narrow (<80 cols) / Short (<20 rows):** Sidebar auto-hides; grid collapses to single-pane view.
- **Double-Click Border Equalize:** Double-clicking any inner pane border equalizes sibling split dimensions; double-clicking structural borders resets sidebar width or status height. In resize mode (`Ctrl+Opt+z`), press `e` to equalize via keyboard.
- **Status Window Settings Tab (6th Tab):** Introduces `[6 Settings]` tab (`Alt+,` / `≤` or direct key `6`):
  - Configure grid columns (`Auto`, `1`–`4`), rows per page (`Auto`, `1`–`3`), fill order (`Row first`, `Column first`), and sidebar mode (`Auto`, `Wide`, `Compact`, `Hidden`).
  - Interactive **Reset UI** action with confirmation modal (`[ Reset ] [ Cancel ]`) to restore default layout geometry without interrupting running agents.
  - Preferences persist across restarts in `SavedState` schema v3.
- **Clickable Brand & Version Link:** Header displays `tandem 1.9.0 ↗` (compact `tdm 1.9 ↗`) linking to `https://github.com/hydrokat/agent-workspace` via OSC 8 terminal hyperlinks and platform browser spawners (`open` / `xdg-open`).
- **Keymap & Keyboard-Only Navigation:**
  - `Opt+Up` / `Opt+Down`: Navigate previous/next agent in sidebar order (shown alone).
  - `Opt+1` / `Opt+2`: Show last planner / last implementer agent.
  - `Opt+b` (new, macOS `∫`): Focus sidebar (pops up when hidden).
  - `Opt+,` (new, macOS `≤`): Jump directly to Settings tab.
  - `Opt+PgUp` / `Opt+PgDn` (new): Scroll multi-agent grid one row.
  - `Esc`: In sidebar, returns focus immediately to the active agent pane.
- **Python Runtime Removal:** Deprecated Python runtime completely removed. `TANDEM_RUNTIME=python` is no longer accepted (use `auto`, `binary`, or `source`). All dependencies on `uv` or Python in tandem binaries eliminated.
- **`run.sh --fresh` Flag:** Starts tandem fresh by wiping all stale sessions, claims, and queries in `.agent-workspace/coordination/` before launching.
- **Performance Optimizations:**
  - Dirty-only TUI redraw loop eliminates 90% of idle redraws (0.5 draws/sec idle).
  - Batched tmux invocations (`\;`) reduce process spawns by up to 88% on build, close, and refresh.
  - Git mtime caching speeds up snapshot collection by >500x (39ms → 74µs warm).
- **Intended Behavior Change:** Single-click on a pane title border now focuses the pane rather than popping up the agent menu (resolving double-click equalize ambiguity). Agent menus remain accessible via right-click and the sidebar.

### Spec Compile Archiving & Guarded Phase Pruning (Phase p-015)

- **Spec Compile Archiving (`specs.py compile`):** Preserves historical archived phase sections in `specs/compiled/completed.md` when compiling, eliminating compile-wipes-archive data loss and ensuring pruned completed phases remain documented.
- **Guarded Phase Pruning (`specs.py prune`):** Provides a guarded command to clean up on-disk completed phase directories once archived in `completed.md`.
  - Dry run by default with explicit candidate and path summaries.
  - Requires explicit `--phases <names...>` and `--apply` flags to execute deletion.
  - Fail-closed safety guards: blocks if the git working tree is dirty, if any target phase is missing or incomplete in `completed.md`, if active agent coordination claims exist (`coord.py`), if active `in-progress.md` entries exist, or if uncompleted specs or active sprints reference the target phase.
- **Sprint Tooling Archived Phase Support:**
  - `sprints.py` (`close`, `status`, `next-work`) treats archived phases as complete with 0 remaining tasks, allowing sprint close and tracking without on-disk phase directories.
  - Missing or unreadable phases that are neither on disk nor archived block `sprints.py close` with an `unreadable_phases` error.
  - Sprint markdown rendering rewrites `Spec Link` to `../../specs/compiled/completed.md` for pruned phases.
  - `sprints.py lint` flags broken spec links pointing to phases that are neither on disk nor archived (`broken-spec-link`).
- **tandem Archived Phase Visibility:** Parses `specs/compiled/completed.md` alongside on-disk specs (with on-disk specs taking precedence on collision) and displays `(archived)` markers on phase rows in the Sprint tab and text summary.
- **`pm-sprint-implement` Step 4 Integration:** Automated compilation (`specs.py compile all`) followed by dry-run pruning (`specs.py prune --phases ...`) and a single interactive confirmation prompt (defaulting to keeping phases) before applying prune.

## [1.7.0] — 2026-11-02

### Sprint & Backlog Tooling (Phase p-016)

- **Backlog Scanner (`sprints.py backlog`):** Scans all incomplete specs and tasks outside the active sprint, classifying backlog items into unscheduled, outside-subset, and deferred (`Won't Have`) sources with active claim and dependency tracking. Supports `--scope specs|tasks|all`.
- **Sprint Task Subsets (`add-phase --tasks`):** Allows sprints to commit individual tasks within a phase rather than the entire phase.
  - Automatically resolves in-phase dependencies with `--with-deps`.
  - Flags `delivery_excluded: true` when the delivery task is not part of the subset.
  - Renders a 10th `Tasks` column in `sprint.md` only when subsets are present, preserving byte-identical formatting for sprints without subsets.
  - Subsets are fully respected by `status`, `next-work`, `close` (carry-over lists only subset tasks), and `lint` (flags unknown tasks in subsets).
  - Preserves custom hand-written markdown sections (such as `Business Objectives & Context`) during sprint file rewrites.
- **`/pm-backlogs` Skill:** Interactive AI skill to scan unscheduled work, inspect sprint capacity, select phases or task subsets, and either fold items into an open sprint or hand off to `/pm-new-sprint`.
- **Sprint Commands Catalog:** `/pm-commands` and `sprints.py commands` updated to include `/pm-backlogs` (expanding the PM command suite from nine to ten commands).

## [1.6.0] — 2026-11-02

### CLI Package & tandem

- **Five-tab Status window (Sprint s-004):** the status window expands from two tabs (Status, Queries) to five (Status, Sprint, Spec, Task, Queries). Navigate with `Tab` / `Shift+Tab`, `1`..`5`, mouse click, and the existing `Alt+s` and `Alt+q`. Content is scrollable with `↑↓`, `PgUp`/`PgDn`, `Home`/`End` and the mouse wheel.
  - **Sprint tab:** full ongoing sprint view with capacity against committed days, progress bar, days left, and phase progress rows sorted in MoSCoW order with missing-phase detection.
  - **Spec tab:** ongoing spec(s) with branch and merge target strategy, phase progress bar, task list ordered by task id with `▶` marking In Progress tasks, and next-up labelling.
  - **Task tab:** detailed ongoing task view with objective checklist progress (`objectives X / Y` with bar), owning session and pane, heartbeat age, branch, worktree, claimed paths, and next step from `in-progress.md`. `Alt+g` selects the owning agent's tmux pane. Bottom summary displays counts of In Review and Blocked tasks across ongoing specs.
- **tandem is now a native Rust binary (sprints s-001 to s-003):** the Python tandem is removed. The Rust port (ratatui + crossterm) keeps every feature and the on-disk formats, so saved sessions, coordination files, update notices and tmux sockets carry over, and running 1.5.0 sessions upgrade through Exit → Update.
- **Static Linux binaries:** `linux-x86_64` and `linux-arm64` are built for musl, which removes the glibc >= 2.31 requirement. macOS binaries target macOS 13+. Release asset names, archive layout and `SHA256SUMS` are unchanged.
- **Build on your machine when no binary is usable, with your consent (`run.sh`):** if the verified binary is unavailable (offline, checksum mismatch, blocked, or no prebuilt binary for your platform), `run.sh` asks whether to build tandem here with `cargo build --release --locked`, says why and where, and compiles only after a yes. Declining exits 2; non-interactive runs without `--yes` exit 6; an earlier healthy build of the same version is reused without asking; `TANDEM_RUNTIME=source` counts as consent. cargo is offered through rustup with the usual ask/describe/execute prompt. uv and Python are no longer needed, and `TANDEM_MIN_CARGO` replaces `TANDEM_MIN_PYTHON` and `TANDEM_MIN_UV`.
- **`TANDEM_RUNTIME=auto|binary|source`:** `python` still works as a deprecated alias of `source` and prints a notice.
- **Installer ships the crate:** `init` and `update` install `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` and `src/**/*.rs` under `.agent-workspace/tandem/`, and remove the legacy Python files (a `.bak` is kept for any you edited).
- **Release build and CI:** `tandem/packaging/build.sh` builds the five targets with cargo; CI runs fmt, clippy and tests for the crate, runs the skill-script pytest suites from `test/skills/`, and the release workflow verifies the tag against `package.json` and `Cargo.toml`.
- **`run.sh --check`:** a missing cargo is only a warning while a binary download is still possible.
- **Fix:** the Status tab showed claims and `in-progress.md` entries on one row.
- **`test-failures` skill:** `run_tests.py` runs any test command and prints only what failed (cargo, pytest, node:test, jest, vitest, go, phpunit, TAP and a generic fallback). Passing tests are never printed, the exit code is passed through, a non-zero exit with nothing recognised always prints `ERROR` plus the output tail, and the full log is kept (owner-only, newest 20) under `.agent-workspace/test-runs/`. `AGENTS.md`, `WORKFLOW.md` and the `code-cleanup`, `code-review-remediation`, `pull-request`, `spec-implement` and `pm-sprint-implement` skills now route test runs through it, and the installer gitignores `test-runs/`.
- **Active sprint in the Status window:** tandem shows the open or locked sprint with progress, days left, remaining Must Have tasks, a locked marker and an overload warning, in a headline, a Sprint section and a short summary-line token.
- **Fix:** `sprints.py list` and `show` double-counted committed effort (a 5.0-day sprint reported 10.0). The scope table rows are now the single source.
- **Branding:** the product is presented as "tandem (agent-workspace)" in the README, `--help` and the package description. The command and the package name stay `agent-workspace`, and `./run.sh` starts the tandem runtime.
- **Docs:** README screenshots are regenerated from the Rust binary with plain `python3` (no uv) and no longer show a real project name.

## [1.5.0] — 2026-11-01

### CLI Package & tandem

- **Compiled Binary Runtime via PyInstaller onedir:** Shipped standalone, compiled binary distribution of tandem across five platforms (`linux-x86_64`, `linux-arm64`, `darwin-arm64`, `darwin-x86_64`, `windows-x86_64`) delivering ~75ms warm launches with zero external Python runtime requirements.
- **Verified Download and Atomic Installation (`run.sh`):** Added automatic release archive downloading from GitHub Releases, cryptographic `SHA256SUMS` verification, atomic extraction to `${XDG_STATE_HOME:-~/.local/state}/tandem/bin/<version>/`, symlinked `current` management, and automatic pruning of obsolete binary versions.
- **Seamless Python and uv Fallback (`run.sh`):** Gracefully falls back to Python execution via `uv run` if precompiled binaries are unavailable, checksum verification fails, or execution fails smoke tests. `uv` is only required when using the Python runtime fallback or developing from source.
- **Runtime Configuration and Non-Interactive Fetch (`run.sh`):** Added `TANDEM_RUNTIME` (`auto|binary|python`), `TANDEM_RELEASE_BASE` override, and `./run.sh --fetch-runtime` for pre-fetching and verifying the binary runtime without launching tmux.
- **Frozen-Aware Self-Execution (`tandem/src/tandem/selfexec.py`):** Added `is_frozen()`, `self_argv()`, and `self_command()` to dynamically resolve entry point commands, ensuring child processes, statusline quota feeds, status panes, and reload handlers launch directly from the frozen binary executable.
- **Portable Cross-Platform File Locking (`tandem/src/tandem/coordination/filelock.py`):** Replaced POSIX-only `fcntl` in coordination storage with portable file locking supporting Windows `msvcrt.locking` alongside POSIX `fcntl`.
- **Windows Platform Support via MSYS2 / Git Bash (`run.sh`):** Added support for Windows shells (`MINGW*|MSYS*|CYGWIN*`) with MSYS2 `pacman` dependency resolution (`tmux`), `.zip` archive extraction, `tandem.exe` execution, and WSL Linux binary path compatibility.
- **In-App Updater Binary Refresh (`tandem/src/tandem/updater.py`):** In frozen mode, F10 / in-app updates invoke `./run.sh --fetch-runtime`, validate the downloaded binary path, set `TANDEM_SELF`, skip unnecessary `uv sync` calls, and reload panes seamlessly.
- **CI Build Matrix and Automated Release Workflows:** Added reusable GitHub Actions binary build workflow (`build-binary.yml`), CI matrix smoke testing across all 5 operating systems and architectures, and automated tag-triggered release workflow (`release.yml`) generating verified `SHA256SUMS`.

## [1.4.0] — 2026-11-01

### CLI Package

- **BA and PM Sprint Management Skills (`/pm-*`):** Added nine first-class sprint planning and governance skills:
  - `/pm-new-sprint`: Scaffolds a complete 1-week sprint deliverable directory (`sprints/s-###-<slug>/`) with dual RICE (`Reach`, `Impact`, `Confidence`, `Effort`) and MoSCoW prioritization, capacity analysis (`sprints.py discover`), `sprint.md`, and three self-contained stakeholder documents (BRD, FRD, and FSD) rendered in semantic HTML.
  - `/pm-sprint-explain`: Provides clear, non-technical explanations of sprint value, business goals, scope, and MoSCoW deliverables.
  - `/pm-sprint-lock`: Locks active sprint scope to enforce commitment discipline; prevents ad-hoc scope creep.
  - `/pm-sprint-unlock`: Unlocks a sprint with mandatory user confirmation and rationale logging.
  - `/pm-sprint-close`: Formally closes a completed sprint, evaluates deliverables, and optionally carries incomplete work over to the product backlog.
  - `/pm-sprint-implement`: Coordinates autonomous multi-agent sprint execution across phases in MoSCoW priority order without collisions using atomic `coord.py claim` locking, worktree isolation, and single-writer plan safety.
  - `/pm-sprint-status`: Real-time sprint progress dashboard tracking live agent claims, completed deliverables, remaining tasks, and sequential vs parallel-wave ETAs.
  - `/pm-sprint-list`: Lists all historical, active, and planned sprints with capacity and status.
  - `/pm-commands`: Catalogs all available PM and sprint commands with contextual availability.
- **Deterministic Python Sprints Engine (`sprints.py`):** Shipped stdlib-only, zero-`hashlib` CLI engine (`templates/skills/pm-new-sprint/scripts/sprints.py`) powering all sprint lifecycle operations, RICE/MoSCoW calculations, collision-free work selection (`next-work`), and deliverable linting.
- **`project-manager` Specialist Agent:** Added the canonical 13th specialist agent role (`templates/agents/project-manager/AGENT.md`) with provider model mappings in `src/data/models.json` (`claude`: `claude-sonnet-4-6`, `antigravity`: `gemini-2.5-pro`, `codex`: `gpt-5.4`). Updated `business-analyst` and `tech-lead-orchestrator` with realistic, non-optimistic sprint routing.
- **First-Class Workspace Sprints Directory (`sprints/`):** Workspace initialization and updates now scaffold `sprints/` with `sprints/README.md`. Sprints are protected from workspace cleanup in `scan_workspace.py`.
- **Sprint-Aware Spec Workflows:**
  - `/spec-planner`: Supports `/spec-planning` alias, evaluates 1-week AI capacity (`> 5.0` days or `> 12` tasks triggers splitting into `/pm-new-sprint`), and integrates spec phases into active sprints via `sprints.py add-phase` (with locked sprint hotfix protection).
  - `/spec-implement`: Default no-argument invocation queries `sprints.py next-work` to automatically claim and implement the highest-priority pending task in the active sprint not currently in development, falling back to `specs.py resolve` when no active sprint exists.
- **Strict Project Boundary & Scope Isolation Guideline (`templates/AGENTS.md`, `templates/WORKFLOW.md`, `templates/knowledgebase/`, skills, and agents):** Enforced that an agent workspace belongs strictly to a specific project. Agents must not cross project boundaries into parent (`..`) or sibling directories to search for, modify, commit to, or create pull requests for unlinked projects unless explicitly linked under `codebase-symlinks/`. Added Principle 9 ("Project Scope & Boundary Isolation") to `templates/AGENTS.md`, reinforced scope checks in `pull-request` and `code-review-remediation`, and added boundary mandates across specialist agent roles.

## [1.3.1] — 2026-10-31

### tandem

- **Fixed agent tab switching:** Clicking a column title no longer fails with `click-tab ... returned 2`. tmux reports no click column on a pane border, so clicking a column title now opens a menu of that column's agents (the visible one is marked `▶`, plus **New agent**) and switches to the one you pick. Keyboard tab switching, drag-to-resize, and the other mouse actions are unchanged.

## [1.3.0] — 2026-10-29

### CLI Package

- **Auto-update on launch (`run.sh`):** `run.sh` checks for a newer release before doing anything else. When one is found it applies the update (`npx --yes <spec> update --yes --no-link --no-update-clis --no-commit`), prints the old → new version and a "What's new" block from the changelog, writes `.agent-workspace/update-notice.env`, then re-execs the updated `run.sh`. Offline, timeout, missing `npx`, or a failed update never block launch; `--check` reports without applying. Pass `--no-update` for a single-launch opt-out; set `TANDEM_AUTO_UPDATE=0` to disable permanently. `TANDEM_UPDATE_SPEC=owner/repo[#ref]` selects an alternate source.
- **Python selection and per-workspace virtualenv isolation (`run.sh`, `tandem/src/tandem/updater.py`):** `run.sh` automatically probes and selects a healthy Python interpreter across `PATH` and standard system paths (`/opt/homebrew/bin/python3`, `/usr/local/bin/python3`, `/usr/bin/python3`) that has a functional `hashlib` with `blake2b`, `blake2s`, and `sha256`, preventing noisy tracebacks from pyenv/OpenSSL builds on startup. It isolates the tandem editable virtualenv per workspace (`~/.local/state/tandem/venv-<workspace>`) so workspaces do not clobber each other's environments, and automatically removes and rebuilds broken virtualenvs. In-app update (`updater.py`) synchronizes directly into the active virtualenv.
- **Zero-`hashlib` coordination script (`coord.py`):** Removed `import secrets` and switched token generation to `os.urandom(4).hex()`, ensuring `coord.py` and all skill scripts start cleanly without touching Python's `hashlib` or triggering OpenSSL warnings.
- **Universal stale skills and agents cleanup:** `update` and `sync` prune deleted templates across all providers (`.agents/skills`, `.claude/skills`, and legacy `.gemini/skills`). Files removed from a template skill are cleaned up within existing skill directories (preserving `.bak` files). Stale agent definitions removed from templates are pruned from `.agents/agents` and provider directories (`.claude/agents`, etc.). Removed files and directories are pruned from `manifest.managedFiles`.
- **`doctor` stale-skill and stale-agent checks:** `doctor` reports stale skills and agents in `.agents/skills` and provider directories, and flags any existing `.gemini/skills` directory as an error.
- **Tool and dependency minimums raised (`min-versions.env`):** tmux minimum raised to 3.4 (required for `range=user` mouse bindings); `textual`, `pytest`, and `mypy` floors raised to current stable releases. Package and tandem versions unified at `1.3.0`.

### tandem

- **What's new notice after an update (`notice.py`, `status/app.py`):** After a launch-time or in-app update, tandem reads `.agent-workspace/update-notice.env` and shows a "What's new in tandem X.Y.Z" popup on the next attach plus a dismissible banner in the Status window. Clicking the banner text opens the popup; `[×]` dismisses it. Both update paths write the same notice so the experience is identical.
- **In-session update check (`update_check.py`, `status/app.py`):** The Status window checks every 4 hours (`TANDEM_UPDATE_INTERVAL`, minimum 600 s; opt out with `TANDEM_UPDATE_CHECK=0`) in a background thread. When a newer release is found, a non-blocking offer banner (`[Update now] [Later] [Skip this version]`) appears plus a single tmux message. Nothing applies without a click or `Alt+u` / `Opt+u`. A failed check still stamps the last-check time. Check state lives in `.agent-workspace/update-check.env`.
- **Clickable status-bar buttons (`tmux/keys.py`, `tmux/layout.py`):** Every hint in the bottom status bar is a clickable button (`range=user` in tmux's status-format; ≤ 15-byte action names). Clicking a hint is equivalent to pressing its keyboard shortcut.
- **Right-click pane menu (`tmux/keys.py`):** Right-clicking any pane opens a tandem context menu (focus, restart if exited, close, new agent, status, queries, resize, help), replacing tmux's default right-click menus.
- **Clickable agent tabs (`tmux/tabs.py`):** Clicking an agent's tab in a column title switches to that agent; clicking "No planners yet…" opens the add-agent wizard. Drag-to-resize on the border is unchanged.
- **Clickable footers and buttons (`status/app.py`, `queries_tab.py`, `wizard/app.py`):** Status window and launch wizard use a Textual `Footer` with OS-aware `Opt`/`Alt` labels. The Queries tab has compact `Send`, `Withdraw`, `Go to agent`, and `Cancel` buttons; numbered answer options are clickable and fill the answer box.
- **OS-aware modifier display and native macOS Option bindings (`tmux/keys.py`, `status/app.py`, `wizard/app.py`):** Tandem renders shortcuts using `Opt` on macOS (`darwin`) and `Alt` on Linux across the status bar hint, Help window, placeholder panes, Status window, Queries tab, and Launch wizard. `parse_shortcut()` accepts `Opt`, `Option`, `⌥`, `⌃`, and `⇧` so macOS configurations in `TANDEM_KEYS` parse naturally. On macOS terminals where "Use Option as Meta" is disabled, tandem binds native macOS Option characters (`˙`, `ß`, `œ`, `¡`, `™`, `©`, `®`, `∑`, `ƒ`, `å`, `∂`) across tmux and Textual.
- **Tandem shortcut and shell quoting fixes:**
  - Fall back to `display-message -p "#{pane_id}"` for `Ctrl+Opt+r` / `Ctrl+Alt+r` (`restart`) when running inside tmux `run-shell` where `TMUX_PANE` is empty, and unset `TMUX_PANE` in tmux configuration to avoid leaking outer tmux session pane IDs.
  - Wrap `run-shell -b` and `display-popup` commands in double quotes so workspace and Python paths containing spaces are cleanly quoted without bash syntax errors.
  - Fixed focus switching in `StatusApp`: `Opt+q`/`Alt+q` focuses `#q-list` immediately, and `Opt+s`/`Alt+s` returns to the Status tab and focuses `#sessions`.
  - Added `?` and `Opt+h`/`Alt+h` help popup support in `WizardApp`.
  - Cleaned up duplicate headers and documented all window, wizard, resize, and customization shortcuts in the expanded Help popup (`Opt+h`/`Alt+h`).
- **Modifier key requirements and multi-modifier chords:** All tandem keyboard shortcuts now require at least one modifier key (`Ctrl`, `Alt`, `Shift`) with support for multi-modifier combinations (`Ctrl+Alt+<key>`). Bare function keys (`F1`–`F12`) are replaced with `Alt+<key>` and `Ctrl+Alt+<key>` shortcuts (e.g. `Alt+h` for help, `Ctrl+Alt+n` for add-agent, `Alt+s` for status window, `Alt+q` for queries tab, `Ctrl+Alt+w` for status window focus, `Ctrl+Alt+x` for quit menu, `Ctrl+Alt+r` for reset layout, `Ctrl+Alt+z` for reflow).
- Enabled `set-option -g extended-keys on` in tmux layout to ensure terminal pass-through of multi-modifier combinations.
- Updated Textual app shortcut keys and action bindings across `StatusApp`, `QueriesTab`, and `WizardApp`.
- Updated SVG screenshots and documentation across the README and tandem README.

## [1.2.0] — 2026-10-21

### CLI Package

- `update` now offers to update the AI CLIs in your workspace (`claude`, `agy`, and `codex` when it is a configured provider; `claude` and `agy` are always checked because tandem launches them). Only installed CLIs are considered; nothing is installed and `sudo` is never used. Each CLI is updated with its own documented command (`claude update`, `agy update`, `npm install -g @openai/codex@latest` or `brew upgrade --cask codex`); a command that would need `sudo` or a piped install script is shown for you to run instead. One question, default No: `--update-clis` or `--yes` applies, `--no-update-clis` skips, `--dry-run` only lists, and with no terminal it prints how to apply. `DISABLE_UPDATES=1` is respected for claude. A failed CLI update is reported and never fails `update`; a CLI below tandem's minimum version gets a warning. `--json` adds an `aiClis` record. `AGENT_WORKSPACE_INTERACTIVE=1` reads the answer from piped input.

### tandem

- After an update, tandem lists the agents still running an older CLI version and offers to restart them with their conversations resumed. Agents with no conversation to reopen, and agents holding a fresh claim, are not selected by default; without a terminal tandem only lists them. The update (`F10` → Update) now also updates the installed AI CLIs. Each pane records the CLI version it started with (`@tandem_cli_version`).

## [1.1.0] — 2026-10-21

### CI

- Added a GitHub Actions workflow: `npm test` on Node 20, and `mypy` plus `pytest` for tandem on Python (with tmux installed), for every pull request and push to `trunk`.

### tandem

- **Resume conversations (AI state):** saved sessions now carry each agent's conversation ID, so resuming reopens the same chats. Claude agents start with `--session-id <uuid>` and resume with `--resume <uuid>`. The ID follows `/clear` and `/resume` through the `session_id` Claude Code passes to the statusline feed. A session with no transcript yet starts fresh under the same ID. `agy` agents write their log to a per-agent `--log-file`; tandem takes the latest conversation ID from it and resumes with `--conversation <id>`. tandem never reads a conversation's contents.
- **Crash recovery:** the session is autosaved on start, on add/close agent, and every 15 s from the status window. If the last save was an autosave, the launch prompt says tandem did not exit cleanly and still offers resume or a blank start (new conversations).
- `F11` (restart an exited agent) reopens its conversation instead of starting a new one.
- `F10` → *Kill session without saving* is now *Quit and discard saved state*: it deletes `tandem-session.json`, so the next launch starts fresh.
- `tandem-session.json` is now version 2 (adds `conversation` per agent and `clean`). Version 1 files still load.

### CLI Package

- Fixed: `update` replaced knowledgebase notes you had edited (for example `context-history/key-decisions.md`, `best-practices/lessons-learned.md`, `guidelines/README.md`) with the shipped template, leaving only a `.bak`. It now only adds notes that are missing and leaves existing ones alone (`↷ … yours; not overwritten`). The guideline documents in `knowledgebase/guidelines/` are still refreshed, with a `.bak` of local edits.

### Base Skills

- Added four commands, each read-only except `/code-cleanup`:
  - `/spec-explain [phase]` explains a phase from its specs: what it fixes, what it develops, why, where, and where it stands.
  - `/explain <module or feature> [--non-technical]` explains how part of a codebase works, with `file:line` references and a diagram, or in plain language. Code is found with the new `locate.py`, which searches the repo and the linked codebases and skips secrets, binaries, and vendored files.
  - `/feasibility <feature>` decides whether something can be built here and how: verdict, effort, options with a recommendation, risks, and unknowns. `locate.py stack` reports the languages, frameworks, and test runners it relies on. Third-party terms and ban risk count as hard blockers.
  - `/code-cleanup [paths] [--diff <base>]` lists unnecessary comments (commented-out code, restating or narrating comments, dividers, empty comments, TODOs with no owner), asks which to delete, then removes only the approved ones. Documentation-generator comments, directives, and license headers are never listed. Deletion refuses files that changed since the scan and runs the tests afterwards.
- Script-first skills: repetitive steps now run as stdlib Python scripts with JSON output, with the manual steps kept as a fallback. `spec-planner/scripts/specs.py` reads and writes specs (`list`, `show`, `resolve`, `new-phase`, `new-task`, `lint`, `set-status`, `normalize`, `compile`, `waves`). `workspace-cleanup/scripts/scan_workspace.py` produces the candidate list and deletes only approved, unchanged, unprotected paths.
- Template-driven skills: the planner's phase, task, and delivery templates, the spec-compile output, the pull request description, the knowledgebase entries, and the new commands' chat layouts moved into each skill's `assets/`. Script-filled fields use `{{field}}`; the agent fills the `[...]` placeholders, and `specs.py lint` fails while any is left.
- `spec-implement` plans parallel waves with `specs.py waves` (dependencies, overlapping Affected Paths, shared hot files, gates, unknown footprints) and runs each wave in parallel through the CLI's own subagents with one worktree per task and ordered, tested merges, or sequentially when subagents are unavailable. Status changes go through `specs.py set-status`, which keeps `t-###.md` and `impl.md` in sync and refuses `Done` until objectives, tests, and security are checked.
- The skill scripts (`specs.py`, `locate.py`, `comments.py`, `scan_workspace.py`, and the existing `coord.py`) now start on Python 3.9, such as macOS's system `python3`; before, they failed with a `TypeError` on startup.
- `spec-implement` and the delivery task now run `/code-cleanup --diff <merge-target>` instead of an unguided comment cleanup pass. `spec-planner` adds a generated `## Parallel Waves` section to `impl.md`.

### Base Files

- Added best-practice notes: deterministic skill scripts, parallel spec execution, and comment classification.

## [2026-10-23]

### Docs

- README: screenshots of tandem (overview, Status and Queries tabs, help) rendered from a fictional demo project; `docs/screenshots/` holds the generator.

### tandem

- Fixed: the status window's border title was tmux's default pane title (the machine's hostname). It now reads `STATUS`.
- Fixed: agent rows in the status window repeated the CLI (`agy·agy·gemini…`).
- Singular counts ("1 agent", "1 worktree", "1 open query").

## [2026-10-22]

### tandem

- Fixed: the help popup (and every other tandem window) began with `ERROR:root:code for hash blake2b was not found` and a traceback on Pythons built against a limited OpenSSL. tandem no longer imports `hashlib` (a test enforces it). The per-workspace tmux socket name is now derived differently, so a session started with the previous build is not reused; end it with `tmux -L <socket> kill-server` or just detach.

## [2026-10-21]

### tandem

- Fixed: starting tandem in a second project attached to the first project's session. Every workspace now gets its own tmux server (`tandem-<hash of the workspace path>`), so projects run side by side. The status and placeholder windows are pinned to their workspace.
- A session started by an older version still lives on the shared `tandem` socket and is not reused; tandem prints a note with the command to end it (`tmux -L tandem kill-server`).

## [2026-10-20]

### CLI Package

- `init` asks whether to create a blank local git repo when the folder isn't one (`--git` / `--no-git` skip the question). It never nests a repo inside another.
- `update` offers to commit only the files the update changed (`--commit` / `--no-commit`); other uncommitted work and `.bak` files are left alone. `--yes` alone never commits.
- New `.agent-workspace/.gitignore` keeps `tandem-session.json`, `coordination/` and backups out of git.
- spec-planner / spec-implement: when the agent workspace is itself a git repo, the delivery task also commits (and, with a remote, PRs and merges) the workspace's own changes.

## [2026-10-19]

### tandem

- Quota line under the window (second tmux status row). Claude: fed by Claude Code's own documented statusline data (`rate_limits` 5-hour and 7-day), via `--settings`, chaining to your existing statusline. Antigravity and anything else: `quota not available`. No pane reading, no token use, no usage endpoints.

## [2026-10-18]

### tandem

- **Save and resume:** `F10` → *Save state and exit* writes `.agent-workspace/tandem-session.json` (owner-only JSON: agents' CLI, role, model, tab number, folder, visible tabs, pane proportions) and ends the session. The next launch asks to resume or start blank; `--resume` / `--fresh` skip the question. Conversations are not restored (each CLI has its own resume). Missing CLIs are skipped and deleted folders fall back to the workspace.
- **Update without quitting:** `F10` → *Update tandem and workspace* (or `tandem update [--yes]`) saves state, runs `npx --yes hydrokat/agent-workspace update --yes --no-link`, syncs tandem's Python environment, and restarts only tandem's own windows and key bindings. Agents keep running. A failed step restarts nothing. `TANDEM_UPDATE_SPEC=owner/repo[#ref]` selects another source.
- The `F10` menu now offers save and exit, detach, update, and kill (no save).

## [2026-10-17]

### tandem

- Status window: new **Repositories** section (expanded by default) lists the workspace and every codebase in `codebase-symlinks/`, one header per repo with each branch below it: `* branch` for the main checkout, `branch → ../worktree` for a branch active in a linked worktree, then idle branches (capped at five). Rows shorten to the window width and re-render on resize. Replaces the collapsed Codebases/Worktrees/Branches sections, which only described the workspace repo.
- Fixed: branch names containing `/` were truncated in worktree listings; `codebase-map.md` inside `codebase-symlinks/` was shown as a missing codebase.
- Keyboard resize: `F12` enters resize mode (arrows resize the focused pane, `=` resets, `Enter`/`Esc` leaves); mouse border-drag still works.
- Responsive: the status window is clamped to 40% of a short terminal on resize; new `tandem reset-layout`.

## [2026-10-16]

### CLI Package

- Added `run.sh`: checks `git`, `tmux`, `uv`, `claude`, and `agy`, asks before every install or update, enforces the minimum versions in `tandem/min-versions.env`, then launches tandem. Supports `--check`, `--yes`, `--no`.
- Added **tandem** (`tandem/`, Python + uv): launches `claude` / `agy` side by side in tmux as planners (left) and implementers (right), with a Textual status window (Status and Queries tabs), per-column agent tabs, a launch wizard, and an F-key keymap. It only spawns the official CLIs; it never sends keys to or reads from their panes.
- `package.json` `files` now ships `run.sh` and the tandem sources. `init` and `update` now install `run.sh` (workspace root, executable) and the tandem project (`.agent-workspace/tandem/`), so `./run.sh` works in any workspace. A modified `run.sh` is backed up to `run.sh.bak`. They still do not require Python; only `run.sh` does.
- `run.sh` prefers `.agent-workspace/tandem/` and falls back to a sibling `tandem/` (package checkout).

### Base Skills

- Added `agent-coordination` (with stdlib `scripts/coord.py`): session registry, atomic task claims, heartbeats, and non-blocking agent questions stored under `.agent-workspace/coordination/`.
- Enhanced `spec-planner`: new "Check Active & Planned Work" step; task template gains `## Affected Paths` and `## Depends On`.
- Enhanced `spec-implement`: claims a task before working, uses a worktree when another implementer is active, heartbeats and checks answers at milestones, blocks only the affected objective, and releases the claim afterwards. Both skills fall back to `in-progress.md` when coordination is unavailable.

### Base Files

- `AGENTS.md` §8 gains the multi-agent coordination principle and the session-start `whoami` rule.
- `specs/in-progress.md` entries gain optional Session and Claim fields.
- Added best-practice notes: ToS-safe orchestration, non-blocking agent questions, and testing bash with a stubbed PATH.

## [2026-10-10]

### Base Skills

- Enhanced `code-review-remediation` into a full PR loop: pull open PRs/MRs (all relevant repositories unless one is named), review, comment, remediate, and repeat until all clear. It now bundles the code review rubric (`references/review-criteria.md`), runs CI locally first and posts evidence when remote CI fails but local passes, produces a merge report, asks before merging, and replies only `Merged` after a successful merge.

## [2026-10-09]

### Base Skills

- Enhanced `specs-planner` to create new phases as `p-###-[name-of-repo]`, use `p-###-multi` for multi-repo phases, create task files as `t-###.md`, and record involved repositories in `impl.md`.
- Updated `spec-implement` and `spec-compile` to read the new `p-###-*` phase directories and `t-###.md` task files while preserving read-only support for existing legacy specs.

### Base Files

- Updated workspace, specs, progress tracking, compiled-output, and package documentation to describe the new repo-scoped phase and task naming conventions.

## [2026-09-22]

### Base Skills

- Enhanced `spec-implement` to use the `caveman` skill whenever possible during spec execution and to document exceptions when terse mode is unavailable or inappropriate.
- Added strict `spec-implement` code-comment discipline: source comments are for durable documentation only, with implementation reasoning kept in task files, plans, commits, or knowledgebase entries.

### Base Files

- Updated package documentation to describe spec implementation's caveman-mode execution and code-comment cleanup expectations.

## [2026-09-02]

### Base Skills

- Enhanced `specs-planner` to require low-fidelity UI mockups for frontend/UI phases and tasks, including responsive variants, important states, interaction notes, and accessibility notes.

### Base Files

- Updated specs documentation to remind agents to include UI mockups before frontend/UI implementation starts.

## [2026-08-16]

### Base Skills

- Enhanced `specs-planner` to prompt for a working branch and merge target before planning, record the selected branch naming pattern for future phases, and always include a final delivery task covering commit, PR creation, code review/remediation loops, pipeline fix loops, and merge.

## [2026-07-16]

### Base Files

- Enhanced `specs/in-progress.md` tracking to be multi-agent aware: agents must explicitly record their role, ID, and working branch/worktree to prevent collisions when running concurrently.
- Updated `AGENTS.md` Progress Tracking rules and `specs/in-progress.md` template to enforce explicitly declaring the agent context.

## [2026-07-03]

### Base Files

- Added a Branch Protection operating principle to `AGENTS.md`: contributors must never commit or make changes directly on `main`, `master`, or `trunk` unless the user explicitly instructs it, and must use a worktree or a new branch before implementing.
- Added a Concurrent Agent Awareness operating principle to `AGENTS.md`: contributors must not assume exclusive access to the codebase — check for other agents' in-progress work via `git status`, task files, and branches/worktrees before starting, and coordinate instead of overwriting.
- Added a Progress Tracking rule to `AGENTS.md`'s Documentation Sync section and a new `specs/in-progress.md` starter file, scaffolded by `init`: agents must list every active task or spec (labeled `adhoc` if it has no spec) with its ongoing status and next step, and remove entries as soon as the task is complete.

### Base Skills

- Updated `spec-implement` to create or switch to a feature branch before implementing (never directly on `main`, `master`, or `trunk`), reusing an existing non-protected branch when already checked out on one.
- Added `workspace-cleanup` skill: scans the workspace for files and directories that may not belong (OS/editor cruft, stale `.bak` backups, orphaned generated provider output, empty directories, stale `.tmp/` scratch files, and other unrecognized files), lists every candidate with a reason, and asks the user which ones to delete before removing anything. Trigger with `/workspace-cleanup`.

## [2026-07-02]

### Base Skills

- Added `code-review` skill: production-grade PR/diff review covering correctness, business flow, architecture, security, performance, database safety, API contracts, tests, deployment risk, and blast radius, with a structured findings-first output and an approval/changes-requested verdict.
- Added `code-review-remediation` skill: takes a pull request from reviewer feedback to a validated remediation commit — gathers unresolved review threads, validates reviewer intent before changing code, implements scoped fixes, reconciles with the base branch, and reports outcomes.
- Added `pull-request` skill: turns completed implementation work into a PR — branch protection checks, atomic commits, validation, a structured PR description template, and a final review checklist.

### Base Files

- Added `.tmp/` as a scaffolded workspace directory for agent working files. It is created by `init`, safe to delete at any time, and documented in `AGENTS.md`'s Core Directory Map.

## [2026-06-04]

### CLI Package

- Introduced `agent-workspace` CLI (`npx hydrokat/agent-workspace`).
- Added `init` command: scaffolds directory structure, installs agents/skills/guidelines from bundled templates, generates provider outputs, optionally links sibling codebases, runs `doctor`, and writes `.agent-workspace/manifest.json`.
- Added `update` command: refreshes managed library files (with `.bak` backups for local edits), refreshes the `AGENTS.md` managed block, fully regenerates provider outputs, never touches project content (`specs/`, `knowledgebase/business-flows/`, user entries).
- Added `doctor` command: validates required dirs, per-provider agent files, frontmatter (`name`, `description`, `model`), model correctness against `models.json`, compat doc symlinks, and codebase symlink resolution. Exits non-zero on failure.
- Added provider adapters for Claude, Gemini, and Codex with per-adapter agent transforms and model injection.
- Added `src/data/models.json` encoding the agent × provider model map sourced from the `AGENTS.md` recommendations table.
- Added `templates/` as the bundled canonical payload (12 agents, 5 skills, knowledgebase starters).
- Ported `link_codebases.py` to JS (`src/core/link-codebases.js`); the package now requires only Node ≥ 18.
- Reduced `workspace-init` and `workspace-sync` skill files to thin wrappers that invoke the CLI.
- Added 22 smoke tests (`test/`) covering init, update, doctor, CLI flags, backup contract, and no-clobber guarantees.

## [2026-05-05]

### Base Files

- Added an Agent Model Recommendations section to `AGENTS.md` for cross-provider role selection guidance.
- Refreshed the Codex/OpenAI recommendations in `AGENTS.md` to use current, role-appropriate model IDs: `gpt-5.5`, `gpt-5.3-codex`, `gpt-5.4`, and `gpt-5.4-mini` instead of stale `o3`, `GPT-4.1`, and `codex-mini` references.

## [2026-04-24]

### Base Files

- Reframed the workspace around vendor-agnostic base sources of truth using `AGENTS.md`, `.agents/agents/`, and `.agents/skills/`.
- Updated `AGENTS.md` with research-first rules, skill-first execution, compatibility sync policy, and base-file precedence.
- Added `WORKFLOW.md` as the shared execution policy for development and orchestration behavior.
- Added `README.md` with setup, initialization, usage, sync, and contribution guidance for humans and agents.
- Neutralized workspace documentation so it describes a reusable project workspace rather than a Gemini-specific agent environment.
- Updated knowledgebase and specs documentation to align with the vendor-agnostic workspace model.

### Base Skills

- Added `workspace-init` to bootstrap a new workspace with starter directories and files.
- Added `workspace-sync` to regenerate Gemini, Claude, and Codex compatibility outputs from base files.
- Updated `workspace-sync` to sync both agents and skills from the base workspace.
- Hardened `workspace-sync` so it preserves base files and avoids overwriting existing non-generated compatibility documents.
- Renamed `knowledgebase-manager` to `knowledge`.
- Updated `knowledge` so it can be triggered with `/knowledge` and so it reviews and updates `guidelines`, `best-practices`, `business-flows`, and `context-history` as needed.
- Updated `knowledge` to require collaboration between `business-analyst` and `technical-writer` for meaningful knowledgebase maintenance.
- Added `find-skills` skill to find skills using the skills MP website.

### Base Agents

- Added a vendor-agnostic agent catalog under `.agents/agents/`.
- Added role definitions for `codebase_investigator`, `generalist`, `business-analyst`, `code-reviewer`, `frontend-dev`, `qa-engineer`, `security-auditor`, `senior-backend-dev`, `tech-lead-orchestrator`, `technical-writer`, and `terminal-agent`.
- Updated `tech-lead-orchestrator` to require `WORKFLOW.md`, explicit task-to-agent mapping, and mandatory pre-report and post-report outputs.
- Added `api-pentester`

## Changelog Rules

- Record only changes to base files, base skills, and base agents.
- Do not log regenerated `.gemini/` or `.claude/` outputs unless the underlying source behavior changed.
- Prefer concise, high-signal entries that describe what changed and why it matters.
