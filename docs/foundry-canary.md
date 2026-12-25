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

## Report

Not run yet.
