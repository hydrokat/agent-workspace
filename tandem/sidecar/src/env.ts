/**
 * The environment Claude Code runs with. The SDK's `env` replaces the child
 * environment, so this is the whole of it: forge credentials and the SSH agent
 * never reach an agent, because only the host pushes and opens pull requests.
 */

const DENIED = new Set([
  "GH_TOKEN",
  "GITHUB_TOKEN",
  "GH_ENTERPRISE_TOKEN",
  "GITHUB_ENTERPRISE_TOKEN",
  "GITLAB_TOKEN",
  "GL_TOKEN",
  "GITLAB_PRIVATE_TOKEN",
  "CI_JOB_TOKEN",
  "SSH_AUTH_SOCK",
  "SSH_AGENT_PID",
]);

const FORGE_PREFIX = /^(GH|GITHUB|GITLAB|GL|GLAB)_/;
const SECRET_WORD = /(TOKEN|PAT|SECRET|PASSWORD)/;

export function agentEnv(source: Record<string, string | undefined>): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [name, value] of Object.entries(source)) {
    if (value === undefined || DENIED.has(name)) continue;
    if (FORGE_PREFIX.test(name) && SECRET_WORD.test(name)) continue;
    env[name] = value;
  }
  return env;
}
