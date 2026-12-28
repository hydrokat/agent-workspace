# Workspace Store

Specs, sprints, and knowledgebase notes live in tandem's embedded SurrealDB store under `.factory/` (owned by one local `tandem store serve` process over a Unix domain socket). In store mode (`.factory/workspace.json` sets `"authority": "store"`), the three directories are no longer committed to git; every change creates an immutable revision with actor and timestamp.

## Privacy & Git Hygiene

- The database (`.factory/`) and backups (under `$XDG_STATE_HOME/tandem/backups/` by default, `0700`/`0600`) are **private local state**. Neither belongs in a git repository.
- Run `tandem store export <dir>` when you explicitly want a byte-for-byte Markdown snapshot for Obsidian or sharing.

## Commands

### Store lifecycle
- `tandem store status` — check whether the service is running
- `tandem store stop` — stop the service cleanly
- `tandem store backup [--dir <path>]` — write a verified SHA-256 backup bundle outside the workspace
- `tandem store verify` — verify document hashes and metadata
- `tandem store export <dir> [--force]` — export documents byte for byte
- `tandem store restore <path> --confirm` — restore a backup into a fresh database (human terminal only)
- `tandem store import [--dry-run]` — import `specs/`, `sprints/`, and `knowledgebase/` with byte-for-byte proof
- `tandem store reindex` — rebuild BM25 search chunks and link graph

### Specs, sprints, and knowledgebase
- `tandem spec list | show | next-phase | next-task | resolve | new-phase | new-task | lint | set-status | normalize | waves | read | write | edit | history | in-progress`
- `tandem sprint next-sprint | resolve | create | add-phase | lock | unlock | list | show | backlog | status | next-work | lint | close | cleanup | commands`
- `tandem kb search | list | show | add | write | append | move | delete | links | history | lint | readme [--json]`
- Cite knowledgebase notes with `tandem kb show <id>` rather than disk links.

## MCP Server (`tandem mcp`)

`./run.sh mcp` starts a silent stdio JSON-RPC 2.0 MCP server (no stdout banners). It exposes the workspace store tools (`workspace_status`, `spec_*`, `sprint_*`, `kb_*`, `tandem_mode_switch`), the Foundry control-plane tools (`foundry_agent_*`, `foundry_idea_*`, `foundry_task_*`, `foundry_query_*`, `foundry_activity_*`, `foundry_repo_*`, `foundry_pr_*`, `foundry_tui_state_*`), and read-only `tandem:///<id>` resources.

- Every document write requires `base_revision`; a stale revision returns the current revision.
- `kb_sync` moves waiting knowledgebase updates into the database (see below). Foundry workers cannot use it.
- Destructive store actions (`unlock`, `cleanup`, `restore`, `purge`) stay terminal-only. `foundry_pr_approve`, `foundry_pr_merge` (including `force` merge, which requires a non-empty `ack`), and `foundry_pr_merge_set` require a confirmed user actor and go through the live forge merge gate; `foundry_pr_update` cannot modify `ci_status` or `review_status`.
- Project-level configs registered on `init`/`update` (never touching home configs or overwriting user edits):
  - Claude Code: `.mcp.json`
  - Codex: `.codex/config.toml`
  - Antigravity: `.agents/mcp_config.json`
  - opencode: `opencode.json`
- **Sandbox note**: Agents running inside strict sandboxes must allow Unix domain socket access to `.factory/foundry.sock` (or the fallback `tandem-foundry-<hash>/foundry.sock` directory under the OS temp dir when the workspace path exceeds 100 bytes).

## Knowledgebase updates from the package

A package update can bring new or changed notes. They stay files until you decide to sync them:

1. `agent-workspace update` writes only the notes that are new or changed since your last sync into `knowledgebase/`, and ends with "3 knowledgebase updates are waiting. Type `/workspace-sync` in an agent." `./run.sh` and `doctor` remind you too. Nothing syncs by itself.
2. Type `/workspace-sync` in Claude, Codex, Antigravity or opencode. The agent uses the MCP tool `kb_sync`, which reads the files itself.
3. New notes, and changed ones you never edited, go in without a question. For a note you edited or deleted, the agent asks: the package's text, yours, or both merged. The old text stays in the note's history (`tandem kb history <id>`).
4. Each note is read back and compared before its file is deleted. The folder is deleted when it is empty.

Good to know:
- The package keeps only `guidelines/` up to date (not its README). Its other notes are starters: you get one if it is missing, and it never replaces yours.
- Your own `.md`, `.html`, `.json` and `.txt` files in `knowledgebase/` are stored too. What cannot be stored (links, `.bak` files, other types) stays, and the agent names it.
- If a sync stops halfway, type `/workspace-sync` again. If you delete the folder before syncing, the next `update` writes the waiting notes again.
- `.factory/knowledge-sync.json` records which package notes were dealt with. Without it, the next `update` delivers every note again and the sync asks where it cannot tell; nothing is lost.
- The first `update` of a workspace that was migrated with 2.0.0 or 2.1.0 has no such record, so it delivers every package note once.
- `update` no longer creates `specs/` and `sprints/` in a workspace that uses the database.

## Status pane and tandem-web

Specs, sprints, tasks and active work come from the database, and a change shows within about 2 seconds. If the database stops answering, both keep the last data and say from when it is. Specs that exist only as files in `specs/` (Factory Mode and the Foundry can still write some) are shown with "only a file, not in the database yet".

## Recovery & Edge Cases

- **Store unavailable**: Run `tandem store status`. If it stopped or crashed, the next `tandem spec|sprint|kb|mcp` command restarts it automatically; if SurrealKV reports corruption, do **not** delete `.factory/` manually — restore from a verified backup with `tandem store restore <path> --confirm`.
- **Fresh clone**: A git clone contains code, agents, skills, and `AGENTS.md`, but not `.factory/`. Either restore a backup (`tandem store restore`), import existing Markdown (`tandem store import`), or start fresh.
- **Cloud / headless agent without a store**: The agent has no local socket; work on code only and leave spec/sprint/KB updates for a local session (or pass the summary back to the user).
