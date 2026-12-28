# Foundry Security Review

**Scope:** Independent read-only security audit of the Foundry hardening changes (`feature/foundry-hardening` vs `4f24038`) plus saved keys, agent start/routing/quota, merge gate/`force` merge, all MCP tools, Gemini cost overrides, release CI/packaging, `clear_factory_logs`, `supervisor.rs`, B9 (agent read scope and host git), and B10 (after-run `RunGuard` coverage).  
**Reviewer:** Independent security auditor (did not author the implementation).  
**Initial Verdict:** `CHANGES_REQUESTED` (0 Critical, 3 High, 7 Medium, 7 Low).  
**Remediation Status:** All **3 High, 7 Medium, and 7 Low** findings (`L-1`–`L-7`), **B10** (`RunGuard` enabled for Claude & Antigravity SDK), **SHA-pinned GitHub Actions**, and **`MergeGateEvidence`/`ForceMergeAck` + trimmed `AGENT_ENV_VARS`** are remediated. Re-reviewed `APPROVE` after H/M fixes; ready for final diff check and PR.

---

## Key Invariants Verified

- Saved Gemini API keys are stored in the macOS keychain via `security -i` stdin (never argv, disk, or env) and passed to the Antigravity SDK sidecar over stdin only.
- `agy` refuses `SlotRole::Planner`, enforces `Confirmation::AgyPermissions` (failing closed to `Sandboxed`), and refuses `.agents/hooks.json`.
- `tandem mcp` runs as `ActorKind::Agent` and passes `gate = None` to `foundry_prs::call_tool`, so live PR approve/merge/merge-set calls fail closed.
- `force` merge is retained in MCP strictly as a user-confirmed action (`ActorKind::User`, non-agent env, non-empty `ack`).
- `ALLOWED_CLIS` excludes `opencode` and rejects it explicitly.
- Release `ci-check` verifies all 7 required jobs against exact `github.sha` with read-only permissions and gates both `build` and `publish`.
- `PriceEntry` rejects negative, NaN, infinite, oversized, and malformed rates/dates, loads only from built-in entries or user `.factory/config.toml`, and never stops a run when a price is missing.

---

## Findings & Remediation

### High

- **H-1 — Worker tampering with `AuditRecord` via `foundry_activity_delete`/`update`** (`tandem/src/mcp/mod.rs`, `tandem/src/mcp/foundry_work.rs`):  
  *Fixed:* Moved both tools to `ToolPolicy::OrchestratorOrUser` and restricted both strictly to `id.starts_with("act-")` so `confirm:*`, `auto-merge:*`, `route:*`, and `merge.*` records are immutable over MCP.
- **H-2 — Host `git` (`factory/broker/git.rs::run_git`) missing hardened config** (`tandem/src/factory/broker/git.rs`):  
  *Fixed:* Prepended `HARDENED_GIT_BASE` (`core.hooksPath=/dev/null`, `core.fsmonitor=false`, `protocol.file.allow=never`, `protocol.ext.allow=never`, `core.pager=cat`, `diff.external=`, `core.editor=false`, `core.sshCommand=false`, `submodule.recurse=false`, `gpg.program=false`) and cleared inherited `GIT_CONFIG_*` env vars inside `run_git_with_config`.
- **H-3 — `foundry_pr_merge` review/audit/env/draft hardening** (`tandem/src/mcp/foundry_prs.rs`):  
  *Fixed:* `require_user_actor` now rejects `AGENT_ENV_VARS`; `review_label` never lets an internal `ReviewCycleRecord` override `ReviewDecision::ChangesRequested`; closed or draft PRs are rejected even when `force: true`; `foundry_pr_merge` and `foundry_pr_merge_set` write pre-merge audit records and fail closed if auditing fails. (Full delegation to `gated_merge.rs` and SHA-bound `ForceMergeAck` remain recommended before wiring a live `User` gate into MCP.)

### Medium

