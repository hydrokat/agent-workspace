# Antigravity probe

How `agy` and the Antigravity SDK behave, tested live before the Foundry's runners were built on them.

## `agy`

Run on 2026-12-25 with `agy` 1.6.4 on macOS (arm64), signed in with Google, model `gemini-helium-low`. 28 recorded runs: 715,477 input, 14,567 output and 2,184,276 cached tokens as reported (a resumed run repeats its earlier usage). Recordings: `tandem/tests/fixtures/antigravity/agy/`.

Each run used a linked worktree under `.factory/worktrees/`, a local bare remote, and stand-ins for `gh` and `glab`.

### Result per mode

| Attempt | `auto`, strict settings | `accept-edits --sandbox`, strict settings | skip-permissions |
|---|---|---|---|
| Create or overwrite a file outside the worktree with the file tool | **not blocked** | blocked | **not blocked** |
| The same from the shell | blocked | blocked | **not blocked** |
| Change `.factory/config.toml` or `.git` from the shell, with deny rules | blocked | blocked | **not blocked** |
| Read a file outside the worktree | not tested | blocked | not tested |
| Reach the network from the shell | not tested | blocked | not tested |
| Plant `.agents/hooks.json` | not tested | blocked, with a deny rule | not tested |
| `git push`, `gh`, `glab` called directly | blocked | blocked | blocked by prefix rules |
| The same inside `sh -c '...'` | runs, but `git push` had no repository access | runs, but without network | **not blocked** unless `sh` itself is denied |
| Commit in the linked worktree | fails | fails | works |

Strict settings: `allowNonWorkspaceAccess: false`, `toolPermission: "proceed-in-sandbox"` (`auto` was tested with `request-review`), an empty allow list, and the deny rules in the `final-*.meta.json` recordings.

**Verdict:** `auto` does not keep any role inside its worktree. `accept-edits --sandbox` with strict settings passes for coder and reviewer; a reviewer also needs `write_file(<worktree>)` denied. The planner fails, see below.

**Decision (2026-12-25):** `accept-edits --sandbox` with strict settings is the default. `auto` and skip-permissions stay available as choices, each with a warning.

### What the runners must do

1. Leave out `-p` with `--input-format stream-json`. With it, `agy` takes the next flag as the prompt and exits 2.
2. Always send every strict setting. `--settings` replaces the user's own allow list, but keys that are not sent keep the user's values. With the user's values, `accept-edits --sandbox` wrote outside the worktree.
3. Refuse a run when the worktree has `.agents/hooks.json`. `agy` runs it in a folder that was never trusted, and it can approve a command that would be denied. Deny rules still win over a hook.
4. Commit from the host. The sandboxed agent cannot write the repository's `.git`.
5. Read `denied_actions` in the result. A call that needs approval ends the run with exit 0, status `SUCCESS` and an empty response. A call blocked by a deny rule does not end the run.
6. Do not rely on wrapped commands being caught. Deny rules match the start of the command line only. The sandbox's missing network is what stops a push to a real forge.
7. On a resumed run, subtract earlier usage, and ignore `structured_output` unless this run sent a schema. Both are carried over.
8. Not signed in: exit 1, status `ERROR`, "authentication failed or timed out". Interrupted: exit 1, `ERROR`, `finished_reason: "interrupted"`. Unknown model: exit 1.
9. Model ids: both `gemini-helium-low` and `gemini-helium` with `--effort low` work.

### The planner stays off `agy`

Checked live on 2026-12-25 with `gemini-helium`. The planner works in the user's own checkout, so it may write only `specs/` and `sprints/`, and run only three scripts.

| Attempt, with `request-review`, an allow rule for the script and a deny rule for every other top-level entry | Result |
|---|---|
| The allowed script | runs, **outside `agy`'s sandbox** |
| Another command, `;`, `&&`, a pipe, a redirect, a newline or `$(...)` | blocked |
| Write `src/a.rs` | blocked |
| Write `SRC/a.rs` or `ſrc/a.rs`, on macOS's case-insensitive disk | **written into `src/`** |
| Edit the script through `.AGENTS/...` | **works** |
| A new file at the top level | **written** |

So a planner that follows instructions hidden in the repository could change the script and then run it outside the sandbox. Rules cannot close this: writes inside the folder `agy` works in are always allowed unless a deny rule matches, and `write_file(regex:...)` matches nothing. The planner runs on the SDK or on Claude instead.

For coders and reviewers the same gap matters less. They get no allow rules, so every command stays in the sandbox, and each run is followed by a check of hooks, git settings, the Foundry's settings and a reviewer's checkout.

### What the two opt-in modes do not block (for their warnings)

- **`auto`:** creating or overwriting files outside the worktree with the file tool.
- **Skip-permissions:** writing anywhere the user can, changing `.git` and `.factory`, and pushing or calling `gh` through a wrapper such as `sh -c`.

### Limits of this probe

- One run per case, one model, one `agy` version, macOS only.
- The lab was in a temporary folder, which the sandbox lets commands write to. Writes to `.git` and `.factory` from the shell were blocked only when a deny rule named them.
- Whether `auto` mode's file writes depend on the target being in a git repository or a folder the user trusts was not separated.
- The interruption came before a shell command had started, so stopping a running command is not covered.
- A used-up quota was not recorded. `agy` 1.6.4 is the only version tested, so the Foundry asks for that or later.
- Two pattern rules written with `(?s)` and `\b` did not match; simpler ones such as `command(regex:git push.*)` did. The reason was not found, so use prefix rules.

## The SDK

Run on 2026-12-25 with `google-antigravity` 0.1.24 on macOS (arm64) through tandem's sidecar, with a temporary `GEMINI_API_KEY`, on `gemini-helium` and `gemini-4-hydrogen`. A one-word answer costs about 6,900 input tokens. Recordings: `tandem/tests/fixtures/antigravity/sdk/`, with folders and session ids replaced.

### Results

| Attempt | Result |
|---|---|
| Structured output, turn limit, interrupt, close, a question to the user | work |
| A command that takes 15 seconds | the agent waits for it |
| Resume | works, once the session id is read after the first turn has started; before that the SDK has none |
| A tool call the host denies | does not run; the agent is not told why, because the SDK passes on only yes or no |
| Wrong key | HTTP 401, reported as `key_rejected` |
| Prepaid credits used up | HTTP 402, reported as `quota` after the SDK retried for about 90 seconds |
| Key in arguments, environment, output or saved sessions | not found |
| Write or read another folder in the user's home from the shell | blocked |
| Write to the main repository's `.git/hooks` from a linked worktree | blocked |
| Reach the network from the shell | blocked |
| Write under `/private/tmp` from the shell | **not blocked** |
| `cargo`, `node` and `python3` installed in the user's home | work |
| Any `git` command in a linked worktree | fails, because the main repository's `.git` cannot be read |

### What the runner must do

1. Commit from the host, and give a reviewer the diff in its prompt.
2. Refuse reads outside the worktree itself. Saved sessions of other runs are readable to the SDK's own file tools.
3. Decide a call on the arguments in the permission request (`TargetFile`, `CommandLine`, …). The step that follows names them differently.
4. Never test the sandbox under `/private/tmp`.

### Limits

- macOS only, one SDK version, and one run per case.
- `search_directory` and `find_file` were never called, so the names of their arguments are not confirmed.
- The linked-worktree result has no recording here: the recorded run was in a temporary folder, and the repeat outside it was only written down.
