# AGENTS.md - Project Workspace

This file serves as the foundational guide for contributors working within this workspace. It defines the architectural standards, operating expectations, and directory navigation required for consistent development.

## Workspace Overview

<!-- project:start -->
A reusable project workspace for planning, implementation, and documentation.
<!-- project:end -->

### System Architecture
n/a

### Core Directory Map
- **[`/.agents/agents`](./.agents/agents/)**: **Agent Definitions.** Vendor-agnostic role specifications for delegated work.
- **[`/.agents/skills`](./.agents/skills/)**: **Reusable Skills.** Task-focused instructions that can be shared across agents and contributors.
- **[`/codebase-symlinks`](./codebase-symlinks/)**: **Linked Codebases.** Symlinked sibling repositories for adjacent project context.
- **[`/knowledgebase`](./knowledgebase/)**: **Reference Material.** Contains guidelines, best practices, and historical context.
- **[`/specs`](./specs/)**: **Active Task Tracking.** Implementation plans (`impl.md`), task-specific breakdowns, and `in-progress.md` tracking all work currently underway.
- **[`/sprints`](./sprints/)**: **Sprint Planning & Governance.** Active and historical 2-week sprint directories (`s-###-<slug>/`) with BRD, FRD, FSD, retrospective, and minutes deliverables.
- **[`/.tmp`](./.tmp/)**: **Agent Working Files.** Scratch space for in-progress agent output. Safe to delete at any time.
- **`src/`**: (Optional) Application or library source code.

<!-- managed:start -->
## Operating Principles

### 1. Research-First Approach
Before modifying code, contributors should:
- Consult the knowledgebase (`tandem kb search` / `tandem kb show` in store mode, or `knowledgebase/` in folder mode) for relevant patterns.
- If `codebase-symlinks/` exists, check `tandem kb show knowledgebase/context-history/codebase-map.md` (or `knowledgebase/context-history/codebase-map.md` in folder mode) before traversing sibling repos.
- Review the current phase plan (`tandem spec show <phase>` or `specs/p-###-[repo-or-multi]/impl.md`) to understand the broader context.
- Load `WORKFLOW.md` for debugging and development tasks.
- Review existing tests to prevent regressions.

### 2. Skill-First Execution
Before executing a task, contributors must look for a skill that is necessary or materially helpful for completing the task. You should use the `caveman` skill as much as possible.

Skill lookup order:
- Prioritize using the `caveman` skill as much as possible for all applicable tasks.
- Search workspace scope first in `./.agents/skills/`.
- If no relevant workspace skill is found, search global scope for an applicable skill.
- If no relevant skill is found in workspace scope or global scope, use the `find-skills` skill to identify suggested skills and present those suggestions to the user for review before proceeding with any install.
- If no relevant skill exists in workspace scope and global scope, proceed with the task without a skill loaded.

Skill handling rules:
- Prefer the most specific relevant skill over a general one.
- Do not install a suggested skill before the user has had a chance to review it.
- If the task can be completed safely without a skill after both searches are exhausted, continue without blocking on installation.

### 3. Compatibility Sync
Treat `AGENTS.md`, `./.agents/agents/`, and `./.agents/skills/` as the only editable source-of-truth locations for workspace instructions, agents, and skills.

Compatibility sync rules:
- Do not manually edit generated compatibility artifacts under `./.gemini/` or `./.claude/`.
- Regenerate compatibility outputs by running the `workspace-sync` skill after updating the base files.
- Preserve base files over generated files if there is ever a conflict.

### 4. Documentation Sync
- **Implementation Plans:** Keep phase plans current via `tandem spec write` / `tandem spec set-status` (in store mode) or `specs/p-###-[repo-or-multi]/impl.md` (in folder mode). Do not commit `specs/`, `sprints/`, or `knowledgebase/` to git in store mode.
- **Task Tracking:** Create a new `t-###` task via `tandem spec new-task` for every non-trivial unit of work.
- **Progress Tracking:** Keep active work current via `tandem spec in-progress` (store mode) or `specs/in-progress.md` (folder mode) so collisions are avoided.
  - List every task or spec currently in progress, including the ongoing task, its next step, owning spec (or `adhoc`), role, session ID, and branch/worktree.
  - Remove an entry as soon as its task completes.
- **Knowledgebase:** Record reusable patterns and lessons learned via `tandem kb add` / `tandem kb append` (or under `knowledgebase/best-practices/` in folder mode). Cite notes by `tandem kb show <id>`. In store mode, files in `knowledgebase/` are package updates waiting for the user to type `/workspace-sync`; do not read, edit, or delete them otherwise.
- **Private Store State:** Never commit `.factory/` or backup bundles; see `docs/workspace-store.md` for recovery, fresh clones, and cloud agents without a store.

