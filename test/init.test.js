import { describe, it, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { makeTmp, cleanup, runCli, fileExists, readFile, writeFile } from './helpers.js';

describe('init', () => {
  let dir;
  before(() => { dir = makeTmp(); });
  after(() => cleanup(dir));

  it('creates workspace structure', async () => {
    const { code } = await runCli(['init', '--yes', '--providers', 'claude', '--no-link'], dir);
    assert.equal(code, 0, 'should exit 0');

    // Dirs
    assert.ok(fileExists(dir, '.agents/agents'), '.agents/agents exists');
    assert.ok(fileExists(dir, '.agents/skills'), '.agents/skills exists');
    assert.ok(!fileExists(dir, 'knowledgebase'), 'knowledgebase not created on disk in store mode');
    assert.ok(!fileExists(dir, 'specs'), 'specs not created on disk in store mode');
    assert.ok(!fileExists(dir, 'sprints'), 'sprints not created on disk in store mode');
    assert.ok(fileExists(dir, 'workflows'), 'workflows exists');
    assert.ok(fileExists(dir, '.tmp'), '.tmp exists');

    // Starter files seeded under .agent-workspace/seed/ for first store open
    assert.ok(fileExists(dir, 'AGENTS.md'), 'AGENTS.md created');
    assert.ok(fileExists(dir, 'WORKFLOW.md'), 'WORKFLOW.md created');
    assert.ok(fileExists(dir, '.agent-workspace/seed/specs/in-progress.md'), 'seed specs/in-progress.md created');
    assert.ok(fileExists(dir, '.agent-workspace/seed/sprints/README.md'), 'seed sprints/README.md created');
    assert.ok(
      fileExists(dir, 'workflows/default-delivery.yaml'),
      'workflows/default-delivery.yaml created'
    );
    assert.ok(
      fileExists(dir, '.agent-workspace/seed/knowledgebase/README.md'),
      'seed knowledgebase/README.md created'
    );
    const gitignore = readFile(dir, '.gitignore');
    assert.ok(gitignore.includes('.factory/'), '.gitignore ignores .factory/');
    assert.ok(gitignore.includes('/specs/'), '.gitignore ignores /specs/');
    assert.ok(gitignore.includes('/sprints/'), '.gitignore ignores /sprints/');
    assert.ok(gitignore.includes('/knowledgebase/'), '.gitignore ignores /knowledgebase/');
    assert.equal(JSON.parse(readFile(dir, '.factory/workspace.json')).authority, 'store');

    // Canonical agents installed
    assert.ok(fileExists(dir, '.agents/agents/tech-lead-orchestrator/AGENT.md'), 'canonical agent installed');
    assert.ok(fileExists(dir, '.agents/agents/project-manager/AGENT.md'), 'project-manager agent installed');
    assert.ok(fileExists(dir, '.agents/skills/code-review-remediation/SKILL.md'), 'code review remediation skill installed');

    // Claude provider output
    assert.ok(fileExists(dir, '.claude/agents/tech-lead-orchestrator.md'), 'claude agent generated');
    assert.ok(fileExists(dir, '.claude/agents/project-manager.md'), 'claude project-manager agent generated');

    // Manifest
    assert.ok(fileExists(dir, '.agent-workspace/manifest.json'), 'manifest written');
    const manifest = JSON.parse(readFile(dir, '.agent-workspace/manifest.json'));
    assert.deepEqual(manifest.providers, ['claude']);
    assert.equal(manifest.authority, 'store');
  });

  it('model injected in generated claude agent', async () => {
    const content = readFile(dir, '.claude/agents/tech-lead-orchestrator.md');
    assert.ok(content.includes('model:'), 'model field present');
    assert.match(content, /^model: claude-opus-5-6$/m, 'correct model injected');
  });

  it('claude agent has no tools field', async () => {
    const content = readFile(dir, '.claude/agents/senior-backend-dev.md');
    assert.ok(!content.match(/^tools:/m), 'tools field removed for claude');
  });

  it('guards against re-init without --force', async () => {
    const { code, stdout, stderr } = await runCli(['init', '--yes', '--no-link'], dir);
    const output = stdout + stderr;
    assert.ok(output.includes('manifest') || output.includes('update'), 'warns about existing manifest');
  });

  it('keeps folder mode and offers migration when specs/ already exists', async () => {
    const legacy = makeTmp();
    try {
      writeFile(legacy, 'specs/p-001/impl.md', '# Existing plan\n');
      const { code, stdout, stderr } = await runCli(['init', '--yes', '--providers', 'claude', '--no-link'], legacy);
      assert.equal(code, 0);
      assert.ok((stdout + stderr).includes('--migrate-store'), 'offers migration command');
      assert.ok(fileExists(legacy, 'specs/p-001/impl.md'), 'existing specs preserved');
      const manifest = JSON.parse(readFile(legacy, '.agent-workspace/manifest.json'));
      assert.notEqual(manifest.authority, 'store');
    } finally {
      cleanup(legacy);
    }
  });
});

describe('init with multiple providers', () => {
  let dir;
  before(async () => {
    dir = makeTmp();
    await runCli(['init', '--yes', '--providers', 'claude,antigravity,codex', '--no-link'], dir);
  });
  after(() => cleanup(dir));

  it('generates claude outputs', () => {
    assert.ok(fileExists(dir, '.claude/agents/tech-lead-orchestrator.md'));
  });

  it('generates antigravity outputs with tools field', () => {
    assert.ok(fileExists(dir, '.gemini/agents/tech-lead-orchestrator.md'));
    const content = readFile(dir, '.gemini/agents/tech-lead-orchestrator.md');
    assert.ok(content.includes('tools:'), 'antigravity agent has tools field');
    assert.ok(content.includes('"*"'), 'antigravity tools is wildcard');
  });

  it('antigravity does not create a separate skills directory', () => {
    assert.ok(!fileExists(dir, '.gemini/skills'), 'no .gemini/skills created for antigravity');
  });

  it('injects model into codex native agent', () => {
    const content = readFile(dir, '.agents/agents/terminal-agent/AGENT.md');
    assert.ok(content.includes('model:'), 'codex agent has model field');
  });

  it('manifest records all three providers', () => {
    const manifest = JSON.parse(readFile(dir, '.agent-workspace/manifest.json'));
    assert.ok(manifest.providers.includes('claude'));
    assert.ok(manifest.providers.includes('antigravity'));
    assert.ok(manifest.providers.includes('codex'));
  });

  it('installs the 5 specialist agents with provider-specific models', () => {
    for (const agent of [
      'devops-engineer',
      'marketing-executive',
      'design-executive',
      'research-agent',
      'customer-support',
    ]) {
      assert.ok(fileExists(dir, `.agents/agents/${agent}/AGENT.md`), `${agent} canonical`);
      assert.ok(fileExists(dir, `.claude/agents/${agent}.md`), `${agent} claude`);
      assert.ok(fileExists(dir, `.gemini/agents/${agent}.md`), `${agent} antigravity`);
      assert.ok(readFile(dir, `.claude/agents/${agent}.md`).includes('model:'), `${agent} claude model`);
      assert.ok(readFile(dir, `.gemini/agents/${agent}.md`).includes('model:'), `${agent} gemini model`);
      assert.ok(readFile(dir, `.agents/agents/${agent}/AGENT.md`).includes('model:'), `${agent} codex model`);
    }
  });
});
