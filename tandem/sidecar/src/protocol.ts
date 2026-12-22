/**
 * The protocol between the tandem host and this sidecar. The host writes one run
 * request as the first stdin line and control lines after it; the sidecar
 * writes each SDK message, and its own `tandem_*` lines, to stdout.
 */

export const PROTOCOL_VERSION = 1;
export const MAX_LINE_BYTES = 1024 * 1024;
const MAX_TOOL_RULES = 256;
const MAX_TOOL_RULE_LENGTH = 512;
const MAX_WRITE_ROOTS = 64;
const MAX_UNIX_SOCKETS = 8;
const MAX_PATH_LENGTH = 4096;
const MAX_REPLY_MESSAGE = 2000;

export const ROLES = ["planner", "coder", "reviewer", "integrator", "hotfixer"] as const;
export type Role = (typeof ROLES)[number];

/** Modes in which the host still answers every call that falls through. */
export const PERMISSION_MODES = ["default", "plan", "dontAsk"] as const;
export type AllowedPermissionMode = (typeof PERMISSION_MODES)[number];

export interface RunRequest {
  protocol: typeof PROTOCOL_VERSION;
  run_id: string;
  role: Role;
  prompt: string;
  cwd: string;
  model: string;
  max_turns: number;
  allowed_tools: string[];
  disallowed_tools: string[];
  write_roots: string[];
  unix_sockets: string[];
  claude_path: string;
  output_schema: Record<string, unknown> | null;
  resume: string | null;
  permission_mode: AllowedPermissionMode;
}

export interface PermissionReply {
  type: "permission_reply";
  request_id: string;
  behavior: "allow" | "deny";
  message?: string;
}

export type ControlLine =
  | { type: "interrupt" }
  | { type: "close" }
  | PermissionReply
  | { type: "user_message"; text: string };

export type DecisionSeverity = "CRITICAL" | "DESTRUCTIVE" | "ESCALATED";

export type TandemLine =
  | { type: "tandem_ready"; protocol: number; run_id: string; sdk_version: string; claude_code_version: string | null }
  | { type: "tandem_permission_request"; request_id: string; tool: string; input: Record<string, unknown> }
  | { type: "tandem_decision"; run_id: string; severity: DecisionSeverity; prompt: string; options: string[] }
  | { type: "tandem_error"; code: string; message: string }
  | { type: "tandem_exit"; run_id: string | null; code: number; reason: string };

export class RequestError extends Error {
  override name = "RequestError";
}

const RUN_ID = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$/;
const MODEL = /^[A-Za-z0-9][A-Za-z0-9._:[\]-]{0,99}$/;
const SESSION_ID = /^[A-Za-z0-9][A-Za-z0-9-]{0,63}$/;
const CONTROL_CHARS = /[\u0000-\u001f\u007f]/;

type Json = Record<string, unknown>;

function parseObject(line: string, what: string): Json {
  if (new TextEncoder().encode(line).length > MAX_LINE_BYTES) {
    throw new RequestError(`${what} is larger than 1 MiB`);
  }
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch {
    throw new RequestError(`${what} is not JSON`);
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new RequestError(`${what} must be a JSON object`);
  }
  return value as Json;
}

function onlyKeys(value: Json, allowed: readonly string[]): void {
  for (const key of Object.keys(value)) {
    if (!allowed.includes(key)) throw new RequestError(`unknown field "${key}"`);
  }
}

function text(value: Json, key: string, pattern?: RegExp): string {
  const field = value[key];
  if (typeof field !== "string" || field.length === 0 || (pattern && !pattern.test(field))) {
    throw new RequestError(`${key} is missing or not valid`);
  }
  return field;
}

function absolutePath(field: unknown, key: string): string {
  if (
    typeof field !== "string" ||
    !field.startsWith("/") ||
    field.length > MAX_PATH_LENGTH ||
    CONTROL_CHARS.test(field)
  ) {
    throw new RequestError(`${key} must be an absolute path`);
  }
  return field;
}

function toolRules(value: Json, key: string): string[] {
  const field = value[key];
  if (!Array.isArray(field) || field.length > MAX_TOOL_RULES) {
    throw new RequestError(`${key} must be a list of at most ${MAX_TOOL_RULES} rules`);
  }
  return field.map((rule) => {
    if (typeof rule !== "string" || rule.length === 0 || rule.length > MAX_TOOL_RULE_LENGTH || CONTROL_CHARS.test(rule)) {
      throw new RequestError(`${key} holds a rule that is not valid`);
    }
    return rule;
  });
}