- **M-1 — Saved keychain key absent from `RedactContext`** (`tandem/src/foundry/runner/antigravity.rs`, `tandem/src/foundry/runner/sidecar.rs`):  
  *Fixed:* `SidecarRunner::launching` now injects `SdkLaunch::key_for_redaction()` into `RedactContext` for `Launch::Antigravity` runs.
- **M-2 — `clear_factory_logs` did not check whether `logs_dir` itself is a symlink** (`tandem/src/foundry/tui/mod.rs`):  
  *Fixed:* Checked `symlink_metadata(logs_dir)` and returned early if symlink or non-directory.
- **M-3 — `AgyRunner::trees` missed nested `worktrees/coding/*` and `worktrees/review/*`** (`tandem/src/foundry/runner/installed.rs`):  
  *Fixed:* Scanned `worktrees`, `worktrees/coding`, and `worktrees/review`, skipping symlinks.
- **M-4 — `DashboardEffect::SaveGeminiKey` derived `Debug`; `typing_gemini_key` missing from guards** (`tandem/src/foundry/tui/dashboard.rs`):  
  *Fixed:* Custom `Debug` implementation prints `SaveGeminiKey(<redacted>)`; added `typing_gemini_key` to `is_text_input_active()` and cleared it (and `gemini_key_input`) on `set_tab()`.
- **M-5 — Direct `${{ github.ref_name }}` interpolation in `release.yml`** (`.github/workflows/release.yml`):  
  *Fixed:* Passed `TAG: ${{ github.ref_name }}` via `env:` and referenced `"$TAG"`. Also added `--paginate --slurp` and `r.app?.slug === "github-actions"` filtering in `ci-check`.
- **M-6 — Over-permissive `WorkerAllowed` MCP tools** (`tandem/src/mcp/mod.rs`):  
  *Fixed:* Moved `foundry_repo_update`, `foundry_pr_update`, `foundry_query_answer`, and `foundry_query_delete` to `ToolPolicy::OrchestratorOrUser`.
- **M-7 — `link_codebase_repo` allowed non-git external directories and defaulted `ci_status` to `"PASS"`** (`tandem/src/prs/repos.rs`, `tandem/src/mcp/foundry_work.rs`):  
  *Fixed:* Verified `target_canon.join(".git").exists()`, guarded `codebase-symlinks` against being a symlink, and initialized `ci_status` to `"UNKNOWN"`.

### Low (Remediated / Tracked)

- **L-1 — Calendar date validation** (`tandem/src/foundry/runner/prices.rs`): *Fixed* (month `1..=12`, day bounds with leap years).
- **L-2 — Clear `next_req.resume` unconditionally on SDK-to-`agy` switch** (`tandem/src/foundry/runner/installed.rs`): *Fixed*.
- **L-3 — `RunGuard` extra paths, size cap, and `[branch]` keys** (`tandem/src/foundry/runner/tree_guard.rs`): *Fixed* (watches `.factory/{config,checks,personas,budget}.toml` + `idle-activities/`, `info/exclude`, per-worktree `config.worktree`, 256 KiB cap on `config_hash`, and ignores only benign `[branch]` tracking keys while catching `pushRemote`/`mergeoptions`).
- **L-4 — GitHub Actions SHA pinning** (`.github/workflows/{ci,release,build-binary}.yml`): *Fixed* (all third-party actions pinned to resolved commit SHAs).
- **L-5 — `dispatch_spawned_slots` & `report_failure` redaction** (`tandem/src/foundry/orchestrator/supervisor.rs`): *Fixed* (dispatches only `TaskStatus::Queued`, re-checks `SlotStatus::WakingUp` inside `repo.update`, redacts `why` before persisting).
- **L-6 — Dashboard `ConfirmSetting` DB confirmation** (`tandem/src/foundry/tui/mod.rs`): *Fixed* (writes/deletes `Confirmation` `AuditRecord` with `ActorKind::User`).
- **L-7 — Hardening items**: *Fixed* `keychain.rs` path escaping + newline refusal, `policy.rs` extra git config keys + Claude `.agents/hooks.json` write protection, `prices.rs` prefix-length specificity before `effective_from`, `foundry_agents.rs` doc string (removed `opencode`), `foundry_work.rs` `room_id` validation against `FOUNDRY_ROOMS`, `tools.rs` `args.task` traversal check, `foundry_prs.rs` trimmed `AGENT_ENV_VARS` + `MergeGateEvidence` / `ForceMergeAck`.
- **B10 (`RunGuard` for Claude & SDK)** (`tandem/src/foundry/runner/sidecar.rs`): *Fixed* (attaches `RunGuard` for Claude and Antigravity SDK runs in git worktrees alongside `agy`).

