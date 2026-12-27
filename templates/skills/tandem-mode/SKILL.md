---
name: tandem-mode
description: Switch the workspace TUI cleanly between Tandem mode and Foundry mode via /tandem-mode [tandem|foundry].
---

# Tandem Mode

Switch the active tmux workspace TUI between **Tandem** mode (side-by-side AI CLIs + sidebar/grid/status) and **Foundry** mode (separate 2-pane Foundry layout with Orchestrator CLI + Foundry dashboard). Both modes share the same SurrealDB workspace store (`.factory/state.db`).

## Usage

```text
/tandem-mode tandem
/tandem-mode foundry
```

## Workflow

1. Validate the requested mode is strictly `tandem` or `foundry`. If omitted, ask the user which mode they want.
2. Call MCP tool `tandem_mode_switch` with `{ "mode": "<tandem|foundry>" }` (or run CLI fallback `tandem mode <tandem|foundry>`).
3. Report the result:
   - Already in target mode → report no-op.
   - Switched → note whether Tandem agents were saved and confirm the target session is active.
   - Refused (e.g., worker role) → report the exact refusal without retrying.

## Mandates
- **Strict mode enum**: only `tandem` or `foundry` is accepted.
- **No manual session kills**: always switch through `tandem_mode_switch` / `tandem mode` so running Tandem agents are saved and Foundry store state stays intact.

## Store Access
- **MCP**: `tandem_mode_switch`
- **CLI**: `tandem mode tandem | foundry`
