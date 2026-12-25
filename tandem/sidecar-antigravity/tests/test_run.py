import asyncio
import json
import os

import pytest
from google.antigravity import types

from helpers import KEY, Host, answer, play, request, step, usage

T = types.BuiltinTools
SESSION = "0123456789abcdef0123456789abcdef"


def test_a_run_reports_ready_session_usage_and_result(tmp_path):
    async def spend(conversation):
        conversation.total_usage = usage(100, cached=40, out=10, thoughts=5)
        conversation.structured = {"summary": "s", "files_changed": []}

    host, code = play(tmp_path, [spend, answer("done")], output_schema={"type": "object"})
    assert code == 0
    assert [line["type"] for line in host.out][:2] == ["tandem_ready", "system"]
    init = host.of("system")[0]
    assert init["session_id"] == SESSION
    assert init["apiKeySource"] == "GEMINI_API_KEY"
    result = host.of("result")[0]
    assert (result["subtype"], result["is_error"], result["result"]) == ("success", False, "done")
    assert result["structured_output"] == {"summary": "s", "files_changed": []}
    expected = {"input_tokens": 60, "output_tokens": 15, "cache_read_input_tokens": 40, "cache_creation_input_tokens": 0}
    assert result["usage"] == expected
    assert host.of("assistant")[0]["message"]["usage"] == expected
    assert host.of("tandem_exit") == [{"type": "tandem_exit", "run_id": "run-1", "code": 0, "reason": "completed"}]
    assert host.agent.closed


def test_a_resumed_run_does_not_count_earlier_tokens_again(tmp_path):
    async def spend(conversation):
        conversation.total_usage = usage(1100, out=60)

    host, _ = play(tmp_path, [spend, answer("ok")], script={"start_usage": usage(1000, out=50)}, resume=SESSION)
    assert host.of("result")[0]["usage"]["input_tokens"] == 100
    assert host.of("result")[0]["usage"]["output_tokens"] == 10
    assert host.agent.config.conversation_id == SESSION
    assert host.agent.config.session_continuation_mode == types.SessionContinuationMode.RESUME


def test_the_agent_is_set_up_closed(tmp_path):
    host, _ = play(tmp_path, [answer("ok")])
    config = host.agent.config
    tools = set(config.capabilities.enabled_tools)
    assert tools == {T.RUN_COMMAND, T.CREATE_FILE, T.EDIT_FILE, T.VIEW_FILE, T.LIST_DIR, T.SEARCH_DIR, T.FIND_FILE, T.FINISH}
    assert config.capabilities.enable_subagents is False
    assert config.capabilities.run_command_config.enable_sandbox is True
    assert config.capabilities.run_command_config.enable_daemons is False
    assert config.budget_config.max_model_calls == 20
    assert config.budget_config.scope == types.BudgetScope.FORWARD_LOOKING
    assert config.workspaces == [str(tmp_path / "tree")]
    assert config.mcp_servers == []
    state = tmp_path / "state"
    for folder in (config.save_dir, config.app_data_dir):
        assert folder.startswith(str(state))
        assert os.stat(folder).st_mode & 0o777 == 0o700


def test_a_reviewer_does_not_see_the_write_tools(tmp_path):
    host, _ = play(tmp_path, [answer("ok")], role="reviewer")
    assert not {T.CREATE_FILE, T.EDIT_FILE} & set(host.agent.config.capabilities.enabled_tools)


def test_the_key_is_passed_directly_and_shown_nowhere(tmp_path, monkeypatch):
    monkeypatch.delenv("GEMINI_API_KEY", raising=False)
    host, code = play(tmp_path, [types.AntigravityExecutionError(f"boom {KEY}")])
    assert code == 2
    assert host.agent.config.api_key == KEY
    assert {m.endpoint.api_key for m in host.agent.config.models} == {KEY}
    assert KEY not in json.dumps(host.out)
    assert KEY not in " ".join(os.environ.values())
    assert not host.agent.config.env or KEY not in str(host.agent.config.env)


