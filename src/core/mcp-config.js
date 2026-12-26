import {
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  renameSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join } from 'node:path';
import { log } from './log.js';

export const MAX_MCP_CONFIG_BYTES = 1024 * 1024;
export const MCP_LAUNCHER = './run.sh';
export const MCP_ARGS = ['mcp'];

export const PROVIDER_MCP_FILES = {
  claude: '.mcp.json',
  codex: '.codex/config.toml',
  antigravity: '.agents/mcp_config.json',
  opencode: 'opencode.json',
};

const JSON_ENTRY = {
  command: MCP_LAUNCHER,
  args: MCP_ARGS,
};

const OPENCODE_ENTRY = {
  type: 'local',
  command: [MCP_LAUNCHER, ...MCP_ARGS],
};

const CODEX_BLOCK = [
  '[mcp_servers.tandem]',
  `command = "${MCP_LAUNCHER}"`,
  `args = ["${MCP_ARGS[0]}"]`,
  '',
].join('\n');

export function manualSnippet(providerName) {
  const file = PROVIDER_MCP_FILES[providerName];
  if (providerName === 'codex') {
    return `${file}:\n${CODEX_BLOCK.trimEnd()}`;
  }
  if (providerName === 'opencode') {
    return `${file}:\n${JSON.stringify({ mcp: { servers: { tandem: OPENCODE_ENTRY } } }, null, 2)}`;
  }
  return `${file}:\n${JSON.stringify({ mcpServers: { tandem: JSON_ENTRY } }, null, 2)}`;
}

function sameEntry(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
}

function atomicWrite(filePath, content, existed, previous) {
  mkdirSync(dirname(filePath), { recursive: true });
  if (existed && previous !== undefined) {
    writeFileSync(`${filePath}.bak`, previous, 'utf8');
  }
  const tmp = `${filePath}.tmp.${process.pid}`;
  writeFileSync(tmp, content, 'utf8');
  renameSync(tmp, filePath);
}

function inspectExistingFile(filePath) {
  if (!existsSync(filePath)) {
    try {
      const lst = lstatSync(filePath);
      if (lst.isSymbolicLink()) return { status: 'symlink' };
    } catch {
      return { status: 'absent' };
    }
    return { status: 'absent' };
  }
  const lst = lstatSync(filePath);
  if (lst.isSymbolicLink()) return { status: 'symlink' };
  if (!lst.isFile()) return { status: 'not_file' };
  if (lst.size > MAX_MCP_CONFIG_BYTES) return { status: 'too_large' };
  return { status: 'ok', content: readFileSync(filePath, 'utf8') };
}

function mergeJsonConfig(providerName, existingContent, filePath, dryRun) {
  let parsed = {};
  if (existingContent !== null) {
    try {
      const val = JSON.parse(existingContent);
      if (!val || typeof val !== 'object' || Array.isArray(val)) {
        return { action: 'invalid' };
      }
      parsed = val;
    } catch {
      return { action: 'invalid' };
    }
  }

  if (providerName === 'opencode') {
    const mcp = parsed.mcp && typeof parsed.mcp === 'object' && !Array.isArray(parsed.mcp)
      ? { ...parsed.mcp }
      : {};
    const servers = mcp.servers && typeof mcp.servers === 'object' && !Array.isArray(mcp.servers)
      ? { ...mcp.servers }
      : {};
    if (Object.prototype.hasOwnProperty.call(servers, 'tandem')) {
      return sameEntry(servers.tandem, OPENCODE_ENTRY)
        ? { action: 'unchanged' }
        : { action: 'conflict' };
    }
    servers.tandem = OPENCODE_ENTRY;
    mcp.servers = servers;
    parsed.mcp = mcp;
  } else {
    const servers = parsed.mcpServers && typeof parsed.mcpServers === 'object' && !Array.isArray(parsed.mcpServers)
      ? { ...parsed.mcpServers }
      : {};
    if (Object.prototype.hasOwnProperty.call(servers, 'tandem')) {
      return sameEntry(servers.tandem, JSON_ENTRY)
        ? { action: 'unchanged' }
        : { action: 'conflict' };
    }
    servers.tandem = JSON_ENTRY;
    parsed.mcpServers = servers;
  }

  const next = JSON.stringify(parsed, null, 2) + '\n';
  if (!dryRun) atomicWrite(filePath, next, existingContent !== null, existingContent);
  return { action: existingContent === null ? 'created' : 'updated' };
}

