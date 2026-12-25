# tandem-agent

The Foundry's agent worker. tandem starts one per agent run: it writes the run
request as the first line of stdin, and the worker runs one
[Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript) `query()`
and streams every message back as one JSON line on stdout. Control messages
(interrupt, close, permission replies, user messages) follow on stdin.

It is not run by hand. To work on it:

```sh
bun install --frozen-lockfile --omit=optional
bunx tsc --noEmit
bun test
```

`--omit=optional` keeps the SDK's bundled Claude Code packages out: every run
names the user's own Claude Code with `claude_path`. The protocol, exit codes
and safety rules are in `src/protocol.ts` and `src/run.ts`.
