---
name: build
description: Execute an approved Foundry idea's sprint end-to-end via Foundry MCP tools, spawning and coordinating agents across rooms and tracking progress in the Foundry TUI.
---

# Build

Execute the sprint associated with an approved Foundry idea (or the currently active sprint) through the Guildmaster (the Foundry orchestrator) and MCP control plane.

## Usage

```text
/build
/build <idea-id-or-sprint-id>
```

## Workflow

1. **Resolve target sprint**:
   - If given an idea ID, call `foundry_idea_read` and resolve its linked sprint (`sprint_show`).
   - If given a sprint ID, call `sprint_show`.
   - If omitted, read `foundry_tui_state_get` / `sprint_list` to find the active sprint.
2. **Validate readiness**:
   - Confirm linked specs pass `spec_lint` and executable tasks exist (`foundry_task_list`).
   - Check `spec_waves` for parallel wave ordering and non-overlapping paths.
3. **Manage implementing agents wave by wave (through Foundry MCP)**:
   - Focus the Foundry TUI on the active sprint (`foundry_tui_state_update`).
   - For each ready `TaskRecord` in the current wave (up to `max_workers`), inspect `foundry_agent_list` and:
     - Reuse an idle or auto-despawned matching-role agent via `foundry_agent_dispatch` (with `task_id`, `repo_id`, and `room`). Never pass an `idea-*` ID to `foundry_agent_dispatch`.
     - Otherwise spawn a new implementing agent via `foundry_agent_spawn` (omitting `dwarf_name` for automatic Dwarven naming, specifying `cli`, `model`, `role`, `room`, `repo_id`, and `task_id`).
   - On `max_workers_reached`, leave the task queued and wait for an agent to finish. Never despawn or reassign a `WORKING` agent to make room.
   - Monitor running agents via `foundry_agent_list`, `foundry_agent_logs`, and `foundry_task_list`.
   - When a wave or the sprint finishes, explicitly despawn unneeded idle implementing agents via `foundry_agent_despawn` with a clear `reason` (e.g., `"wave complete"` or `"build complete"`). Never despawn slot `0` or an agent still marked `WORKING` (`foundry_agent_despawn` refuses busy agents with `error: "busy"`).
   - Record progress and handoffs via `foundry_activity_append` and `foundry_task_update`.
   - With `auto_assign = false` in Settings, the supervisor runs only agents you spawned/dispatched through Foundry.
4. **Handle queries and PRs**:
   - Surface pending user decisions (`foundry_query_list`) immediately and pause only affected tasks while continuing independent work.
   - When tasks produce PRs, track CI/review state via `foundry_pr_list` / `foundry_pr_read`. Merge only PRs passing all gates (or coordinated merge sets via `foundry_pr_merge_set`).
5. **Report completion**:
   - Summarize completed tasks, merged/open PRs, unresolved queries, and updated sprint status.

## Mandates

- **Never bypass gates**: do not merge unapproved or failing-CI PRs, and never call forbidden/destructive operations without explicit user confirmation.
- **Keep TUI synced**: update task statuses, queries, activities, and TUI state via MCP as work advances.
- **Respect parallelism**: run disjoint tasks concurrently within waves; serialize overlapping file paths.
