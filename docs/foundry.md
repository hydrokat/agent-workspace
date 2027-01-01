# The Foundry

The Foundry is a software factory that takes an idea to production: it checks an
idea, plans it, builds it in pull requests, reviews and fixes them, waits for CI,
merges each one with your permission, then checks staging and cleans up. It is experimental
until its [live canary](#live-canary) has passed. It replaces Factory Mode, which
is deprecated and keeps working until [it can be removed](#removing-factory-mode).

The Foundry is a terminal workspace launched with `./run.sh --foundry` (or
`tandem --foundry`). It opens a **2-pane tmux session**:
- **Left pane**: the **Guildmaster**, your native CLI (`agy`, `claude`, or `opencode`,
  chosen at first start or configured under `[orchestrator]` in
  `.factory/config.toml`). It chats with you and operates the Foundry through
  the Foundry MCP server.
- **Right pane**: the live Foundry Ratatui dashboard (`./run.sh foundry --dashboard`),
  synced in real time over SurrealDB `LIVE SELECT`. Press `Ctrl+g` to switch
  focus between the Guildmaster and the dashboard (auto-zooms below 110
  columns).

```bash
./run.sh --foundry                  # 2-pane Guildmaster CLI + Foundry dashboard
./run.sh foundry --dashboard        # open the dashboard directly
./run.sh foundry --reduced-motion   # no flicker, no walking
```

The redesigned dashboard is organized around:
- **Topbar**: `╔═ FOUNDRY ═╗`, `REPO:` scope filter (workspace + `codebase-symlinks/`),
  tabs `[1] FORTRESS`, `[2] QUERIES` (with pending/processing badge), `[3] SPRINTS`,
  `[4] SPECS`, `[5] TASKS`, `[6] PRS`, `[RUNNING]`/`[PAUSED]`, and `[⚙ SETTINGS]`.
- **Center**: 70% active viewport (the [cave fortress](#the-cave-fortress): `FORGE`,
  `WORKSHOP`, `ARCHIVES`, `TAVERN`, `DEPOT`, `BASTION` connected by the
  `X-REPO SYNC CORRIDOR`, under the surface; or the active secondary tab) and 30% real-time redacted agent logs.
- **Right column**: live host CPU/RAM and token budget telemetry with sprint/spec/task
  jump links, Repositories, Active Agents, and the Contextual Inspector (with
  redacted, bounded PR diff previews).

Every control works interchangeably via **Guildmaster MCP chat**, **mouse clicks**,
or **keyboard-only navigation** (`1`–`6`, `,` Settings, `Space` run/pause, `r` cycle
repo scope, `Tab`/`Shift+Tab` focus ring, `j`/`k`/Arrows, `Enter`, `Esc`). When a
text input is active (`r` reply in Queries, `n` new task, Add Repository, or `CONFIRM`
gate), shortcut keys type literally.

### The reading window

`Enter`, or a click on the selected row, opens an idea, sprint, spec or task in a window.
The Specs, Tasks & Sprints browser of tandem mode opens the same window.

That browser also has **Ideas** (`4`) and **Feasibility** (`5`) tabs in store mode. Ideas are
the ones the Foundry lists; reports are `specs/feasibility/*.md`. There, `c` comments, `Enter`
opens the item to read or edit, and `d` deletes it after `y`. An idea that has a spec, sprint
or tasks is kept. Deleting a report clears the link and verdict on its idea. An edit of a
report must keep its `<!-- feasibility: {...} -->` line.

| Key | What it does |
|---|---|
| `↑`/`↓`, `PgUp`/`PgDn`, `Home`/`End`, wheel | Scroll |
| `c` | Comment |
| `e` | Edit; for an idea, `Tab` moves between title and text |
| `Ctrl+S` | Save the comment or edit |
| `r` | Read the text again |
| `Esc` | Leave the comment or edit, then close; asks before it drops changes |

- **Someone else changed it:** the save is refused and your draft is kept. `Ctrl+R` shows the
  newer text. Saving again replaces it only after you confirm.
- **Read-only texts:** a text with something that looks like a secret, or with control
  characters, can be read and commented on but not edited here.
- **Reviewed specs:** `/build` refuses a spec that changed after its review, so the window
  warns before saving an edit or a comment to one. Run `/plan` to review it again. In a workspace that keeps its plans
  in folders, tandem mode's browser does not show this warning.
- **Tasks without a document**, such as those made with `n`, only have a title to edit.

On a task, `c` in the list and `[CYCLE]` change its status.

### Choosing and answering

When an idea's assessment ends, the log says which idea waits for a direction. Press
`i` for the Inbox and select the idea: its options are listed with numbers. Press a
number or click an option, then `Enter` to confirm it or `Esc` to cancel. Planning
starts, and the last option rejects the idea. `/choose I#1 2` does the same from the
Command Pane, without asking again, and `/choose 2` or just `2` is enough while only
one idea is waiting.

Questions, such as the one `/build` asks when no sprint holds the plan, are in Queries
(`2`). A number or a click answers the selected one at once, and `r` types an answer.
The build then starts, or the task that was waiting runs again. An answer an agent
suggested is only shown, and yours is the one that counts.

### The cave fortress

The six rooms are caverns joined by tunnels. A road leads from the surface through the
`SURFACE GATE` down into them, and agents walk it:

- An agent with work is in its room. An agent without work walks out and waits on
  the surface, with how long it has been idle beside its name.
- Given a task, an idle agent walks back in. The task starts at once: work never
  waits for the walk.
- An agent idle for more than 10 minutes is **despawned**: it leaves the map and the
  agent list. Its record and its logs stay, and work for its role calls it back.
- A new agent, or one called back, walks in from the surface.

The 10 minutes start over when the Foundry is paused or reopened, so time it was
closed does not count. The Guildmaster never leaves. Agents you sent away with
`/dismiss` stay away until you `/wake` them.

A pane too small for the caverns shows the rooms as six boxes. With reduced motion,
agents appear where they belong without walking.

### Staffing

When a task needs a role, the Foundry takes the first of these it can:

1. an idle agent with that role;
2. a despawned agent with that role, called back;
3. a new agent, when fewer than `max_workers` agents are working.

With `max_workers` agents working, the task waits and the Guildmaster shows
`waiting for a free slot`. Nobody is stopped to make room. The Guildmaster follows the
same rules when it spawns or dispatches agents for you, and does not count towards
the limit.

Related skills: `/tandem-mode [tandem|foundry]`, `/foundry-orchestrator`, `/idea`,
`/build`, `/kb-add`, `/kb-ask`, and `/kb-forget`.

It needs a real terminal on macOS or Linux. `TANDEM_REDUCED_MOTION=1` also turns
motion off, keeping the status glyphs. `TANDEM_ASCII=1` draws the glyphs and
sprites with plain characters.

> The dashboard starts the planner for your ideas (see [Ideas](#ideas) and
> [Plan review](#plan-review)) and, once `/build` approves a sprint, the workers
> that deliver it (see [Starting tasks](#starting-tasks)).
> `./run.sh --foundry` (or `tandem --foundry`) opens a tandem session whose main
> window is this dashboard.

## What it never does

- It never merges without your permission: `/merge` or a `Merge` button for one
  request, or [auto-merge](#auto-merge), which is off until you turn it on.
- It never force-pushes, and it pushes only its own `foundry/…` branches to
  `origin`.
- Only you pick a direction, approve a plan, merge or start a hotfix. A terminal
  marked as an agent's changes nothing.
- Agents get no forge token and may not push.
- A merge is tied to the commit that was reviewed.

## The agent's parts

A released `tandem` holds the agent's own script. The rest comes from its
official source: Bun from bun.com, the Claude Agent SDK from npm (at the version
the lockfile pins) and Claude Code from your own install, which `./run.sh`
manages.

```bash
tandem agent-setup   # writes the script and installs the locked packages
tandem self-check    # tandem, Bun, the agent, the SDK and Claude Code, one line each
```

`agent-setup` installs once per version, into `~/.local/state/tandem/agent/`
(or under `XDG_STATE_HOME`), private to you. A script changed since then is put
back before it runs. Claude Code older than the workspace's `TANDEM_MIN_CLAUDE`
is refused; run `./run.sh` to update it. A source checkout needs no setup: it
runs `tandem/sidecar` as it is.

### Gemini roles

Setting a role's model to a Gemini one is all it takes. When the Foundry starts, it
installs what is missing, and runs of Gemini roles wait for that while Claude roles
carry on. macOS and Linux only.

| Part | From | Goes to |
|---|---|---|
| uv, unless yours is 0.13 or later | GitHub, checked against a checksum in `tandem` | `~/.local/state/tandem/antigravity/` |
| Python 3.13 | uv's own builds | the same folder |
| Antigravity SDK, at the locked version | PyPI, checked against `uv.lock` | the same folder |
| `agy`, unless yours is 1.6.4 or later | Google's installer | `~/.local/bin` |

The folder takes about 300 MB and is reused by later releases until the SDK or the
agent's script changes. Your system Python, shell profile and own uv are not
changed, and an `agy` older than 1.6.4 is updated with `agy update`. Nothing is
signed in for you.

```bash
tandem agent-setup --antigravity   # try again after a failed install
```

`tandem self-check` lists the SDK and `agy` when a role uses a Gemini model.

How a Gemini role runs depends on what you have. `/settings` shows it on the
Antigravity line:

| You have | It runs on | Paid by |
|---|---|---|
| a Gemini API key | the Antigravity SDK | the key |
| no key, or one that is rejected before the agent did anything | your own `agy`, after `agy login` | your Google plan's quota |
| neither | nothing: the task waits for you, with the reason | |

A non-planner run on the SDK whose API key is rejected before working, or whose
quota is used up (even mid-task, continuing in the same worktree with a fresh
session), falls back to your signed-in `agy` login. The planner never moves to
`agy`. Short rate limits are told apart from exhausted quota. Turn Gemini on in
the dashboard **Settings → PROVIDERS** (`gemini_sdk_enabled`, `agy_enabled` in
`.factory/config.toml`; both default off in new workspaces). The audit log
records the route of every run and why it was chosen.

**The key.** On macOS, save it under `Gemini API key` in `/settings`: it goes to your
keychain, never to a file, and the screen shows only whether it is set. `Delete`
removes it. Elsewhere, set
`GEMINI_API_KEY` before you start the Foundry. A saved key comes first.

**What `agy` may do** is `agy_permissions` in `/settings`:

| Mode | What it means |
|---|---|
| `sandboxed` (default) | edits only its own worktree, and runs commands in a sandbox |
| `auto` | `agy` decides for itself. In tests it created and overwrote files outside its worktree |
| `skip` | asks nothing and has no sandbox: it can write any file you can, change `.git` and `.factory`, and push. Leave auto-merge off with it |

`auto` and `skip` count as `sandboxed` until you type `CONFIRM`. The Foundry never
picks them itself.

- **The planner needs a key.** `agy` cannot keep it to `specs/` and `sprints/`, so
  without a key, give the planner a Claude model.
- **Leave `.factory/config.toml` alone while `agy` runs.** A run during which it, a git
  hook or the git settings change fails.
- **`.agents/hooks.json`** in a repository stops `agy` runs there, because `agy` runs
  its commands without asking.
- **Google's terms.** The SDK needs an API key; your Google plan cannot pay for it
  directly. Google permits other tools to run `agy` with your own login, for one person
  and one account. Use a paid key for private code: Google may use what you send on an
  unpaid one to improve its products.
- **Quota.** Several workers on one Google plan use up its five-hour and weekly quota
  faster. Lower `max_workers`, or use a key.
- **Cost.** Gemini runs count towards `token_budget`. API-key runs record an
  estimated USD cost from dated per-million-token rates; `agy` runs show as
  covered by your Google plan. Google's bill always decides.

To remove it all, give every role a Claude model, clear the key in `/settings`, then
delete `~/.local/state/tandem/antigravity/`. `agy` is a separate program, so remove it
yourself if you no longer want it.

## Foundry sessions

`./run.sh --foundry` opens the tandem tmux session with the sidebar and status
windows, and this dashboard in the main window. It needs your own terminal: from
an agent's terminal or a script it exits 2 and changes nothing. When another mode
is running in the workspace, you are asked to save and end it, attach to it, or
cancel, which is the default. `--foundry` cannot be combined with `--factory`.

The Foundry starts its own workers, so agents cannot be added to this session.
Quitting it leaves your saved tandem and Factory sessions as they were. If you
quit the dashboard alone, press Enter in its pane to open it again.

## Coming from Factory Mode

The first start in a workspace that has `.agent-workspace/factory/` imports it
once: ideas, runs, open questions and the worker limit. The Factory files are only
read. Approvals, permission grants and sign-in confirmations are never imported,
so confirm them again in the Foundry.

Confirmed check commands are written to `.factory/checks.toml` without
`confirmed_by`. Nothing is pushed until you review the file and add it, or delete
the file. An existing `checks.toml` is never overwritten.

An import that is refused (a symlinked or oversized file, an unreadable log line)
shows why, leaves the dashboard open and is tried again at the next start.

## The screen

At 110 columns or wider the chat takes one third and the fortress two thirds.
Narrower, they are two tabs: press `1` or `2`, or click the tab.

The oldest open question is pinned at the top of the chat, with its task, how
serious it is, its options and how many more are waiting. A digit answers it.

Each dwarf shows a glyph and a label: `@P1` for the planner, `@R1` for the
reviewer and `@A1`, `@A2`… for the other workers.

| Glyph | Plain | Means |
|---|---|---|
| ⚒ | `*` | working |
| 🔍 | `R` | in review |
| ⏳ | `C` | waiting for CI |
| 💬❓ | `?` | waiting for your answer |
| 💤 | `z` | idle or paused |
| 🔥 | `!` | working on through a hotfix |

| Key | Does |
|---|---|
| `Tab` | moves between the input, the chat and the fortress |
| `Enter` | sends the input; in the fortress, opens the selected dwarf's log |
| arrows | in the fortress, select a dwarf |
| `1`–`9` | answers the oldest question, when the input is empty |
| `PageUp` / `PageDown` | scrolls the chat |
| `q`, `Ctrl+C` | leaves |

## Commands

| Command | Does |
|---|---|
| `/idea <text>` | records a new idea and queues it for assessment |
| `/retry <I#n>` | assesses an idea again after a failed or unreadable run |
| `/choose [I#n] <number>` | picks the direction of an assessed idea; the idea can be left out while only one is waiting |
| `/revise <note>` | sends the plan under review back to the planner with your note |
| `/reject` | drops the plan under review, and rejects its idea |
| `/plan [spec]` | marks a spec you wrote yourself ready for planning; on the plan under review, records it as reviewed again |
| `/build [sprint]` | approves the plan under review, in its sprint; offers to make one when there is none |
| `/hotfix <what>` | interrupts the work for a fix |
| `/merge <#pr\|!mr>` | checks a request live, then merges it, or says why not and offers what to do |
| `/force-merge <#pr\|!mr>` | `/merge`, going straight to the risks when the request is not ready |
| `/status` | prints the factory, sprint, slots and open requests |
| `/prs` (or `p`) | lists the requests with their merge-ability and Merge buttons |
| `/activity` (or `a`) | shows what agents, CI and the host are doing |
| `/logs <slot\|@A1>` | shows the end of a worker's log, redacted |
| `/inspect <slot>` | the same as `/logs` |
| `/abort` | after you type `yes`: drops the plan being made or reviewed, or pauses the sprint |
| `/cancel-sprint` | after you type `CONFIRM`: ends a running or stuck sprint and keeps its work |
| `/wake <dwarf>` | calls a dwarf back from Quarters |
| `/dismiss <dwarf>` | sends a dwarf to Quarters |

Plain text answers the oldest open question. With no question open and a
feasibility card waiting, a number picks that option and other text is a note on
the idea. Otherwise plain text records a new idea, as `/idea <text>` always does.
A dwarf is named by its name, its first name or its slot (`@A1`).

A paused sprint starts nothing and is not verified. Its running workers save
their sessions and their tasks go back to the queue with their worktrees kept,
as when you quit the dashboard. `/build` resumes it.

`/cancel-sprint` ends a sprint that is running, verifying or cleaning up, paused
or not. It first says what it will do. It stops the sprint's agents and waits for
them, then puts every task without a pull or merge request back in the queue and
marks its task file `Pending`, dismisses the sprint's questions and leaves the
Foundry idle. Its staging and cleanup questions are removed, so a later run of the
sprint asks them again. Branches, worktrees
and open requests are not touched, and the reply names them. To run the work
again, `/plan <spec>`, then `/build`. While a hotfix is running, finish it first.
If the agents do not stop within a minute, the sprint is only paused: run the
command again.

Only you can run these. In a terminal marked as an agent's (`TANDEM_ROLE`,
`TANDEM_SESSION_ID` or `TANDEM_FACTORY_IDEA`), nothing is changed.

## Statuses

| What | Statuses, in order |
|---|---|
| Factory | `IDLE`, `IDEA_INTAKE`, `PLANNING`, `PLAN_REVIEW`, `EXECUTING_SPRINT`, `VERIFYING`, `CLEANUP`; `HOTFIX_PREEMPT` while a hotfix interrupts |
| Idea | `INBOX`, `ASSESSING`, `ASSESSED`, then `CHOSEN` or `REJECTED` |
| Task | `QUEUED`, `CODING`, `PR_OPEN`, `IN_REVIEW`, `REMEDIATING`, `WAITING_CI`, `MERGE_READY`, `MERGED`; `BLOCKED_USER` waits for you, `FAILED` is given up |

## When the Foundry asks you

A question is answered from the chat. Those marked critical or destructive always
come to you; the others may first be answered from the knowledgebase. It asks,
among other times:

- when review rounds pass `review_cycle_cap`, or CI fixes pass `ci_fix_cap`;
- when an agent's run fails, with the reason;
- when a CI runner, not your code, is the problem;
- when a staging check fails on something no task can fix, such as a hotfix;
- when a plan has been revised five times, or the planner cannot decide;
- when a crash or a cleanup leaves something only you should delete or push.

A question never stops the work that does not depend on it.

## Where the data lives

`.factory/` holds a SurrealDB (SurrealKV) database, `state.db`, and is ignored by
git. Specs, sprints and task files stay the Markdown source of truth: they are
read into the database when the dashboard starts, and status and checklist
changes are written back to them. The screen follows the database live.

The database records its layout version. A `.factory/state.db` written by
tandem 1.33.0 or earlier is upgraded to version 2 the first time a newer tandem
opens it, in one transaction, and the upgrade is recorded in the audit log. If
anything in it cannot be read, nothing is changed and the dashboard does not
start. Task statuses become the delivery statuses:

| 1.33.0 | Now |
|---|---|
| `PENDING` | `QUEUED` |
| `IN_PROGRESS` | `CODING` |
| `BLOCKED` | `BLOCKED_USER` |
| `DONE` with an open pull request | `PR_OPEN` |
| `DONE` with a merged pull request, and `MERGED` | `MERGED` |
| `DONE` with no open pull request | `CODING`, so it is published again |
| `FAILED` | `FAILED` |

A task marked Done in its Markdown file counts as merged: the Foundry does not
deliver it again.

### Worktrees and branches

The Foundry works on the target repository only through git worktrees under
`.factory/worktrees/`:

- `coding/<sprint>-<task>` on the branch `foundry/sprint-<sprint>/<task>`, one
  per task;
- `wt-hotfix-<id>` on `foundry/hotfix-<id>`, for a [hotfix](#hotfixes);
- `review/pr-<n>`, detached at the pull request's head, for a reviewer that
  writes nothing.

Its git never runs the repository's hooks or `core.fsmonitor` command and never
uses a remote on local disk, whatever the repository's config says
(`core.hooksPath=/dev/null`, `core.fsmonitor=false`, `protocol.file.allow=never`).
A WIP checkpoint commits every change in a worktree with `--no-verify`. A rebase
that conflicts is aborted, and the files in conflict are listed. Only `foundry/…`
branches are ever deleted.

### Starting tasks

While a sprint is executing, the dashboard hands its ready tasks to coders: a
task whose dependencies are merged and whose paths no unmerged task holds. A
path is compared by its fixed part (`src/**/*.rs` is `src`), and a task that
lists no paths runs alone. Coders run side by side, up to `max_workers`,
and agents are [spawned when none is free](#staffing); a reviewer and an integrator slot are kept free only while
requests wait for them. A task that waits for your answer frees its slot, so
the others carry on, and the answer puts it back in the queue. Each coder gets
its own worktree. The slot shows what the coder last said it was doing, and its token use is
added to the budget. Quitting the dashboard asks running coders to save their
session and stop. A task whose worktree cannot be created is marked failed and
its slot is freed. The tasks come from the one repository linked to the
workspace, or from the workspace itself.

### From a finished task to a pull request

When a coder finishes, the Foundry takes the task to a pull request that is
ready to merge, and stops there. It is merged when you run `/merge`, or by
[auto-merge](#auto-merge) if you turned it on.

1. The host runs your confirmed checks in the task's worktree. If they fail,
   the coder gets their output and fixes it, and nothing is pushed.
2. The work is committed with hooks turned off and pushed to the task's
   `foundry/` branch. The first push opens the pull request against
   `base_branch`, or against the branch the repository has checked out.
3. A reviewer reads the pushed commit in a read-only checkout. Only that
   reviewer's verdict on that commit counts. If it asks for changes, its
   findings are posted on the pull request, the coder fixes them, and the
   loop starts again from step 1. If the branch moved to a commit the Foundry
   did not push, the verdict is dropped and you are asked.
4. The Foundry waits for CI on the reviewed commit. A failure's log goes to the
   coder, and the loop starts again. A runner problem is re-run once first.
5. When CI is green on the reviewed commit, the task is ready to merge and a
   card in the chat says so.

The task stops and asks you, with the last failure quoted, when an agent's run
fails, when the review
still asks for changes after `review_cycle_cap` fixes, when checks or CI still
fail after `ci_fix_cap` fixes, or when anything else stops the loop. Its slots
are freed while it waits.

Without a base branch, or without an `origin` on GitHub or GitLab, the
dashboard says that no pull request will be opened, and tasks stop after
coding.

The confirmed checks live in `.factory/checks.toml`. Each command is a list of
arguments and never a shell line. The file is read before every push, and the
checks run only when `confirmed_by` is set:

```toml
confirmed_by = "you"
timeout_secs = 900
network = false # default; set true only when tests need remote access
test = [["cargo", "test"]]
lint = [["cargo", "clippy", "--all-targets", "--", "-D", "warnings"]]
```

Without the file, CI is the only check. A file that is unconfirmed, a link,
over 64 KiB, has an unknown key, or runs a shell stops the task with a
question, since no coder can fix it.

#### Host check sandbox and limits

Foundry host checks run inside an operating system sandbox (`sandbox-exec` on
macOS, `bwrap` on Linux):

- **Allowed writes:** the task worktree, a per-run private temporary folder
  (outside the worktree), and narrow build caches (`~/.cargo/registry`,
  `~/.cargo/git`, `~/.npm`, `~/.cache/{pip,go-build,yarn,pnpm}`). `~/.cargo/bin`,
  the worktree's `.factory` and `.git` file, and the repository's shared `.git`
  folder stay read-only. `~/.cargo/config{,.toml}` and
  `~/.cargo/credentials{,.toml}` are blocked.
- **Blocked reads and IPC:** the rest of your home folder (including `~/.ssh`,
  `~/.config/gh`, and `~/.local/share`), macOS keychain/LaunchServices/AppleEvents/
  pasteboard Mach services, and Unix domain sockets (such as the SSH agent
  socket). Toolchains (`~/.rustup`, `~/.cargo/bin`, `~/.nvm`, `~/.pyenv`,
  `~/.local/bin`, `~/.asdf`, `~/.volta`, `~/.fnm`) are mounted read-only.
- **Network:** off by default (`network = false`), allowing only loopback
  (`127.0.0.1` / `::1`). Set `network = true` in `.factory/checks.toml` only
  when checks must download dependencies, connect to a remote test server, or
  test connectivity.
- **No working sandbox:** if the runtime probe detects no working sandbox
  (for example on Windows, or on Linux where `bwrap` is missing or blocked by
  user-namespace policy), the Foundry does not block the task. It runs the
  checks unsandboxed, records `sandbox=unsandboxed` in `sandbox.log` and the
  `delivery.checks` audit event, and posts a `StatusNote` warning card.
- **Timeouts:** kill the whole process group inside the sandbox.
- **Audit and failure hints:** each run records `sandboxed`, `sandbox`, and
  `network` in `sandbox.log` and the `delivery.checks` audit event. Failures
  matching permission/sandbox errors include a `[sandbox]` hint so a coder is
  not asked to rewrite honest code.

**Known limits and history:**

- Releases **`v1.35.0` through `v2.3.0`** ran Foundry host checks unsandboxed.
- The **staging probe** (`verify.rs`, running your command on merged code) and
  deprecated **Factory Mode** checks still run unsandboxed.
- macOS `sandbox-exec` is deprecated by Apple (still enforced on macOS 27),
  uses no PID namespace (so a `setsid()`-detached grandchild can outlive a
  timeout kill), and relies on path/Mach denials rather than a full mount
  namespace.
- Linux `bwrap` may be missing or restricted by unprivileged user namespace
  settings (e.g. AppArmor). Live Linux `bwrap` execution still needs verification
  on a Linux host or CI runner.
- Windows has no OS check sandbox yet.
- The live Foundry canary has not run yet (see [Live canary](#live-canary)).

### Verifying staging

When every task of the sprint is merged, the Foundry moves to `VERIFYING` and
checks staging before the sprint is cleaned up. Each check is a `deploy_run`
record.

1. With `deploy_workflow` set in `[staging]`, it waits for that workflow's next
   run on the base branch, for 30 minutes at most. A run an earlier check
   already judged does not count.
2. It probes the deployment. With `health_url`, it runs a fixed `curl` against
   it: http or https only, no redirects, failing on an HTTP error and stopped
   after `timeout_secs`. With `probe_argv`, it runs that command instead, but
   only after you allow it. The first time, a question asks you to, and the
   command never runs until you answer `Run it`.
3. A healthy deploy records the sprint's staging URL, marks its pull requests'
   staging as passed and moves the Foundry to `CLEANUP`.
4. A failed deploy or probe, or one that times out, adds a
   `T-DEPLOY-FIX-N` task to the sprint's phase with `specs.py new-task`. The
   failure's log goes in its description, redacted and quoted as data. The
   sprint goes back to work, and once the fix is merged, staging is checked
   again.
5. After three deploy fixes, the next failure becomes a question for you instead
   of a fourth fix. Answer `Let the Foundry try again` to check once more, or
   `Leave it to me`.

Without a `[staging]` table the check is skipped: the chat says so, and the
sprint goes to cleanup with its staging marked not configured.

### Cleaning up

In `CLEANUP` the dashboard cleans the sprint up on its own:

- it removes the sprint's worktrees, `coding/<sprint>-<task>` and the
  `review/pr-<n>` checkouts of its pull requests;
- it deletes the sprint's `foundry/…` branches, locally and on the remote;
- it never deletes the base branch, or a branch whose pull request is still open,
  even when you waive the delivery gate;
- it never follows a link, and touches nothing outside `.factory/worktrees/`.

The audit log lists every worktree removed and every branch kept. If the
repository's `git status` is not clean afterwards, or a worktree is left under
`.factory/worktrees/`, the Foundry stays in `CLEANUP` and asks you about what is
left. Answer `Clean up again` once you have dealt with it, or `Leave it to me`
to stop it trying.

### After a crash

When the dashboard starts, it first recovers from whatever the last one left:

1. Every slot a dead run held is freed. The process id it recorded is written to
   the audit log, and the process is never signalled: the number may belong to
   another program by now. An agent worker stops by itself when the dashboard
   that started it goes away.
2. Runs still marked started are closed: `PREEMPTED` when their task's worktree
   held work, `FAILED` otherwise.
3. Every task that was in flight goes back to the queue. Its worktree is
   kept, with any unsaved work in a checkpoint commit. A task whose worktree is
   gone starts again from its branch.
4. Worktrees under `.factory/worktrees/` that belong to no task are removed when
   they hold nothing. One that holds work gets a checkpoint commit, is kept, and
   becomes a question for you. Review checkouts are always removed.

## Hotfixes

`/hotfix <what>` interrupts the work for one fix. Only you can start one, and at
most three can be stacked.

1. Each running worker is asked to save its work, and stopped if it does not
   answer in time. What it left is committed as `wip: preempt checkpoint`.
2. The sprint is paused, and the hotfix becomes a sprint of one task, `t-001`,
   coded in `.factory/worktrees/wt-hotfix-<id>` on `foundry/hotfix-<id>`.
3. The hotfix goes through the same checks, review and CI as any task, waits for
   your `/merge` (or auto-merge), then staging and cleanup. A failed staging check asks you at
   once, since a hotfix has no plan to add a fix task to.
4. After the cleanup the interrupted sprint resumes. A paused task that was not
   pushed yet is rebased onto your local base branch, and a conflict goes to its
   coder. A pushed branch is left as it is, because the Foundry never
   force-pushes.

The Foundry does not fetch: pull the base branch after `/merge` if the resumed
tasks should start from the merged hotfix.

## Pull and merge requests

GitHub is read through `gh` and GitLab through `glab`, whichever the `origin`
remote points to. Set `TANDEM_GITLAB_HOSTS` for a self-hosted GitLab. Requests
are checked every 30 seconds and shown in the strip under the fortress:

| Badge | Means |
|---|---|
| `[✔]` | CI passed |
| `[✖CI]` | CI failed |
| `[⏳CI]` | CI still running |
| `[⏸Runner]` | waiting for your answer about a CI runner problem |
| `[merged]`, `[closed]` | no longer open |

The Foundry pushes only its own `foundry/…` branches, to `origin`, and never
forces a push. Titles, descriptions and review comments it posts are redacted
and capped at 64 KiB, and failed CI logs it reads are redacted and cut to their
last 256 KiB. A review is posted as a comment headed by its verdict, because a
forge refuses an approval from the request's own author. A merge is always tied
to the commit that was reviewed, and a refusal (branch protection, for example)
is reported as it is, never retried with an admin override. Set `forge` in
`.factory/config.toml` to `github` or `gitlab` when `origin` does not say which
one it is.

### Merging with `/merge`

Type `/merge #42` (or `!42` for GitLab) to merge a request. Only requests the Foundry opened are
accepted. The request is checked against the forge then and there, never from
what the dashboard last saw:

- **Ready**: the review passed for its current commit, every CI check on that
  commit passed, and the forge reports no conflict, no draft and no rule holding
  it back. Staging counts only once it has failed, because a sprint's staging
  runs after its requests are merged. The dialog shows this evidence, and Enter
  merges it, tied to the commit that was checked. If the request gets a new
  commit in the meantime, nothing is merged and it is checked again.
- **Not ready**: the dialog lists every reason and asks how you want to proceed.
  It offers only the steps that fit the reasons:
  1. *Wait for CI, then ask me again*: a card says when CI finishes ("ready to
     merge" or "CI failed"). Waiting does not merge it. The wait survives a
     restart and ends after 6 hours.
  2. *Fix it*: the failed CI log or the review's findings go to the task's coder,
     and the task comes back through checks, review and CI. Past the CI-fix cap,
     one extra cycle is allowed and recorded.
  3. *Run the review again*, when the review is missing or of an older commit.
  4. *Re-run the failed CI jobs*.
  5. *Merge anyway: I accept these risks*: lists every gate you skip and needs
     `MERGE` typed.
- **Blocked**: a conflict, a draft, branch protection (such as a required
  approval), or a request that is closed or already merged. Nothing offered
  merges it. You can wait for the approval, or have a coder rebase the branch to
  fix a conflict. The dialog shows the request's link.

`/force-merge` runs the same check and goes straight to the risks when the
request is not ready. No agent can do either: they work only from the dashboard's
own keyboard. Every merge is recorded in the audit log, with the commit, the
verdict and any gates you skipped.

The dashboard's `PRS` tab has two buttons for the same thing. `[APPROVE]` records
your own review of the request's current commit, which is the review `/merge`
reads; it posts no approval on GitHub or GitLab. It asks for `CONFIRM` first when
the reviewer still has findings open on that commit, when nothing has reviewed
it, or when it is newer than what the screen showed. A new commit makes the
approval outdated. `[MERGE]` runs the same check as `/merge`
and merges only a **Ready** request; otherwise it says why. What the forge holds
back, such as a required approval, stays held back. A request merged anywhere
else, on the forge for one, also finishes its task.

### Auto-merge

Auto-merge lets the Foundry merge its own requests without asking you each time. It
is off by default. Turn it on under `Auto-merge` in `/settings` and type `CONFIRM`;
writing `auto_merge = true` in `.factory/config.toml` alone does nothing. It also
covers requests that are ready at that moment.

It merges a request only when `/merge` would call it **Ready**: the review passed for
the current commit and every CI check on it is green. A check that CI skipped counts
as passed. It merges one request each time it asks the forge, tied to the commit that
was checked, and the chat says `Merged automatically: …`.

Everything else still waits for you, with a card that says why and the `/merge`
command to use:

- a failed check, a conflict, a draft or a missing approval;
- a request with no CI checks at all;
- a task with an open question, also one an agent has only suggested an answer to;
- a merge the forge did not confirm. It is tried once for each commit.

It never skips a gate. It merges only requests of the sprint that is running, so
nothing is merged while the sprint is paused. What a cancelled sprint leaves open
stays yours to merge, also after you build that sprint again. Agents cannot resolve a question that holds a merge, or
set a task to `MERGE_READY` or `MERGED`. Turning it off takes effect at once.

### Merge-ability and activity

Each open request in the status strip carries a badge, from the same verdict
`/merge` uses: ready, CI running (jobs finished out of all), CI failed (the
job), review, changes requested, conflicts, needs approval, draft or merged.
`TANDEM_ASCII=1` writes them in plain characters. The strip also counts the
requests that are ready for you ("1 to merge"). The dashboard asks the forge
every `ci_poll_secs`; a request the forge fails on is asked less often until it
answers again, and keeps its last badge, marked "forge unreachable".

`/prs`, `p` or a click on the strip's requests opens the list, with when each
was last checked. `Enter`, `m` or a click on `[ Merge ]` (`[ Merge… ]` when
not ready) opens the `/merge` check; nothing merges from the list itself. `l`
opens the coder's log. Ready cards in the chat carry the same button.

`/activity`, `a` or a click on the CI room opens what is running now: each
agent's task, time and latest tool calls (from its redacted log; a finished run
stays for five minutes), the CI jobs of each open request with `[ Fix it ]` and
`[ Re-run ]` on failed ones, and the host's last 20 pushes, requests, comments
and merges. In a narrow window `Tab` switches between the three.

## Ideas

An idea gets the next number, `I#1`, `I#2` and so on, and waits in a queue. The
planner assesses one idea at a time with the `feasibility` skill and saves the
report in `specs/feasibility/`. While it works, the chat shows
`Assessing I#1 "…" (planner @P1)`. Then the idea's card appears:

```text
[FEASIBILITY] I#1 add dark mode to the web dashboard
Verdict: Feasible — the theme already lives in one stylesheet · effort M
Risks: Theme tokens are duplicated in 3 files
  [1] CSS variables + toggle (recommended)
  [2] Tailwind dark: classes only
  [3] Reject the idea
```

The card is read only from the report's fixed parts: its `<!-- feasibility: … -->`
line, the **Verdict** and **Effort** lines, the Approaches table and the Risks
list. The recommended approach comes first. A report that is missing any of them,
is a link, is larger than 256 KiB or was not written in `specs/feasibility/` is
not read: an alert says why, and `/retry I#1` assesses the idea again. No choice
is ever guessed.

In the dashboard, pick an option in the Inbox (see
[Choosing and answering](#choosing-and-answering)). On the older full screen, press a
number on an empty line. Only you can pick: a pick from
an agent's terminal is refused and recorded as `orchestrator.refused`. The last
option rejects the idea. Any other option reserves the next phase id (one past
every `p-###` folder in `specs/` and every id already reserved) and starts
planning it. Every pick is recorded in the audit log with the option's text.

## Plan review

After a pick, the planner writes the phase with the `foundry-planner` skill:
`specs/p-###-<repo>/` with its `impl.md`, its task files and `tasks.json`, the
task manifest. tandem then checks the phase before you see it:

1. `specs.py lint` passes on it.
2. `tasks.json` has no unknown fields, at most 200 tasks and at most 256 KiB, and
   is a plain file. Every entry matches a task file (title, Affected Paths,
   Depends On and Verify), every task file has an entry, and no path leaves the
   repository.
3. The tasks depend on each other without a cycle, and the sync imports them.

When all of that passes, the plan's card appears and the Foundry waits for you:

```text
[PLAN REVIEW] p-046-web · 3 tasks · DAG ok
  + added t-002 Toggle in the header  [web/src/header]  needs t-001
  ~ changed t-003 title: "Docs" → "Docs and screenshots"
  - removed t-005 Screenshots
  /build builds it (you merge each PR) · /revise <note> · /reject
```

The card lists what changed since the version you last reviewed: tasks added,
removed or changed, at most six lines and then how many more. Otherwise the chat
lists every problem it found, and the plan stays out of review until
`/revise <note>` fixes it or `/reject` drops it. The tasks are always read from
the task files; `tasks.json` only confirms them.

`/revise` and `/reject` are yours alone: an agent's are refused and recorded as
`orchestrator.refused`. Each revision is recorded as `plan.revised` with your
note and a hash of the plan. A plan can be revised five times; the sixth
`/revise` is refused and a question asks whether to build it as it is, reject it
or edit its files yourself. The planner's Open Questions in `impl.md`, and any
decision it cannot take alone, become questions in your inbox, each asked once.

### Building a reviewed plan

`/build` starts only the version you reviewed. It compares the SHA-256 of every
plan file (`impl.md`, the `t-###.md` task files and `tasks.json`) with the ones
recorded at review. A file edited, added or removed since then stops it:

```text
! p-046-web changed after review: t-002.md. Review it again with /plan, or /revise <note>.
```

`/plan` shows the plan as it is now and records that version as reviewed.

The plan must be in a sprint. When its tasks already belong to one that is not
closed, `/build` starts it. Otherwise a question asks first, and nothing changes
until you pick yes:

```text
p-046-web is in no open sprint. Add it to s-030-current (1.5 days of work)?
It takes s-030-current from 4.0 to 5.5 of 5.0 days. That is over capacity.
  [1] Yes, add p-046-web to s-030-current
  [2] No
```

With no open sprint, it offers to create a one-phase sprint instead. Over
capacity is a warning, not a block. A locked sprint is never changed: `/build`
says so, and you unlock or close it first. The work is counted as `sprints.py`
counts it, half a day per task not merged.

On yes, tandem runs `sprints.py create` or `add-phase` itself, with a fixed list
of arguments and no shell, so the files are the ones the `pm-*` skills write.
Then it imports them and starts the build. If any step fails, tandem removes the
new sprint folder or puts the sprint file back, restores the tasks, says why, and
the plan stays in review. Only you can answer: a pick from an agent's terminal is
refused.

## Agent runs

This section is about Claude roles; for the others see [Gemini roles](#gemini-roles).

Each worker runs as one agent run in `tandem-agent`, a small Bun program in
`tandem/sidecar/` built on the official Claude Agent SDK. tandem looks for it in
this order: the one `tandem agent-setup` installed (see
[The agent's parts](#the-agents-parts)), the program named by
`TANDEM_AGENT_SIDECAR`, then `tandem/sidecar/src/main.ts` in a source checkout.
It needs `bun` and Claude Code (`claude`) on the `PATH`; when one is missing, the
run is refused with a message saying how to install it. A run signs in the way the
`sign_in` setting says, and a run that reports another sign-in fails.

What an agent gets:

- **Its environment** is a short allowlist, not yours: `PATH`, `HOME`, `USER`,
  `LANG`, `LC_*`, `TMPDIR`, the sign-in variables and the run's own
  `TANDEM_RUN_*` values. It never sees `GH_TOKEN`, `GITHUB_TOKEN`, `GITLAB_TOKEN`
  or your SSH agent. `gh` and `glab` see an empty config folder, git never asks
  for credentials, and `TANDEM_ROLE=worker` marks it as an agent, so the commands
  that are yours alone refuse it.
- **Its tools** are checked by tandem. Reading is allowed. Files may be written
  only inside the task's worktree, never under `.claude`, `.git` or `.factory`,
  and never `.mcp.json`. Commands may not push, change remotes or git
  credentials, run `gh` or `glab`, or `rm -r` the worktree, your home folder or
  `/`, including inside `sh -c`, `eval` or `$( )`. Reviewers write nothing.
  Web fetches are refused.
- **Its store access** is the socket and token in `TANDEM_RUN_SOCKET` and
  `TANDEM_RUN_TOKEN`, which its progress reports (the Foundry's `act`
  subcommand) use.

A run ends `SUCCESS`, `FAILED` or `PREEMPTED` in its `worker_run` record. A
failed run names why, such as `deadline`, `budget`, `api_key_source`,
`invalid_output` or `line_too_large`. A run that goes past its deadline (an hour
by default), or past its token budget, is stopped in steps: it is interrupted,
then closed, then sent SIGTERM and finally SIGKILL, with every process it
started.

Every agent's prompt carries the escalation policy:

- An agent fixes compiler, lint and test failures, review findings, merge
  conflicts, CI failures and staging configuration on its own, and never asks
  about them.
- It stops and asks, with 2 to 8 short options, before a destructive schema or
  data change (`DESTRUCTIVE`), or before an authentication or security boundary
  change, a breaking public API change or a paid dependency (`CRITICAL`). It
  also asks about business rules that contradict each other (`ESCALATED`).

The question is linked to its task, keeps at most nine options of 200
characters, and blocks only that task: its slot is freed and other tasks keep
going.

- An `ESCALATED` question is first looked up in `knowledgebase/` and `docs/`.
  If they settle it, the question is answered from there, with the files cited.
- A `DESTRUCTIVE` or `CRITICAL` question always waits for you.
- Your answer, or the knowledgebase's, puts the task back in the queue in the
  worktree it already has, with the question and answer in its next prompt.
- An agent cannot answer or dismiss a question. A dismissed question fails its
  task.

### The planner

The planner is the agent that assesses an idea, writes its plan and revises it.
One planner runs at a time, in the workspace root, on the planner slot (`@P1`).

- It writes only under `specs/` and `sprints/`. When either is a link rather than
  a folder, the planner does not start.
- Its only commands are `python3` with `specs.py`, `sprints.py` or the explain
  skill's `locate.py`, as one plain command: no `;`, `|`, `$`, redirection or
  globbing.
- Your idea and notes reach it with secrets redacted and control characters
  removed, marked as your text rather than instructions.
- Before and after each run tandem reads `git status`. A change anywhere else,
  even to a file you had already changed, fails the run as `outside_roots` and is
  listed in the audit log. Nothing is undone for you: look at the listed files and
  keep or revert them yourself. Your own changes from before the run do not
  count.

## Tokens and cost

Every agent run writes one `token_ledger` row per model it used, with input,
output and cache tokens, the execution route (`claude`, `sdk`, or `agy`), and
how the cost was obtained (`reported`, `estimated`, `plan`, or `unknown`).

- **Claude** records the exact cost Claude Code reported.
- **Gemini API key (`sdk`)** estimates cost from dated rates in
  `tandem/src/foundry/runner/prices.rs` (effective dates and the last-checked
  date live beside each entry, including thinking tokens billed as output,
  cached input discounts, and scheduled cache-write and model rate changes).
  Unknown models show `cost unknown`, never `0`. Override or add entries in
  `.factory/config.toml` with `[[gemini_prices]]` without waiting for a
  release. **Google's bill always decides.**
- **Gemini `agy`** shows as `Google plan` (no API charge). When a run switches
  from the SDK to `agy`, each part is recorded under its own route.

The footer adds up the tokens and cost of recorded worker runs (marking Gemini
estimates with `~` and `(estimate)`), and warns at 80% (yellow) and 95% (red)
of `token_budget` in `.factory/config.toml` (500 000 by default; see
[Settings](#settings)). `Sprint` counts the current sprint, `Session` what was
used since the dashboard opened. The limit only warns; it stops nothing.

## Settings

`.factory/config.toml` is written with commented defaults the first time the
Foundry starts, readable only by you. An older workspace keeps its values: the
stored worker limit and a `.factory/budget.toml` `token_limit` are copied in once.
After that the file is what counts.

`/settings` edits the sign-in, the models, the Gemini API key, what `agy` may do,
auto-merge, `max_workers`, `token_budget` and the two caps from the dashboard. Arrows move and change, digits and Enter set a
number, Esc closes. Every change is checked, audited and refused from an agent's
terminal. Sign-in and models apply to the next agent run; limits apply when the
Foundry is next opened.

| Key | Default | Allowed |
|---|---|---|
| `sign_in` | `"api_key"` | `"api_key"` (`ANTHROPIC_API_KEY`), `"bedrock"`, `"vertex"`, `"subscription"` (Claude login) |
| `[models]` | each role's own | `planner`, `coder`, `reviewer`, `integrator`, `hotfixer`: a model the Foundry knows |
| `max_workers` | 5 | 1 to 16 agents working at once, the integrator included and the Guildmaster not |
| `token_budget` | 500000 | 1 to 1 000 000 000 tokens a sprint |
| `review_cycle_cap` | 3 | 1 to 10 review rounds before a pull request waits for you |
| `ci_fix_cap` | 3 | 1 to 10 tries at fixing CI before a pull request waits for you |
| `ci_poll_secs` | 30 | 15 to 600: how often the dashboard asks the forge about open pull requests |
| `forge` | `"auto"` | `"auto"` (read from `origin`), `"github"`, `"gitlab"` |
| `agy_permissions` | `"sandboxed"` | what `agy` may do without asking. `"auto"` can overwrite files outside the worktree and `"skip"` blocks almost nothing; both count as `"sandboxed"` until you confirm them |
| `auto_merge` | `false` | `true` merges requests that passed everything, once you confirm it; see [Auto-merge](#auto-merge) |
| `[orchestrator]` | none | `cli` (`"agy"`, `"claude"`, `"opencode"`) and optional `model` for the Guildmaster in the left pane |
| `theme` | `"foundry"` | `"foundry"`, `"phosphor"`, `"ice"`, or `"crimson"` |
| `show_bubbles` | `true` | show what agents say in the caverns |
| `show_trails` | `true` | show the trails agents leave as they walk |
| `show_packets` | `true` | show animated packets in the X-Repo Sync Corridor |
| `auto_assign` | `true` | automatically assign ready tasks in Foundry |
| `base_branch` | the repository's default | a plain branch name |
| `checks_file` | every check the forge reports | a file in the repository listing required checks |
| `[staging]` | none | `deploy_workflow` (a `.yml` file name), `health_url` (https, or http on localhost) or `probe_argv` (an argument list, never a shell line), `timeout_secs` (1 to 300, default 120) |

An unknown key, a value out of range, a symlink or a file over 64 KiB stops the
dashboard with an error naming the key. The file never holds a token or password,
and `/settings` refuses a value that looks like a key, except in the Gemini API key's
own field, which saves to your keychain.

Claude's terms do not allow claude.ai login for agents built on the Agent SDK, so
no agent starts with `sign_in = "subscription"` until you type `CONFIRM` in
`/settings`.

## Your dwarves

To rename a dwarf before the workspace's first start, create
`.factory/personas.toml`:

```toml
[slots.1]
name = "Mim Coppervein"
role = "Master of Forges"
```

Names are stored when the slots are first created, so later edits do not rename
existing dwarves. The technical role under each name is fixed.

## Writing idle activities

Idle and dismissed dwarves play small scripts from
`.factory/idle-activities/*.toml`. Twelve are written there on first start, and
files you add are picked up while the dashboard runs. They use no tokens and run
nothing. The fields, tokens and limits are in
`.factory/idle-activities/README.md`
([shipped copy](../templates/foundry/idle-activities/README.md)).

```toml
id = "counting-gems"
name = "Counting gems"
room = "quarters"
icon = "💎"
weight = 5
min_repeat = 1
max_repeat = 2
participants = 1

[[steps]]
duration_ticks = 40
frames = ["🧔💎", "🧔✨"]
bubble = "{prs_merged} merged, and twice as many gems."
```

## Worker logs

`/inspect <slot>`, a click on a dwarf, or `Enter` on the selected one shows the
last 500 lines of its latest run from `.factory/logs/` (`<run>.ndjson`, readable
by you alone). Secrets are removed before a line is written, and secrets and terminal
escape codes are removed before anything is drawn. `Esc` closes, the arrows and
`PageUp` scroll, and `End` follows the tail again.

## Offline tests

`cargo test --test e2e_factory` drives the whole flow with scripted agents, a
fake forge and a local remote, so it needs no network and no tokens. CI runs it
with the network turned off, as "Foundry offline E2E". It covers:

| Test | What it shows |
|---|---|
| `e2e_happy_path_stops_at_merge_ready_without_merging` | nothing merges by itself while auto-merge is off |
| `e2e_happy_path_full_delivery` | idea to merged, verified and cleaned up |
| `e2e_review_remediation_loop` | review findings are fixed and reviewed again |
| `e2e_ci_failure_auto_fix` | a CI failure is fixed |
| `e2e_fourth_ci_failure_escalates_to_the_user` | the CI-fix cap asks you |
| `e2e_crash_recovery_and_cleanup` | a killed dashboard resumes and leaves nothing behind |
| `e2e_non_blocking_user_decision` | an open question does not stop other tasks |
| `e2e_hotfix_preemption_and_resume` | a hotfix interrupts, merges and the sprint resumes |
| `a_coder_that_fails_at_first_asks_the_user_and_can_try_again` | a failed run becomes a question |
| `antigravity::…` | Gemini roles on both routes, the fallback, and auto-merge |

## Live canary

Not run yet. It delivers a two-task sprint and a hotfix on a sandbox repository
with real Claude, `gh` and GitHub Actions; the offline tests cannot show that
those behave as expected. The results will be recorded here.

## Removing Factory Mode

Factory Mode is removed only in a major version, after every item is done.

| Item | State |
|---|---|
| The Foundry takes an idea to a merged pull request offline | done |
| The live canary passes | open |
| A tandem-web view of the Foundry | open |
| Workers on CLIs other than Claude | open |
| Exporting the audit log | open |
| A data handling report | open |


## Workspace Store

Specs, sprints, and knowledgebase notes live in the shared store in store mode (`.factory/`, never committed to git). See [`docs/workspace-store.md`](./workspace-store.md) for `tandem store`, `spec`, `sprint`, `kb`, and `./run.sh mcp`.
