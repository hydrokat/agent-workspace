"""Runs one request to the end."""

import asyncio
import json
import os
import re
import threading
from dataclasses import dataclass
from typing import Any, Awaitable, Callable

from google.antigravity import types
from google.antigravity.connections.local.local_connection_config import LocalAgentConfig

from .policy import PermissionBroker, enabled_tools, policies
from .protocol import PROTOCOL_VERSION, RequestError, parse_control_line, parse_run_request
from .redact import MARK, redact
from .tools import decision_tool

COMPLETED, FAILED, STOPPED, INVALID = 0, 2, 3, 4
PERMISSION_TIMEOUT = 30.0
COMMAND_TIMEOUT = 600.0

_KEY_ERROR = re.compile(r"\bapi[ _]key\b", re.IGNORECASE)
_QUOTA_ERROR = re.compile(r"RESOURCE_EXHAUSTED|\bquota\b", re.IGNORECASE)


@dataclass
class Deps:
    open_agent: Callable[[LocalAgentConfig], Any]
    next_line: Callable[[], Awaitable[str | None]]
    write: Callable[[str], None]
    sdk_version: str
    permission_timeout: float = PERMISSION_TIMEOUT
    on_stop: Callable[[Callable[[], None]], None] | None = None


class RunError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


def _contract(req):
    writes = (
        f"File writes outside {', '.join(req.write_roots)} are refused." if req.write_roots else "This run is read-only."
    )
    return "\n".join(
        [
            f"You are the Foundry's {req.role} agent for run {req.run_id}.",
            f"- Work in {req.cwd}. {writes}",
            "- Do not push, and do not open, update or merge pull requests: the Foundry does that after you finish.",
            "- When the user must decide something you cannot decide safely, call the foundry_decision tool, then end your turn.",
            "- When the run asks for structured output, finish with it.",
        ]
    )


def _private_dir(*parts):
    path = os.path.join(*parts)
    os.makedirs(path, mode=0o700, exist_ok=True)
    os.chmod(path, 0o700)
    return path


def build_config(req, broker, emit):
    tools = enabled_tools(req.role, req.write_roots)
    state = _private_dir(req.state_dir)
    return LocalAgentConfig(
        model=req.model,
        api_key=req.api_key,
        # Set, so the environment cannot switch the run to Vertex AI.
        vertex=False,
        system_instructions=_contract(req),
        workspaces=[req.cwd],
        save_dir=_private_dir(state, "sessions"),
        app_data_dir=_private_dir(state, "app"),
        conversation_id=req.resume,
        session_continuation_mode=(
            types.SessionContinuationMode.RESUME if req.resume else types.SessionContinuationMode.CREATE_ONLY
        ),
        response_schema=req.output_schema,
        tools=[decision_tool(req.run_id, emit)],
        policies=policies(tools, broker),
        capabilities=types.CapabilitiesConfig(
            enable_subagents=False,
            enabled_tools=tools,
            run_command_config=types.RunCommandConfig(
                enable_sandbox=True, enable_daemons=False, timeout_seconds=COMMAND_TIMEOUT
            ),
        ),
        budget_config=types.BudgetConfig(
            max_model_calls=req.max_turns, scope=types.BudgetScope.FORWARD_LOOKING
        ),
    )


def _tokens(usage):
    cached = usage.cached_content_token_count or 0
    return {
        "input_tokens": max((usage.prompt_token_count or 0) - cached, 0),
        "output_tokens": (usage.candidates_token_count or 0) + (usage.thoughts_token_count or 0),
        "cache_read_input_tokens": cached,
        "cache_creation_input_tokens": 0,
    }


def _since(now, before):
    return {name: max(count - before[name], 0) for name, count in now.items()}


def _error_code(error):
    text = str(error)
    if isinstance(error, RunError):
        return error.code
    if _QUOTA_ERROR.search(text):
        return "quota"
    if isinstance(error, types.AntigravityConnectionError) and _KEY_ERROR.search(text):
        return "key_rejected"
    return "sdk_error"


