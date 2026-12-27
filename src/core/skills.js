import { copyFileSync, existsSync, lstatSync, readdirSync, readFileSync, realpathSync, rmdirSync, unlinkSync } from 'node:fs';
import { basename, dirname, join, sep } from 'node:path';
import { listSkills, templatePath } from './assets.js';
import { writeManaged } from './manifest.js';
import { log } from './log.js';

export const CANONICAL_SKILLS = '.agents/skills';
export const LEGACY_GEMINI_SKILLS = '.gemini/skills';
const MAX_NAMES = 8;
const MODIFIED_GRACE_MS = 2000;

const posix = (rel) => (sep === '\\' ? rel.replaceAll('\\', '/') : rel);
const lstat = (path) => lstatSync(path, { throwIfNoEntry: false });
const isBackup = (rel) => rel.endsWith('.bak');
const isNoise = (rel) => isBackup(rel) || rel.split('/').includes('__pycache__') || basename(rel) === '.DS_Store';

/** Whether a file was written after the last update. A copied file counts: its `ctime` is new even when its `mtime` is not. */
function changedSince(stat, updatedAt) {
  const last = Date.parse(updatedAt);
  return Number.isNaN(last) || Math.max(stat.mtimeMs, stat.ctimeMs) > last + MODIFIED_GRACE_MS;
}

/** Every file below `dir` that `skip` does not name, as paths relative to it. A link is one entry and is never followed. */
function filesIn(dir, skip = () => false, base = '') {
  return readdirSync(join(dir, base)).sort().flatMap((name) => {
    const rel = base ? `${base}/${name}` : name;
    if (skip(rel)) return [];
    return lstat(join(dir, rel))?.isDirectory() ? filesIn(dir, skip, rel) : [rel];
  });
}

const shippedFiles = (name) => filesIn(templatePath('skills', name), isNoise);

function listedUnder(manifest, folder) {
  return (manifest?.managedFiles ?? []).map(posix).filter((rel) => rel.startsWith(`${folder}/`));
}

function forget(manifest, rel) {
  manifest.managedFiles = manifest.managedFiles.filter((item) => posix(item) !== rel && !posix(item).startsWith(`${rel}/`));
}

/** The names of the skills in `place` that the installed list holds. */
export function listedSkills(manifest, place) {
  return new Set(listedUnder(manifest, place).map((rel) => rel.slice(place.length + 1).split('/')[0]));
}

/** Listed skills in `place` that the package no longer ships but that are still there. */
export function staleSkills(target, place, manifest, shipped) {
  return [...listedSkills(manifest, place)].filter((name) => !shipped.has(name) && lstat(join(target, place, name))?.isDirectory());
}

/** Whether `name` in the canonical folder belongs to the user, so the shipped skill was not installed. */
export function isOwnSkill(target, manifest, name) {
  const listed = listedSkills(manifest, CANONICAL_SKILLS);
  return listed.size > 0 && !listed.has(name) && lstat(join(target, CANONICAL_SKILLS, name)) !== undefined;
}

function equalsShipped(target, rel, name) {
  const same = (file) => lstat(join(target, rel, file))?.isFile()
    && readFileSync(join(target, rel, file), 'utf8') === readFileSync(templatePath('skills', name, file), 'utf8');
  return same('SKILL.md')
    && shippedFiles(name).every((file) => !existsSync(join(target, rel, file)) || same(file));
}

/** Whether the folder of `rel` really is where the path says, inside the workspace, with no link on the way. */
function isInPlace(target, place, rel) {
  try {
    const root = realpathSync(join(target, place));
    return root.startsWith(realpathSync(target) + sep)
      && realpathSync(dirname(join(target, rel))) === dirname(join(root, rel.slice(place.length + 1)));
  } catch {
    return false;
  }
}

function removeFile(target, place, rel, backup) {
  const full = join(target, rel);
  if (backup) copyFileSync(full, `${full}.bak`);
  unlinkSync(full);
  for (let dir = dirname(rel); dir !== place; dir = dirname(dir)) {
    if (readdirSync(join(target, dir)).length > 0) return;
    rmdirSync(join(target, dir));
  }
}

const cacheOf = (rel) => (rel.endsWith('.py') ? `${dirname(rel)}/__pycache__/${basename(rel, '.py')}.` : null);

/**
 * Deletes the files of one skill that `retired` names, and the bytecode caches of deleted scripts.
 * Returns the paths that were deleted and those that are left, relative to the skill.
 */
