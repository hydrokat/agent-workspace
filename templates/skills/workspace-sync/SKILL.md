---
name: workspace-sync
description: Use when the user asks to regenerate Antigravity, Claude, Codex, or opencode compatibility from the base workspace files. Runs the CLI update command which handles all provider sync, model injection, and verification.
---

# Workspace Sync Skill

This skill regenerates compatibility outputs for all selected providers from the canonical source files (`AGENTS.md`, `.agents/agents`, `.agents/skills`).

## How to Sync

1. **Check the store across every branch** (read-only; never checks out, fetches, stashes, or pushes):
   ```bash
   tandem store check --all-branches
   ```
   Review any missing, newer, conflicting, refused, or other-project files before changing anything.

2. **If not yet migrated** (and only after explicit user confirmation):
   ```bash
   npx hydrokat/agent-workspace update --migrate-store
   ```
   Never start migration unasked or from an agent terminal without explicit user confirmation.

3. **Run the update command** from the workspace root to regenerate provider outputs:
   ```bash
   npx hydrokat/agent-workspace update
   ```

4. **Check again** and report success only when `tandem store check --all-branches` is clean.

### Sync specific providers

```bash
npx hydrokat/agent-workspace update --providers claude,antigravity,opencode
```

### Verify without writing

```bash
npx hydrokat/agent-workspace doctor
```

## What Gets Regenerated

For each selected provider:
- Agent files with correct `model:` injected from `models.json`
- Skill directory copy (Claude only — Antigravity, Codex, and opencode use `.agents/skills/` natively)
- opencode agents in `.opencode/agents/` (`mode: subagent`, `provider/model`); opencode reads `AGENTS.md` itself, so no compat doc link is created
- Compat doc symlink (`CLAUDE.md` / `GEMINI.md`) when safe
- Project-level MCP server registration (`./run.sh mcp`) when missing and unmodified

The `AGENTS.md` managed block (operating principles + model table) is also refreshed on every update.

## Rules

- **Source of Truth:** `AGENTS.md`, `.agents/agents`, and `.agents/skills` remain the canonical source material. Do not hand-edit `.claude/` or `.gemini/` files — they will be overwritten on next update.
- **Managed files are overwritten:** Changed files are backed up to `*.bak` before overwriting.
- **Your own skills stay:** `update` removes only skills and skill files it installed earlier and no longer ships (the list is in `.agent-workspace/manifest.json`). Never delete a skill it reports as kept; tell the user its name.
- **Workspace store:** Specs, sprints, and knowledgebase notes live in the shared store in store mode (`.factory/`, never committed to git). Use `tandem store check --all-branches` to find leftovers on other branches; never discard, overwrite, or push a branch.
- **Safe Linking:** Compat doc symlinks are only created when the target file is missing or already a managed link to `AGENTS.md`.
- **Antigravity skills:** Antigravity reads skills from `.agents/skills/` directly — no separate `.gemini/skills/` copy is created or needed.
- **opencode content is yours:** only the agent files `update` generated are replaced or pruned. Your own agents, skills, `opencode.json`, and plugins under `.opencode/` are never touched.
