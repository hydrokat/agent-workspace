import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  checkMigrationPreconditions,
  migrateWorkspaceToStore,
  MIGRATION_RECORD_REL,
  undoStoreMigration,
  validateBranchName,
} from '../src/core/store-migration.js';

function withTemp(fn) {
  const dir = mkdtempSync(join(tmpdir(), 'store-mig-'));
  try {
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function git(cwd, args) {
  const r = spawnSync('git', args, { cwd, encoding: 'utf8' });
  assert.equal(r.status, 0, `git ${args.join(' ')} failed: ${r.stderr}`);
  return r.stdout.trim();
}

function stubTandem(failOn = null) {
  const calls = [];
  const fn = (_cwd, args) => {
    const key = args.slice(0, 2).join(' ');
    calls.push(key);
    if (failOn === args[1]) return { ok: false, out: '', err: `injected failure at ${args[1]}`, status: 1 };
    return { ok: true, out: `${key} ok`, err: '', status: 0 };
  };
  return { fn, calls };
}

test('refuses agent terminals and dirty unrelated files before changing anything', () => {
  withTemp((dir) => {
    const agent = checkMigrationPreconditions(dir, { env: { TANDEM_ROLE: 'coder' } });
    assert.equal(agent.ok, false);
    assert.match(agent.blockers[0], /TANDEM_ROLE/);

    git(dir, ['init', '-q', '-b', 'trunk']);
    git(dir, ['config', 'user.name', 'Test']);
    git(dir, ['config', 'user.email', 'test@local']);
    mkdirSync(join(dir, 'specs'), { recursive: true });
    writeFileSync(join(dir, 'specs/README.md'), '# Specs\n');
    writeFileSync(join(dir, 'notes.txt'), 'dirty\n');

    const dirty = checkMigrationPreconditions(dir, { env: {} });
    assert.equal(dirty.ok, false);
    assert.deepEqual(dirty.unrelated, ['notes.txt']);
  });
});

test('leaves folders untouched when backup, import, branch-check, verify, restore, or authority fails', () => {
  for (const [failCmd, expectedStage] of [
    ['backup', 'backup'],
    ['import', 'import'],
    ['check', 'branch-check'],
    ['verify', 'verify'],
    ['restore', 'test-restore'],
    ['authority', 'set-authority'],
  ]) {
    withTemp((dir) => {
      mkdirSync(join(dir, 'specs'), { recursive: true });
      writeFileSync(join(dir, 'specs/README.md'), '# Keep me\n');
      const stub = stubTandem(failCmd);
      const res = migrateWorkspaceToStore(dir, { env: {}, runTandem: stub.fn });
      assert.equal(res.ok, false, `expected failure for ${failCmd}`);
      assert.equal(res.stage, expectedStage);
      assert.ok(existsSync(join(dir, 'specs/README.md')), `${expectedStage} failure must preserve specs/`);
    });
  }
});

test('migrates, ignores .factory and old folders, writes record, and merges into trunk', () => {
  withTemp((dir) => {
    git(dir, ['init', '-q', '-b', 'trunk']);
    git(dir, ['config', 'user.name', 'Test']);
    git(dir, ['config', 'user.email', 'test@local']);
    writeFileSync(join(dir, 'app.js'), 'console.log(1);\n');
    git(dir, ['add', 'app.js']);
    git(dir, ['commit', '-q', '-m', 'init']);

    git(dir, ['checkout', '-q', '-b', 'feature/work']);
    mkdirSync(join(dir, 'specs'), { recursive: true });
    mkdirSync(join(dir, 'sprints'), { recursive: true });
    mkdirSync(join(dir, 'knowledgebase'), { recursive: true });
    writeFileSync(join(dir, 'specs/README.md'), '# Specs\n');
    writeFileSync(join(dir, 'sprints/README.md'), '# Sprints\n');
    writeFileSync(join(dir, 'knowledgebase/README.md'), '# KB\n');

    const stub = stubTandem();
    const res = migrateWorkspaceToStore(dir, { env: {}, runTandem: stub.fn });
    assert.equal(res.ok, true);
    assert.equal(res.merged, true);
    assert.equal(git(dir, ['branch', '--show-current']), 'trunk');
    assert.ok(!existsSync(join(dir, 'specs')));
    assert.ok(!existsSync(join(dir, 'sprints')));
    assert.ok(!existsSync(join(dir, 'knowledgebase')));
    assert.equal(JSON.parse(readFileSync(join(dir, '.factory/workspace.json'), 'utf8')).authority, 'store');
    assert.ok(readFileSync(join(dir, '.gitignore'), 'utf8').includes('.factory/'));
    assert.ok(existsSync(join(dir, MIGRATION_RECORD_REL)));
    assert.equal(res.undo, 'tandem store export .');
    assert.deepEqual(stub.calls, [
      'store backup',
      'store import',
      'store check',
      'store verify',
      'store restore',
      'store authority',
    ]);
  });
});

test('aborts cleanly on merge conflict and stays on current branch with migration committed', () => {
  withTemp((dir) => {
    git(dir, ['init', '-q', '-b', 'trunk']);
    git(dir, ['config', 'user.name', 'Test']);
    git(dir, ['config', 'user.email', 'test@local']);
    writeFileSync(join(dir, '.gitignore'), 'node_modules/\n');
    git(dir, ['add', '.gitignore']);
    git(dir, ['commit', '-q', '-m', 'init']);

    git(dir, ['checkout', '-q', '-b', 'feature/conflict']);
    mkdirSync(join(dir, 'specs'), { recursive: true });
    writeFileSync(join(dir, 'specs/README.md'), '# Specs\n');

    git(dir, ['checkout', '-q', 'trunk']);
    writeFileSync(join(dir, '.gitignore'), 'dist/\nbuild/\n');
    git(dir, ['add', '.gitignore']);
    git(dir, ['commit', '-q', '-m', 'trunk gitignore change']);

    git(dir, ['checkout', '-q', 'feature/conflict']);
    const stub = stubTandem();
    const res = migrateWorkspaceToStore(dir, { env: {}, runTandem: stub.fn });
    assert.equal(res.ok, false);
    assert.equal(res.mergeConflict, true);
    assert.equal(git(dir, ['branch', '--show-current']), 'feature/conflict');
    assert.ok(!existsSync(join(dir, '.git/MERGE_HEAD')), 'merge must be aborted');
  });
});

test('rejects unsafe branch names', () => {
  assert.throws(() => validateBranchName('--exec=evil'));
  assert.throws(() => validateBranchName('a..b'));
});

test('commits its record when git already ignored one of the folders', () => {
  withTemp((dir) => {
    git(dir, ['init', '-q', '-b', 'trunk']);
    git(dir, ['config', 'user.name', 'Test']);
    git(dir, ['config', 'user.email', 'test@local']);
    writeFileSync(join(dir, '.gitignore'), '/knowledgebase/\n');
    for (const folder of ['specs', 'knowledgebase']) {
      mkdirSync(join(dir, folder));
      writeFileSync(join(dir, folder, 'README.md'), '# Readme\n');
    }
    git(dir, ['add', '-A']);
    git(dir, ['commit', '-q', '-m', 'init']);

    assert.equal(migrateWorkspaceToStore(dir, { env: {}, runTandem: stubTandem().fn }).ok, true);
    assert.equal(git(dir, ['status', '--porcelain']), '');
    const tracked = git(dir, ['ls-files']).split('\n');
    assert.ok(tracked.includes(MIGRATION_RECORD_REL));
    assert.ok(!tracked.includes('specs/README.md'));
  });
});

test('stops when active sessions, open claims, or main branch worktree exist', () => {
  withTemp((dir) => {
    const sessionsDir = join(dir, '.agent-workspace/coordination/sessions');
    mkdirSync(sessionsDir, { recursive: true });
    writeFileSync(join(sessionsDir, 's-live.json'), JSON.stringify({ id: 's-live', heartbeat: Date.now() / 1000 }));
    const active = checkMigrationPreconditions(dir, { env: {} });
    assert.equal(active.ok, false);
    assert.match(active.blockers.join(' '), /Active agent session/);
    rmSync(sessionsDir, { recursive: true, force: true });

    const claimsDir = join(dir, '.agent-workspace/coordination/claims');
    mkdirSync(claimsDir, { recursive: true });
    writeFileSync(join(claimsDir, 'p-001--t-001.json'), JSON.stringify({ phase: 'p-001', task: 't-001' }));
    const claimed = checkMigrationPreconditions(dir, { env: {} });
    assert.equal(claimed.ok, false);
    assert.match(claimed.blockers.join(' '), /Open task claim/);
    rmSync(claimsDir, { recursive: true, force: true });

    git(dir, ['init', '-q', '-b', 'trunk']);
    git(dir, ['config', 'user.name', 'Test']);
    git(dir, ['config', 'user.email', 'test@local']);
    writeFileSync(join(dir, 'app.js'), '1\n');
    git(dir, ['add', 'app.js']);
    git(dir, ['commit', '-q', '-m', 'init']);
    const other = join(dir, 'wt-feature');
    git(dir, ['worktree', 'add', '-q', '-b', 'feature/wt', other]);
    const wtBlocked = checkMigrationPreconditions(other, { env: {} });
    assert.equal(wtBlocked.ok, false);
    assert.match(wtBlocked.blockers.join(' '), /checked out in another worktree/);
  });
});

test('undoStoreMigration exports docs and restores authority to files', () => {
  withTemp((dir) => {
    mkdirSync(join(dir, '.agent-workspace'), { recursive: true });
    writeFileSync(join(dir, '.agent-workspace/manifest.json'), JSON.stringify({ authority: 'store' }));
    const stub = stubTandem();
    const blocked = undoStoreMigration(dir, { env: { TANDEM_ROLE: 'coder' }, runTandem: stub.fn });
    assert.equal(blocked.ok, false);
    assert.match(blocked.error, /TANDEM_ROLE/);

    const res = undoStoreMigration(dir, { env: {}, runTandem: stub.fn });
    assert.equal(res.ok, true);
    assert.equal(res.authority, 'files');
    assert.equal(res.exportDir, '.tandem-export');
    assert.deepEqual(stub.calls, ['store export', 'store authority']);
    assert.equal(JSON.parse(readFileSync(join(dir, '.factory/workspace.json'), 'utf8')).authority, 'files');
    assert.equal(JSON.parse(readFileSync(join(dir, '.agent-workspace/manifest.json'), 'utf8')).authority, 'files');
  });
});

test('stops migration on corrupt session file or branch-check JSON conflict', () => {
  withTemp((dir) => {
    const sessionsDir = join(dir, '.agent-workspace/coordination/sessions');
    mkdirSync(sessionsDir, { recursive: true });
    writeFileSync(join(sessionsDir, 'bad.json'), '{not-json');
    const bad = checkMigrationPreconditions(dir, { env: {} });
    assert.equal(bad.ok, false);
    assert.match(bad.blockers.join(' '), /Corrupt session record/);
  });

  withTemp((dir) => {
    mkdirSync(join(dir, 'specs'), { recursive: true });
    writeFileSync(join(dir, 'specs/README.md'), '# Keep me\n');
    const fn = (_cwd, args) => {
      if (args[1] === 'check') {
        return { ok: true, out: JSON.stringify({ truncated: false, missing: [], conflicts: [{ path: 'specs/README.md' }], refused: [] }), err: '', status: 0 };
      }
      return { ok: true, out: JSON.stringify({ path: join(dir, 'bak.json') }), err: '', status: 0 };
    };
    const res = migrateWorkspaceToStore(dir, { env: {}, runTandem: fn });
    assert.equal(res.ok, false);
    assert.equal(res.stage, 'branch-check');
    assert.ok(existsSync(join(dir, 'specs/README.md')));
  });
});