class _Session:
    """The agent's turns, reported to the host in the lines it already reads."""

    def __init__(self, req, deps, broker, emit):
        self.req = req
        self.deps = deps
        self.broker = broker
        self.emit = emit
        self.notes = []
        self.agent = None
        self.conversation = None
        self.introduced = False
        self.seen_calls = set()

    async def run(self):
        """Returns whether the agent finished its work."""
        async with self.deps.open_agent(build_config(self.req, self.broker, self.emit)) as agent:
            sandbox = agent.sandbox_status
            if sandbox is None or not sandbox.available:
                raise RunError("sandbox_unavailable", "the SDK's command sandbox is not available on this machine")
            self.agent = agent
            self.conversation = agent.conversation
            self.started_at = self.reported = _tokens(self.conversation.total_usage)
            prompt = self.req.prompt
            while True:
                stop = await self.turn(prompt)
                if stop is not types.StopReason.UNSPECIFIED or not self.notes:
                    break
                prompt = self.notes.pop(0)
            return self.result(stop)

    async def turn(self, prompt):
        await self.conversation.send(prompt)
        error = None
        async for step in self.conversation.receive_steps():
            self.introduce()
            if step.status == types.StepStatus.ERROR and step.source == types.StepSource.SYSTEM:
                error = step.error or "the SDK reported an error"
            elif step.is_complete_response:
                error = None
            self.report(step)
        self.introduce()
        self.report(None)
        stop = self.conversation._last_turn_stop_reason
        if stop is types.StopReason.QUOTA_EXHAUSTED:
            raise RunError("quota", error or "the Gemini API quota is used up")
        if error is not None:
            raise types.AntigravityExecutionError(error)
        return stop

    def introduce(self):
        """Tells the host the session id, which the SDK has only once the first turn is under way."""
        session_id = self.agent.conversation_id
        if self.introduced or not session_id:
            return
        self.introduced = True
        self.emit(
            {
                "type": "system",
                "subtype": "init",
                "session_id": session_id,
                "model": self.req.model,
                "apiKeySource": "GEMINI_API_KEY",
            }
        )

    def report(self, step):
        calls = []
        for call in step.tool_calls if step else ():
            if call.id and call.id in self.seen_calls:
                continue
            self.seen_calls.add(call.id)
            calls.append({"type": "tool_use", "name": str(call.name), "input": call.args})
        total = _tokens(self.conversation.total_usage)
        usage = _since(total, self.reported)
        if calls or any(usage.values()):
            self.reported = total
            self.emit({"type": "assistant", "message": {"content": calls, "usage": usage}})

    def result(self, stop):
        finished = stop is types.StopReason.UNSPECIFIED
        self.emit(
            {
                "type": "result",
                "subtype": "success" if finished else "error_max_turns",
                "is_error": not finished,
                "result": self.conversation.last_response,
                "structured_output": self.conversation.get_last_structured_output() if finished else None,
                "usage": _since(_tokens(self.conversation.total_usage), self.started_at),
            }
        )
        return finished


async def run(deps):
    """Runs one request and returns the exit code."""
    secret = None
    writing = threading.Lock()

    def emit(line):
        text = json.dumps(line, default=str)
        if secret:
            text = text.replace(secret, MARK)
        with writing:
            deps.write(text)

    def fail(code, message):
        emit({"type": "tandem_error", "code": code, "message": redact(message)})

    def leave(run_id, code, reason):
        emit({"type": "tandem_exit", "run_id": run_id, "code": code, "reason": reason})
        return code

    first = await deps.next_line()
    try:
        if first is None:
            raise RequestError("no run request was sent")
        req = parse_run_request(first)
    except RequestError as error:
        fail("invalid_request", str(error))
        return leave(None, INVALID, "invalid_request")
    secret = req.api_key

    emit(
        {
            "type": "tandem_ready",
            "protocol": PROTOCOL_VERSION,
            "run_id": req.run_id,
            "sdk_version": deps.sdk_version,
        }
    )
    broker = PermissionBroker(emit, deps.permission_timeout)
    session = _Session(req, deps, broker, emit)
    work = asyncio.ensure_future(session.run())
    stopping = False

    def stop():
        nonlocal stopping
        stopping = True
        broker.deny_all()
        work.cancel()

    async def listen():
        nonlocal stopping
        while (text := await deps.next_line()) is not None:
            try:
                line = parse_control_line(text)
            except RequestError as error:
                fail("invalid_control", str(error))
                continue
            if line["type"] == "close":
                break
            if line["type"] == "interrupt":
                stopping = True
                if session.conversation is None:
                    break
                broker.deny_all()
                await session.conversation.cancel()
            elif line["type"] == "permission_reply":
                if not broker.reply(line):
                    fail("unknown_request", "no open permission request has that id")
            else:
                session.notes.append(line["text"])
        stop()

    listener = asyncio.ensure_future(listen())
    listener.add_done_callback(lambda task: None if task.cancelled() or task.exception() is None else stop())
    if deps.on_stop:
        deps.on_stop(stop)
    try:
        finished = await work
    except (asyncio.CancelledError, types.AntigravityCancelledError):
        return leave(req.run_id, STOPPED, "stopped")
    except Exception as error:  # pylint: disable=broad-exception-caught
        if stopping:
            return leave(req.run_id, STOPPED, "stopped")
        fail(_error_code(error), str(error))
        return leave(req.run_id, FAILED, "failed")
    finally:
        broker.deny_all()
        listener.cancel()
    if finished:
        return leave(req.run_id, COMPLETED, "completed")
    return leave(req.run_id, FAILED, "failed")
