"""An agent of our own in place of the SDK's, and a host to drive the sidecar with."""

import asyncio
import json

from google.antigravity import types

from tandem_antigravity.run import Deps, run

KEY = "AIza" + "TestOnly" * 4


def request(tmp_path, **changes):
    tree = tmp_path / "tree"
    tree.mkdir(exist_ok=True)
    base = {
        "protocol": 1,
        "run_id": "run-1",
        "role": "coder",
        "prompt": "do it",
        "cwd": str(tree),
        "model": "gemini-4-hydrogen",
        "max_turns": 20,
        "write_roots": [str(tree)],
        "output_schema": None,
        "resume": None,
        "state_dir": str(tmp_path / "state"),
        "api_key": KEY,
    }
    base.update(changes)
    return json.dumps({k: v for k, v in base.items() if v != "DROP"})


def usage(prompt, cached=0, out=0, thoughts=0):
    return types.UsageMetadata(
        prompt_token_count=prompt,
        cached_content_token_count=cached,
        candidates_token_count=out,
        thoughts_token_count=thoughts,
        total_token_count=prompt + out + thoughts,
    )


def step(**fields):
    base = {"type": types.StepType.TEXT_RESPONSE, "source": types.StepSource.MODEL, "status": types.StepStatus.DONE}
    return types.Step(**{**base, **fields})


def answer(text):
    return step(content=text, is_complete_response=True)


class FakeConversation:
    def __init__(self, agent):
        self.agent = agent
        self.sent = []
        self.total_usage = agent.script.get("start_usage", usage(0))
        self.structured = None
        self.last_response = ""
        self._last_turn_stop_reason = types.StopReason.UNSPECIFIED
        self.cancelled = asyncio.Event()

    async def send(self, text):
        self.sent.append(text)

    def _begin(self):
        """The SDK has no conversation id until the first turn is under way."""
        self.agent.conversation_id = "0123456789abcdef0123456789abcdef"

    async def receive_steps(self):
        self._begin()
        for item in self.agent.script["turns"].pop(0):
            if isinstance(item, BaseException):
                raise item
            if callable(item):
                await item(self)
                continue
            if item.is_complete_response:
                self.last_response = item.content
            yield item

    async def cancel(self):
        self.cancelled.set()

    def get_last_structured_output(self):
        return self.structured


class FakeAgent:
    """Stands in for `google.antigravity.Agent`: same calls, scripted steps."""

    def __init__(self, config, script):
        self.config = config
        self.script = script
        self.closed = False
        self.sandbox_status = script.get("sandbox", types.SandboxStatus(available=True))
        self.conversation_id = None

    async def __aenter__(self):
        if "start_error" in self.script:
            raise self.script["start_error"]
        self.conversation = FakeConversation(self)
        return self

    async def __aexit__(self, *_):
        self.closed = True

    async def call(self, tool, args):
        """Asks the run's policies about a call, as the SDK does."""
        from google.antigravity.hooks import hooks, policy

        hook = policy.enforce(self.config.policies)
        result = await hook.run(hooks.TurnContext(hooks.SessionContext()), types.ToolCall(name=tool, args=args))
        return result.allow


class Host:
    """Feeds lines to the sidecar and answers its permission requests."""

    def __init__(self, first, script, reply=None, permission_timeout=5.0):
        self.queue = asyncio.Queue()
        if first is not None:
            self.queue.put_nowait(first)
        self.out = []
        self.reply = reply
        self.agent = None
        self.script = script
        self.permission_timeout = permission_timeout

    def send(self, **line):
        self.queue.put_nowait(json.dumps(line))

    def close(self):
        self.queue.put_nowait(None)

    def write(self, line):
        value = json.loads(line)
        self.out.append(value)
        if value["type"] == "tandem_permission_request" and self.reply:
            behavior = self.reply(value["tool"], value["input"])
            if behavior:
                self.send(type="permission_reply", request_id=value["request_id"], behavior=behavior)

    def open_agent(self, config):
        self.agent = FakeAgent(config, self.script)
        return self.agent

    async def run(self):
        deps = Deps(
            open_agent=self.open_agent,
            next_line=self.queue.get,
            write=self.write,
            sdk_version="test",
            permission_timeout=self.permission_timeout,
        )
        return await asyncio.wait_for(run(deps), 10)

    def of(self, kind):
        return [line for line in self.out if line["type"] == kind]

    def error(self):
        errors = self.of("tandem_error")
        return errors[0]["code"] if errors else None


def play(tmp_path, *turns, reply=None, script=None, **changes):
    async def go():
        host = Host(request(tmp_path, **changes), {**(script or {}), "turns": list(turns)}, reply)
        code = await host.run()
        return host, code

    return asyncio.run(go())
