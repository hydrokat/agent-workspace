# tandem (agent-workspace)

**tandem** is the product, also known as **agent-workspace**. It turns any project directory into an AI-ready workspace — pre-loaded with specialized agents, reusable skills, and shared guidelines, configured for whichever AI provider you use.

> **Naming:** the command is `agent-workspace` (`npx hydrokat/agent-workspace init`), and `./run.sh` starts the tandem runtime that runs your AI CLIs side by side. There is no separate `tandem` command to install from npm.

## What it does

When you work with AI coding assistants (Claude Code, Antigravity CLI, Codex, opencode), each conversation starts cold. The assistant has no knowledge of your team's standards, no understanding of what each role should do, and no shared guidelines to follow. You end up re-explaining the same things repeatedly.

`agent-workspace` solves that by giving you a structured directory that your AI provider reads automatically:

- **Agent definitions** — named roles (`tech-lead-orchestrator`, `senior-backend-dev`, `qa-engineer`, etc.) with clear responsibilities, delegation rules, and the right model pre-assigned per provider
- **Reusable skills** — step-by-step instructions the AI follows for recurring tasks (workspace init, knowledge management, spec planning with repo-scoped `p-###` phases, `t-###` tasks, and UI mockups for frontend work, spec implementation with caveman-mode execution and strict code-comment discipline, pull requests, code review, `/workspace-cleanup` to find and remove files that don't belong in the workspace, `/symlink` to link another codebase into `codebase-symlinks/`, and the read-and-explain commands `/spec-explain`, `/explain`, `/feasibility`, and `/code-cleanup` — see [Slash commands](#slash-commands-for-your-ai))
- **Shared guidelines** — architecture standards, security rules, and best practices the AI respects across every conversation, including branch protection (agents never commit directly to `main`, `master`, or `trunk` unless explicitly told to, and use a worktree or a new branch before implementing) and concurrent agent awareness (agents check for other agents' in-progress work before starting instead of assuming exclusive access)
- **Live progress tracking** — `specs/in-progress.md` lists every task or spec an agent is actively working on, its next step, the owning spec (or `adhoc` if it has none), and the explicitly assigned agent and worktree to prevent collision, so you always know what's in flight; entries are removed as soon as the task completes
- **Provider outputs** — each provider gets its own compatibility format (`.claude/`, `.gemini/`) auto-generated from a single source of truth

Run one command. Get a workspace that works with Claude, Antigravity, Codex, or opencode out of the box.

## Quick start

No installation. Run directly with `npx`:

```bash
cd your-project-agent-workspace
npx hydrokat/agent-workspace init
```

The CLI will ask for your project name, which providers to configure, and whether to link any sibling codebases. Answer the prompts and you're done.

To skip prompts (CI or scripted setup):

```bash
npx hydrokat/agent-workspace init --yes --providers claude --name "my-project"
```

## Commands

### `init` — set up a new workspace

Run this once in a project directory that doesn't have a workspace yet.

```bash
npx hydrokat/agent-workspace init
```

What it does:
1. Asks for project name, providers, and whether to link sibling codebases
2. Creates the directory structure (`knowledgebase/`, `specs/`, `.agents/`)
3. Installs all agents, skills, and guidelines
4. Generates provider-specific outputs for each selected provider
5. Runs `doctor` to verify everything is correct
6. Writes `.agent-workspace/manifest.json` to remember your setup

**If the directory already has a workspace**, init will warn you and suggest running `update` instead.

Example — set up for Claude and Codex, non-interactively:

```bash
npx hydrokat/agent-workspace init --yes --providers claude,codex --name "payments-api"
```

Set up for opencode (v2, `@opencode/cli`) next to Claude:

```bash
npx hydrokat/agent-workspace init --yes --providers claude,opencode --name "payments-api"
```

---

### `update` — pull in the latest content

Run this when you want to get new or updated agents, skills, or guidelines from the package.

```bash
npx hydrokat/agent-workspace update
```

What it does:
- Refreshes all managed files (agents, skills, and the guideline documents in `knowledgebase/guidelines/`) with the latest shipped versions
- Removes skills, and files inside skills, that it installed earlier and no longer ships (`.agents/skills`, `.claude/skills`, and legacy `.gemini/skills`). It knows them from the list in `.agent-workspace/manifest.json`; a file you edited is saved as `.bak` first
- Keeps every skill, and every file inside a skill, that is not on that list, and names what it kept. If a shipped skill has the name of one of yours, yours stays and the shipped one is not installed
- Removes stale agents, on the list or not, while preserving `.bak` backups
- Adds any knowledgebase note or README that is missing, but never overwrites one that already exists: notes like `context-history/key-decisions.md` and `best-practices/*.md` are yours once created
- If you edited a managed file locally, it backs it up to `<file>.bak` before overwriting
- Refreshes the model table and operating principles in `AGENTS.md` (the managed block between `<!-- managed:start -->` and `<!-- managed:end -->`)
- Fully regenerates provider outputs, fixing any manual drift
- Offers to update your AI CLIs (see below)
- **Never touches** your project content: `specs/`, `knowledgebase/business-flows/`, or any knowledgebase entries you wrote yourself

`update` reads your saved manifest so it remembers which providers you configured — no re-prompting required.

#### Updating your AI CLIs

After the workspace files are updated, `update` looks at the AI CLIs this workspace uses: `claude`, `agy` (Antigravity), and `codex` or `opencode` when they are configured providers, plus `claude` and `agy` always, because tandem launches them. Only CLIs already on your `PATH` are considered; `update` never installs one and never uses `sudo`.

```
▶ AI CLIs
  claude  2.1.305  native   latest unknown → claude update
  codex   0.52.0   npm      0.54.1 available → npm install -g @openai/codex@latest
Check and apply these updates? [y/N]
  ✔ claude  2.1.305 → 2.1.310
  ✖ codex   update failed (exit 1) — run it yourself: npm install -g @openai/codex@latest
```

- Each CLI is updated with its own documented command (`claude update`, `agy update`, and for codex `npm install -g @openai/codex@latest` or `brew upgrade --cask codex`; for opencode `npm install -g @opencode/cli@latest` or `brew upgrade anomalyco/tap/opencode-v2`). Where a CLI has no documented command that is safe to run, for example codex or opencode installed with their install scripts, `update` prints the command for you to run. It never pipes a download into a shell.
- Where a read-only check exists (npm, Homebrew), a CLI that is already current is left out. `claude` and `agy` have no check-only mode, so they are listed as "latest unknown" and their updater decides.
- **Consent:** one question, default No. `--update-clis` or `--yes` applies without asking; `--no-update-clis` skips (and wins over `--yes`); `--dry-run` only lists. With no terminal and no flag, it prints one line saying how to apply and does nothing. Set `AGENT_WORKSPACE_INTERACTIVE=1` to answer from piped input.
- `DISABLE_UPDATES=1` is respected for claude: it is skipped with a note.
- A failed or timed-out (5 minutes) CLI update never fails `update`; it is reported with the command to run yourself. A CLI still below tandem's minimum version gets a warning.
- `--json` adds an `aiClis` record with the results. The step runs last, so a slow CLI update cannot leave the workspace half-updated.

---

### Git handling in `init` and `update`

- `init` checks whether the folder is a git repository. If it isn't (and isn't inside another repo), it asks whether to create a **blank local repo**; link a remote yourself later with `git remote add origin <url>`.
- `update` records which files it changes and, if the workspace is its own repo, asks whether to **commit just those files** (`chore: update agent-workspace to <version>`). Your other uncommitted edits and `.bak` backups are never included, and a protected branch (`main`, `master`, `trunk`) is called out in the question.
- `--yes` never creates a repo or commits by itself; pass `--git` / `--commit` for that. Both default to **No**.
- Private tandem state (`tandem-session.json`, coordination files) is git-ignored via `.agent-workspace/.gitignore`.
- When the workspace uses the shared store (`.factory/workspace.json` sets `"authority": "store"`), specs, sprints, and knowledgebase notes live in the local database (`.factory/`, never committed to git) and are accessed through `tandem spec`, `tandem sprint`, `tandem kb`, or `./run.sh mcp`. Knowledgebase updates from the package wait as files in `knowledgebase/` until you type `/workspace-sync` in an agent. See [`docs/workspace-store.md`](./docs/workspace-store.md).

### `doctor` — verify the workspace

Run this any time you want to confirm the workspace is in a valid state.

```bash
npx hydrokat/agent-workspace doctor
```

What it checks:
- Required directories and `AGENTS.md` exist
- All template skills are present, and none that `update` installed earlier and no longer ships is left. Your own skills are fine
- Every agent has a generated output file for each configured provider
- Generated agents have valid frontmatter (`name`, `description`, `model`)
- Each agent's `model:` value matches the expected model for that provider
- Compatibility symlinks (`CLAUDE.md`, `GEMINI.md`) are correct
- Codebase symlinks resolve

Exits with code `0` if everything passes, non-zero if anything fails — useful in CI.

```bash
# Machine-readable output for CI pipelines
npx hydrokat/agent-workspace doctor --json
```

### `web` — remote multi-workspace web interface

Start, stop, or check the status of the remote mobile/tablet web interface (`tandem-web`):

```bash
# Launch tandem with remote web enabled
./run.sh --web

# Or manage the daemon directly
npx hydrokat/agent-workspace web
npx hydrokat/agent-workspace web --status   # prints the URL and a QR code to scan with your phone
npx hydrokat/agent-workspace web --stop
npx hydrokat/agent-workspace web --list-ips
```

**First use installs it.** `./run.sh --web` and `web` set up `tandem-web` the first time they run, and skip every step that is already done:
- If your workspace has no `tandem-web` folder (the normal case after `init`), the bundled source is copied once into `~/.local/state/tandem/tandem-web` (or `$XDG_STATE_HOME/tandem/tandem-web`), stamped with the package version. It is replaced automatically after an upgrade. Nothing is written into your workspace.
- Dependencies are installed (`bun install --frozen-lockfile`) and the dashboard is built (`bun run build`) only when missing.
- **Dependency check.** Before enabling, tandem checks that `bun` is installed *and runs on this host* (`bun --version`), looking on `PATH`, `$BUN_INSTALL/bin` and `~/.bun/bin`. If `terminal attach` is on it also notes whether `ttyd` is installed (optional, never blocks).
- **If something is missing, you choose.** tandem asks whether it should install it or whether you will. *Let tandem install* generates a script for your platform from the [official bun guide](https://bun.com/docs/installation), saves it as `install-web-deps.sh` (or `.ps1`) in the state directory, shows its path, runs it, then re-checks that bun works before enabling. *I'll install it myself* keeps the script for review and prints the exact commands. The script never uses `sudo`.
  - macOS and Linux: `curl -fsSL https://bun.com/install | bash` (Linux needs `unzip`; macOS 13+; x64 CPUs need SSE4.2). Windows: `powershell -c "irm bun.sh/install.ps1|iex"`.
  - Missing prerequisites (`curl`, `unzip`) and unsupported platforms are explained with the right command for your package manager instead of offering an install that cannot work.
  - `ttyd` is installed automatically only on macOS with Homebrew; elsewhere you get the command.
  - Flags: `--yes` installs without asking; `--no-install-deps` never installs and prints how to; with no terminal and no `--yes` nothing is installed.
- Without a local `bin/agent-workspace.js`, `./run.sh --web` runs `npx --yes <TANDEM_UPDATE_SPEC or hydrokat/agent-workspace> web`, so Node.js is required. If `npx` is missing you get a message saying so instead of a silent no-op.
- Enabling web from the tandem **Web** tab shows a first-time prompt that says additional dependencies (bun, tandem-web packages, ttyd) may be installed. If tandem-web is not installed or built yet, the tab shows the command to run (`agent-workspace web`).

What it does:
1. Launches the responsive `tandem-web` dashboard on your chosen VPN or localhost IP address
2. Lets you monitor multiple running `tandem` workspaces from phone or browser
3. Provides live status, sprint, spec, and task tracking over Server-Sent Events (SSE)
4. Lets you answer agent queries (`coord.py ask`) with one-tap quick-option chips or custom text
5. Optionally attaches to the workspace's live `tmux` session via `ttyd` with touch modifier buttons
6. Maintains a strict 100% ToS air-gap: zero keystroke injection or scraping into AI agent panes

**File browser:** `tandem-web` exposes read-only file browsing, text preview (up to 256 KiB), and attachment download for registered workspaces and directories linked directly under `codebase-symlinks/`. Symlinks or paths resolving outside those roots are refused, and a built-in deny list blocks common secret paths (such as `.git`, `.ssh`, `.env`, private keys, and credential files). The deny list is a convenience guard, not a substitute for keeping secrets out of a directory you expose over a network.

---

## Flags

| Flag | Commands | Description |
|---|---|---|
| `--yes` | `init`, `update` | Skip all prompts and accept defaults |
| `--providers <list>` | `init`, `update` | Comma-separated: `claude`, `antigravity`, `codex`, `opencode` |
| `--name <name>` | `init` | Set the project name without prompting |
| `--no-link` | `init` | Skip sibling codebase linking |
| `--link-all` | `init` | Link all sibling codebases without prompting |
| `--git` / `--no-git` | `init` | Create (or skip) a blank local git repo without asking |
| `--commit` / `--no-commit` | `update` | Commit (or skip committing) the files the update changed without asking |
| `--update-clis` / `--no-update-clis` | `update` | Update (or skip updating) the installed AI CLIs without asking |
| `--bind <ip>` | `web` | Bind IP address for tandem-web (VPN or localhost) |
| `--port <port>` | `web` | Port for tandem-web (default: 3940) |
| `--status` | `web` | Check running state of tandem-web daemon |
| `--stop` | `web` | Stop tandem-web daemon |
| `--no-qr` | `web` | Do not print the connect QR code |
| `--no-install-deps` | `web` | Never install bun or other dependencies; print how to install them |
| `--list-ips` | `web` | List detected host network IPs and source interfaces |
| `--dry-run` | `init`, `update` | Show what would change without writing anything |
| `--quiet` | all | Suppress per-file output; show only summaries |
| `--verbose` | all | Show all actions, including unchanged files |
| `--json` | all | Emit structured JSON output (one record per line) |
| `--version` | — | Print the package version |
| `--help` | — | Print usage |

---

## What gets created

After running `init`, your project directory will contain:

```
your-project-agent-workspace/
├── AGENTS.md                          # Workspace rules (edit the overview; the rest is managed)
├── WORKFLOW.md                        # Shared execution style for all agents
├── .agent-workspace/
│   └── manifest.json                  # Tracks providers, version, managed files
├── .agents/
│   ├── agents/
│   │   ├── tech-lead-orchestrator/
│   │   ├── project-manager/
│   │   ├── senior-backend-dev/
│   │   ├── frontend-dev/
│   │   ├── qa-engineer/
│   │   ├── security-auditor/
│   │   └── ...                        # 18 agents total
│   └── skills/
│       ├── spec-planner/
│       ├── pm-new-sprint/
│       ├── pm-sprint-implement/
│       ├── ui-ux-pro-max/
│       ├── marketing-plan/
│       ├── workspace-init/
│       ├── workspace-sync/
│       └── ...                        # includes pricing, offers, social, sales-enablement
├── .claude/                           # Generated — do not edit manually
│   ├── agents/                        # Claude-compatible agent files (model injected)
│   └── skills/
├── .gemini/                           # Generated — do not edit manually (if configured)
│   └── agents/
├── knowledgebase/
│   ├── guidelines/                    # Architecture, security, testing standards
│   ├── best-practices/                # Operating principles
│   ├── business-flows/                # Your project-specific flows (never touched by update)
│   └── context-history/
├── sprints/                           # 2-week sprints (s-###-<slug>/ with sprint.md, BRD, FRD, FSD)
│   └── README.md
├── specs/                             # Your implementation plans (never touched by update)
│   └── in-progress.md                 # Live list of active tasks/specs, per-task next steps
└── .tmp/                              # Agent working files — safe to delete anytime
```

---

## Providers

Each provider gets its own format generated from the same source agents:

| Provider | Where agents live | Workspace doc | Skills location | Model behavior |
|---|---|---|---|---|
| **Claude** | `.claude/agents/*.md` | `CLAUDE.md` → symlink to `AGENTS.md` | `.claude/skills/` | `tools:` field removed; `model:` injected |
| **Antigravity** | `.gemini/agents/*.md` | `GEMINI.md` → symlink to `AGENTS.md` | `.agents/skills/` (shared) | `tools: ["*"]` added; `model:` injected |
| **Codex** | `.agents/agents/*/AGENT.md` | `AGENTS.md` (native) | `.agents/skills/` (shared) | `model:` injected in place |
| **opencode** | `.opencode/agents/*.md` | `AGENTS.md` (native, no link created) | `.agents/skills/` (shared) | `tools:` removed; `mode: subagent` and `model: provider/model` set |

The correct model is automatically assigned per agent per provider — for example, `tech-lead-orchestrator` gets `claude-opus-5-6` for Claude, the `pro` tier for Antigravity, `gpt-6.2-sol` for Codex, and `anthropic/claude-opus-5-6` for opencode (the opencode defaults mirror the Claude models under the `anthropic/` provider; run `opencode models` to see what is available to you).

Antigravity and opencode read skills from `.agents/skills/` directly (the canonical source), so no separate skills directory is created for them.

`.opencode/` also holds your own opencode content (custom agents, skills, `opencode.json`, plugins). `update` only replaces or prunes the agent files it generated itself and never touches anything else there.

---

## Editing your workspace

### Things you should edit

- **`AGENTS.md`** — set your project name, system architecture, and directory overview in the section above `<!-- managed:start -->`. The block between the managed markers is refreshed on every `update`; content outside it is yours.
- **`WORKFLOW.md`** — customize the shared execution style for your team.
- **`knowledgebase/business-flows/`** — add process flows, decision paths, and operational context specific to your project.
- **`knowledgebase/context-history/`** — record important architectural decisions or major changes.
- **`specs/`** — create implementation plans and task breakdowns here.

### Things you should not edit manually

- **`.claude/agents/`**, **`.gemini/agents/`** and the shipped skills in **`.claude/skills/`** — these are regenerated on every `update`. Any manual edits will be overwritten (with a `.bak` backup). (`.gemini/` is the agent output directory for Antigravity.)
- **`.opencode/agents/<agent>.md`** files that `update` generated are rewritten the same way (with a `.bak` backup). Your own agents, skills, `opencode.json`, and plugins in `.opencode/` are never touched.
- **`.agents/agents/`** and the shipped skills in **`.agents/skills/`** — these are managed library files. If you edit them locally, `update` will back them up and restore the shipped version.

Your own skills can live in `.agents/skills/` and `.claude/skills/`: `update` never changes or removes a skill it did not install, as long as it has a name of its own. A custom agent belongs in a separate directory outside `.agents/` (e.g., `my-agents/`), referenced from your `AGENTS.md`, because `update` removes agents it does not ship.

---

## Slash commands for your AI

Skills in `.agents/skills/` are triggered by name in Claude Code, Antigravity, Codex, and opencode.

| Command | What it does |
|---|---|
| `/pm-new-sprint` | Plan a 2-week sprint with RICE + MoSCoW prioritization, capacity check, and HTML stakeholder docs (BRD, FRD, FSD) |
| `/pm-sprint-explain [sprint]` | Explain sprint value, business goals, scope, and MoSCoW deliverables in plain language |
| `/pm-sprint-lock [sprint]` | Lock sprint scope to prevent ad-hoc additions; freeze commitments |
| `/pm-sprint-unlock [sprint]` | Unlock a locked sprint with user confirmation and logged rationale |
| `/pm-sprint-close [sprint]` | Handle carry-over, hold a closing meeting between the team roles, write the sprint retrospective and minutes, and close the sprint |
| `/pm-sprint-cleanup [range]` | Delete completed sprints and their specs closed at least 1 week, 1 month, 3 months, or 1 year ago, after a dry run and confirmation; incomplete work is never deleted |
| `/pm-sprint-implement [sprint]` | Implement sprint phases in MoSCoW order with multi-agent collision prevention and wave isolation |
| `/pm-sprint-status [sprint]` | Live sprint dashboard with active agent claims, deliverables, and sequential/parallel ETAs |
| `/pm-sprint-list` | List all historical, active, and planned sprints |
| `/pm-commands` | Catalog of all PM and sprint management commands |
| `/pm-backlogs [specs|tasks|all] [sprint]` | Scan unscheduled backlog specs and tasks, folding chosen items or task subsets into active sprint or planning next sprint |
| `/spec-plan` | Plan a phase: branches, scope, tasks with Affected Paths and Depends On, sprint sizing (splits oversized work into `/pm-new-sprint`), and delivery task |
| `/spec-implement [phase] [task]` | Implement a phase or active sprint task: queries `sprints.py next-work` by default, runs the phase's fresh start first (deletes build output, dependencies and the project's own Docker containers and images, then rebuilds and tests), plans parallel waves, claims tasks, keeps progress in sync, runs `/code-cleanup --diff` |
| `/spec-compile [all\|completed\|incomplete\|NNN\|NNN-NNN]` | Compile completed and incomplete specs into `specs/compiled/`; preserves archived phases from guarded phase pruning |
| `/spec-explain [phase]` | Explain a phase: what it fixes, what it develops, why, where, and its state |
| `/explain <module or feature> [--non-technical]` | Explain how part of the codebase works, technically by default or in plain language |
| `/feasibility <feature>` | Decide whether a feature can be built here and how: verdict, effort, options, risks, unknowns |
| `/idea <idea> [--auto] [--factory]` | Assess feasibility with `/feasibility --save`, gate on the verdict, and plan a phase with `/spec-planner` (or in Factory Mode, create/reuse a Factory idea and drive it through Gate 1 and the 5-section Factory plan up to Gate 2) |
| `/code-cleanup [paths] [--diff <base>]` | List unnecessary comments, ask which to delete, then delete only those |
| `/cleanup-tests [paths]` | Audit, clean up, and strengthen tests: remove dead or redundant tests, fill missing coverage, verify security and data-isolation paths, run the suite |
| `/workspace-cleanup` | List files that may not belong in the workspace and delete the ones you approve |
| `/symlink [path] [--name <name>]` | Link a directory into `codebase-symlinks/` and refresh the codebase map; with no path, lists sibling directories to choose from |
| `test-failures` (used automatically) | Agents run tests through `run_tests.py`, so only the failing tests reach their context; the full log is saved under `.agent-workspace/test-runs/` |

`/spec-explain`, `/explain`, and `/feasibility` never change files unless you ask them to save. `/code-cleanup`, `/workspace-cleanup`, and guarded phase pruning (`specs.py prune`) delete nothing without your explicit answer. `/idea --auto` runs unattended without asking questions, applies documented defaults recorded in `impl.md`, and ends with one `idea_result` JSON line.

### Script-first skills

Repetitive steps run as small Python 3 scripts (standard library only) that print JSON, so the AI keeps only the judgment work. Run them with `python3`, for example `python3 .agents/skills/spec-planner/scripts/specs.py list`. If a script is missing or fails, the skill says so and falls back to the manual steps. Skills that scaffold files render templates from their `assets/` folder.

---

## tandem: run several AI CLIs side by side

`init` and `update` install `./run.sh` in your workspace (the tandem project goes under `.agent-workspace/tandem/`). `./run.sh` launches **tandem**: your `claude`, `agy`, and (optionally) `opencode` sessions in one tmux window, an agent sidebar on the left, a responsive multi-agent grid in the main area, and a 6-tab status window below. The sidebar's **Specs & Sprints** row opens a window with Sprints, Specs, Tasks, Ideas and Feasibility tabs; in store mode, ideas and feasibility reports can be read, commented on, edited and deleted there.

```bash
./run.sh            # check dependencies, ask before installing/updating, then launch
./run.sh --tandem   # the same: tandem mode is the default. It also overrides a mode set in the environment
./run.sh --foundry  # open the Foundry, which takes an idea to a pull request (see the tutorial below)
./run.sh --factory  # start tandem in Factory Mode (deprecated: use the Foundry)
./run.sh --fresh    # end a running tandem session, clear .agent-workspace/coordination/, discard the saved session and start fresh
./run.sh --check    # report only; change nothing
./run.sh --yes      # answer yes to every prompt (--no answers no)
./run.sh --no-update  # skip the launch-time update check this time
./run.sh --fetch-only  # download, verify and set up the release binary, then exit
```

### The Foundry (experimental)

The Foundry takes an idea to production: it checks the idea, plans it, builds it in
pull requests, reviews and fixes them, waits for CI, merges each one with your
permission, then checks staging and cleans up. It replaces Factory Mode. It is
experimental until its live canary has passed, so try it on a repository you can
afford to break first.

![The Foundry dashboard: an idea is typed, its feasibility card and plan are approved, an agent codes it, another reviews it, and the pull request is ready to merge](docs/images/foundry-idea-to-pr.gif)

*One real run, from an idea to a pull request that is ready to merge, with every agent on
Gemini. The keys are typed by [a script](docs/recordings/record_foundry.py) at a person's
speed, and the waits are shortened: the run took 15 minutes. For a smaller, sharper copy, run
`asciinema play docs/images/foundry-idea-to-pr.cast`.*

This tutorial takes one idea to a merged pull request, then lists every command and
setting. [docs/foundry.md](docs/foundry.md) is the detailed reference.

#### Step 1: get ready

You need:

- macOS or Linux, and a workspace made with `init`. The Foundry builds the one
  repository linked under `codebase-symlinks/`, or the workspace itself when it is
  the repository.
- An `origin` on GitHub or GitLab, with `gh auth login` or `glab auth login` done.
  Without one the work stops after coding, and no pull request is opened.
- A committed `.gitignore`. Agents work in fresh copies of your main branch, so build
  output that only your uncommitted `.gitignore` covers ends up in the pull request.
- A way for agents to sign in. The default is an API key, billed to you:

```bash
export ANTHROPIC_API_KEY=...   # your key, in your shell only: never in a file of the workspace
```

| `sign_in` | Uses |
|---|---|
| `"api_key"` (default) | `ANTHROPIC_API_KEY` |
| `"bedrock"`, `"vertex"` | your cloud account, from its usual variables |
| `"subscription"` | your Claude login. Claude's terms do not allow it for agents like these, so nothing starts until you type `CONFIRM` in `/settings` |

CI on pull requests is strongly advised: the Foundry waits for it, sends failures back
to the coder, and never merges on its own without it.

#### Step 2: open it

```bash
./run.sh --foundry
```

`run.sh` checks your tools, offers to install what is missing (Bun runs the agents) and
opens a tandem session with the dashboard in the main window. `./run.sh foundry` opens
the dashboard alone, with no sidebar or status window, and
`./run.sh foundry --reduced-motion` keeps it still. Run it in your own terminal: from an agent's terminal it
changes nothing. If tandem mode is already running here, you are asked whether to save
and end it, attach to it, or cancel.

The chat is on the left. On the right is a fortress where each agent is a dwarf: `@P1`
plans, `@R1` reviews, `@A1` and up write code. Below 110 columns they are two tabs,
`1` and `2`.

#### Step 3: type an idea

Type it in plain words and press `Enter`. Say how big it is and how you will know it
works:

```text
Add scripts/version.py that prints the version from app/health.json, with a test. One task.
```

The planner reads your code and answers with a card:

```text
[FEASIBILITY] I#1 Add scripts/version.py that prints the version
Verdict: Feasible · effort S
  [1] A small script that reuses the health file (recommended)
  [2] Reject the idea
```

Press `i` for the Inbox, select the idea and press the number of a direction, then
`Enter`. The last one rejects the idea. `/choose 1` does the same from the Command Pane. If the assessment failed, `/retry I#1` runs it again.

#### Step 4: review the plan

The planner writes the plan as files in `specs/`, tandem checks them, and a card lists
the tasks:

```text
[PLAN REVIEW] p-001-web · 1 task · DAG ok
  + added t-001 Print the version  [scripts]
```

Read the files if you want the detail. Then:

- `/build` approves it. The plan needs a sprint: when it offers to make one or to add the
  plan to the open one, press `2` for Queries, then the number of your answer.
- `/revise use argparse` sends it back with your note, five times at most.
- `/reject` drops the plan and its idea.
- `/plan` records the plan as reviewed again after you edited its files yourself.
  `/build` refuses a plan that changed since you reviewed it.

#### Step 5: watch it work

Coders start on every task whose dependencies are merged, each in its own git worktree
under `.factory/worktrees/`. For each task the Foundry runs your confirmed checks,
pushes a `foundry/` branch, opens the pull request, has another agent review it, and
waits for CI. Findings and failures go back to the coder.

- `/activity` (or `a`) shows what each agent, CI and the host are doing right now.
- `/logs @A1` shows the end of a worker's log. So does clicking its dwarf.
- `/status` prints the sprint, the agents and the open requests.

The footer counts tokens and cost, and turns yellow at 80% and red at 95% of
`token_budget`. **The budget only warns: it stops nothing.** To stop, use `/abort`.

#### Step 6: answer questions

When an agent needs a decision, the question is pinned at the top of the chat with its
options. Press its number, or type an answer. Only that task waits; the others carry
on. You are asked, for example, before a change that destroys data or touches security,
when an agent's run fails, and when fixes keep failing (`review_cycle_cap`,
`ci_fix_cap`).

