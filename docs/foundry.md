# The Foundry

The Foundry is the coming software factory that takes an idea to production: it
will check an idea, plan it, build it in pull requests, review and fix them, wait
for CI, let you merge each one, then check staging and clean up. It replaces
Factory Mode, which is deprecated and keeps working until then.

Today the Foundry is a terminal dashboard for the workspace in the current folder:
a chat on the left, and on the right an ASCII and emoji fortress where each agent
slot is a dwarf.

```bash
./run.sh foundry                    # open the dashboard
./run.sh foundry --reduced-motion   # no flicker, no walking
```

It needs a real terminal on macOS or Linux. `TANDEM_REDUCED_MOTION=1` also turns
motion off.

> The dashboard shows and controls what the Foundry has stored. It does not start
> agents yet: `/plan` records that a spec is ready, and `/build` approves a
> sprint, but no planner or worker is launched from this screen. Planning from an
> idea, the delivery loop and `./run.sh --foundry` come in later releases.

## The screen

At 110 columns or wider the chat takes one third and the fortress two thirds.
Narrower, they are two tabs: press `1` or `2`, or click the tab.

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
| `/plan [spec]` | marks a spec ready for planning |
| `/build [sprint]` | approves a sprint |
| `/hotfix <what>` | interrupts the work for a fix |
| `/force-merge <#pr\|!mr>` | merges past the gates, after you read the risks and type `MERGE` |
| `/inspect <slot>` | shows the end of a worker's log |
| `/wake <dwarf>` | calls a dwarf back from Quarters |
| `/dismiss <dwarf>` | sends a dwarf to Quarters |

Plain text answers the oldest open question, or records a new idea when there is
none. A dwarf is named by its name, its first name or its slot (`@A1`).

Only you can run these. In a terminal marked as an agent's (`TANDEM_ROLE`,
`TANDEM_SESSION_ID` or `TANDEM_FACTORY_IDEA`), nothing is changed.

## Where the data lives

`.factory/` holds a SurrealDB (SurrealKV) database, `state.db`, and is ignored by
git. Specs, sprints and task files stay the Markdown source of truth: they are
read into the database when the dashboard starts, and status and checklist
changes are written back to them. The screen follows the database live.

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

A request is merged automatically only when its review is finished with no open
issue, CI is green on the head commit, and staging has passed or is not
configured. `/force-merge` is the only way past those gates, it is yours alone,
and it is recorded in the audit log.

## Tokens and cost

The footer adds up the tokens and cost of every recorded worker run. To get a
warning at 80% of a ceiling, create `.factory/budget.toml`:

```toml
token_limit = 500000
```

`Sprint` counts the current sprint, `Session` what was used since the dashboard
opened. The limit only warns; it stops nothing.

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
last 500 lines of its latest run from `.factory/logs/`. Secrets and terminal
escape codes are removed before anything is drawn. `Esc` closes, the arrows and
`PageUp` scroll, and `End` follows the tail again.
