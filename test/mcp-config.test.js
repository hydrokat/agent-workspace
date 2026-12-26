import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, symlinkSync, rmSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  syncProviderMcpConfig,
  syncAllMcpConfigs,
  MAX_MCP_CONFIG_BYTES,
  PROVIDER_MCP_FILES,
} from '../src/core/mcp-config.js';

function withTempDir(fn) {
  const dir = mkdtempSync(join(tmpdir(), 'mcp-cfg-'));
  try {
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('registers tandem MCP entry for all four providers preserving existing entries', () => {
  withTempDir((dir) => {
    writeFileSync(join(dir, '.mcp.json'), JSON.stringify({
      mcpServers: { other: { command: 'node', args: ['server.js'] } },
    }, null, 2));
    mkdirSync(join(dir, '.codex'), { recursive: true });
    writeFileSync(join(dir, '.codex/config.toml'), '# keep this comment\nmodel = "gpt-5"\n');
    mkdirSync(join(dir, '.agents'), { recursive: true });
    writeFileSync(join(dir, '.agents/mcp_config.json'), JSON.stringify({ mcpServers: { existing: { command: 'echo' } } }));
    writeFileSync(join(dir, 'opencode.json'), JSON.stringify({ theme: 'dark', mcp: { servers: { foo: { type: 'local', command: ['foo'] } } } }));

    const manifest = { mcpRegistered: [] };
    syncAllMcpConfigs(dir, ['claude', 'codex', 'antigravity', 'opencode'], manifest);

    const claude = JSON.parse(readFileSync(join(dir, '.mcp.json'), 'utf8'));
    assert.deepEqual(claude.mcpServers.other, { command: 'node', args: ['server.js'] });
    assert.deepEqual(claude.mcpServers.tandem, { command: './run.sh', args: ['mcp'] });
    assert.ok(existsSync(join(dir, '.mcp.json.bak')));

    const codex = readFileSync(join(dir, '.codex/config.toml'), 'utf8');
    assert.ok(codex.includes('# keep this comment'));
    assert.ok(codex.includes('[mcp_servers.tandem]'));
    assert.ok(codex.includes('command = "./run.sh"'));

    const agy = JSON.parse(readFileSync(join(dir, '.agents/mcp_config.json'), 'utf8'));
    assert.deepEqual(agy.mcpServers.existing, { command: 'echo' });
    assert.deepEqual(agy.mcpServers.tandem, { command: './run.sh', args: ['mcp'] });

    const oc = JSON.parse(readFileSync(join(dir, 'opencode.json'), 'utf8'));
    assert.equal(oc.theme, 'dark');
    assert.deepEqual(oc.mcp.servers.foo, { type: 'local', command: ['foo'] });
    assert.deepEqual(oc.mcp.servers.tandem, { type: 'local', command: ['./run.sh', 'mcp'] });

    for (const rel of Object.values(PROVIDER_MCP_FILES)) {
      const text = readFileSync(join(dir, rel), 'utf8');
      assert.ok(!text.includes('/Users/') && !text.includes('/home/'), `${rel} must not contain home path`);
      assert.ok(!text.toLowerCase().includes('token'), `${rel} must not contain tokens`);
    }
  });
});

test('keeps conflicting, invalid, symlinked, and oversized files untouched', () => {
  withTempDir((dir) => {
    const conflictBody = JSON.stringify({ mcpServers: { tandem: { command: 'custom', args: ['x'] } } }, null, 2);
    writeFileSync(join(dir, '.mcp.json'), conflictBody);
    const conflict = syncProviderMcpConfig(dir, 'claude', { mcpRegistered: [] });
    assert.equal(conflict.action, 'conflict');
    assert.equal(readFileSync(join(dir, '.mcp.json'), 'utf8'), conflictBody);

    writeFileSync(join(dir, 'opencode.json'), '{not valid json');
    const invalid = syncProviderMcpConfig(dir, 'opencode', { mcpRegistered: [] });
    assert.equal(invalid.action, 'invalid');
    assert.equal(readFileSync(join(dir, 'opencode.json'), 'utf8'), '{not valid json');

    mkdirSync(join(dir, '.agents'), { recursive: true });
    const outside = join(dir, 'outside.json');
    writeFileSync(outside, '{}');
    symlinkSync(outside, join(dir, '.agents/mcp_config.json'));
    const sym = syncProviderMcpConfig(dir, 'antigravity', { mcpRegistered: [] });
    assert.equal(sym.action, 'skipped');
    assert.equal(sym.reason, 'symlink');

    mkdirSync(join(dir, '.codex'), { recursive: true });
    writeFileSync(join(dir, '.codex/config.toml'), 'x'.repeat(MAX_MCP_CONFIG_BYTES + 10));
    const big = syncProviderMcpConfig(dir, 'codex', { mcpRegistered: [] });
    assert.equal(big.action, 'skipped');
    assert.equal(big.reason, 'too_large');
  });
});

test('respects user removal after initial registration', () => {
  withTempDir((dir) => {
    const manifest = { mcpRegistered: [] };
    syncProviderMcpConfig(dir, 'claude', manifest);
    assert.deepEqual(manifest.mcpRegistered, ['claude']);

    writeFileSync(join(dir, '.mcp.json'), JSON.stringify({ mcpServers: {} }, null, 2));
    const res = syncProviderMcpConfig(dir, 'claude', manifest);
    assert.equal(res.action, 'respected');
    assert.deepEqual(JSON.parse(readFileSync(join(dir, '.mcp.json'), 'utf8')), { mcpServers: {} });
  });
});
