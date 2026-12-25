import { existsSync, realpathSync } from "node:fs";
import { basename, dirname, isAbsolute, relative, resolve, sep } from "node:path";

/** File tools Claude Code runs outside the sandbox, with the field holding their path. */
export const FILE_WRITE_TOOLS: Record<string, string> = {
  Write: "file_path",
  Edit: "file_path",
  MultiEdit: "file_path",
  NotebookEdit: "notebook_path",
};

/** The real path of `path`, resolving the longest part of it that exists. */
function realPath(path: string): string {
  let existing = path;
  const rest: string[] = [];
  while (!existsSync(existing)) {
    const parent = dirname(existing);
    if (parent === existing) break;
    rest.unshift(basename(existing));
    existing = parent;
  }
  const real = existsSync(existing) ? realpathSync(existing) : existing;
  return rest.length > 0 ? resolve(real, ...rest) : real;
}

function inside(root: string, target: string): boolean {
  const rel = relative(root, target);
  return rel === "" || (!rel.startsWith("..") && !isAbsolute(rel));
}

/**
 * Agent settings and MCP config could widen a later run's permissions, and git
 * internals (hooks, config) run code when the host itself commits.
 */
function isProtected(root: string, target: string): boolean {
  // Lower-cased because macOS and Windows file systems ignore case.
  const parts = relative(root, target).toLowerCase().split(sep);
  return parts.some((part) => part === ".claude" || part === ".git") || parts.at(-1) === ".mcp.json";
}

/**
 * Why a file write must be refused, or `null` when the tool is not a file
 * write or its path is inside a write root. Symlinks are followed, so a link
 * inside a root that points out of it is refused.
 */
export function writeDenial(
  toolName: string,
  input: Record<string, unknown>,
  roots: readonly string[],
  cwd: string,
): string | null {
  const field = FILE_WRITE_TOOLS[toolName];
  if (field === undefined) return null;
  const path = input[field];
  if (typeof path !== "string" || path.length === 0 || path.includes("\u0000")) {
    return `${toolName} needs a usable ${field}`;
  }
  if (roots.length === 0) return "this run is read-only: no file may be written";
  const target = realPath(resolve(cwd, path));
  const root = roots.map((r) => realPath(resolve(r))).find((r) => inside(r, target));
  if (root === undefined) return `${path} is outside the paths this run may write`;
  if (isProtected(root, target)) return `${path} is protected: agents may not change it`;
  return null;
}
