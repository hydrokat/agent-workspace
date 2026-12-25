"""Which tools the agent has, and the question to the host before each call."""

import asyncio
import json

from google.antigravity import types
from google.antigravity.hooks import policy

MAX_TOOL_INPUT_BYTES = 64 * 1024

_T = types.BuiltinTools
READ_TOOLS = (_T.VIEW_FILE, _T.LIST_DIR, _T.SEARCH_DIR, _T.FIND_FILE)
WRITE_TOOLS = (_T.CREATE_FILE, _T.EDIT_FILE)


class PermissionBroker:
    """Asks the host about a tool call. Anything but a clear yes in time is a no."""

    def __init__(self, emit, timeout):
        self._emit = emit
        self._timeout = timeout
        self._waiting = {}
        self._count = 0
        self._closed = False

    async def ask(self, call):
        if self._closed or call.server_name:
            return False
        if len(json.dumps(call.args).encode()) > MAX_TOOL_INPUT_BYTES:
            return False
        self._count += 1
        request_id = f"p{self._count}"
        answer = asyncio.get_running_loop().create_future()
        self._waiting[request_id] = answer
        try:
            self._emit(
                {
                    "type": "tandem_permission_request",
                    "request_id": request_id,
                    "tool": str(call.name),
                    "input": call.args,
                }
            )
            # Not `wait_for`: before Python 3.12 it can lose a cancel that comes with the answer.
            await asyncio.wait({answer}, timeout=self._timeout)
            return answer.done() and answer.result()
        finally:
            del self._waiting[request_id]

    def reply(self, line):
        answer = self._waiting.get(line["request_id"])
        if answer is None or answer.done():
            return False
        answer.set_result(line["behavior"] == "allow")
        return True

    def deny_all(self):
        self._closed = True
        for answer in self._waiting.values():
            if not answer.done():
                answer.set_result(False)


def enabled_tools(role, write_roots):
    writes = WRITE_TOOLS if write_roots and role != "reviewer" else ()
    return [*READ_TOOLS, *writes, _T.RUN_COMMAND, _T.FINISH]


def policies(tools, broker):
    """Everything is denied, except what the host is asked about and the two tools that only report."""

    async def ask(call: types.ToolCall) -> bool:
        return await broker.ask(call)

    return [
        policy.deny_all(),
        *(policy.ask_user(tool.value, handler=ask) for tool in tools if tool != _T.FINISH),
        policy.allow(_T.FINISH.value),
        policy.allow("foundry_decision"),
    ]
