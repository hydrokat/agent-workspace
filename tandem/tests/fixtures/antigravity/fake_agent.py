"""A scripted agent for the offline end-to-end tests. It speaks as the Antigravity SDK
sidecar or as `agy`, does nothing over the network, and takes each run's behaviour from
the next queued turn of its role: `turns/<role>-<n>.json` in the desk folder.

Without a turn, a coder writes the file its worktree is named for and a reviewer approves.
Each run is recorded in `seen/`, without the API key itself.
"""

import json
import os
import sys
import time
import uuid

DESK = sys.argv[2]
SDK = sys.argv[1] == "sdk"
ARGS = sys.argv[3:]


def say(line):
    print(json.dumps(line), flush=True)


def next_turn(role):
    folder = os.path.join(DESK, "turns")
    for name in sorted(os.listdir(folder)):
        if name.startswith(role + "-"):
            mine = os.path.join(DESK, "taken-" + name)
            try:
                os.rename(os.path.join(folder, name), mine)
            except FileNotFoundError:
                continue
            with open(mine) as turn:
                return json.load(turn)
    return {}


def default_files(cwd):
    names = {"t-001": "a", "t-002": "b"}
    return {
        f"src/{file}.rs": f"pub fn {file}() {{}}\n"
        for task, file in names.items()
        if os.path.basename(cwd).endswith(task)
    }


def denied_by_agy(rules, tool, value):
    """What `agy` does with the deny rules it was given: a rule covers its prefix."""
    names = {"run_command": "command", "create_file": "write_file"}
    prefix = names[tool] + "("
    denied = [r[len(prefix) : -1] for r in rules if r.startswith(prefix)]
    return any(value == rule or value.startswith((rule + " ", rule + "/")) for rule in denied)


class Agent:
    def __init__(self):
        if SDK:
            request = json.loads(sys.stdin.readline())
            self.key = request.pop("api_key")
            self.role = request["role"]
            self.cwd = request["cwd"]
            self.prompt = request["prompt"]
            self.rules = []
        else:
            self.key = None
            message = json.loads(sys.stdin.readline())
            self.prompt = message["message"]["content"]
            self.cwd = os.getcwd()
            schema = ARGS[ARGS.index("--json-schema") + 1]
            self.role = "reviewer" if '"approved"' in schema else "coder"
            settings = json.loads(ARGS[ARGS.index("--settings") + 1])
            self.rules = settings["permissions"]["deny"]
        self.answers = []
        self.record()

    def record(self):
        run = {
            "route": "sdk" if SDK else "agy",
            "role": self.role,
            "had_key": self.key is not None,
            "cwd": self.cwd,
            "prompt": self.prompt,
            "args": ARGS,
            "env": dict(os.environ),
        }
        name = f"{time.time_ns()}-{uuid.uuid4().hex}.json"
        with open(os.path.join(DESK, "seen", name), "w") as seen:
            json.dump(run, seen)

    def allowed(self, tool, value):
        if not SDK:
            return not denied_by_agy(self.rules, tool, value)
        shapes = {
            "run_command": {"CommandLine": value},
            "create_file": {"TargetFile": value, "CodeContent": "x"},
        }
        ask = {"type": "tandem_permission_request", "request_id": uuid.uuid4().hex}
        say({**ask, "tool": tool, "input": shapes[tool]})
        return json.loads(sys.stdin.readline())["behavior"] == "allow"

    def write(self, files):
        for path, text in files.items():
            path = os.path.join(self.cwd, path)
            if not self.allowed("create_file", path):
                raise SystemExit(f"the policy refused {path}")
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as file:
                file.write(text)

    def start(self):
        if SDK:
            source = {"apiKeySource": "GEMINI_API_KEY", "model": "gemini"}
            say({"type": "system", "subtype": "init", "session_id": uuid.uuid4().hex, **source})
        else:
            say({"event": "init", "conversation_id": str(uuid.uuid4()), "init": {}})

    def finish_text(self, text):
        result = {"type": "result", "subtype": "success", "is_error": False, "result": text}
        say({**result, "usage": {"input_tokens": 60, "output_tokens": 15}})

    def finish(self, output):
        if SDK:
            usage = {"input_tokens": 60, "output_tokens": 15}
            usage |= {"cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}
            result = {"type": "result", "subtype": "success", "is_error": False}
            say({**result, "result": "done", "structured_output": output, "usage": usage})
        else:
            usage = {"input_tokens": 60, "output_tokens": 15, "cache_read_tokens": 0}
            step = {"state": "DONE", "step_type": "agent_response", "usage": usage}
            say({"event": "step_update", "step_update": step})
            result = {"status": "SUCCESS", "response": "", "structured_output": output}
            say({"event": "result", "result": {**result, "usage": usage}})

    def run(self):
        turn = next_turn(self.role)
        rejected = SDK and os.path.exists(os.path.join(DESK, "key-rejected"))
        error = "key_rejected" if rejected else turn.get("error")
        if error and SDK:
            say({"type": "tandem_error", "code": error, "message": "no"})
            raise SystemExit(2)
        self.start()
        if error:
            say({"event": "result", "result": {"status": "ERROR", "error": error}})
            raise SystemExit(1)
        for tool, value in turn.get("tries", []):
            answer = "allow" if self.allowed(tool, value) else "deny"
            with open(os.path.join(DESK, "answers.txt"), "a") as answers:
                answers.write(f"{answer} {value}\n")
        coder = {} if self.role == "reviewer" else default_files(self.cwd)
        self.write(turn.get("write", coder))
        if turn.get("hang"):
            open(os.path.join(DESK, "hanging"), "w").close()
            time.sleep(60)
        if "decision" in turn:
            if SDK:
                say({"type": "tandem_decision", **turn["decision"]})
            self.finish({} if SDK else {"decision": turn["decision"]})
        elif self.role == "planner":
            self.finish_text("Saved.")
        elif self.role == "reviewer":
            self.finish(turn.get("review", {"approved": True, "findings": []}))
        else:
            leak = f" with {self.key}" if self.key else ""
            self.finish({"summary": f"Did it{leak}.", "files_changed": []})


if ARGS[:1] == ["login"]:
    raise SystemExit(int(os.path.exists(os.path.join(DESK, "signed-out"))))
Agent().run()