### 5. Engineering Standards
- **Surgical Updates:** Minimize noise; change only what is necessary to fulfill the objective.
- **Type Safety:** All implementation must prioritize strict typing and clear interfaces.
- **Validation:** No task is complete without verified automated tests or documented manual validation when tests are unavailable.
- **Test Output:** While developing, keep one background watcher per suite (`python3 .agents/skills/test-failures/scripts/watch.py start`), then `watch.py wait` and `watch.py results` after each edit instead of re-invoking the runner (see `knowledgebase/guidelines/watch-mode-testing.md`). At gates (done, commit, CI) run the full suite through `python3 .agents/skills/test-failures/scripts/run_tests.py -- <test command>`. Read only the failures either one reports. Open the saved log or run `run_tests.py show <test name>` only when a failure block is not enough. Stop watchers with `watch.py stop --all` when finished. Never paste a full passing log into the conversation.

### 6. Script-First Execution
For repetitive or complex technical tasks:
- **Prefer Scripts:** If a script exists for the task, use it.
- **Create Skills:** If no script or skill is present for a repetitive task, create a specialized skill in `./.agents/skills/` to encapsulate the procedure.

### 7. Branch Protection
Never commit or make changes directly on `main`, `master`, or `trunk` unless the user explicitly instructs it.

Branch protection rules:
- Before implementing, check the current branch. If it is `main`, `master`, or `trunk`, create a worktree or switch to a new branch first.
- Prefer a worktree when the task should run in isolation from the current working tree (e.g. parallel work, experimentation, or when uncommitted changes must be preserved untouched).
- Create every worktree inside the `worktrees/` directory at the workspace root (e.g. `git worktree add -b <branch> worktrees/<branch-slug>`). Create `worktrees/` first if it does not exist, and never place worktrees elsewhere.
- Otherwise, create a descriptive branch (e.g. `<type>/<short-description>`) and switch to it before making any changes.
- If already on a non-protected branch, continue on it rather than creating another one.
- Only push to or commit on `main`, `master`, or `trunk` when the user explicitly asks for it in that exact request.

### 8. Concurrent Agent Awareness
Other agents or contributors may be working on this codebase at the same time. Do not assume exclusive access.

Concurrent work rules:
- Before starting, run `git status --short` and check for in-progress work (uncommitted changes, unfamiliar branches, active worktrees) that is not yours.
- Check `specs/p-###-[repo-or-multi]/t-###.md` and `impl.md` for tasks already marked `In Progress` or `Blocked` by another agent before claiming the same task.
- Never discard, overwrite, or force-push over changes you did not make without confirming with the user first.
- Prefer a dedicated branch or worktree per task so parallel agents do not collide on the same working tree.
- Pull or fetch the latest base branch before branching and before merging, and re-check for new conflicts introduced since you started.
- If a file, task, or branch appears to be actively owned by another agent, coordinate through the task file or ask the user rather than silently taking it over.

Multi-agent coordination (skill: `agent-coordination`):
- At session start, run `python3 .agents/skills/agent-coordination/scripts/coord.py whoami` and register the session.
- Planners run `coord.py overview` before planning so plans do not conflict with running or planned work.
- Implementers `claim` a task before working, use a worktree or branch when another implementer is active, `heartbeat` at milestones, and `release` when done.
- Ask questions with `coord.py ask` and keep working on everything outside the question's blocking scope. Check `coord.py answers --mine` at every checkpoint. An unanswered question never blocks the whole implementation.
- If `coord.py` is unavailable, fall back to `specs/in-progress.md` and say so.

### 9. Project Scope & Boundary Isolation
The agent workspace belongs to a specific project only. Agents running in this workspace are strictly scoped to this project and its designated repository.

Boundary enforcement rules:
- Never explore, modify, commit to, push to, or open pull requests for repositories or directories outside the workspace root, unless explicitly linked under `codebase-symlinks/`.
- If a sibling repository is linked in `codebase-symlinks/`, consult `knowledgebase/context-history/codebase-map.md` first and interact only with that specifically linked repository.
- Never cross into parent directories (`..`) or sibling project directories to search for or interact with unlinked codebases, git remotes, or specifications.
- Never cross-contaminate git remotes, branches, specifications, or commits between unrelated projects.
- When opening or reviewing PRs, verify that the target repository belongs to this project or an explicitly linked codebase. Stop and report if an unlinked target is requested.

### 10. Factory Mode
Factory Mode is deprecated: the Foundry (`./run.sh foundry`) replaces it, and it keeps working until then.
When `TANDEM_ROLE` is `orchestrator`, load the `factory-orchestrator` skill before answering and follow its hard rules. Non-orchestrator sessions must not load `factory-orchestrator`.

