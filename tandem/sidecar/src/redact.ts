const MAX_ERROR_LENGTH = 4096;
const MARK = "[REDACTED]";

const PATTERNS: [RegExp, string][] = [
  [/sk-ant-[A-Za-z0-9_-]{8,}/g, MARK],
  [/\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b/g, MARK],
  [/\bgithub_pat_[A-Za-z0-9_]{20,}\b/g, MARK],
  [/\bglpat-[A-Za-z0-9_-]{20,}\b/g, MARK],
  [/\bxox[abprs]-[A-Za-z0-9-]{10,}\b/g, MARK],
  [/\bAKIA[0-9A-Z]{16}\b/g, MARK],
  [/(authorization:\s*bearer\s+)[^\s"']+/gi, `$1${MARK}`],
];

/** Removes credentials from text the sidecar writes about an error, and caps its length. */
export function redact(text: string): string {
  let clean = text;
  for (const [pattern, replacement] of PATTERNS) clean = clean.replace(pattern, replacement);
  return clean.length > MAX_ERROR_LENGTH ? clean.slice(0, MAX_ERROR_LENGTH) : clean;
}
