"""Removes credentials from what the sidecar writes."""

import re

MARK = "[REDACTED]"
MAX_ERROR_LENGTH = 4096

_PATTERNS = [
    re.compile(r"\bAIza[A-Za-z0-9_-]{20,}"),
    re.compile(r"\bAQ\.[A-Za-z0-9_-]{20,}"),
    re.compile(r"\bya29\.[A-Za-z0-9_.-]{20,}"),
    re.compile(r"sk-ant-[A-Za-z0-9_-]{8,}"),
    re.compile(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b"),
    re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b"),
    re.compile(r"\bglpat-[A-Za-z0-9_-]{20,}\b"),
    re.compile(r"\bxox[abprs]-[A-Za-z0-9-]{10,}\b"),
    re.compile(r"\bAKIA[0-9A-Z]{16}\b"),
    re.compile(r"(?<=bearer )[^\s\"']+", re.IGNORECASE),
]


def redact(text):
    """Cleans an error text and caps its length."""
    for pattern in _PATTERNS:
        text = pattern.sub(MARK, text)
    return text[:MAX_ERROR_LENGTH]