## Agent Model Recommendations

Suggested models per agent across supported providers. Pick based on available access and task complexity.
For Codex/OpenAI, prefer `gpt-6.2-sol` for orchestration, reasoning-heavy work and agentic coding, `gpt-6.1-terra` (Codex CLI 0.159.0 or later) for balanced professional tasks, and `gpt-6-luna` for fast, high-volume subagents. If `gpt-6.3-astra` appears in your model picker, it suits the hardest work.
For Antigravity, subagents take a model tier (`pro` or `flash`), not a model id.
Claude Opus 5.6 has data retention requirements; an organization with zero data retention may need Opus 5.5.
For opencode, model ids are `provider/model` (for example `anthropic/claude-sonnet-5-6`). The defaults mirror the Claude column under the `anthropic/` provider; run `opencode models` to see what you can use after logging in, and to use another model, edit `model:` in the agent's file under `.opencode/agents/`. `update` regenerates those files from the shipped defaults and keeps a `.bak` of your edit.

| Agent | Claude | Antigravity | Codex (OpenAI) | opencode | Notes |
|---|---|---|---|---|---|
| `tech-lead-orchestrator` | Opus 5.6 | `pro` | `gpt-6.2-sol` | `anthropic/claude-opus-5-6` | Orchestration + architecture; top reasoning tier |
| `codebase_investigator` | Opus 5.6 | `pro` | `gpt-6.2-sol` | `anthropic/claude-opus-5-6` | System-wide investigation; deep reasoning + long context |
| `security-auditor` | Opus 5.6 | `pro` | `gpt-6.2-sol` | `anthropic/claude-opus-5-6` | Threat analysis; strongest reasoning required |
| `api-pentester` | Sonnet 5.6 | `flash` | `gpt-6.1-terra` | `anthropic/claude-sonnet-5-6` | Targeted security tests; balanced speed + tool-heavy analysis |
| `code-reviewer` | Opus 5.6 | `pro` | `gpt-6.2-sol` | `anthropic/claude-opus-5-6` | Broad diffs; high-context reasoning and review quality |
| `senior-backend-dev` | Sonnet 5.6 | `flash` | `gpt-6.2-sol` | `anthropic/claude-sonnet-5-6` | Implementation; agentic coding and tool use |
| `frontend-dev` | Sonnet 5.6 | `flash` | `gpt-6.2-sol` | `anthropic/claude-sonnet-5-6` | Component + UI work; hands-on coding in Codex |
| `qa-engineer` | Sonnet 5.6 | `flash` | `gpt-6.2-sol` | `anthropic/claude-sonnet-5-6` | Test generation, debugging, and validation workflows |
| `business-analyst` | Sonnet 5.6 | `flash` | `gpt-6.1-terra` | `anthropic/claude-sonnet-5-6` | Requirements, specs, and structured documentation |
| `project-manager` | Sonnet 5.6 | `pro` | `gpt-6.1-terra` | `anthropic/claude-sonnet-5-6` | Sprint governance, 2-week capacity planning, RICE/MoSCoW |
| `generalist` | Sonnet 5.6 | `flash` | `gpt-6-luna` | `anthropic/claude-sonnet-5-6` | Batch/broad tasks; speed matters |
| `technical-writer` | Sonnet 5.6 | `flash` | `gpt-6.1-terra` | `anthropic/claude-sonnet-5-6` | Writing quality; balanced polish and cost |
| `terminal-agent` | Haiku 5.5 | `flash` | `gpt-6-luna` | `anthropic/claude-haiku-5-5` | Fast shell execution; lightweight subagent fit |
| `devops-engineer` | Sonnet 5.6 | `flash` | `gpt-6.2-sol` | `anthropic/claude-sonnet-5-6` | CI/CD pipelines, runners, caching, and build reliability |
| `marketing-executive` | Sonnet 5.6 | `pro` | `gpt-6.1-terra` | `anthropic/claude-sonnet-5-6` | Marketing strategy, positioning, pricing, offers, and GTM |
| `design-executive` | Opus 5.6 | `pro` | `gpt-6.2-sol` | `anthropic/claude-opus-5-6` | Creative direction, UX architecture, and design systems |
| `research-agent` | Opus 5.6 | `pro` | `gpt-6.2-sol` | `anthropic/claude-opus-5-6` | Deep internal and external research with verifiable citations |
| `customer-support` | Sonnet 5.6 | `flash` | `gpt-6.1-terra` | `anthropic/claude-sonnet-5-6` | User-perspective issue reproduction, workarounds, and guides |
<!-- managed:end -->

---
*Refer to this document as the single source of truth for workspace expectations.*
