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

`./run.sh mcp` starts a silent stdio JSON-RPC 2.0 MCP server (no stdout banners). It exposes 12 tools (`workspace_status`, `spec_list`, `spec_read`, `spec_write`, `spec_new`, `spec_set_status`, `spec_lint`, `sprint_status`, `sprint_plan`, `kb_search`, `kb_read`, `kb_write`) and read-only `tandem:///<id>` resources.

- Every write requires `base_revision`; a stale revision returns the current revision.
- User-only actions (approve, merge, unlock, cleanup, restore, purge, delete) are not offered.
- Project-level configs registered on `init`/`update` (never touching home configs or overwriting user edits):
  - Claude Code: `.mcp.json`
  - Codex: `.codex/config.toml`
  - Antigravity: `.agents/mcp_config.json`
  - opencode: `opencode.json`
- **Sandbox note**: Agents running inside strict sandboxes must allow Unix domain socket access to `.factory/foundry.sock` (or the fallback `tandem-foundry-<hash>/foundry.sock` directory under the OS temp dir when the workspace path exceeds 100 bytes).

## Recovery & Edge Cases

- **Store unavailable**: Run `tandem store status`. If it stopped or crashed, the next `tandem spec|sprint|kb|mcp` command restarts it automatically; if SurrealKV reports corruption, do **not** delete `.factory/` manually — restore from a verified backup with `tandem store restore <path> --confirm`.
- **Fresh clone**: A git clone contains code, agents, skills, and `AGENTS.md`, but not `.factory/`. Either restore a backup (`tandem store restore`), import existing Markdown (`tandem store import`), or start fresh.
- **Cloud / headless agent without a store**: The agent has no local socket; work on code only and leave spec/sprint/KB updates for a local session (or pass the summary back to the user).