---

## B9: Agent File Read Scope & Host Git Defenses

### File Read Scope

- **Claude sidecar:** `Read`, `Glob`, `Grep`, `LS`, and `TodoWrite` have no path restriction, and `Bash` runs with `HOME` in the allowlisted env. A Claude agent can read any file readable by the OS user (accepted documented gap until OS sandboxing is applied to agent sessions).
- **Antigravity SDK:** Dedicated read tools enforce `may_read(path)` inside `cwd`/`write_roots` (resolving symlinks); `run_command` relies on the SDK sandbox and lacks an OS-level read sandbox.
- **`agy`:** Uses `allowNonWorkspaceAccess: false` and `--sandbox` in `Sandboxed` mode; `Auto` and `Skip` widen access substantially and require explicit `CONFIRM`.
- **Keychain:** Saved Gemini keys live in the macOS keychain rather than files; real protection from an unsandboxed shell invoking `/usr/bin/security` requires OS sandboxing or keychain ACLs.

### Host Git Defenses

- `GitManager` uses `HARDENED_CONFIG` and verifies `worktree/.git` points inside the repo's `.git/worktrees/`.
- `factory/broker/git.rs::run_git_with_config` now applies `HARDENED_GIT_BASE` and strips inherited `GIT_CONFIG_*` variables on every host `git` call.

---

## B10: After-Run `RunGuard` Coverage Recommendation

**Recommendation:** Enable `RunGuard` for both Claude and the Antigravity SDK as defense-in-depth detection now that **H-2** (hardened `run_git`) and **M-3** (nested worktree scanning) are fixed, after completing **L-3** (per-worktree `config.worktree`, `info/exclude`, `.factory/*` control files, and size cap). Because `RunGuard` is post-run detection only, it complements — rather than replaces — OS sandboxing.

---

## STRIDE Summary (`p-065`)

| Threat | Control | Status |
|---|---|---|
| **Spoofing** | `mcp_actor()` forces `ActorKind::Agent`; `AGENT_ENV_VARS` checked in `foundry_prs.rs` and `gated_merge.rs`; `apiKeySource` verified on `init`. | Remediated |
| **Tampering** | Audit records protected (`act-` only, `OrchestratorOrUser`); `run_git` hardened; `review_label` respects `ChangesRequested`; `clear_factory_logs` and `link_codebase_repo` reject symlinks; `PriceEntry` validates calendar dates. | Remediated |
| **Repudiation** | Pre-merge audit records written and fail closed; `KEY_CHANGED` and `run.route` audited; `report_failure` atomic batch. | Remediated |
| **Information Disclosure** | Saved key injected into `RedactContext`; `DashboardEffect` redacts `SaveGeminiKey`; `open_log` uses `O_NOFOLLOW` + `0o600`. Broad agent file read scope documented under B9. | Remediated / B9 documented |
| **Denial of Service** | Size/rate/line caps enforced; missing price never stops a run; worker cannot delete confirmation records. | Remediated |
| **Elevation of Privilege** | `release.yml` uses `env: TAG` and paginated `github-actions` `ci-check`; `agy` planner refused; `opencode` refused; `force` merge user-confirmed only. | Remediated |
