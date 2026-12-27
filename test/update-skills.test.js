import { describe, it, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { cpSync, existsSync, lstatSync, mkdirSync, readdirSync, readlinkSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { templatePath } from '../src/core/assets.js';
import { makeTmp, cleanup, runCli, fileExists, readFile, writeFile } from './helpers.js';

const LIST = '.agent-workspace/manifest.json';
const PLACES = ['.agents/skills', '.claude/skills'];
const UPDATE = ['update', '--yes', '--no-link', '--no-update-clis'];

const listOf = (dir) => JSON.parse(readFile(dir, LIST));
const editList = (dir, change) => {
  const list = listOf(dir);
  change(list);
  writeFile(dir, LIST, JSON.stringify(list, null, 2) + '\n');
};
const link = (to, dir, rel) => symlinkSync(to, join(dir, rel), 'junction');
const nextHour = () => new Date(Date.now() + 3600_000).toISOString();

function tree(dir, rel = '') {
  return readdirSync(join(dir, rel)).sort().flatMap((name) => {
    const path = rel ? `${rel}/${name}` : name;
    const stat = lstatSync(join(dir, path));
    if (stat.isSymbolicLink()) return [`${path} -> ${readlinkSync(join(dir, path))}`];
    return stat.isDirectory() ? tree(dir, path) : [`${path}: ${readFile(dir, path)}`];
  });
}

describe('update and the skills it did not install', { concurrency: 4 }, () => {
  let base;
  const made = [];
  before(async () => {
    base = makeTmp();
    await runCli(['init', '--yes', '--providers', 'claude,antigravity,codex', '--no-link'], base);
  });
  after(() => [base, ...made].forEach(cleanup));

  const workspace = () => {
    const dir = makeTmp();
    made.push(dir);
    cpSync(base, dir, { recursive: true, verbatimSymlinks: true });
    return dir;
  };
  const update = async (dir, ...more) => {
    const { code, stdout, stderr } = await runCli([...UPDATE, ...more], dir);
    assert.equal(code, 0, stdout + stderr);
    return stdout;
  };

  it('lists every skill file it installs, in both places', () => {
    const list = listOf(base).managedFiles;
    for (const place of PLACES) {
      for (const rel of ['spec-planner', 'spec-planner/SKILL.md', 'spec-planner/scripts/specs.py']) {
        assert.ok(list.includes(`${place}/${rel}`), `${place}/${rel}`);
      }
    }
    assert.equal(new Set(list).size, list.length, 'no entry twice');
  });

  it('does not install the bytecode caches of the package\'s own scripts', async () => {
    const cache = templatePath('skills', 'spec-planner', 'scripts', '__pycache__');
    const file = join(cache, 'specs.cpython-test.pyc');
    mkdirSync(cache, { recursive: true });
    writeFileSync(file, 'c');
    try {
      const dir = workspace();
      await update(dir);
      assert.ok(!listOf(dir).managedFiles.some((rel) => rel.includes('__pycache__')));
    } finally {
      rmSync(file);
    }
  });

  it('keeps a skill that is not on the list, and says so', async () => {
    const dir = workspace();
    for (const place of PLACES) writeFile(dir, `${place}/my-skill/SKILL.md`, '# mine');
    writeFile(dir, '.agents/skills/my-skill/data/a.txt', 'a');
    const out = await update(dir);
    for (const place of PLACES) {
      assert.equal(readFile(dir, `${place}/my-skill/SKILL.md`), '# mine');
      assert.match(out, new RegExp(`Kept in ${place.replaceAll('.', '\\.')}, not installed by agent-workspace: my-skill`));
    }
    assert.ok(fileExists(dir, '.agents/skills/my-skill/data/a.txt'));
    assert.ok(!listOf(dir).managedFiles.some((rel) => rel.includes('my-skill')));
  });

  it('keeps unknown files inside a shipped skill, and names them', async () => {
    const dir = workspace();
    for (const place of PLACES) {
      writeFile(dir, `${place}/spec-planner/notes.md`, 'mine');
      writeFile(dir, `${place}/spec-planner/scripts/own/x.py`, 'mine');
    }
    writeFile(dir, '.agents/skills/spec-planner/scripts/__pycache__/specs.cpython-312.pyc', 'c');
    const out = await update(dir);
    for (const place of PLACES) {
      assert.equal(readFile(dir, `${place}/spec-planner/notes.md`), 'mine');
      assert.ok(fileExists(dir, `${place}/spec-planner/scripts/own/x.py`));
      assert.ok(out.includes(`Kept in ${place}/spec-planner, not installed by agent-workspace: notes.md, scripts/own/x.py`));
    }
    assert.ok(!out.includes('.pyc'));
  });

  it('removes a listed file that is no longer shipped, with the cache of its script', async () => {
    const dir = workspace();
    const old = '.agents/skills/spec-planner/legacy/old.py';
    writeFile(dir, old, 'old');
    writeFile(dir, '.agents/skills/spec-planner/legacy/__pycache__/old.cpython-312.pyc', 'c');
    editList(dir, (list) => { list.managedFiles.push(old); list.updatedAt = nextHour(); });
    const out = await update(dir);
    assert.ok(out.includes(`Removed stale skill file: ${old}`));
    assert.ok(!fileExists(dir, '.agents/skills/spec-planner/legacy'), 'the empty folder goes too');
    assert.ok(!listOf(dir).managedFiles.includes(old));
  });

  it('saves a retired file as .bak when it was edited', async () => {
    const dir = workspace();
    const old = '.agents/skills/spec-planner/old.md';
    writeFile(dir, old, 'edited');
    editList(dir, (list) => { list.managedFiles.push(old); list.updatedAt = '2020-01-01T00:00:00.000Z'; });
    await update(dir);
    assert.ok(!fileExists(dir, old));
    assert.equal(readFile(dir, `${old}.bak`), 'edited');
  });

  it('removes the listed files of a retired skill and keeps the rest', async () => {
    const dir = workspace();
    const skill = '.claude/skills/retired';
    for (const name of ['SKILL.md', 'scripts/run.py', 'mine.txt']) writeFile(dir, `${skill}/${name}`, name);
    editList(dir, (list) => {
      list.managedFiles.push(skill, `${skill}/SKILL.md`, `${skill}/scripts/run.py`);
      list.updatedAt = nextHour();
    });
    const out = await update(dir);
    assert.deepEqual(tree(dir, skill), [`${skill}/mine.txt: mine.txt`]);
    assert.ok(out.includes(`Removed stale skill: ${skill} (kept mine.txt)`));
    assert.ok(!listOf(dir).managedFiles.some((rel) => rel.startsWith(skill)));
    assert.ok(!(await update(dir)).includes('Removed stale'));
  });

  it('on an older list, removes only the files of a retired skill that did not change since the last update', async () => {
    const dir = workspace();
    for (const name of ['unchanged', 'changed']) writeFile(dir, `.agents/skills/${name}/SKILL.md`, name);
    editList(dir, (list) => { list.managedFiles.push('.agents/skills/unchanged'); list.updatedAt = nextHour(); });
    await update(dir);
    assert.ok(!fileExists(dir, '.agents/skills/unchanged'));
    for (const updatedAt of ['2020-01-01T00:00:00.000Z', 'not a date', undefined]) {
      editList(dir, (list) => { list.managedFiles.push('.agents/skills/changed'); list.updatedAt = updatedAt; });
      await update(dir);
      assert.equal(readFile(dir, '.agents/skills/changed/SKILL.md'), 'changed', String(updatedAt));
    }
  });

  it('on an older list, still keeps extra files inside a shipped skill', async () => {
    const dir = workspace();
    writeFile(dir, '.agents/skills/spec-planner/extra.md', 'x');
    editList(dir, (list) => {
      list.managedFiles = list.managedFiles.filter((rel) => !/^\.\w+\/skills\/[^/]+\//.test(rel));
      list.updatedAt = nextHour();
    });
    await update(dir);
    assert.ok(fileExists(dir, '.agents/skills/spec-planner/extra.md'));
    assert.ok(listOf(dir).managedFiles.includes('.agents/skills/spec-planner/SKILL.md'), 'the list is completed');
    assert.ok(!listOf(dir).managedFiles.includes('.agents/skills/spec-planner/extra.md'));
  });

  it('keeps your skill when the package ships one with the same name', async () => {
    const dir = workspace();
    const forget = (list) => { list.managedFiles = list.managedFiles.filter((rel) => !/skills\/explain(\/|$)/.test(rel)); };
    editList(dir, forget);
    for (const place of PLACES) cleanup(join(dir, place, 'explain'));
    writeFile(dir, '.agents/skills/explain/SKILL.md', '# mine');
    const out = await update(dir);
    assert.deepEqual(tree(dir, '.agents/skills/explain'), ['.agents/skills/explain/SKILL.md: # mine']);
    assert.ok(!fileExists(dir, '.claude/skills/explain'), 'ours is not installed beside it');
    assert.equal(out.split('explain is your own skill').length, 2, 'one warning');
    assert.ok(!listOf(dir).managedFiles.some((rel) => rel.includes('skills/explain')));
    assert.equal((await runCli(['doctor'], dir)).code, 0);
  });

  it('takes over an unlisted skill that is the same as the shipped one', async () => {
    const dir = workspace();
    editList(dir, (list) => { list.managedFiles = list.managedFiles.filter((rel) => !rel.includes('skills/explain')); });
    const out = await update(dir);
    assert.ok(!out.includes('your own skill'));
    for (const place of PLACES) assert.ok(listOf(dir).managedFiles.includes(`${place}/explain/SKILL.md`));
  });

  it('deletes nothing when the list is missing or damaged', async () => {
    const good = JSON.stringify(listOf(base));
    for (const text of [null, '{ broken', '[]', 'null', '{"providers":["claude"],"managedFiles":"x"}',
      good.replace('"managedFiles":[', '"managedFiles":[null,5,{"a":1},"",')]) {
      const dir = workspace();
      writeFile(dir, '.agents/skills/my-skill/SKILL.md', '# mine');
      writeFile(dir, '.agents/skills/spec-planner/notes.md', 'mine');
      if (text === null) cleanup(join(dir, LIST));
      else writeFile(dir, LIST, text);
      await update(dir, '--providers', 'claude');
      assert.equal(readFile(dir, '.agents/skills/my-skill/SKILL.md'), '# mine', String(text).slice(0, 40));
      assert.equal(readFile(dir, '.agents/skills/spec-planner/notes.md'), 'mine');
      assert.ok(listOf(dir).managedFiles.includes('.agents/skills/spec-planner/SKILL.md'));
    }
  });

  it('ignores entries that point outside the skill folders', async () => {
    const dir = workspace();
    const outside = makeTmp();
    made.push(outside);
    writeFile(outside, 'keep.txt', 'keep');
    writeFile(dir, 'specs/keep.md', 'keep');
    writeFile(dir, '.agents/skills/my-skill/SKILL.md', '# mine');
    const bad = [
      '.agents/skills/../../specs', '.agents/skills/../../specs/keep.md', '.agents/skills/spec-planner/../my-skill/SKILL.md',
      '.agents/skills/.', '.agents/skills/./my-skill', '.agents/skills//my-skill', '.agents/skills/',
      '.agent-workspace/tandem/../../specs/keep.md', join(outside, 'keep.txt'), `.agents/skills/../../../${outside}/keep.txt`,
      '..\\..\\specs\\keep.md', '.agents/skills/my-skill\0',
    ];
    editList(dir, (list) => { list.managedFiles.push(...bad); list.updatedAt = nextHour(); });
    await update(dir);
    assert.equal(readFile(outside, 'keep.txt'), 'keep');
    assert.equal(readFile(dir, 'specs/keep.md'), 'keep');
    assert.equal(readFile(dir, '.agents/skills/my-skill/SKILL.md'), '# mine');
    assert.deepEqual(listOf(dir).managedFiles.filter((rel) => bad.includes(rel)), []);
  });

  it('never follows a link when it deletes', async () => {
    const dir = workspace();
    const outside = makeTmp();
    made.push(outside);
    for (const rel of ['skill/SKILL.md', 'sub/old.md', 'gemini/legacy/SKILL.md']) writeFile(outside, rel, 'outside');
    const before = tree(outside);
    link(join(outside, 'skill'), dir, '.agents/skills/linked');
    link(join(outside, 'sub'), dir, '.agents/skills/spec-planner/sub');
    link(join(outside, 'skill/SKILL.md'), dir, '.agents/skills/spec-planner/old.md');
    mkdirSync(join(dir, '.gemini'), { recursive: true });
    link(join(outside, 'gemini'), dir, '.gemini/skills');
    editList(dir, (list) => {
      list.managedFiles.push('.agents/skills/linked', '.agents/skills/linked/SKILL.md', '.agents/skills/spec-planner/sub/old.md',
        '.agents/skills/spec-planner/old.md', '.gemini/skills/legacy', '.gemini/skills/legacy/SKILL.md');
      list.updatedAt = nextHour();
    });
    await update(dir);
    assert.deepEqual(tree(outside), before);
    for (const rel of ['linked', 'spec-planner/sub', 'spec-planner/old.md']) {
      assert.ok(lstatSync(join(dir, '.agents/skills', rel)).isSymbolicLink(), rel);
    }
  });

  it('works when .claude/skills is a link to .agents/skills', async () => {
    const dir = workspace();
    cleanup(join(dir, '.claude/skills'));
    link(join('..', '.agents', 'skills'), dir, '.claude/skills');
    writeFile(dir, '.agents/skills/my-skill/SKILL.md', '# mine');
    writeFile(dir, '.agents/skills/retired/SKILL.md', 'old');
    editList(dir, (list) => {
      list.managedFiles.push(...PLACES.flatMap((p) => [`${p}/retired`, `${p}/retired/SKILL.md`]));
      list.updatedAt = nextHour();
    });
    await update(dir);
    assert.ok(fileExists(dir, '.agents/skills/my-skill/SKILL.md'));
    assert.ok(!fileExists(dir, '.agents/skills/retired'));
  });

  it('keeps unknown skills in the old .gemini/skills and removes listed ones', async () => {
    const dir = workspace();
    for (const name of ['specs-planner', 'mine']) writeFile(dir, `.gemini/skills/${name}/SKILL.md`, name);
    editList(dir, (list) => { list.managedFiles.push('.gemini/skills/specs-planner'); list.updatedAt = nextHour(); });
    await update(dir);
    assert.ok(!fileExists(dir, '.gemini/skills/specs-planner'));
    assert.ok(fileExists(dir, '.gemini/skills/mine/SKILL.md'));
    assert.equal((await runCli(['doctor'], dir)).code, 0);
  });

  it('--dry-run names what it would remove and keep, and changes nothing', async () => {
    const dir = workspace();
    writeFile(dir, '.agents/skills/my-skill/SKILL.md', '# mine');
    writeFile(dir, '.agents/skills/retired/SKILL.md', 'old');
    writeFile(dir, '.agents/skills/spec-planner/old.md', 'old');
    editList(dir, (list) => {
      list.managedFiles.push('.agents/skills/retired', '.agents/skills/retired/SKILL.md', '.agents/skills/spec-planner/old.md');
      list.updatedAt = nextHour();
    });
    const before = tree(dir);
    const out = await update(dir, '--dry-run').catch((error) => error.message);
    assert.deepEqual(tree(dir), before);
    assert.ok(out.includes('Would remove stale skill: .agents/skills/retired'));
    assert.ok(out.includes('Would remove stale skill file: .agents/skills/spec-planner/old.md'));
    assert.ok(out.includes('Kept in .agents/skills, not installed by agent-workspace: my-skill'));
  });

  it('init --force keeps the old list and what is not on it', async () => {
    const dir = workspace();
    writeFile(dir, '.agents/skills/my-skill/SKILL.md', '# mine');
    writeFile(dir, '.agents/skills/changed/SKILL.md', 'changed');
    writeFile(dir, '.agents/skills/retired/SKILL.md', 'old');
    editList(dir, (list) => {
      list.managedFiles.push('.agents/skills/changed', '.agents/skills/retired', '.agents/skills/retired/SKILL.md');
      list.updatedAt = '2020-01-01T00:00:00.000Z';
    });
    const { code, stdout } = await runCli(['init', '--force', '--yes', '--providers', 'claude', '--no-link'], dir);
    assert.equal(code, 0, stdout);
    assert.ok(fileExists(dir, '.agents/skills/my-skill/SKILL.md'));
    assert.ok(fileExists(dir, '.agents/skills/changed/SKILL.md'), 'its files changed since the last update');
    assert.ok(!fileExists(dir, '.agents/skills/retired/SKILL.md'));
    assert.ok(Date.parse(listOf(dir).updatedAt) > Date.now() - 600_000);
    const shipped = readdirSync(join(base, '.agents/skills')).length;
    assert.match(stdout, new RegExp(`Skills: ${shipped * 2} directories`));
  });
});

describe('doctor and the installed list', () => {
  let dir;
  before(async () => {
    dir = makeTmp();
    await runCli(['init', '--yes', '--providers', 'claude', '--no-link'], dir);
  });
  after(() => cleanup(dir));

  it('accepts a skill that is not on the list and fails for a listed leftover', async () => {
    for (const place of PLACES) writeFile(dir, `${place}/my-skill/SKILL.md`, '# mine');
    assert.equal((await runCli(['doctor'], dir)).code, 0);
    editList(dir, (list) => list.managedFiles.push('.claude/skills/my-skill'));
    const { code, stdout } = await runCli(['doctor'], dir);
    assert.notEqual(code, 0);
    assert.match(stdout, /✗ No stale skill: \.claude\/skills\/my-skill/);
  });

  it('still fails when a shipped skill is missing', async () => {
    editList(dir, (list) => { list.managedFiles = list.managedFiles.filter((rel) => !rel.includes('my-skill')); });
    cleanup(join(dir, '.claude/skills/explain'));
    assert.ok(!existsSync(join(dir, '.claude/skills/explain')));
    const { code, stdout } = await runCli(['doctor'], dir);
    assert.notEqual(code, 0);
    assert.match(stdout, /✗ \[claude\] skill exists: explain/);
  });
});