@pytest.mark.parametrize("status", [None, types.SandboxStatus(available=False, unavailable_reason="no")])
def test_no_sandbox_means_no_run(tmp_path, status):
    host, code = play(tmp_path, [answer("ok")], script={"sandbox": status})
    assert (code, host.error()) == (2, "sandbox_unavailable")
    assert host.agent.conversation.sent == []


def ask(tool, args, seen):
    async def call(conversation):
        seen.append(await conversation.agent.call(tool, args))

    return call


@pytest.mark.parametrize("behavior, allowed", [("allow", True), ("deny", False)])
def test_the_host_decides_every_tool_call(tmp_path, behavior, allowed):
    calls = [
        ("run_command", {"CommandLine": "ls"}),
        ("create_file", {"TargetFile": "/x"}),
        ("edit_file", {"TargetFile": "/x"}),
        ("view_file", {"AbsolutePath": "/x"}),
        ("list_directory", {}),
        ("search_directory", {}),
        ("find_file", {}),
    ]
    seen = []
    host, _ = play(tmp_path, [*(ask(t, a, seen) for t, a in calls), answer("ok")], reply=lambda *_: behavior)
    assert seen == [allowed] * len(calls)
    assert [(p["tool"], p["input"]) for p in host.of("tandem_permission_request")] == calls


def test_other_tools_are_denied_without_asking(tmp_path):
    seen = []
    tools = ["invoke_subagent", "run_workflow", "search_web", "read_url_content", "generate_image", "schedule", "brand_new"]
    host, _ = play(tmp_path, [*(ask(t, {}, seen) for t in tools), answer("ok")], reply=lambda *_: "allow")
    assert seen == [False] * len(tools)
    assert host.of("tandem_permission_request") == []


def test_no_answer_in_time_is_a_no(tmp_path):
    async def go():
        seen = []
        script = {"turns": [[ask("run_command", {}, seen), answer("ok")]]}
        host = Host(request(tmp_path), script, permission_timeout=0.05)
        await host.run()
        return seen

    assert asyncio.run(go()) == [False]


def test_an_oversized_tool_input_is_denied_without_asking(tmp_path):
    seen = []
    host, _ = play(tmp_path, [ask("run_command", {"CommandLine": "x" * 70000}, seen), answer("ok")], reply=lambda *_: "allow")
    assert seen == [False]
    assert host.of("tandem_permission_request") == []


def test_a_closed_pipe_stops_the_run_and_denies(tmp_path):
    async def go():
        seen = []

        async def call(conversation):
            host.close()
            seen.append(await conversation.agent.call("run_command", {}))

        host = Host(request(tmp_path), {"turns": [[call, answer("ok")]]})
        code = await host.run()
        return host, code, seen

    host, code, seen = asyncio.run(go())
    assert code == 3
    assert seen in ([], [False])
    assert host.agent.closed


def test_interrupt_cancels_the_turn(tmp_path):
    async def go():
        async def wait(conversation):
            host.send(type="interrupt")
            await conversation.cancelled.wait()
            raise types.AntigravityCancelledError()

        host = Host(request(tmp_path), {"turns": [[wait]]})
        return host, await host.run()

    host, code = asyncio.run(go())
    assert code == 3
    assert host.of("tandem_exit")[0]["reason"] == "stopped"


def test_a_note_during_a_turn_is_sent_before_the_run_ends(tmp_path):
    async def go():
        async def note(_):
            host.send(type="user_message", text="also this")
            await asyncio.sleep(0.02)

        host = Host(request(tmp_path), {"turns": [[note, answer("one")], [answer("two")]]})
        return host, await host.run()

    host, code = asyncio.run(go())
    assert code == 0
    assert host.agent.conversation.sent == ["do it", "also this"]
    assert [r["result"] for r in host.of("result")] == ["two"]