function hasCodexTandemSection(content) {
  return /^\s*\[mcp_servers\.tandem(?:\.[^\]]+)?\]\s*$/m.test(content);
}

function codexSectionMatches(content) {
  const match = content.match(/^\s*\[mcp_servers\.tandem\]\s*\n([\s\S]*?)(?=^\s*\[|\s*$)/m);
  if (!match) return false;
  const body = match[1];
  const hasCmd = new RegExp(`^\\s*command\\s*=\\s*"${MCP_LAUNCHER.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}"\\s*$`, 'm').test(body);
  const hasArgs = /^\s*args\s*=\s*\[\s*"mcp"\s*\]\s*$/m.test(body);
  return hasCmd && hasArgs;
}

function mergeCodexConfig(existingContent, filePath, dryRun) {
  if (existingContent === null) {
    if (!dryRun) atomicWrite(filePath, CODEX_BLOCK, false);
    return { action: 'created' };
  }
  if (hasCodexTandemSection(existingContent)) {
    return codexSectionMatches(existingContent)
      ? { action: 'unchanged' }
      : { action: 'conflict' };
  }
  const sep = existingContent.length === 0 || existingContent.endsWith('\n\n')
    ? ''
    : existingContent.endsWith('\n') ? '\n' : '\n\n';
  const next = `${existingContent}${sep}${CODEX_BLOCK}`;
  if (!dryRun) atomicWrite(filePath, next, true, existingContent);
  return { action: 'updated' };
}

export function syncProviderMcpConfig(target, providerName, manifest = null, dryRun = false) {
  const rel = PROVIDER_MCP_FILES[providerName];
  if (!rel) return { action: 'unsupported', file: null };

  const previouslyRegistered = Array.isArray(manifest?.mcpRegistered)
    && manifest.mcpRegistered.includes(providerName);

  const filePath = join(target, rel);
  const info = inspectExistingFile(filePath);
  if (info.status === 'symlink' || info.status === 'not_file' || info.status === 'too_large') {
    log.warn(`[${providerName}] leaving ${rel} untouched (${info.status}). Add manually:\n${manualSnippet(providerName)}`);
    return { action: 'skipped', reason: info.status, file: rel };
  }

  if (previouslyRegistered) {
    // Respect a user's later removal or modification instead of re-adding tandem.
    return { action: 'respected', file: rel };
  }

  const existingContent = info.status === 'ok' ? info.content : null;
  const result = providerName === 'codex'
    ? mergeCodexConfig(existingContent, filePath, dryRun)
    : mergeJsonConfig(providerName, existingContent, filePath, dryRun);

  if (result.action === 'invalid') {
    log.warn(`[${providerName}] could not parse ${rel}; left untouched. Add manually:\n${manualSnippet(providerName)}`);
  } else if (result.action === 'conflict') {
    log.warn(`[${providerName}] existing different "tandem" MCP entry in ${rel} kept untouched.`);
  } else if (result.action === 'created') {
    log.created(rel);
  } else if (result.action === 'updated') {
    log.backedUp(`${rel}.bak`);
    log.updated(rel);
  } else if (result.action === 'unchanged') {
    log.unchanged(rel);
  }

  if (!dryRun && manifest && (result.action === 'created' || result.action === 'updated' || result.action === 'unchanged')) {
    if (!Array.isArray(manifest.mcpRegistered)) manifest.mcpRegistered = [];
    if (!manifest.mcpRegistered.includes(providerName)) manifest.mcpRegistered.push(providerName);
  }

  return { ...result, file: rel };
}

export function syncAllMcpConfigs(target, providers, manifest = null, dryRun = false) {
  const results = [];
  for (const providerName of providers) {
    results.push({ provider: providerName, ...syncProviderMcpConfig(target, providerName, manifest, dryRun) });
  }
  return results;
}
