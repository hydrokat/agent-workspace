"""The `foundry_decision` tool: the agent asks the user something it cannot decide safely."""

import json

SEVERITIES = ("CRITICAL", "DESTRUCTIVE", "ESCALATED")
MAX_PROMPT = 4000
MIN_OPTIONS = 2
MAX_OPTIONS = 8
MAX_OPTIONS_BYTES = 8 * 1024


def decision_tool(run_id, emit):
    def foundry_decision(severity: str, prompt: str, options: list[str]) -> str:
        """Ask the user to decide something you cannot decide safely.

        Use it for a destructive step, a critical choice, or a question you escalate. End your
        turn after calling it; the answer comes back as a new message.

        Args:
            severity: CRITICAL, DESTRUCTIVE or ESCALATED.
            prompt: The question, at most 4000 characters.
            options: 2 to 8 answers to choose from.
        """
        if severity not in SEVERITIES:
            return f"Refused: severity must be one of {', '.join(SEVERITIES)}."
        if not isinstance(prompt, str) or not prompt.strip() or len(prompt) > MAX_PROMPT:
            return f"Refused: prompt must be a question of at most {MAX_PROMPT} characters."
        if (
            not isinstance(options, list)
            or not MIN_OPTIONS <= len(options) <= MAX_OPTIONS
            or not all(isinstance(option, str) and option.strip() for option in options)
        ):
            return f"Refused: options must be {MIN_OPTIONS} to {MAX_OPTIONS} answers."
        if len(json.dumps(options).encode()) > MAX_OPTIONS_BYTES:
            return "Refused: the options are larger than 8 KiB."
        emit({"type": "tandem_decision", "run_id": run_id, "severity": severity, "prompt": prompt, "options": options})
        return "The question was sent to the user. End your turn now: the answer comes back as a new message."

    return foundry_decision