@pytest.mark.parametrize(
    "error, code",
    [
        (types.AntigravityConnectionError("API key not valid. Please pass a valid API key."), "key_rejected"),
        (types.AntigravityConnectionError("API key expired. Please renew the API key."), "key_rejected"),
        (types.AntigravityConnectionError("Request contains an invalid argument."), "sdk_error"),
        (types.AntigravityExecutionError("model call failed"), "sdk_error"),
    ],
)
def test_a_rejected_key_has_its_own_code(tmp_path, error, code):
    host, exit_code = play(tmp_path, [error])
    assert (exit_code, host.error()) == (2, code)


@pytest.mark.parametrize(
    "stop, error, subtype",
    [
        (types.StopReason.QUOTA_EXHAUSTED, "quota", None),
        (types.StopReason.MAX_MODEL_CALLS_EXCEEDED, None, "error_max_turns"),
    ],
)
def test_quota_and_turn_cap_are_told_apart(tmp_path, stop, error, subtype):
    async def end(conversation):
        conversation._last_turn_stop_reason = stop

    host, code = play(tmp_path, [end])
    assert (code, host.error()) == (2, error)
    assert [r["subtype"] for r in host.of("result")] == ([subtype] if subtype else [])


def test_a_turn_that_ends_in_an_error_step_fails(tmp_path):
    failed = step(status=types.StepStatus.ERROR, source=types.StepSource.SYSTEM, error="backend down")
    host, code = play(tmp_path, [failed])
    assert (code, host.error()) == (2, "sdk_error")


def test_tool_calls_are_reported_once(tmp_path):
    call = types.ToolCall(id="c1", name="run_command", args={"CommandLine": "ls"})
    host, _ = play(tmp_path, [step(tool_calls=[call]), step(tool_calls=[call]), answer("ok")])
    blocks = [b for a in host.of("assistant") for b in a["message"]["content"]]
    assert blocks == [{"type": "tool_use", "name": "run_command", "input": {"CommandLine": "ls"}}]


def decision_tool(host):
    return next(t for t in host.agent.config.tools if t.__name__ == "foundry_decision")


def test_a_decision_reaches_the_host(tmp_path):
    async def decide(conversation):
        assert await conversation.agent.call("foundry_decision", {})
        tool = next(t for t in conversation.agent.config.tools if t.__name__ == "foundry_decision")
        assert "severity" in tool("MILD", "Drop it?", ["yes", "no"])
        assert "options" in tool("CRITICAL", "Drop it?", ["yes"])
        tool("CRITICAL", "Drop it?", ["yes", "no"])

    host, _ = play(tmp_path, [decide, answer("ok")])
    assert host.of("tandem_decision") == [
        {"type": "tandem_decision", "run_id": "run-1", "severity": "CRITICAL", "prompt": "Drop it?", "options": ["yes", "no"]}
    ]


def test_a_bad_request_ends_with_an_error_and_starts_nothing(tmp_path):
    host, code = play(tmp_path, role="admin")
    assert (code, host.error(), host.agent) == (4, "invalid_request", None)


def test_no_request_at_all():
    async def go():
        host = Host(None, {})
        host.close()
        return host, await host.run()

    host, code = asyncio.run(go())
    assert (code, host.error()) == (4, "invalid_request")


def test_an_agent_that_does_not_start_is_reported(tmp_path):
    host, code = play(tmp_path, script={"start_error": RuntimeError("no helper")})
    assert (code, host.error()) == (2, "sdk_error")


def test_the_sdk_still_has_what_the_fake_agent_stands_in_for():
    """The fake would hide a renamed attribute, so the names are checked on the real classes."""
    from google.antigravity import Agent
    from google.antigravity.conversation.conversation import Conversation

    for name in ("conversation", "conversation_id", "sandbox_status"):
        assert isinstance(getattr(Agent, name), property)
    for name in ("total_usage", "last_response", "_last_turn_stop_reason"):
        assert isinstance(getattr(Conversation, name), property)
    for name in ("send", "receive_steps", "cancel", "get_last_structured_output"):
        assert callable(getattr(Conversation, name))
