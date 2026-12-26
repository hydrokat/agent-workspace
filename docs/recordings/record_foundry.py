"""Record the Foundry taking an idea to a pull request, typed at the speed of a person.

    python3 docs/recordings/record_foundry.py --workspace path/to/sandbox --origin <url of the sandbox> --out take.cast
    python3 docs/recordings/record_foundry.py --render take.cast --gif docs/images/foundry-idea-to-pr.gif

It opens the real dashboard in a private tmux server, so agents run and cost money, and a pull
request is opened on the sandbox. It stops when the request is ready: it can not type a merge command.
Use it only on a sandbox that is yours. Needs tmux, asciinema 3 and agg.
"""
import argparse
import json
import os
import random
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

COLS, ROWS = 160, 45
IDEA = "Add scripts/version.py that prints the version from app/health.json, with a test. One task."
AGENT_MARKERS = ("TANDEM_ROLE", "TANDEM_SESSION_ID", "TANDEM_FACTORY_IDEA")
FORBIDDEN = re.compile(r"^\s*/(merge|force-merge|settings|hotfix)\b", re.I)
ANSI = re.compile(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]|\x1b\[[0-?]*[ -/]*[@-~]")
PRIVATE = {
    "home folder": re.compile(r"/Users/|/home/[a-z]", re.I),
    "email": re.compile(r"[\w.+-]+@[\w-]+\.[a-z]{2,}", re.I),
    "key": re.compile(r"sk-ant-|AIza[\w-]{20}|\bAQ\.[\w-]{16}|gh[pousr]_\w{16}|github_pat_|AKIA[A-Z0-9]{12}"),
}


class Stopped(Exception):
    """The screen did not get where the script expected."""


def private_text(text: str) -> list[str]:
    plain = ANSI.sub("", text)
    return [name for name, pattern in PRIVATE.items() if pattern.search(plain)]


def speed_up(events: list[list], waits: list[tuple[float, float]], longest: float) -> list[list]:
    """Squeezes each wait into at most `longest` seconds; everything else keeps its pace."""
    def moved(at: float) -> float:
        saved = 0.0
        for start, end in waits:
            length = end - start
            if at <= start or length <= longest:
                continue
            inside = min(at, end) - start
            saved += inside * (1 - longest / length)
        return round(at - saved, 6)
    return [[moved(at), kind, data] for at, kind, data in events]


def without_shutdown(events: list[list]) -> list[list]:
    """Drops the burst in which tmux clears the screen and hands the terminal back."""
    left = [at for at, kind, data in events if kind == "o" and "\x1b[?1049l" in data]
    return [event for event in events if event[0] < left[-1] - 0.1] if left else events


def refusal(env: dict[str, str], origin: str, expected: str) -> str | None:
    marked = [name for name in AGENT_MARKERS if env.get(name, "").strip()]
    if marked:
        return f"this terminal is marked as an agent's ({', '.join(marked)})"
    if origin != expected:
        return f"origin is {origin!r}, not {expected!r}"
    return None


def read_cast(path: Path) -> tuple[dict, list[list]]:
    lines = path.read_text().splitlines()
    return json.loads(lines[0]), [json.loads(line) for line in lines[1:] if line.startswith("[")]


class Take:
    def __init__(self, workspace: Path, out: Path, seed: int, state: Path | None = None):
        self.workspace, self.out, self.state = workspace, out, state
        self.server = f"foundry-take-{os.getpid()}"
        self.random = random.Random(seed)
        self.waits: list[tuple[float, float]] = []
        self.recorder: subprocess.Popen | None = None
        self.began = 0.0

    def tmux(self, *args: str) -> str:
        done = subprocess.run(["tmux", "-L", self.server, *args], capture_output=True, text=True)
        if done.returncode:
            raise Stopped(f"tmux {args[0]}: {done.stderr.strip()}")
        return done.stdout

    def screen(self) -> str:
        return self.tmux("capture-pane", "-p", "-t", "take")

    def start(self) -> None:
        env = {k: v for k, v in os.environ.items() if k not in ("TMUX", "TMUX_PANE", "PROMPT_COMMAND")}
        env.update(PS1="$ ", TERM="xterm-256color", LANG="en_US.UTF-8", TANDEM_AUTO_UPDATE="0",
                   BASH_SILENCE_DEPRECATION_WARNING="1", COLORTERM="truecolor")
        if self.state:
            env["XDG_STATE_HOME"] = str(self.state)
        subprocess.run(["tmux", "-L", self.server, "-f", "/dev/null", "new-session", "-d", "-s", "take", "-x", str(COLS),
                        "-y", str(ROWS), "-c", str(self.workspace), "bash --noprofile --norc"], env=env, check=True)
        self.tmux("set", "-g", "status", "off")
        self.tmux("set", "-g", "default-terminal", "tmux-256color")
        self.tmux("set", "-ga", "terminal-overrides", ",*:Tc")
        self.recorder = subprocess.Popen(
            ["asciinema", "rec", "--headless", "--quiet", "--overwrite", "--output-format", "asciicast-v2",
             "--window-size", f"{COLS}x{ROWS}", "--command", f"tmux -L {self.server} attach -t take", str(self.out)],
            env=env, stdin=subprocess.DEVNULL)
        self.began = time.monotonic()
        time.sleep(2)

    def pause(self, low: float, high: float) -> None:
        time.sleep(self.random.uniform(low, high))

    def key(self, name: str) -> None:
        self.tmux("send-keys", "-t", "take", name)

    def type(self, text: str) -> None:
        if FORBIDDEN.match(text):
            raise Stopped(f"the recording never types {text.split()[0]}")
        for char in text:
            self.tmux("send-keys", "-t", "take", "-l", "--", char)
            self.pause(0.04, 0.13)
            if char in " ,." and self.random.random() < 0.25:
                self.pause(0.1, 0.35)
        self.pause(0.4, 0.9)
        self.key("Enter")

    def wait(self, wanted: str, minutes: float, stop: str = "") -> str:
        """Waits for `wanted` on the screen; `stop` on it ends the take."""
        since = time.monotonic()
        while time.monotonic() - since < minutes * 60:
            shown = self.screen()
            if re.search(wanted, shown):
                self.waits.append((since - self.began, time.monotonic() - self.began))
                return shown
            if stop and re.search(stop, shown):
                raise Stopped(f"the screen shows {re.search(stop, shown).group(0)!r}")
            time.sleep(1)
        raise Stopped(f"{wanted!r} did not appear in {minutes} minutes")

    def finish(self, keep: bool) -> None:
        self.out.with_suffix(".waits.json").write_text(json.dumps(self.waits))
        if self.recorder:
            self.recorder.send_signal(signal.SIGTERM)
            self.recorder.wait(timeout=20)
        if keep:
            print(f"left open: tmux -L {self.server} attach -t take")
        else:
            self.close()

    def close(self) -> None:
        """Ends the dashboard's own tmux session, found through this take's pane, then the take's."""
        pane = self.tmux("list-panes", "-t", "take", "-F", "#{pane_pid}").strip()
        children = subprocess.run(["pgrep", "-P", pane], capture_output=True, text=True).stdout.split()
        for child in children:
            command = subprocess.run(["ps", "-o", "command=", "-p", child], capture_output=True, text=True).stdout
            attached = re.match(r"tmux -L (tandem-[0-9a-f]+) attach", command)
            if attached:
                subprocess.run(["tmux", "-L", attached[1], "kill-session", "-t", "tandem"], capture_output=True)
        subprocess.run(["tmux", "-L", self.server, "kill-server"], capture_output=True)


def idea_to_pull_request(take: Take, idea: str) -> None:
    trouble = r"did not finish|FAILED|/retry I#|▶ Q#\d+[^\n│]*"
    take.pause(1, 2)
    take.type("./run.sh --foundry")
    take.wait(r"Welcome to the Foundry", 3)
    take.pause(3, 5)
    take.type(idea)
    take.wait(r"\[FEASIBILITY\]", 15, trouble)
    take.pause(6, 9)
    take.key("1")
    take.wait(r"\[PLAN REVIEW\]", 25, trouble)
    take.pause(7, 10)
    take.type("/build")
    take.wait(r"\[1\] Yes", 2)
    take.pause(3, 5)
    take.key("1")
    take.pause(4, 6)
    take.type("/activity")
    take.pause(12, 15)
    take.key("Escape")
    take.wait(r"\| \d+ to merge", 60, trouble)
    take.pause(4, 6)
    take.type("/prs")
    take.pause(8, 10)
    take.key("Escape")
    take.pause(2, 3)


def render(cast: Path, gif: Path, longest: float) -> None:
    header, events = read_cast(cast)
    waits = [tuple(w) for w in json.loads(cast.with_suffix(".waits.json").read_text())]
    found = private_text("".join(data for _, kind, data in events if kind == "o"))
    if found:
        sys.exit(f"not rendered: the recording shows a private {', '.join(found)}")
    header.pop("env", None)
    header.pop("command", None)
    final = gif.with_suffix(".cast")
    lines = [header, *speed_up(without_shutdown(events), waits, longest)]
    final.write_text("".join(json.dumps(line, ensure_ascii=False) + "\n" for line in lines))
    subprocess.run(["agg", "--theme", "github-dark", "--font-size", "12", "--fps-cap", "10", "--idle-time-limit", "4",
                    str(final), str(gif)], check=True)
    print("wrote", final, "and", gif)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--workspace", type=Path)
    parser.add_argument("--origin", help="the sandbox's origin; anything else is refused")
    parser.add_argument("--out", type=Path, default=Path("take.cast"))
    parser.add_argument("--idea", default=IDEA)
    parser.add_argument("--seed", type=int, default=7)
    parser.add_argument("--state", type=Path, help="a state folder of its own, to record a tandem build that is not installed")
    parser.add_argument("--keep", action="store_true", help="leave the dashboard running afterwards")
    parser.add_argument("--render", type=Path, metavar="CAST")
    parser.add_argument("--gif", type=Path)
    parser.add_argument("--longest-wait", type=float, default=6.0, help="seconds each wait is sped up to")
    args = parser.parse_args()
    if args.render:
        if not args.gif:
            parser.error("--render needs --gif")
        render(args.render, args.gif, args.longest_wait)
        return
    if not args.workspace or not args.origin:
        parser.error("--workspace and --origin are required")
    for tool in ("tmux", "asciinema"):
        if not shutil.which(tool):
            sys.exit(f"{tool} is not installed")
    workspace = args.workspace.resolve()
    origin = subprocess.run(["git", "-C", str(workspace), "remote", "get-url", "origin"],
                            capture_output=True, text=True).stdout.strip()
    reason = refusal(dict(os.environ), origin, args.origin)
    if reason:
        sys.exit(f"Nothing was recorded: {reason}.")
    take = Take(workspace, args.out.resolve(), args.seed, args.state and args.state.resolve())
    take.start()
    try:
        idea_to_pull_request(take, args.idea)
    except Stopped as stopped:
        args.out.with_suffix(".screen.txt").write_text(take.screen())
        sys.exit(f"The take stopped: {stopped}. The last screen is in {args.out.with_suffix('.screen.txt')}")
    finally:
        take.finish(args.keep)
    print("recorded", args.out)


if __name__ == "__main__":
    main()
