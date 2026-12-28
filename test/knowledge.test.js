import { afterEach, beforeEach, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { cleanup, makeTmp, runCli, runRunSh } from './helpers.js';
import { SYNC_RECORD_REL } from '../src/core/knowledge.js';
import { findTandem, migrateWorkspaceToStore } from '../src/core/store-migration.js';
import { readTemplate, templatePath } from '../src/core/assets.js';

const GUIDE = 'knowledgebase/guidelines/security.md';
const STARTER = 'knowledgebase/context-history/key-decisions.md';
const sha256 = (text) => createHash('sha256').update(text).digest('hex');
const template = (rel) => readTemplate(...rel.split('/'));

describe('package notes in a migrated workspace', () => {
  let dir;
  const at = (rel) => join(dir, rel);
  const write = (rel, text) => {
    mkdirSync(dirname(at(rel)), { recursive: true });
    writeFileSync(at(rel), text);
  };
  const record = () => JSON.parse(readFileSync(at(SYNC_RECORD_REL), 'utf8'));
  const update = async (...flags) => {
    const { code, stdout, stderr } = await runCli(['update', '--yes', '--no-commit', '--no-update-clis', ...flags], dir);
    assert.equal(code, 0, stdout + stderr);
    return stdout + stderr;
  };
  const migrate = () => {
    const result = migrateWorkspaceToStore(dir, {
      env: {},
      runTandem: (_cwd, args) => ({
        ok: true,
        out: args[1] === 'backup' ? JSON.stringify({ path: join(dir, 'backup.json') }) : '',
        err: '',
        status: 0,
      }),
    });
    assert.equal(result.ok, true, result.error);
  };
  /** What `kb_sync` leaves behind once every note is stored. */
  const syncAll = () => {
    const { synced, waiting } = record();
    for (const [rel, note] of Object.entries(waiting)) synced[rel] = note.sha256;
    write(SYNC_RECORD_REL, JSON.stringify({ synced, waiting: {} }));
    rmSync(at('knowledgebase'), { recursive: true });
  };

  beforeEach(async () => {
    dir = makeTmp();
    write('.factory/workspace.json', JSON.stringify({ authority: 'files' }));
    const { code, stderr } = await runCli(['init', '--yes', '--providers', 'claude', '--name', 'kb'], dir);
    assert.equal(code, 0, stderr);
  });
  afterEach(() => cleanup(dir));

  it('delivers nothing after a migration that already took every note', async () => {
    migrate();
    const out = await update();
    for (const folder of ['knowledgebase', 'specs', 'sprints']) assert.equal(existsSync(at(folder)), false, folder);
    assert.doesNotMatch(out, /waiting/);
    const doctor = await runCli(['doctor'], dir);
    assert.equal(doctor.code, 0, doctor.stdout);
  });

  it('delivers only what is new or changed, and reminds the user', async () => {
    write(STARTER, '# Our decisions\n');
    write(GUIDE, '# An older version, or our edit\n');
    rmSync(at('knowledgebase/guidelines/fresh-start.md'));
    migrate();
    const out = await update();
    assert.match(out, /2 knowledgebase updates are waiting\. Type `\/workspace-sync`/);
    assert.deepEqual(readdirSync(at('knowledgebase')), ['guidelines']);
    assert.deepEqual(readdirSync(at('knowledgebase/guidelines')).sort(), ['fresh-start.md', 'security.md']);
    assert.equal(readFileSync(at(GUIDE), 'utf8'), template(GUIDE));
    assert.deepEqual(record().waiting[GUIDE], { sha256: sha256(template(GUIDE)), managed: true });
    assert.equal(record().synced[GUIDE], undefined, 'only the user knows whether the old text was theirs');

    const doctor = await runCli(['doctor'], dir);
    assert.equal(doctor.code, 0, doctor.stdout);
    assert.match(doctor.stdout + doctor.stderr, /2 knowledgebase updates are waiting/);

    const before = JSON.stringify(record());
    await update();
    assert.equal(JSON.stringify(record()), before, 'a second update changes nothing');
    rmSync(at('knowledgebase'), { recursive: true });
    await update();
    assert.equal(existsSync(at(GUIDE)), true, 'notes deleted before syncing come back');
    syncAll();
    assert.doesNotMatch(await update(), /waiting/);
    assert.equal(existsSync(at('knowledgebase')), false, 'synced notes do not come back');
  });

  it('delivers a newer package version of a synced guideline, but never a starter again', async () => {
    migrate();
    const saved = record();
    saved.synced[GUIDE] = sha256('last release');
    saved.synced[STARTER] = sha256('last release');
    write(SYNC_RECORD_REL, JSON.stringify(saved));
    assert.match(await update(), /1 knowledgebase update is waiting/);
    assert.equal(existsSync(at(GUIDE)), true);
    assert.equal(existsSync(at(STARTER)), false);
    assert.equal(record().synced[GUIDE], sha256('last release'), 'the sync compares the stored note with this');
  });

  it('delivers every note to a workspace migrated by an older version', async () => {
    migrate();
    rmSync(at(SYNC_RECORD_REL));
    await update();
    assert.equal(readFileSync(at(STARTER), 'utf8'), template(STARTER));
    assert.equal(record().waiting[STARTER].managed, false);
    assert.equal(record().waiting['knowledgebase/guidelines/README.md'].managed, false);
    write(SYNC_RECORD_REL, '{ broken');
    await update();
    assert.equal(record().waiting[GUIDE].managed, true);
  });

  it('keeps a waiting file the user changed, and writes nothing on a dry run', async () => {
    migrate();
    write(SYNC_RECORD_REL, '{}');
    await update('--dry-run');
    assert.equal(existsSync(at('knowledgebase')), false);
    assert.equal(readFileSync(at(SYNC_RECORD_REL), 'utf8'), '{}');
    await update();
    write(GUIDE, 'mine\n');
    await update();
    assert.equal(readFileSync(at(GUIDE), 'utf8'), 'mine\n');
    assert.equal(existsSync(at(`${GUIDE}.bak`)), false);
  });

  it('still delivers the package note after syncing a file that is not from this release', async () => {
    migrate();
    rmSync(at(SYNC_RECORD_REL));
    write(GUIDE, '# The note of an older release\n');
    const out = await update();
    assert.doesNotMatch(out, /you changed/);
    assert.match(out, /security\.md \(differs from the package's note; not overwritten\)/);
    assert.equal(record().waiting[GUIDE], undefined, 'the new note has not been offered yet');
    syncAll();
    await update();
    assert.equal(readFileSync(at(GUIDE), 'utf8'), template(GUIDE));
  });

  it('never writes through a link', async () => {
    migrate();
    rmSync(at(SYNC_RECORD_REL));
    const outside = makeTmp();
    try {
      symlinkSync(outside, at('knowledgebase'));
      await update();
      assert.deepEqual(readdirSync(outside), []);
      rmSync(at('knowledgebase'));
      mkdirSync(at('knowledgebase'));
      symlinkSync(outside, at('knowledgebase/guidelines'));
      await update();
      assert.deepEqual(readdirSync(outside), []);
    } finally {
      cleanup(outside);
    }
  });

  it('leaves a workspace with plain folders as it was', async () => {
    rmSync(at('.factory'), { recursive: true, force: true });
    rmSync(at(GUIDE));
    const out = await update();
    assert.equal(readFileSync(at(GUIDE), 'utf8'), template(GUIDE));
    assert.equal(existsSync(at('.factory')), false);
    assert.doesNotMatch(out, /waiting/);
  });

  it('run.sh reminds only in a migrated workspace', () => {
    const script = at('run.sh');
    const check = () => runRunSh(['--check'], { script }).output;
    assert.doesNotMatch(check(), /waiting/);
    write('.factory/workspace.json', '{"authority": "store"}\n');
    rmSync(at('knowledgebase'), { recursive: true });
    assert.doesNotMatch(check(), /waiting/);
    write(GUIDE, 'x');
    write('knowledgebase/.DS_Store', 'x');
    assert.match(check(), /1 knowledgebase update is waiting\. Type \/workspace-sync/);
  });

  it('a migration without a tandem to run says so and changes nothing', () => {
    assert.equal(findTandem({ TANDEM_NO_FETCH: '1' }), 'tandem');
    const path = process.env.PATH;
    process.env.PATH = dirname(process.execPath) + ':/usr/bin:/bin';
    try {
      const result = migrateWorkspaceToStore(dir, { env: {} });
      assert.equal(result.stage, 'backup');
      assert.match(result.error, /tandem could not be started/);
    } finally {
      process.env.PATH = path;
    }
    assert.equal(existsSync(at(GUIDE)), true);
  });

  it('a second migration never stores waiting files over the notes', async () => {
    migrate();
    write(STARTER, template(STARTER));
    const calls = [];
    const runTandem = (_cwd, args) => { calls.push(args); return { ok: true, out: '', err: '', status: 0 }; };
    const result = migrateWorkspaceToStore(dir, { env: {}, runTandem });
    assert.equal(result.stage, 'already-migrated');
    assert.deepEqual(calls, []);
    assert.equal(existsSync(at(STARTER)), true);
    assert.match(await update('--migrate-store'), /already uses the database/);
    assert.equal(existsSync(at(STARTER)), true);
  });

  it('knows every shipped note', () => {
    const shipped = (d) => readdirSync(d, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? shipped(join(d, e.name)) : [e.name]));
    migrate();
    assert.equal(Object.keys(record().synced).length, shipped(templatePath('knowledgebase')).length);
  });
});