#### Step 7: merge

A card says when a request is ready. `/prs` (or `p`) lists them all:

| Badge | What to do |
|---|---|
| ready | merge it |
| review, CI running | wait |
| changes requested, CI failed | nothing yet: the coder is on it, up to the cap |
| conflicts | `/merge` offers to have a coder rebase it |
| needs approval, draft | approve it, or mark it ready, on GitHub or GitLab |
| merged | done |

`/merge #12` (`!12` on GitLab), or the `[ Merge ]` button, checks the request again and
shows the evidence before it merges. If it is not ready you see why, and can wait, fix,
review again, re-run CI, or accept the risks by typing `MERGE`. `/force-merge #12` goes
straight to those risks.

To merge without being asked, turn on **Auto-merge** in `/settings` and type `CONFIRM`.
It merges only what has a passed review and green CI on the same commit. Everything
else still waits for you.

#### Step 8: staging and cleanup

After the last merge the Foundry checks staging, if you set up `[staging]` (see the
settings below). A failed check becomes a fix task, three times at most. Then it
removes its worktrees and `foundry/` branches, and is ready for the next idea.

#### When things change

| You want to | Do this |
|---|---|
| fix something urgent now | `/hotfix the login page returns 500`. It interrupts the sprint, goes through the same review, CI and `/merge`, and the sprint resumes |
| pause the sprint, or drop a plan | `/abort`, then type `yes`. `/build` resumes a paused sprint |
| leave | `q` outside the input line, or `Ctrl+C`. Running agents save their work |
| carry on after quitting or a crash | open the Foundry again. Unfinished tasks go back to the queue with their work kept |

