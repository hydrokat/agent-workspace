import { describe, it, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdirSync, unlinkSync, writeFileSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { makeTmp, cleanup, runCli, fileExists, readFile, writeFile } from './helpers.js';

const BIN = join(import.meta.dirname, '..', 'bin', 'agent-workspace.js');

describe('doctor', () => {
  let dir;
  before(async () => {
    dir = makeTmp();
    await runCli(['init', '--yes', '--providers', 'claude', '--no-link'], dir);
  });
  after(() => cleanup(dir));

  it('passes on a correctly initialized workspace', async () => {
    const { code } = await runCli(['doctor'], dir);
    assert.equal(code, 0, 'doctor exits 0 on clean workspace');
  });

  it('fails when a generated agent is deleted', async () => {
    const agentPath = join(dir, '.claude/agents/tech-lead-orchestrator.md');
    unlinkSync(agentPath);

    const { code, stdout, stderr } = await runCli(['doctor'], dir);
    assert.notEqual(code, 0, 'doctor exits non-zero');
    const output = stdout + stderr;
    assert.ok(output.includes('tech-lead-orchestrator'), 'reports missing agent');

    // restore
    await runCli(['update', '--yes', '--no-link'], dir);
  });

  it('fails when model value is wrong', async () => {
    const rel = '.claude/agents/terminal-agent.md';
    const content = readFile(dir, rel);
    const corrupted = content.replace(/^model:.*$/m, 'model: wrong-model-id');
    writeFile(dir, rel, corrupted);

    const { code, stdout, stderr } = await runCli(['doctor'], dir);
    assert.notEqual(code, 0, 'doctor exits non-zero on bad model');
    const output = stdout + stderr;
    assert.ok(output.includes('terminal-agent'), 'reports which agent has bad model');

    // restore
    await runCli(['update', '--yes', '--no-link'], dir);
  });

  it('--json emits structured output', async () => {
    const { stdout } = await runCli(['doctor', '--json'], dir);
    const lines = stdout.split('\n').filter(Boolean);
    assert.ok(lines.length > 0, 'produces json lines');
    const first = JSON.parse(lines[0]);
    assert.ok(typeof first.level === 'string', 'json records have level');
    assert.ok(typeof first.message === 'string', 'json records have message');
  });

  it('fails when a template skill SKILL.md is missing', async () => {
    const skillMd = join(dir, '.agents/skills/spec-implement/SKILL.md');
    unlinkSync(skillMd);

    const { code, stdout, stderr } = await runCli(['doctor'], dir);
    assert.notEqual(code, 0, 'doctor exits non-zero on missing skill');
    const output = stdout + stderr;
    assert.ok(output.includes('spec-implement'), 'reports missing skill');

    // restore
    await runCli(['update', '--yes', '--no-link'], dir);
  });

  async function withLeftover(rel, check) {
    const list = join(dir, '.agent-workspace/manifest.json');
    const before = readFileSync(list, 'utf8');
    const manifest = JSON.parse(before);
    manifest.managedFiles.push(rel);
    writeFileSync(list, JSON.stringify(manifest));
    mkdirSync(join(dir, rel), { recursive: true });
    writeFileSync(join(dir, rel, 'SKILL.md'), '# Stale');
    try {
      await check();
    } finally {
      cleanup(join(dir, rel));
      writeFileSync(list, before);
    }
  }

  it('fails when a skill it installed earlier is left in .agents/skills', async () => {
    await withLeftover('.agents/skills/stale-skill', async () => {
      const { code, stdout, stderr } = await runCli(['doctor'], dir);
      assert.notEqual(code, 0, 'doctor exits non-zero on stale skill directory');
      assert.ok((stdout + stderr).includes('stale-skill'), 'reports stale skill');
    });
  });

  it('fails when a skill it installed earlier is left in .gemini/skills', async () => {
    await withLeftover('.gemini/skills/specs-planner', async () => {
      const { code, stdout, stderr } = await runCli(['doctor'], dir);
      assert.notEqual(code, 0, 'doctor exits non-zero on legacy .gemini/skills');
      assert.ok((stdout + stderr).includes('.gemini/skills'), 'reports legacy .gemini/skills');
    });
  });

  it('prints its whole report when the reader is slow', async () => {
    await withLeftover('.gemini/skills/specs-planner', async () => {
      const { code, stdout } = await new Promise((resolve) => {
        const proc = spawn(process.execPath, [BIN, 'doctor'], { cwd: dir });
        let stdout = '';
        proc.stdout.on('data', (d) => { stdout += d; });
        proc.on('close', (code) => resolve({ code, stdout }));
        // Blocks this process, so nothing reads the pipe while doctor writes.
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1000);
      });
      assert.equal(code, 1);
      assert.ok(stdout.includes('.gemini/skills'), 'the last lines of the report arrive');
    });
  });

  it('warns when workflows/default-delivery.yaml is missing without failing', async () => {
    const wfPath = join(dir, 'workflows/default-delivery.yaml');
    unlinkSync(wfPath);

    const { code, stdout, stderr } = await runCli(['doctor'], dir);
    assert.equal(code, 0, 'doctor still exits 0 when default-delivery.yaml is missing');
    const output = stdout + stderr;
    assert.ok(output.includes('workflows/default-delivery.yaml'), 'warns about missing default workflow');

    // restore
    await runCli(['update', '--yes', '--no-link'], dir);
  });

  it('reports store health, last backup, and leftover folders in store mode', async () => {
    writeFile(dir, 'specs/leftover.md', '# Leftover\n');
    const { code, stdout, stderr } = await runCli(['doctor'], dir);
    assert.equal(code, 0);
    const output = stdout + stderr;
    assert.ok(output.includes('Workspace store authority: store'), 'reports store authority');
    assert.ok(output.includes('Last store backup:'), 'reports last backup status');
    assert.ok(output.includes('Leftover folder present in store mode: specs/'), 'warns on leftover folder');
    cleanup(join(dir, 'specs'));
  });
});
