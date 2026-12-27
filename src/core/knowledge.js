import { createHash } from 'node:crypto';
import { existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, renameSync, writeFileSync } from 'node:fs';
import { dirname, join, sep } from 'node:path';
import { log } from './log.js';
import { templatePath } from './assets.js';
import { isStoreAuthorized } from './store-migration.js';

/** Shared with `tandem/src/knowledge/sync.rs`, which empties `waiting` as notes reach the database. */
export const SYNC_RECORD_REL = '.factory/knowledge-sync.json';
const FOLDER = 'knowledgebase';
const OS_JUNK = new Set(['.DS_Store', 'Thumbs.db', 'desktop.ini']);

const sha256 = (data) => createHash('sha256').update(data).digest('hex');

function statOf(path) {
  try { return lstatSync(path); } catch { return null; }
}

function shippedNotes(dir = FOLDER) {
  return readdirSync(templatePath(dir), { withFileTypes: true }).flatMap((entry) => {
    const rel = `${dir}/${entry.name}`;
    if (entry.isDirectory()) return shippedNotes(rel);
    if (!entry.name.endsWith('.md')) return [];
    const content = readFileSync(templatePath(rel));
    const managed = dir === `${FOLDER}/guidelines` && entry.name !== 'README.md';
    return [{ rel, content, sha256: sha256(content), managed }];
  });
}

const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);

/** A missing or damaged record counts as empty, so every note waits again and nothing is lost. */
function loadRecord(target) {
  let data;
  try { data = JSON.parse(readFileSync(join(target, SYNC_RECORD_REL), 'utf8')); } catch { data = null; }
  const synced = isObject(data?.synced) ? data.synced : {};
  const waiting = isObject(data?.waiting) ? data.waiting : {};
  return {
    synced: Object.fromEntries(Object.entries(synced).filter(([, hash]) => typeof hash === 'string')),
    waiting: Object.fromEntries(Object.entries(waiting).filter(([, note]) => typeof note?.sha256 === 'string')),
  };
}

function saveRecord(target, record) {
  const path = join(target, SYNC_RECORD_REL);
  const sorted = (object) => Object.fromEntries(Object.entries(object).sort(([a], [b]) => (a < b ? -1 : 1)));
  const text = JSON.stringify({ synced: sorted(record.synced), waiting: sorted(record.waiting) }, null, 2) + '\n';
  if (statOf(path)?.isFile() && readFileSync(path, 'utf8') === text) return;
  writeFileSync(`${path}.new`, text, { encoding: 'utf8', mode: 0o600 });
  renameSync(`${path}.new`, path);
}

/** Whether a note can be written at `rel` without leaving the workspace through a link. */
function staysInside(target, rel) {
  let dir = dirname(join(target, rel));
  while (!existsSync(dir) && !statOf(dir)) dir = dirname(dir);
  if (!existsSync(dir)) return false;
  const root = realpathSync(target);
  const real = realpathSync(dir);
  return real === root || (real.startsWith(root + sep) && real === join(root, dir.slice(target.length)));
}

/**
 * Writes the package's notes that are new or changed since the last sync. The database holds the notes, so
 * they wait in `knowledgebase/` until the user types `/workspace-sync`.
 */
export function writeWaitingNotes(target, dryRun = false) {
  const record = loadRecord(target);
  for (const { rel, content, sha256: hash, managed } of shippedNotes()) {
    const dealtWith = managed ? record.synced[rel] === hash : rel in record.synced;
    if (dealtWith) continue;
    const full = join(target, rel);
    const stat = statOf(full);
    if (!staysInside(target, rel) || (stat && !stat.isFile())) {
      log.warn(`${rel} is behind a link or not a file; not written`);
      continue;
    }
    if (stat) {
      const found = sha256(readFileSync(full));
      if (found !== hash && found !== record.waiting[rel]?.sha256) {
        log.skipped(`${rel} (differs from the package's note; not overwritten)`);
        continue;
      }
      if (found === hash) {
        record.waiting[rel] = { sha256: hash, managed };
        log.unchanged(rel);
        continue;
      }
    }
    record.waiting[rel] = { sha256: hash, managed };
    if (!dryRun) {
      mkdirSync(dirname(full), { recursive: true });
      writeFileSync(full, content);
    }
    if (stat) log.updated(rel);
    else log.created(rel);
  }
  if (!dryRun) saveRecord(target, record);
}

/**
 * Remembers which package notes a migration took into the database. A managed note that differs from the
 * package's is left out: only the user can say whether the difference is theirs.
 */
export function recordMigratedNotes(target) {
  const record = loadRecord(target);
  for (const { rel, sha256: hash, managed } of shippedNotes()) {
    const full = join(target, rel);
    if (!statOf(full)?.isFile()) continue;
    if (!managed || sha256(readFileSync(full)) === hash) record.synced[rel] = hash;
  }
  mkdirSync(join(target, '.factory'), { recursive: true });
  saveRecord(target, record);
}

/** Files in `knowledgebase/` that `/workspace-sync` has not stored yet. */
export function countWaitingNotes(target) {
  if (!isStoreAuthorized(target)) return 0;
  const count = (dir) => {
    if (!statOf(dir)?.isDirectory()) return 0;
    return readdirSync(dir, { withFileTypes: true }).reduce((sum, entry) => {
      if (entry.isDirectory()) return sum + count(join(dir, entry.name));
      return sum + (entry.isFile() && !OS_JUNK.has(entry.name) ? 1 : 0);
    }, 0);
  };
  return count(join(target, FOLDER));
}

export function waitingNotesMessage(count) {
  const what = count === 1 ? '1 knowledgebase update is' : `${count} knowledgebase updates are`;
  return `${what} waiting. Type \`/workspace-sync\` in an agent.`;
}
