# tandem-antigravity

Runs one Foundry task on the [Google Antigravity SDK](https://github.com/Google-Antigravity/antigravity-sdk-python).
tandem starts it and speaks to it over stdin and stdout, one JSON object per line, with the
same protocol as `tandem/sidecar`.

- The Gemini API key arrives in the first stdin line. It is never put in the environment.
- Every tool call is sent to tandem, which decides. No answer means no.
- Commands run in the SDK's sandbox. If the sandbox is not available, the run stops.

```bash
uv sync --frozen
uv run --frozen pytest
```

The tests replace the SDK's agent with one of their own. They start none of Google's programs
and use no network.
