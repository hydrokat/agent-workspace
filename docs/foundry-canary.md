# Foundry live canary

The canary delivers a two-task sprint and a hotfix on a sandbox repository with
real Claude, `gh` and GitHub Actions. **Status: not run yet.**

## Sandbox

A private repository used for nothing else, holding a CI workflow (`ci`), a dummy
staging deploy (`deploy-staging`, which publishes nothing) and a health script.
Its workspace files (`agent-workspace init`) and `.factory/config.toml` stay local.

```toml
[staging]
deploy_workflow = "deploy-staging.yml"
probe_argv = ["python3", "scripts/health.py"]
```

## Run

In your own terminal, never an agent's: the Foundry changes nothing from one.
`TANDEM` is a build of the release candidate
(`TANDEM_EMBED_AGENT=dist/agent cargo build --release --locked`).

```bash
export ANTHROPIC_API_KEY=…       # billed to your key; the sprint cap is token_budget
cd <sandbox>
"$TANDEM" agent-setup
"$TANDEM" self-check            # every line must end in ✔
"$TANDEM" foundry
```

1. Type: `Add scripts/version.py that prints the version from app/health.json, with a test, then document it in the README. Two tasks.`
2. Press the number of a direction, read the plan, then `/build`.
3. When a request is ready, `/merge <#pr>` (or its button). Do both.
4. While the second task is being coded, type `/hotfix the health check must also fail when version is empty`. Merge it when it is ready.
5. Wait for staging and cleanup, then `/status`. Leave with `q`.

## Checks afterwards

| Check | Expected |
|---|---|
| `git branch -a` | no `foundry/*` branch, local or remote |
| `git worktree list` | only the sandbox itself |
| Token total in the dashboard | equals the sum of the runs' reported usage in `.factory/logs` |

## Gemini roles

A shorter check of each route, in the same sandbox. **Status: not run yet.** It uses
your own key and Google quota. Leave `/settings` on `sandboxed`, and auto-merge off
until step 4.

1. In `/settings`, give the coder and the reviewer a Gemini model, and the planner a
   Claude one. Wait until the Antigravity line stops installing.
2. **On your Google login**, with no Gemini key set and `agy login` done: type
   `Add a CHANGELOG.md with one line. One task.`, pick a direction, `/build`, and
   merge the request.
3. **On a key**: save it in `/settings`, then do the same with
   `Add a second line to CHANGELOG.md. One task.`
4. Before that request is ready, turn auto-merge on. Expect
   `Merged automatically: …` and no question.
5. Clear the key and turn auto-merge off again.

| Check | Expected |
|---|---|
| Antigravity line in `/settings` | your login in step 2, the SDK in step 3 |
| `git status` in the sandbox and your other folders | no file you did not expect |
| The key, searched for in `.factory/` | not found |

## Report

Not run yet.
