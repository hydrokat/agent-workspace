---
name: workspace-sync
description: Use when the user asks to regenerate Antigravity, Claude, Codex, or opencode compatibility from the base workspace files, or to sync waiting knowledgebase updates into the workspace database. Runs the CLI update command which handles all provider sync, model injection, and verification, and stores waiting notes with the kb_sync MCP tool.
---

# Workspace Sync Skill

This skill regenerates compatibility outputs for all selected providers from the canonical source files (`AGENTS.md`, `.agents/agents`, `.agents/skills`). In a workspace that uses the database it also stores the knowledgebase updates that wait in `knowledgebase/`.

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

4. **Sync the knowledgebase updates** (see below) when `.factory/workspace.json` says `"authority": "store"` and `knowledgebase/` exists.

5. **Check again** and report success only when `tandem store check --all-branches` is clean.

### Sync knowledgebase updates

In a workspace that uses the database, `update` writes the package's new and changed notes as files in `knowledgebase/`. They reach the database only when the user asks for `/workspace-sync`. If the user asked only for this, do just the steps below: no `update`, migration or branch check.

1. Call the MCP tool `kb_sync` with `{"mode": "list"}`. It changes nothing.
2. Tell the user how many notes are new or changed. For each note with `needs_choice`, read the file and the stored note (`kb_read`), say in a sentence or two how they differ, and ask which one to use: the package's, theirs, or both merged. Never decide this for them.
3. For a merge, write the merged text with `kb_write` (`mode: "write"`), then call `list` again: the note has a new revision, and the choice for it is `"take": "stored"`.
4. Call `kb_sync` with `{"mode": "apply", "choices": [...]}`. Each choice repeats `path`, `file_hash` and `stored_revision` from the last list and has `take`: `"file"` or `"stored"`. The tool stores each note, reads it back, compares it, and deletes its file. It deletes the folder once it is empty.
5. Report what was stored and kept. If `folder_deleted` is false, name every file in `needs_choice`, `cannot_store` and `problems` with its reason. Warn the user about notes in `flagged`: they may hold a password or key.

Never copy notes into the database by retyping them, and never delete `knowledgebase/` or a file in it yourself. If `kb_sync` is not available, tell the user to check the `tandem` MCP server and stop. If it answers `files_in_charge`, this workspace keeps its notes as files and there is nothing to sync.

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