const REQUEST_KEYS = [
  "protocol",
  "run_id",
  "role",
  "prompt",
  "cwd",
  "model",
  "max_turns",
  "allowed_tools",
  "disallowed_tools",
  "write_roots",
  "unix_sockets",
  "claude_path",
  "output_schema",
  "resume",
  "permission_mode",
] as const;

export function parseRunRequest(line: string): RunRequest {
  const value = parseObject(line, "the run request");
  onlyKeys(value, REQUEST_KEYS);
  if (value.protocol !== PROTOCOL_VERSION) {
    throw new RequestError(`unsupported protocol ${JSON.stringify(value.protocol ?? null)}`);
  }
  const role = value.role;
  if (typeof role !== "string" || !(ROLES as readonly string[]).includes(role)) {
    throw new RequestError(`no policy for role ${JSON.stringify(role ?? null)}`);
  }
  const maxTurns = value.max_turns;
  if (typeof maxTurns !== "number" || !Number.isInteger(maxTurns) || maxTurns < 1 || maxTurns > 500) {
    throw new RequestError("max_turns must be a whole number from 1 to 500");
  }
  const roots = value.write_roots;
  if (!Array.isArray(roots) || roots.length > MAX_WRITE_ROOTS) {
    throw new RequestError(`write_roots must be a list of at most ${MAX_WRITE_ROOTS} absolute paths`);
  }
  const sockets = value.unix_sockets ?? [];
  if (!Array.isArray(sockets) || sockets.length > MAX_UNIX_SOCKETS) {
    throw new RequestError(`unix_sockets must be a list of at most ${MAX_UNIX_SOCKETS} absolute paths`);
  }
  const schema = value.output_schema ?? null;
  if (schema !== null && (typeof schema !== "object" || Array.isArray(schema))) {
    throw new RequestError("output_schema must be a JSON object");
  }
  const resume = value.resume ?? null;
  if (resume !== null && (typeof resume !== "string" || !SESSION_ID.test(resume))) {
    throw new RequestError("resume is not a session id");
  }
  const mode = value.permission_mode ?? "default";
  if (typeof mode !== "string" || !(PERMISSION_MODES as readonly string[]).includes(mode)) {
    throw new RequestError(`permission mode ${JSON.stringify(mode)} is not allowed`);
  }
  return {
    protocol: PROTOCOL_VERSION,
    run_id: text(value, "run_id", RUN_ID),
    role: role as Role,
    prompt: text(value, "prompt"),
    cwd: absolutePath(value.cwd, "cwd"),
    model: text(value, "model", MODEL),
    max_turns: maxTurns,
    allowed_tools: toolRules(value, "allowed_tools"),
    disallowed_tools: toolRules(value, "disallowed_tools"),
    write_roots: roots.map((root) => absolutePath(root, "write_roots")),
    unix_sockets: sockets.map((socket) => absolutePath(socket, "unix_sockets")),
    claude_path: absolutePath(value.claude_path, "claude_path"),
    output_schema: schema as Record<string, unknown> | null,
    resume: resume as string | null,
    permission_mode: mode as AllowedPermissionMode,
  };
}

export function parseControlLine(line: string): ControlLine {
  const value = parseObject(line, "the control line");
  switch (value.type) {
    case "interrupt":
    case "close":
      onlyKeys(value, ["type"]);
      return { type: value.type };
    case "permission_reply": {
      onlyKeys(value, ["type", "request_id", "behavior", "message"]);
      const behavior = value.behavior;
      if (behavior !== "allow" && behavior !== "deny") {
        throw new RequestError("behavior must be allow or deny");
      }
      const reply: PermissionReply = { type: "permission_reply", request_id: text(value, "request_id"), behavior };
      if (value.message !== undefined) {
        if (typeof value.message !== "string" || value.message.length > MAX_REPLY_MESSAGE) {
          throw new RequestError(`message must be text of at most ${MAX_REPLY_MESSAGE} characters`);
        }
        reply.message = value.message;
      }
      return reply;
    }
    case "user_message":
      onlyKeys(value, ["type", "text"]);
      return { type: "user_message", text: text(value, "text") };
    default:
      throw new RequestError(`unknown control line ${JSON.stringify(value.type ?? null)}`);
  }
}