#### Confirm your checks

By default CI is the only check. To also run your tests before every push, write
`.factory/checks.toml`:

```toml
confirmed_by = "you"
timeout_secs = 900
network = false # default (loopback only); set true only when needed
test = [["npm", "test"]]
lint = [["npm", "run", "lint"]]
```

> **Sandbox limits.** On macOS (`sandbox-exec`) and Linux (`bwrap`), Foundry host
> checks run in an OS sandbox with read-only access to toolchains, write access
> only to the worktree, a private temp folder and named build caches, blocked
> home/keychain/Unix-socket access, and outbound network off by default. If no
> working sandbox exists (e.g. Windows or Linux without `bwrap`), checks run
> unsandboxed with a visible warning and audit record. Releases `v1.35.0`–`v2.3.0`
> ran checks unsandboxed; the staging probe and deprecated Factory Mode still do.
> See [`docs/foundry.md`](docs/foundry.md#host-check-sandbox-and-limits).

#### All commands

| Command | Does |
|---|---|
| `/idea <text>` | adds an idea, even while a question or card is waiting |
| `/retry <I#n>` | assesses an idea again |
| `/choose [I#n] <number>` | picks an assessed idea's direction |
| `/plan [spec]` | reviews the plan again after you edited it, or takes a spec you wrote yourself |
| `/revise <note>` | sends the plan back with your note |
| `/reject` | drops the plan and its idea |
| `/build [sprint]` | approves the plan, or resumes a paused sprint |
| `/hotfix <what>` | interrupts for an urgent fix |
| `/merge <#pr or !mr>` | checks a request, then merges it |
| `/force-merge <#pr or !mr>` | the same, straight to the risks |
| `/status` | the sprint, agents and open requests |
| `/prs` | the requests and their Merge buttons |
| `/activity` | what agents, CI and the host are doing |
| `/logs <slot or @A1>`, `/inspect <slot>` | a worker's log |
| `/abort` | drops the plan, or pauses the sprint |
| `/cancel-sprint` | ends a running or stuck sprint and keeps its branches and requests |
| `/settings` | sign-in, models, Gemini, auto-merge, budget and caps |
| `/wake <dwarf>`, `/dismiss <dwarf>` | calls a dwarf back from its quarters, or sends it there |

| Key | Does |
|---|---|
| `Tab` | moves between the input, the chat and the fortress |
| `Enter` | sends the line; on a dwarf, opens its log |
| arrows | select a dwarf |
| `1` to `9` | answer the oldest question, or pick a direction, when the input is empty |
| `PageUp`, `PageDown` | scroll the chat |
| `p`, `a`, `q` | requests, activity, leave (when you are not typing) |
| `Esc` | leaves the input, or closes a panel |

#### All settings

`/settings` changes the first group. The rest you edit in `.factory/config.toml`, which
is written with comments on the first start; reopen the Foundry afterwards. The file
never holds a key or password.

| Key | Default | What it sets |
|---|---|---|
| `sign_in` | `"api_key"` | how Claude agents sign in (Step 1) |
| `[models]` | each role's own | the model of the `planner`, `coder`, `reviewer`, `integrator` and `hotfixer` |
| `agy_permissions` | `"sandboxed"` | what Gemini agents on your `agy` login may do. `"auto"` and `"skip"` are risky and need your `CONFIRM` |
| `auto_merge` | `false` | merge what passed everything (Step 7); confirmed in `/settings` only |
| `gemini_sdk_enabled` | `false` | allow Gemini roles to run on the Antigravity SDK with an API key (paid) |
| `agy_enabled` | `false` | allow Gemini non-planner roles to run on your signed-in `agy` login |
| `gemini_prices` | built-in dated rates | optional `[[gemini_prices]]` overrides for Gemini API cost estimates |
| `[orchestrator]` | none | `cli` (`"agy"`, `"claude"`, `"opencode"`) and optional `model` for the Guildmaster in the left pane |
| `theme` | `"foundry"` | `"foundry"`, `"phosphor"`, `"ice"`, or `"crimson"` |
| `show_bubbles` | `true` | show speech bubbles on the Foundry floor |
| `show_trails` | `true` | show corridor trails on the Foundry floor |
| `show_packets` | `true` | show animated X-Repo Sync Corridor packets |
| `auto_assign` | `true` | automatically assign ready tasks |
| `max_workers` | 5 | agents working at once, 1 to 16; more are spawned as needed up to this |
| `token_budget` | 500000 | tokens a sprint before the footer warns. Cached input counts, so one small idea can use millions |
| `review_cycle_cap` | 3 | review rounds before you are asked |
| `ci_fix_cap` | 3 | tries at fixing CI before you are asked |
| `ci_poll_secs` | 30 | how often requests are checked, 15 to 600 |
| `forge` | `"auto"` | `"github"` or `"gitlab"` when `origin` does not say |
| `base_branch` | the repository's default | the branch pull requests target |
| `checks_file` | every check | a file listing the CI checks that must pass |
| `[staging]` | none | `deploy_workflow`, then `health_url` or `probe_argv`, and `timeout_secs` |

```toml
[staging]
deploy_workflow = "deploy-staging.yml"
health_url = "https://staging.example.com/health"
```

#### Use Gemini for some roles

Give a role a Gemini model in `/settings`. The Foundry installs what it needs. With a
Gemini API key (saved to the macOS keychain in `/settings`, or `GEMINI_API_KEY`) the
role runs on Google's Antigravity SDK; without one, coders and reviewers run on your own
`agy` login. The planner needs a key. See
[Gemini roles](docs/foundry.md#gemini-roles) for the terms and limits.

#### Make it yours

Name your dwarves in `.factory/personas.toml` before the first start, and add what they
do when idle in `.factory/idle-activities/`. Both are described in
[docs/foundry.md](docs/foundry.md#your-dwarves). `TANDEM_REDUCED_MOTION=1` stops the
animation and `TANDEM_ASCII=1` draws with plain characters.

#### If something goes wrong

| You see | Do this |
|---|---|
| "This is an agent's terminal" | open the Foundry in a terminal of your own, not in one tandem started for an agent |
| an agent fails at once | check the sign-in: `ANTHROPIC_API_KEY` must be set in the shell that started the Foundry |
| no pull request will be opened | add an `origin` on GitHub or GitLab, and sign in with `gh` or `glab` |
| "changed after review" | `/plan` to review the edited plan again, then `/build` |
| a locked sprint | unlock or close it with `/pm-sprint-unlock` or `/pm-sprint-close`, then `/build` |
| a badge says "forge unreachable" | check your network and `gh auth status`; it recovers by itself |
| the dashboard does not start and names a key | fix that key in `.factory/config.toml` |

### Factory Mode (deprecated)

> **Deprecated.** The Foundry (`./run.sh foundry`) replaces Factory Mode. Factory
> Mode keeps working, and it will be removed only after the Foundry takes an idea to
> a merged pull request, and only in a major version. The reference below stays for
> current users. To start with the Foundry, follow [the tutorial above](#the-foundry-experimental).

Factory Mode is an opt-in operating mode that takes a feature or fix **from idea to pull request, with a human at the right gate**. An Orchestrator works with you to scope the idea, check feasibility, and draft a plan before any code is written. Once you approve the plan and open the required gates, tandem runs the delivery stages in an isolated git worktree and hands back a GitHub pull request with test and review evidence.

#### Sign-in method & risk

Factory Mode agents use your own sign-ins. Claude agents use the **Claude auth mode** you choose below; `opencode` uses whatever you configured inside it. Before choosing how to sign in:

- **Subscription vs. API key**: Using a consumer subscription in an orchestrator-driven workflow may conflict with provider terms of service. Review the 2026-11-20 terms verdicts in [`factory-provider-terms.md`](../../knowledgebase/architecture-decisions/factory-provider-terms.md):
  - `claude`: API key / Claude Console commercial terms are `allowed-with-conditions`; consumer subscription automation is `not-allowed` (gray area for local end-user workflows).
  - `opencode`: uses whichever provider/API-key configuration you set inside opencode; no terms row is verified for it yet, so tandem treats it as risky until you confirm.
- **Risky sign-ins are your decision, with a warning**: tandem checks each signed-in CLI's method against the terms table (`tandem factory login risk [--json]`). A method is *risky* when its verdict is `not-allowed` or `unclear`, there is no verified terms row, the method cannot be detected, or the terms are past their re-verify date. Selecting a risky CLI shows a warning with the verdict and consequences (your account may be limited or suspended; an API key is safer). You confirm by typing the CLI name in the TUI or web dialog, or run `tandem factory login acknowledge-risk <cli> --method <method> --confirm <cli>`. Only you can confirm (agents are refused, exit `3`). The confirmation is recorded once per CLI and method, and asked again if the terms are re-verified or expire or the method changes. Until you confirm, a run pauses at the stage that would use that CLI and `idea start` / `agent relaunch` refuse.
- **`opencode` sign-in**: open **Settings → Agents & sign-in** (in TUI or `tandem-web`) or run `tandem factory login open opencode`, which opens the CLI's own sign-in screen in an isolated tmux pane.

#### How Factory agents run

| Agent | How it runs | How you talk to it |
|---|---|---|
| Claude worker | `tandem factory agent-host` drives the official `claude` CLI (stream-json, the Claude Agent SDK protocol) in a detached tmux pane | Run Monitor and Agents view: message, interrupt, stop, relaunch |
| Claude Orchestrator | tandem's own chat (`tandem factory orchestrator-chat`) in the Orchestrator pane | The chat pane, or the chat panel on the idea page in `tandem-web` |
| `opencode` worker or Orchestrator | The interactive CLI in its own tmux pane | In the pane |

Gemini (`agy`) is **disabled in Factory Mode for now**. It is shown as disabled and refused with a reason; saved settings are left as they are. Tandem mode still runs it. Re-enabling it is a source change (`FACTORY_ENABLED_CLIS` in `tandem/src/factory/providers.rs` and its copy in `tandem-web`).

**Claude auth mode** (Settings → Factory, or `tandem factory settings set claude_auth_mode <subscription|api_key>`) applies to Claude workers and the Orchestrator:

- `subscription` (default): Claude Code's own sign-in (`claude auth login`). tandem refuses to start if API key variables are set in the environment.
- `api_key`: tandem reads the key when a session starts, from the first of these that has it: the environment variable named by `claude_api_key_env` (default `ANTHROPIC_API_KEY`), the same variable in the tandem tmux session, or the macOS keychain service named by `claude_api_key_keychain_service`. To store it in the keychain:

  ```bash
  security add-generic-password -s tandem-anthropic-api-key -a "$USER" -w   # prompts for the key
  ```

  The key is never saved by tandem, shown, or passed on a command line. `tandem factory settings key-status` says whether one can be found and where.

In both modes a session stops if the CLI reports a different key source from the one you chose.

**Auto mode:** every Factory agent, the Orchestrator included, runs without asking you to approve its tools. Claude agents use Claude Code's `auto` permission mode, where a classifier approves ordinary work, blocks risky actions, and tells the agent why. `opencode` agents run with `--auto`, which approves everything your `opencode` configuration does not deny. Read-only stages cannot edit their worktree, and the Orchestrator cannot edit `.agents`, `.claude`, or `.agent-workspace`. If `auto` is not available (an older model, or turned off in your Claude settings), the transcript says so: the Orchestrator then asks before running tools, and a worker is limited to its stage's granted tools.

**Orchestrator chat keys:** `Enter` send, `Ctrl-J` new line, `Esc` interrupt, `PgUp`/`PgDn` scroll, `Tab` move to the transcript, `Ctrl-C` twice to close. You are asked only when auto mode hands a decision back, for example after it has blocked several actions in a row: `a` allow once, `A` always for this session, `d` or `Esc` deny. "Always" covers the same tool (for shell commands, the exact same command) and never covers writes to `.agents`, `.claude`, `.agent-workspace`, `.git`, or `.mcp.json`, or commands run outside the sandbox. In `tandem-web` the same request appears as a card with **Allow once**, **Always for this session**, and **Deny**.

**From the shell:** `tandem factory agent status [--run <run-id>] [--idea <idea-id>] [--json]` lists agents with their state and cost, and `tandem factory orchestrator transcript --idea <idea-id> [--json]` prints an Orchestrator conversation with secrets redacted. Only you can control agents or answer permission requests; agent sessions are refused.

#### Before you start

Make sure these four prerequisites are in place before starting a run:

1. **A Factory Mode session**: Launch with `./run.sh --factory` (or `tandem --factory`). Normal and Factory Mode sessions cannot share the same workspace at the same time; if the other mode is active on an interactive terminal, tandem asks whether to save and terminate it before switching modes or attach to it so you can terminate it manually (non-TTY invocations exit `2`).
2. **At least one signed-in AI CLI**: Verify `claude` or `opencode` is installed and signed in via **Settings → Agents & sign-in** or `tandem factory login status --json` (and `tandem factory login open <cli>`). If its sign-in method is risky, confirm it there or with `tandem factory login acknowledge-risk` (see above).
3. **`gh` authenticated by you**: Run `gh auth login` on your machine so tandem can open a pull request on GitHub using your existing CLI session.
4. **Confirmed check commands**: Inspect proposed `test` and `lint` commands with `tandem factory checks discover` and confirm them as the user with `tandem factory checks set --target <name> --test "<cmd>" --lint "<cmd>" --confirm <name>`.

#### Walkthrough: from idea to pull request

Using the example idea *"Export team activity as CSV for the last 90 days"*:

1. **Start an idea**: Open the **Factory** tab (`Alt+f` / `Opt+f`, or in `tandem-web`) and create an idea, picking the Orchestrator CLI (`claude` or `opencode`) and model, or run `tandem factory idea start --cli claude --model opus --title "Export team activity as CSV for the last 90 days"`. You see a bound Orchestrator pane open for the idea: tandem's chat for `claude`, the CLI itself for `opencode`.
2. **Talk to the Orchestrator (or run `/idea <idea text>`)**: Describe the idea directly in the Orchestrator pane, or invoke `/idea <idea text>` from chat. In Factory Mode, `/idea` automatically reuses a bound blank `Inbox` idea (or creates and binds a new Factory idea via `factory.py ensure-idea`), runs `/feasibility --save`, stores the feasibility study (`artifact put --kind feasibility`), logs assumptions (`idea assume`), advances past Gate 1 (`idea select-direction`), and stores the 5-section Factory plan (`artifact put --kind plan`), stopping at Gate 2 (`Planning`) for your review.
3. **Answer decision-relevant questions**: Open questions tagged `idea:<id>` surface on the ideas board (`Needs you` / `Blockers`) and are answered in the **Queries** tab or `tandem-web` Queries inbox. You decide any scope or product trade-offs before planning finishes.
4. **Review and mark `ready-for-development` (Gate 2)**: Inspect the feasibility study, versioned plan, and assumptions in the **Factory** detail view (TUI or `tandem-web`). In multi-repo workspaces (2+ linked git repositories under `codebase-symlinks/`), the Orchestrator recommends one target repository with its reasons—and recommends splitting work that spans repositories into one idea per repo (one repo per run)—and only you can confirm the target when marking ready (required in the TUI and `tandem-web` pickers; optional via `--target <name>` or `--accept-recommended-target` in CLI). Only the user can mark an idea ready (`tandem factory idea ready <id> --confirm <id> [--workflow NAME] [--target NAME | --accept-recommended-target] [--deploy]` or the UI confirmation dialog), which freezes `plan-snapshot.md` with its SHA-256 hash and creates a **queued** run (`runs/<run-id>/workflow.yaml` + `run.json`). During the `approval_grace_secs` undo window, you can undo via the banner, or withdraw a queued run (`tandem factory run withdraw <run-id> --confirm <run-id>`) and revoke `ready-for-development` (`tandem factory idea revoke-ready <id>`) before any stage starts.
5. **Dry-run a workflow & assign stage models (optional)**: Preview what a workflow would do with `tandem factory run simulate --workflow default-delivery`. Optionally override any stage's CLI or model in **Run Monitor → Assignments** (`a` in TUI or Assignment Editor in `tandem-web`) or via `tandem factory agent assign <run-id> <stage> --cli <cli> --model <model> --by user`; user assignments always override the Orchestrator's choices. When neither chose, the default is the cheapest capable model among your signed-in CLIs (`tandem factory models recommend --run <run-id> --stage <stage> [--complexity low|medium|high]`), and the team view shows the tier, cost basis, and number of candidates.
6. **Confirm check commands**: Before `create-tests`/`develop`/`test` run, confirm `test` / `lint` commands (`tandem factory checks set --target <name> --test "<cmd>" --lint "<cmd>" --confirm <name>`).
7. **Run through the team & quality path to PR**: When the run starts, tandem prepares an isolated git worktree (`worktrees/factory-<run-id>` on `feat/<idea-id>-<slug>` — use `tandem factory run target <run-id> <repo>` if multiple repos exist) and starts one worker per stage in its own tmux pane. Monitor workers in the **Run Monitor Team** panel (`[v]iew`, `[m]essage`, `[s]top`, `[relaunch]`; Claude workers report measured cost, `opencode` shows `cost: not tracked`):
   - `plan`: decomposes work into `slices.json` and slice task files.
   - `create-tests`: writes failing tests for the CSV export acceptance criteria inside the slice paths.
   - `develop`: implements the CSV export while preserving the tests from `create-tests`.
   - `test`: tandem itself executes your confirmed test and lint commands directly (not an agent) and records pass/fail evidence.
   - `review`: reviews the diff against the plan and runs bounded fix rounds (up to `max_review_rounds`) if blocker/major findings are raised.
   - `demo` (conditional): runs when `ui_changed` is set, capturing local PNG screenshots for UI acceptance criteria.
   - **Pull request & handoff**: once review approves and required evidence is complete, tandem pushes the feature branch and opens **one pull request per run** on GitHub via `gh`, then hands off the PR link, evidence summary (`tandem factory run evidence <run-id>`), and `tandem factory run prs <run-id>` status to you for review and merge. Clean up the worktree afterward with `tandem factory run cleanup <run-id> --confirm <run-id>`.

#### The ideas board and the Agents view

The Factory tab shows ideas as a kanban board (one column per state, in lifecycle order) in both the TUI and `tandem-web`. Only the moves the Factory offers for an idea appear, and Gate 2 still needs you: choosing *Ready for development* opens the same confirmation as in the detail view, and nothing changes state from the board itself.

| Move | From | Does |
|---|---|---|
| Ready for development (Gate 2) | Planning | Opens the Gate 2 confirmation (typed idea id). |
| Back to Planning | Ready for development | Revokes ready; asks to confirm once the approval grace window has passed, and is refused while a run is active. |
| Cancel idea | Any open state | Asks for confirmation, then cancels the idea and stops its workers. |

Queued, In development, Review, and Delivered are driven by the Factory and are read-only. Give an idea a description when you create it (the new-idea dialog and modal have Title and Description fields; `tandem factory idea start --text-file <path>` or `--text-stdin` from the shell).

| Key (TUI Factory tab) | Action |
|---|---|
| `h` / `l` (or Left / Right) | Previous / next column |
| `j` / `k` (or Down / Up) | Next / previous card |
| `m` | Move picker for the selected card |
| `v` | Toggle board columns and the list |
| `g` | Agents view (all workers across ideas) |
| `f`, `n`, `Enter` | Filter, new idea, open (unchanged) |

Below 110 columns the board shows one column at a time as a list with a `Planning (3) h/l` indicator. In the Agents view: `f` Running/All, `Enter` the run's monitor, `v` view the pane, `m` message, `i` interrupt a Claude agent (`y` confirms), `s` stop (type the job id), `r` relaunch, `Esc` back. Claude rows show session state and cost, and Orchestrator chats are listed beside workers. In `tandem-web`, the board supports drag-and-drop to legal columns and a keyboard `Move to...` menu on every card, a `Board | List` toggle, and an `Ideas | Agents` switch with a running-agent count.

#### The three gates

| Gate | What it authorizes | Who can pass it | How to undo |
|---|---|---|---|
| **Gate 1** | Ideation → Planning (after a non-infeasible `feasibility` artifact is recorded). | Orchestrator or user (`tandem factory idea select-direction <id>`). | Record updated feasibility/plan artifacts or close/re-describe the idea before Gate 2. |
| **Gate 2** | Planning → `ready-for-development`; freezes `plan-snapshot.md` (SHA-256) and queues a run. | **User-only** (`tandem factory idea ready <id> --confirm <id>`, TUI, or `tandem-web`). | Undo during the `approval_grace_secs` window (TUI `Ctrl+Opt+u` / Web `[Undo]`), or run `tandem factory run withdraw <run-id> --confirm <run-id>` and `tandem factory idea revoke-ready <id>` before any stage starts. |
| **Gate 3** | Protected actions (`production_deploy`, `secrets_access`, `production_access`); 1-hour TTL bound to run, stage, and `workflow_sha256`. | **User-only** (`tandem factory run approve <run-id> --action <ACTION> --confirm <run-id> [--stage <STAGE>]`). | Do not approve, or pause/cancel the run (`tandem factory run pause <run-id> --now` / `tandem factory run cancel <run-id> --confirm <run-id>`); deploy also requires `--deploy`, a PR, and a confirmed deploy command. |

#### When a run pauses

| Pause reason | Command or screen that resolves it |
|---|---|
| Multiple target repositories found | Choose in the TUI pause picker (`t`), `tandem-web` run monitor picker, or `tandem factory run target <run-id> <repo>` (then `tandem factory run resume <run-id>`); any non-stale recommendation is listed first |
| CLI not signed in or missing | Open **Settings → Agents & sign-in** (or run `tandem factory login open <cli>`), sign in, then `tandem factory run resume <run-id>` |
| `auth risk not acknowledged for <cli> (<method>)` | Review the warning in **Settings → Agents & sign-in**, or run the shown `tandem factory login acknowledge-risk <cli> --method <method> --confirm <cli>`, or switch the stage to another CLI (`tandem factory agent assign ...`), then `tandem factory run resume <run-id>` |
| `tmux is required for Factory workers` | Start Factory Mode with `./run.sh --factory` (a tandem tmux session must be running), then `tandem factory run resume <run-id>` |
| Test and lint commands not confirmed | `tandem factory checks set --target <name> --test "<cmd>" --lint "<cmd>" --confirm <name>`, then `tandem factory run resume <run-id>` |
| Checks fail on the base branch | Fix the base branch checks outside the run (or update check commands), then `tandem factory run resume <run-id>` |
| Stage failed without a new hypothesis, or retries exhausted | `tandem factory run retry <run-id> <stage> --hypothesis "<what changed>"` (or `tandem factory run cancel <run-id> --confirm <run-id>`) |
| Budget cap reached (`max_cost_usd`, `max_duration_secs`, `max_retries`) | Raise the cap with `tandem factory run budget <run-id> ...` and `tandem factory run resume <run-id>`, or `tandem factory run cancel <run-id> --confirm <run-id>` |
| Tool permission denied or Gate 3 approval required | `tandem factory permissions allow ...` or `tandem factory run approve <run-id> --action <ACTION> --confirm <run-id>`, then `tandem factory run resume <run-id>` |
| Review loop exhausted (`max_review_rounds`) | Inspect findings (`tandem factory run show <run-id> --json`), resolve manually or raise `max_review_rounds`, then resume or cancel |
| PR creation or deploy precondition failed (`gh` auth, clean worktree, remote, or missing PR/deploy cmd) | Resolve the precondition shown in `action_commands` (`gh auth login`, `checks set --deploy`, `run prs --refresh`), then `tandem factory run resume <run-id>` |
| User-requested pause or interrupted job after restart | `tandem factory run resume <run-id>` (or run `tandem factory doctor --fix` if state needs recovery) |

#### Settings and workflows

- **Where they live**: Workspace settings live in `.agent-workspace/factory/settings.json` (managed via `tandem factory settings get|set`, `checks`, and `permissions`). Workflows live in `<workspace>/workflows/*.yaml` (`init` installs `default-delivery.yaml`, which is user-owned; if deleted, tandem falls back to the embedded default).
- **What you can change**: Non-protected settings (`max_parallel_agents`, `default_temperature`, `max_review_rounds`, `approval_grace_secs`, `default_workflow`, `default_budget`, `model_tiers`, `price_table`) can be changed by the user via `tandem factory settings set <KEY> <VALUE>`. Protected keys (`provider_gates`, `providers`, `checks`, `deploy`, `deploy_command`, `allowed_tools`, `denied_tools`) require their dedicated user-only commands.
- **Workflows can only tighten**: A workflow's `policy` and stage budgets cannot relax `settings.json` bounds—tandem enforces the stricter (`min`) of workflow policy and workspace settings.

#### Troubleshooting

- **Mode mismatch (`exit 2`)**: Normal and Factory Mode cannot run in the same workspace simultaneously. Quit the active session (`Settings → Quit`) before switching between `./run.sh` and `./run.sh --factory`.
- **CLI not signed in**: Run `tandem factory login status --json` or open **Settings → Agents & sign-in** to launch the CLI's native sign-in pane (`claude auth login` or `opencode auth login`), then resume the run.
- **No Claude API key found**: Run `tandem factory settings key-status`, then export the variable in the environment tandem starts from or add the keychain item above.
- **Claude key source mismatch**: In `subscription` mode unset `ANTHROPIC_API_KEY` and `ANTHROPIC_AUTH_TOKEN`, or switch to `api_key` mode, then relaunch the agent.
- **`gh` not authenticated**: Run `gh auth login` in your terminal and verify `gh auth status` succeeds before resuming the run.
- **Check commands missing**: Run `tandem factory checks discover` to inspect detected commands, then confirm them with `tandem factory checks set --target <name> --test "<cmd>" --lint "<cmd>" --confirm <name>`.
- **Checks failing on the base branch**: The `test` stage checks the base branch before running work so pre-existing failures are not blamed on the run. Fix the base branch first, then `tandem factory run resume <run-id>`.
- **Budget pause**: Run `tandem factory run usage <run-id>` to see what hit the limit, then either raise caps with `tandem factory run budget <run-id>` and `run resume`, or `run cancel`.
- **Policy denial**: Check `tandem factory permissions show` and the run's `action_commands` (`tandem factory run show <run-id> --json`) to see whether a tool is denied for the target/agent or needs Gate 3 `run approve`.
- **Unsupported host**: Check `tandem/README.md` for supported platforms (`linux-x86_64`, `linux-arm64`, `darwin-arm64`, `darwin-x86_64`, and experimental `windows-x86_64` under MSYS2/WSL); on unsupported hosts, use `TANDEM_RUNTIME=source` with Rust/Cargo installed.
- **Screenshot tool missing (`demo` stage)**: If `ui_changed` is set and the `demo` stage cannot capture PNG screenshots (e.g. Playwright/browser not installed), install the project's screenshot tool or review the `demo` stage log (`tandem factory run log <run-id> <job>`) before resuming.
- **Recovery with `factory doctor`**: If a run or session was interrupted mid-flight (stale runner lock, interrupted job state, or workspace mismatch), run `tandem factory doctor` to diagnose and `tandem factory doctor --fix` to repair safely.

#### Governance

##### What stays yours

> **Governance stance:** Factory Mode accelerates execution; it does not transfer accountability. Teams keep approval, merge, deployment, and compliance responsibility.

Review, merge, deployment, and compliance remain yours: tandem never approves or merges pull requests, never force pushes or pushes to protected branches, and never deploys without explicit Gate 3 approval.

##### What Factory Mode does not do

The six non-goals from the Factory Mode proposal:

1. **No autonomous production deployment by default** (`deploy` is gated behind `--deploy`, a PR, a confirmed deploy command, and Gate 3 `run approve`).
2. **No unrestricted provider execution** (every worker is an interactive CLI in a tmux pane, never headless, with tool allowlists; risky sign-in methods need your explicit confirmation).
3. **No cross-project portfolio optimization** (each Factory Mode run is scoped to one workspace and one target repository).
4. **No self-modifying workflows** (agents cannot edit `workflows/*.yaml`, `.github/workflows/`, `.agent-workspace/`, or `settings.json`).
5. **No fully automatic merge** (tandem opens a PR and hands it off; humans review and merge).
6. **No IDE replacement** (tandem orchestrates CLIs, worktrees, and checks alongside your editor).

##### Known limits

- **Approval boundary & threat model**: The user-only approval boundary (`approval::require_user`: terminal `IsTerminal` check, tmux `@tandem_role` check, derived surface with `--via` removed, `approval_grace_secs` undo window, and audit log) is a guard-rail and audit trail against accidental or prompt-injected agent actions, not a sandbox—it does not stop a deliberately hostile process running as the **same OS user** (which requires OS isolation). See `tandem/README.md` for all five measures, limits, and exit codes.
- **Process termination**: Jobs are stopped with a kill after a grace period and their own child processes may survive.
- **Cost visibility**: Cost is `unknown` unless the provider reports usage or a `price_table` entry exists; `max_cost_usd` is not enforceable for providers that report no usage.
- **Local-only artifacts**: `demo` screenshots and raw local logs (`log.txt`) stay local on the machine and are not uploaded or rewritten by redaction.
- **PR scope & host**: Factory Mode opens at most **one pull request per run** and supports **GitHub only** (`gh`).

##### Your data

- **What tandem sends**: Inspect what each job explicitly sent (`sent_files` in `context_manifest` and byte counts) with `tandem factory run data <run-id>`.
- **What a job can read**: A provider CLI running in the worktree can read any file in the readable target/worktree scope; tandem does not see which files the provider CLI read beyond `context_manifest`.
- **Default exclusions**: `.env*`, `*.pem`, `*.key`, `id_rsa*`, `secrets/**`, and `.git/**` are excluded from `context_manifest` by default. Redaction (`tandem factory redact test <file>`) masks secrets in exported artifacts and audit summaries.

**Governance (`p-018`) & Quality Path (`p-017`) reference:** See `tandem/README.md` for the full CLI reference (`settings get|set`, `run budget`, `run usage`, `run approve`, `run data`, `redact test`, `permissions allow|deny|show`, `audit`, `audit verify`, `checks discover|set|show`, `run evidence`, `run prs`, `run export-specs`, `factory doctor`), stage contracts, and exit codes.

**Auto-update on launch.** Before checking dependencies, `run.sh` checks whether a newer agent-workspace release exists. When one is found, it applies the update (`npx --yes hydrokat/agent-workspace update --yes --no-link --no-update-clis --no-commit`), prints the old → new version and what changed, then re-execs the updated `run.sh`. If the workspace has no `manifest.json` (a dev checkout), if `npx` is not on `PATH`, or if the update fails, launch continues with the installed version.

| Environment variable | Default | Description |
|---|---|---|
| `TANDEM_AUTO_UPDATE` | `1` | Set to `0` to disable the launch-time update check permanently. |
| `TANDEM_UPDATE_SPEC` | `hydrokat/agent-workspace` | npm package spec to update from; set to `owner/repo` or `owner/repo#ref` when running from a fork. |
| `TANDEM_RUNTIME` | `auto` | Runtime mode: `auto` or `binary` (the release binary; exit 4 if it cannot be had), or `source` (build with cargo). |
| `TANDEM_RELEASE_BASE` | `https://github.com/hydrokat/agent-workspace/releases/download` | Base download URL for release binaries and checksums. |

The version check waits at most 15 seconds, so an offline or slow network delays launch by that long at worst; set `TANDEM_AUTO_UPDATE=0` to skip it entirely. Pass `--no-update` for a single-launch opt-out. `--check` reports an available update without applying it. See `tandem/README.md` for the in-session update check that runs while tandem is open.

### Runtime: the release binary

tandem is a native Rust binary, so it starts instantly. `./run.sh` downloads the binary for your platform and version from GitHub Releases and checks it against `SHA256SUMS`. It never builds tandem on your machine unless you ask with `TANDEM_RUNTIME=source`.

A cached binary that reports another version, is not executable or fails `tandem self-check --offline` is deleted and downloaded again, with one retry. If that also fails, `run.sh` stops with exit 4 and the reason. When the release has no asset for your platform, `run.sh` offers the latest stable release, but only after a yes typed at a terminal (`--yes` does not count), and suggests `npx hydrokat/agent-workspace update`.

**Bun and Claude Code.** `run.sh` checks them like the other tools and installs a missing or older one from its official installer after asking (Bun from bun.com, pinned to `TANDEM_MIN_BUN`). Bun is needed by Foundry agents only: without it tandem still starts. `run.sh` then runs `tandem agent-setup`. Inside an agent session (`TANDEM_ROLE` set) `run.sh` installs nothing.

**Supported platforms:**
- `linux-x86_64` and `linux-arm64` (static musl binaries; no glibc requirement)
- `darwin-arm64` and `darwin-x86_64` (macOS 13+)
- `windows-x86_64` (experimental support under MSYS2 / Git Bash with tmux, or the Linux binary inside WSL)

**Binary cache & verification:**
Binaries are verified against `SHA256SUMS` and cached under `${XDG_STATE_HOME:-~/.local/state}/tandem/bin/<version>-<platform>/` with the active version pointed to by `tandem/bin/current`. Stale versions are pruned. Source builds go to `${XDG_STATE_HOME:-~/.local/state}/tandem/build-<workspace>/`, outside the package directory.

**Edited sources:** `update` and every launch use the release binary. If the tandem sources differ from the ones recorded with that binary, `run.sh` says so; `TANDEM_RUNTIME=source` builds and runs them (every launch builds, incrementally).

**Flags and variables:**
- `./run.sh --fetch-only`: downloads, verifies and sets up the binary without checking tools or launching (exit 0 on success, exit 4 on failure). `npx hydrokat/agent-workspace update` runs it. `--fetch-runtime` is the same.
- `TANDEM_RUNTIME=auto|binary|source`:
  - `auto` (default) and `binary`: the release binary; exit 4 if it cannot be had. `binary` does not mention edited sources.
  - `source`: builds with cargo and runs that.
- `TANDEM_RELEASE_BASE`: base URL for binary release archives and `SHA256SUMS`.

`run.sh` needs `git`, `tmux`, at least one of `claude` / `agy` / `opencode` (it offers to install `claude` and `agy` but never installs `opencode`; an installed opencode is only checked against `TANDEM_MIN_OPENCODE`, and an opencode below it is skipped with the update command to run, never a reason to stop), and, only when tandem has to be built from source, `cargo` (run.sh offers to install it through rustup). Rules:

- Missing dependency: asks to install it. Declining stops (exit 2), except that declining one AI CLI is fine while the other is installed.
- Installed but outdated (where a check exists): asks to update; declining continues with what you have.
- Installed but below tandem's minimum version (it may crash): asks again; declining stops (exit 3).
- Prompts default to **No**, show the exact command first, and never pipe an installer to a shell without showing its URL. `claude` and `agy` update themselves and have no check-only mode, so only the minimum-version gate applies to them.
- Exit codes: 0 ok, 2 declined install, 3 declined required update, 4 install/update/config failure, 5 unsupported platform, 6 needs a prompt but stdin is not a terminal.

macOS (Homebrew) is tested; Linux (apt, dnf) is covered by stubbed tests only.

<p align="center"><img src="docs/images/overview.svg" alt="tandem: planner and implementer columns with a status window and quota line below" width="100%"></p>

The window shows the agent sidebar on the left, the agent grid in the main area, and the status window below. The status window features six tabs:
- **Status:** live agent sessions, active claims, repository branches and worktrees, and sprint progress summary.
- **Sprint:** the active sprint in full, tracking capacity vs committed days, task progress, days left, and phase progress in MoSCoW order.
- **Spec:** ongoing specification phases with their branch strategy, progress bar, task status ordered by task id with in-progress marker `▶`, and next-up labelling.
- **Task:** ongoing tasks with objective checklist progress, owning session and pane, heartbeat age, branch, worktree, claimed paths, and next step from `in-progress.md`. Press `Alt+g` to jump to the owning agent's tmux pane.
- **Queries:** non-blocking questions queued by your agents.
- **Web:** enable or disable `tandem-web` with first-time dependency consent, pick the bind IP and source, set the port, toggle the `ttyd` terminal, show or hide the auth token, regenerate it, and open a scannable QR code to connect a phone. Start errors are shown in the pane.
- **Settings:** UI layout preferences (grid columns, rows per page, fill order, sidebar mode) and interactive Reset UI.

Navigate between tabs with `Tab` / `Shift+Tab`, number keys `1-7`, or mouse click; scroll tab content with `↑↓`, `PgUp`/`PgDn`, `Home`/`End`, and the mouse wheel. Global shortcuts `Alt+s` (focus Status window), `Alt+q` (focus Queries tab), and `Alt+,` (focus Settings tab) remain available.

<p align="center"><img src="docs/images/status.svg" alt="Status tab with repositories, branches and worktrees" width="32%"> <img src="docs/images/task.svg" alt="Task tab with ongoing task, claim, and objective progress" width="32%"> <img src="docs/images/queries.svg" alt="Queries tab with an open question" width="32%"></p>

<p align="center"><img src="docs/images/help.svg" alt="Alt+h help popup listing tandem's keys" width="70%"></p>

<sub>The screenshots show a fictional demo project ("acme") with stand-in agents, rendered from a real tandem run. Regenerate them with `cargo build --release --manifest-path tandem/Cargo.toml && python3 docs/screenshots/make_screenshots.py` (needs tmux and python3); a test fails if a screenshot contains a home-directory path.</sub>

**Models** are asked at every launch (no hard-coded defaults). `claude` always runs with `--permission-mode auto`; `agy` runs with `--dangerously-skip-permissions` only if you answer **Yes** to the warning. `opencode` (v2) is optional: tandem offers it when it is on your `PATH`, lists models with `opencode models` (type an id such as `anthropic/claude-sonnet-5-5` if the list is empty), passes the model to opencode through its `OPENCODE_CONFIG_CONTENT` environment variable, and adds `--auto` only if you answer **Yes** to the same warning.

**Save and resume.** tandem autosaves the session (agents, models, folders, layout and each agent's conversation ID) while it runs. After a crash or a clean `Ctrl+Alt+x` → *Save state and exit*, the next `./run.sh` asks whether to resume, which reopens every agent's conversation through `claude --resume` / `agy --conversation`, or to start blank. See `tandem/README.md` → *Save, resume and update*. opencode agents do not resume yet: tandem always starts a fresh opencode session (its session-id handling is not verified), so a restart or resume loses that agent's conversation history inside tandem; use opencode's own `--continue` in a shell if you need it.

**Coordination.** The `agent-coordination` skill (`scripts/coord.py`) lets sessions register, claim spec tasks atomically, send heartbeats, and ask questions without blocking: an agent keeps working outside the blocked scope while the question waits in the **Queries** tab. Planners check running and planned work before planning; implementers claim before coding and use a worktree when another implementer is active. Without tandem, the same skill works from any CLI.

**Not included, on purpose:** a unified chat or prompt routing across CLIs. providers such as Google (Antigravity) restrict or do not support wrapping their CLI inside third-party applications on consumer plans, so tandem only spawns each CLI as you would yourself and never types into or reads its pane. See `tandem/README.md` for the keymap and layout.

## Sibling codebase linking

If you work across multiple repositories, `init` can create symlinks to sibling directories (projects at the same level in your filesystem) under `codebase-symlinks/`. It also generates a `codebase-map.md` that agents read before navigating between repos.

```bash
# Init will prompt: "Link sibling codebases? [y/N]"
npx hydrokat/agent-workspace init

# Or link all siblings automatically
npx hydrokat/agent-workspace init --link-all

# Or skip linking entirely
npx hydrokat/agent-workspace init --no-link
```

---

## Workflow for day-to-day use

```
1. init once          →  npx hydrokat/agent-workspace init
2. open your AI tool  →  Claude Code, Antigravity CLI (`agy`), Codex, opencode, etc.
3. agents are ready   →  the AI reads .claude/ or .gemini/ automatically
4. update when needed →  npx hydrokat/agent-workspace update
5. verify any time    →  npx hydrokat/agent-workspace doctor
```

---

## Contributing

1. Edit canonical files only: `AGENTS.md`, `.agents/agents/`, `.agents/skills/`, `templates/`.
2. Never manually edit generated files under `.gemini/` or `.claude/`. (`.gemini/` contains Antigravity agent files.)
3. After editing base files, run `npx . update` to regenerate outputs.
4. To add a new agent or skill, add it under `templates/agents/` or `templates/skills/` and update `src/data/models.json` with its model assignments.
5. Run `npm test` before submitting.

### Watch mode while developing

Keep one watcher running per suite and wait for its re-run instead of repeating full runs (see `knowledgebase/guidelines/watch-mode-testing.md`). Run the full suites before committing and in CI.

| Suite | Watcher |
| --- | --- |
| Rust (`tandem/`) | `cd tandem && bacon` (`bacon --headless test` for agents; results land in `tandem/.bacon-locations`) |
| Node (`test/`) | `npm run test:watch` |
| Bun (`tandem-web/`) | `cd tandem-web && bun run test:watch` |

Agents use `python3 .agents/skills/test-failures/scripts/watch.py start|wait|results|stop`, which picks the right runner automatically. Install bacon with `cargo install --locked bacon`.

## License

MIT