function retireFiles(target, place, skill, retired, manifest, dryRun) {
  const present = filesIn(join(target, skill)).map((file) => `${skill}/${file}`);
  const removed = present.filter((rel) => {
    const stat = lstat(join(target, rel));
    const backup = lstat(join(target, `${rel}.bak`));
    return retired(rel, stat) && stat.isFile() && (!backup || backup.isFile()) && isInPlace(target, place, rel);
  });
  const caches = removed.map(cacheOf).filter(Boolean);
  const cached = present.filter((rel) => !removed.includes(rel) && caches.some((prefix) => rel.startsWith(prefix)));
  if (!dryRun) {
    for (const rel of [...removed, ...cached]) {
      const edited = removed.includes(rel) && changedSince(lstat(join(target, rel)), manifest.updatedAt);
      removeFile(target, place, rel, edited);
      if (edited) log.backedUp(rel);
    }
  }
  const gone = new Set([...removed, ...cached]);
  const inSkill = (rel) => rel.slice(skill.length + 1);
  return { removed, left: present.filter((rel) => !gone.has(rel)).map(inSkill) };
}

function names(items) {
  const more = items.length - MAX_NAMES;
  return items.slice(0, MAX_NAMES).join(', ') + (more > 0 ? ` and ${more} more` : '');
}

function reportKept(where, items) {
  const own = items.filter((item) => !isNoise(item));
  if (own.length > 0) log.info(`Kept in ${where}, not installed by agent-workspace: ${names(own)}`);
}

/** Removes the skills in `place` that are on the installed list and not in `shipped`. Everything else stays. */
export function retireSkills(target, place, shipped, manifest, dryRun = false) {
  const verb = dryRun ? 'Would remove' : 'Removed';
  const gone = new Set();
  for (const name of staleSkills(target, place, manifest, shipped)) {
    const skill = `${place}/${name}`;
    const files = new Set(listedUnder(manifest, skill));
    const retired = files.size > 0
      ? (rel) => files.has(rel)
      : (rel, stat) => !isBackup(rel) && !changedSince(stat, manifest.updatedAt);
    const { removed, left } = retireFiles(target, place, skill, retired, manifest, dryRun);
    if (left.length === 0) gone.add(name);
    if (removed.length > 0) log.info(`${verb} stale skill: ${skill}${left.length > 0 ? ` (kept ${names(left)})` : ''}`);
  }
  for (const name of listedSkills(manifest, place)) if (!shipped.has(name)) forget(manifest, `${place}/${name}`);

  const listed = listedSkills(manifest, place);
  const folder = join(target, place);
  if (existsSync(folder)) {
    reportKept(place, readdirSync(folder).filter((name) => !listed.has(name) && !shipped.has(name) && !gone.has(name)));
  }
}

/** Installs the shipped skills into `place`, records each file, and removes what the list says was retired. */
export function installSkills(target, place, manifest, dryRun = false) {
  const verb = dryRun ? 'Would remove' : 'Removed';
  const listed = listedSkills(manifest, place);
  const shipped = listSkills();
  for (const name of shipped) {
    const skill = `${place}/${name}`;
    if (place !== CANONICAL_SKILLS && isOwnSkill(target, manifest, name)) continue;
    const there = lstat(join(target, skill)) !== undefined;
    if (there && listed.size > 0 && !listed.has(name) && !equalsShipped(target, skill, name)) {
      log.warn(`${skill}: ${name} is your own skill, so the shipped one was not installed. Rename yours and run update to get it.`);
      continue;
    }
    const files = new Set(shippedFiles(name).map((file) => `${skill}/${file}`));
    if (there) {
      const old = new Set(listedUnder(manifest, skill).filter((rel) => !files.has(rel)));
      const { removed, left } = retireFiles(target, place, skill, (rel) => old.has(rel), manifest, dryRun);
      for (const rel of old) forget(manifest, rel);
      for (const rel of removed) log.info(`${verb} stale skill file: ${rel}`);
      reportKept(skill, left.filter((file) => !files.has(`${skill}/${file}`)));
    }
    if (!manifest.managedFiles.includes(skill)) manifest.managedFiles.push(skill);
    for (const rel of files) {
      const action = writeManaged(target, rel, readFileSync(templatePath('skills', name, rel.slice(skill.length + 1)), 'utf8'), manifest, dryRun);
      if (action === 'updated') log.backedUp(rel);
      log[action](rel);
    }
  }
  retireSkills(target, place, new Set(shipped), manifest, dryRun);
}
