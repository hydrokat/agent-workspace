---
name: factory-planner
description: "Deprecated (Factory Mode): Factory Mode plan-stage playbook. Reads prompt.md, turns an approved plan snapshot into specs via specs.py, writes artifacts/slices.json and result.json without modifying the repository, then stops."
---

# Factory Planner

> Deprecated: the Foundry (`./run.sh foundry`) replaces Factory Mode. Factory sessions keep following this skill until Factory Mode is removed.

## Read-Only Mandate

The `plan` stage runs in a worker pane with only `repo_read` and `issue_context` tools. Read `$TANDEM_JOB_DIR/prompt.md` first, never modify, create, or delete files inside the target repository or worktree, write outputs only under `$TANDEM_FACTORY_RUN_DIR/artifacts` and `$TANDEM_JOB_DIR/result.json`, and finish your turn once `result.json` is written.

Claude workers run under tandem's agent host instead of the interactive CLI: nobody can answer a prompt, so never wait for one, and stop once `result.json` is written.

## Procedure

1. **Read the plan snapshot.** Read `plan-snapshot.md` from the stage context and list every item under `## Acceptance criteria`.
2. **Inspect the target repository (read-only).** Explore the codebase structure, existing patterns, and affected paths the same way `/spec-planner` inspects a repository, without asking the user or editing files.
3. **Write specs with `specs.py`.** Reuse `.agents/skills/spec-planner/scripts/specs.py` (never copy it) pointed at the run's artifact directory:
   - Ensure the artifact specs directory exists: `mkdir -p "$TANDEM_FACTORY_RUN_DIR/artifacts/specs"`.
   - Derive `--repo` or `--multi`, `--title`, `--branch`, and `--target` from the plan snapshot and run record; never prompt interactively.
   - Create the phase:
     ```bash
     python3 .agents/skills/spec-planner/scripts/specs.py --root "$TANDEM_FACTORY_RUN_DIR/artifacts" new-phase --repo <repo> --title "<title>" --branch <branch> --target <target> --no-fresh-start "Factory runs use a new worktree"
     ```
   - Add one task per work slice:
     ```bash
     python3 .agents/skills/spec-planner/scripts/specs.py --root "$TANDEM_FACTORY_RUN_DIR/artifacts" new-task <phase> --title "<title>" --type "<New Feature|Enhancement|Bug Fix>" --paths <path...> [--depends <t-###...>]
     ```
   - Validate the generated phase:
     ```bash
     python3 .agents/skills/spec-planner/scripts/specs.py --root "$TANDEM_FACTORY_RUN_DIR/artifacts" lint <phase>
     ```
4. **Write `artifacts/slices.json`.** Write `$TANDEM_FACTORY_RUN_DIR/artifacts/slices.json` with one entry per task:
   ```json
   {
     "phase": "<phase-dir-name>",
     "slices": [
       {
         "id": "t-001",
         "title": "<task title>",
         "type": "New Feature",
         "paths": ["src/example.rs"],
         "dependencies": [],
         "acceptance_criteria": ["<exact criterion from plan-snapshot.md>"],
         "ui": false,
         "complexity": "low",
         "model_rationale": "<one line: why this complexity>"
       }
     ]
   }
   ```
   Ensure:
   - Every acceptance criterion in `plan-snapshot.md` appears in `acceptance_criteria` of at least one slice.
   - Every path in `paths` is relative to and inside the target repository (no `..` or absolute paths).
   - `ui` is `true` if the slice includes UI/frontend changes, otherwise `false`.
   - `complexity` (optional) is `low`, `medium`, or `high`, and drives which model tier works the slice. Prefer the lowest tier that can do the job: `low` for mechanical or well-specified changes, `medium` for ordinary feature work, and `high` only for security-sensitive, cross-cutting, or ambiguous work. Add `model_rationale` whenever you choose `high`. Optionally set `required_tier` (`economy`, `standard`, or `premium`) to pin a minimum tier. Omitting these fields is valid.
5. **Write `result.json`.** Write the job's `result.json` with `status: "succeeded"`, `files_changed: []`, a concise `summary`, and `artifacts` listing every generated spec file (`specs/<phase>/impl.md`, `specs/<phase>/t-001.md`, ...) plus `slices.json`.

## Store Access

- **CLI**: `tandem spec new-phase | new-task | write | lint | waves`
- **MCP**: `spec_new`, `spec_write`, `spec_lint`
- **Notes**: Factory Mode is deprecated; prefer the Foundry and keep specs in the workspace store in store mode.
