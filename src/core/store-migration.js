import { spawnSync } from 'node:child_process';
import {
  existsSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  writeFileSync,
  mkdirSync,
} from 'node:fs';
import { join } from 'node:path';
import { currentBranch } from './git.js';
import { recordMigratedNotes } from './knowledge.js';
import { templatesDir } from './assets.js';

export const STORE_FOLDERS = ['specs', 'sprints', 'knowledgebase'];
export const ROOT_IGNORE_ENTRIES = ['.factory/', '/specs/', '/sprints/', '/knowledgebase/'];
export const MIGRATION_RECORD_REL = '.agent-workspace/store-migration.json';
const MAIN_BRANCHES = ['trunk', 'main', 'master'];
const VALID_BRANCH_RE = /^[A-Za-z0-9][A-Za-z0-9._/-]*$/;

function runGit(cwd, args) {
  const r = spawnSync('git', args, { cwd, encoding: 'utf8', stdio: ['pipe', 'pipe', 'pipe'] });
  return { ok: r.status === 0, out: (r.stdout ?? '').trim(), err: (r.stderr ?? '').trim(), status: r.status ?? 1 };
}

/** The release that belongs to this package, or the `tandem` on the PATH when it cannot be downloaded. */
export function findTandem(env = process.env) {
  if (env.TANDEM_NO_FETCH === '1') return 'tandem';
  const runSh = join(templatesDir(), '..', 'run.sh');
  const fetched = spawnSync('bash', [runSh, '--fetch-only'], { encoding: 'utf8', env, stdio: ['ignore', 'pipe', 'ignore'] });
  return /^TANDEM_SELF=(.+)$/m.exec(fetched.stdout ?? '')?.[1] ?? 'tandem';
}

let tandemCommand;

function defaultRunTandem(cwd, args) {
  tandemCommand ??= findTandem();
  const r = spawnSync(tandemCommand, [...args, '--root', cwd], {
    cwd,
    encoding: 'utf8',
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  if (r.error) return { ok: false, out: '', err: `tandem could not be started (${r.error.code}); run ./run.sh once, then try again`, status: 1 };
  return { ok: r.status === 0, out: (r.stdout ?? '').trim(), err: (r.stderr ?? '').trim(), status: r.status ?? 1 };
}

export function validateBranchName(name) {
  if (!name || name.includes('..') || name.startsWith('-') || !VALID_BRANCH_RE.test(name)) {
    throw new Error(`unsafe git branch name: ${name}`);
  }
  return name;
}

export function isStoreAuthorized(cwd) {
  const wsCfg = join(cwd, '.factory', 'workspace.json');
  if (existsSync(wsCfg)) {
    try {
      const parsed = JSON.parse(readFileSync(wsCfg, 'utf8'));
      if (parsed && typeof parsed.authority === 'string') {
        return parsed.authority === 'store';
      }
    } catch {
      return false;
    }
  }
  const manifestPath = join(cwd, '.agent-workspace', 'manifest.json');
  if (!existsSync(manifestPath)) return false;
  try {
    return JSON.parse(readFileSync(manifestPath, 'utf8')).authority === 'store';
  } catch {
    return false;
  }
}

export function writeWorkspaceAuthority(cwd, authority) {
  const dir = join(cwd, '.factory');
  mkdirSync(dir, { recursive: true });
  const target = join(dir, 'workspace.json');
  const tmp = join(dir, `.workspace.json.tmp-${process.pid}-${Date.now()}`);
  writeFileSync(tmp, JSON.stringify({ authority }, null, 2) + '\n', 'utf8');
  renameSync(tmp, target);
}

export function hasTrackedFactoryFiles(cwd) {
  const ls = runGit(cwd, ['ls-files', '--', '.factory']);
  const staged = runGit(cwd, ['diff', '--cached', '--name-only', '--', '.factory']);
  return Boolean(ls.out || staged.out);
}

export function ensureRootGitignore(cwd) {
  const p = join(cwd, '.gitignore');
  const existing = existsSync(p) ? readFileSync(p, 'utf8') : '';
  const lines = existing.split('\n').map((l) => l.trim());
  const missing = ROOT_IGNORE_ENTRIES.filter((entry) => !lines.includes(entry));
  if (missing.length === 0) return false;
  const sep = existing.length === 0 || existing.endsWith('\n') ? '' : '\n';
  writeFileSync(p, `${existing}${sep}${missing.join('\n')}\n`, 'utf8');
  return true;
}

export function detectMainBranch(cwd) {
  for (const name of MAIN_BRANCHES) {
    const ref = runGit(cwd, ['show-ref', '--verify', '--quiet', `refs/heads/${name}`]);
    if (ref.ok) return name;
  }
  return 'trunk';
}

function findActiveSessions(cwd, nowSecs = Date.now() / 1000) {
  const dir = join(cwd, '.agent-workspace', 'coordination', 'sessions');
  if (!existsSync(dir)) return { active: [], corrupt: [] };
  const active = [];
  const corrupt = [];
  for (const name of readdirSync(dir)) {
    if (!name.endsWith('.json')) continue;
    try {
      const rec = JSON.parse(readFileSync(join(dir, name), 'utf8'));
      const hb = Number(rec.heartbeat ?? rec.started ?? 0);
      if (hb > 0 && nowSecs - hb < 600) {
        active.push(rec.id ?? name.replace(/\.json$/, ''));
      }
    } catch {
      corrupt.push(name);
    }
  }
  return { active, corrupt };
}

function findOpenClaims(cwd) {
  const dir = join(cwd, '.agent-workspace', 'coordination', 'claims');
  if (!existsSync(dir)) return [];
  return readdirSync(dir)
    .filter((name) => name.endsWith('.json'))
    .map((name) => name.replace(/\.json$/, ''));
}

function mainBranchWorktreeConflict(cwd, mainBranch) {
  const wt = runGit(cwd, ['worktree', 'list', '--porcelain', '-z']);
  if (!wt.ok) return { error: `could not inspect git worktrees: ${wt.err || 'git worktree list failed'}` };
  const top = runGit(cwd, ['rev-parse', '--show-toplevel']);
  let selfReal;
  try { selfReal = realpathSync(top.ok && top.out ? top.out : cwd); } catch { selfReal = cwd; }
  const targetRef = `refs/heads/${mainBranch}`;
  let currentPath = null;
  for (const entry of wt.out.split('\0')) {
    if (entry.startsWith('worktree ')) {
      currentPath = entry.slice('worktree '.length);
    } else if (entry.startsWith('branch ') && currentPath) {
      const branchRef = entry.slice('branch '.length);
      if (branchRef === targetRef) {
        let otherReal;
        try { otherReal = realpathSync(currentPath); } catch { otherReal = currentPath; }
        if (otherReal !== selfReal) return { conflict: currentPath };
      }
    } else if (entry === '') {
      currentPath = null;
    }
  }
  return { conflict: null };
}

export function checkMigrationPreconditions(cwd, { env = process.env, allowAgent = false } = {}) {
  const blockers = [];
  if (env.TANDEM_ROLE && !allowAgent) {
    blockers.push('Refused in an agent terminal (TANDEM_ROLE is set). Run from your own terminal.');
    return { ok: false, blockers, unrelated: [] };
  }

  const { active: activeSessions, corrupt: corruptSessions } = findActiveSessions(cwd);
  if (activeSessions.length > 0) {
    blockers.push(`Active agent session(s) running: ${activeSessions.join(', ')}. Stop them before migrating.`);
  }
  if (corruptSessions.length > 0) {
    blockers.push(`Corrupt session record(s): ${corruptSessions.join(', ')}. Inspect or remove them before migrating.`);
  }
  const openClaims = findOpenClaims(cwd);
  if (openClaims.length > 0) {
    blockers.push(`Open task claim(s): ${openClaims.join(', ')}. Release them before migrating.`);
  }

  const inRepo = runGit(cwd, ['rev-parse', '--show-toplevel']).ok;
  if (inRepo) {
    if (hasTrackedFactoryFiles(cwd)) {
      blockers.push('.factory/ contains tracked or staged files; untrack them before migrating.');
    }
    const head = runGit(cwd, ['symbolic-ref', '--quiet', '--short', 'HEAD']);
    if (!head.ok && runGit(cwd, ['rev-parse', '--verify', 'HEAD']).ok) {
      blockers.push('HEAD is detached; switch to a branch before migrating.');
    }
    const mainBranch = detectMainBranch(cwd);
    const wtCheck = mainBranchWorktreeConflict(cwd, mainBranch);
    if (wtCheck.error) {
      blockers.push(wtCheck.error);
    } else if (wtCheck.conflict) {
      blockers.push(`Main branch '${mainBranch}' is checked out in another worktree: ${wtCheck.conflict}.`);
    }
    const status = runGit(cwd, ['status', '--porcelain', '-z', '-uall']);
    const unrelated = [];
    if (status.ok && status.out) {
      for (const entry of status.out.split('\0').filter(Boolean)) {
        const rel = entry.slice(3);
        const insideStore = STORE_FOLDERS.some((f) => rel === f || rel.startsWith(`${f}/`));
        if (!insideStore && rel !== '.gitignore' && !rel.startsWith('.agent-workspace/')) {
          unrelated.push(rel);
        }
      }
    }
    if (unrelated.length > 0) {
      blockers.push(`Uncommitted unrelated changes: ${unrelated.join(', ')}. Commit or stash them first.`);
      return { ok: false, blockers, unrelated };
    }
  }
  return { ok: blockers.length === 0, blockers, unrelated: [] };
}

/** One `git add` per path: git refuses the whole command when it ignores one of them. */
function stage(cwd, paths) {
  for (const path of paths) runGit(cwd, ['add', '-A', '--', path]);
}

function ensureLocalIdentity(cwd) {
  if (!runGit(cwd, ['config', 'user.name']).out) {
    runGit(cwd, ['config', 'user.name', 'agent-workspace']);
  }
  if (!runGit(cwd, ['config', 'user.email']).out) {
    runGit(cwd, ['config', 'user.email', 'agent-workspace@local']);
  }
}

export function migrateWorkspaceToStore(cwd, options = {}) {
  const {
    env = process.env,
    allowAgent = false,
    runTandem = defaultRunTandem,
    onStep = () => {},
  } = options;

  if (isStoreAuthorized(cwd)) return { ok: true, stage: 'already-migrated' };

  const pre = checkMigrationPreconditions(cwd, { env, allowAgent });
  if (!pre.ok) {
    return { ok: false, stage: 'preflight', error: pre.blockers.join(' '), blockers: pre.blockers };
  }

  let createdRepo = false;
  if (!runGit(cwd, ['rev-parse', '--show-toplevel']).ok) {
    const init = runGit(cwd, ['init', '-q', '-b', 'trunk']);
    if (!init.ok) return { ok: false, stage: 'git-init', error: init.err };
    ensureLocalIdentity(cwd);
    createdRepo = true;
    onStep('git-init');
  } else {
    ensureLocalIdentity(cwd);
  }

  const branch = validateBranchName(currentBranch(cwd) || 'trunk');
  const existingFolders = STORE_FOLDERS.filter((f) => existsSync(join(cwd, f)));
  let preCommit = '';
  if (existingFolders.length > 0) {
    stage(cwd, existingFolders);
    if (runGit(cwd, ['diff', '--cached', '--quiet']).status !== 0) {
      const c = runGit(cwd, ['commit', '-q', '-m', 'chore: snapshot specs, sprints, and knowledgebase before store migration']);
      if (!c.ok) return { ok: false, stage: 'pre-commit', error: c.err };
      preCommit = runGit(cwd, ['rev-parse', '--short', 'HEAD']).out;
    }
    onStep('pre-commit');
  }

  ensureRootGitignore(cwd);

  const backup = runTandem(cwd, ['store', 'backup']);
  if (!backup.ok) return { ok: false, stage: 'backup', error: backup.err || backup.out };
  let backupPath = '';
  try {
    const parsed = JSON.parse(backup.out);
    if (parsed && typeof parsed.path === 'string') backupPath = parsed.path;
  } catch {
    backupPath = '';
  }
  onStep('backup');

  const imp = runTandem(cwd, ['store', 'import']);
  if (!imp.ok) return { ok: false, stage: 'import', error: imp.err || imp.out };
  onStep('import');

  const branchCheck = runTandem(cwd, ['store', 'check', '--all-branches', '--json']);
  if (!branchCheck.ok) {
    return { ok: false, stage: 'branch-check', error: branchCheck.err || branchCheck.out };
  }
  if (branchCheck.out && branchCheck.out.trim().startsWith('{')) {
    let parsedCheck;
    try {
      parsedCheck = JSON.parse(branchCheck.out);
    } catch {
      return { ok: false, stage: 'branch-check', error: 'Invalid JSON returned by store check --all-branches.' };
    }
    const problems = [];
    if (parsedCheck.truncated) problems.push('truncated');
    if (Array.isArray(parsedCheck.missing) && parsedCheck.missing.length > 0) problems.push(`${parsedCheck.missing.length} missing`);
    if (Array.isArray(parsedCheck.conflicts) && parsedCheck.conflicts.length > 0) problems.push(`${parsedCheck.conflicts.length} conflict(s)`);
    if (Array.isArray(parsedCheck.refused) && parsedCheck.refused.length > 0) problems.push(`${parsedCheck.refused.length} refused`);
    if (parsedCheck.other_project_branches && typeof parsedCheck.other_project_branches === 'object' && Object.keys(parsedCheck.other_project_branches).length > 0) {
      problems.push(`${Object.keys(parsedCheck.other_project_branches).length} other-project branch(es)`);
    }
    if (problems.length > 0) {
      return { ok: false, stage: 'branch-check', error: `Branch check blocked migration: ${problems.join(', ')}.` };
    }
  }
  onStep('branch-check');

  const verify = runTandem(cwd, ['store', 'verify']);
  if (!verify.ok) return { ok: false, stage: 'verify', error: verify.err || verify.out };
  onStep('verify');

  if (!backupPath && backup.out && backup.out.trim().startsWith('{')) {
    return { ok: false, stage: 'test-restore', error: 'Backup command did not return a backup path.' };
  }
  const restoreTarget = backupPath || (backup.out ? backup.out.trim() : '');
  if (!restoreTarget) {
    return { ok: false, stage: 'test-restore', error: 'Backup path unavailable for verification restore.' };
  }
  const testRestore = runTandem(cwd, ['store', 'restore', restoreTarget, '--verify-only']);
  if (!testRestore.ok) {
    return { ok: false, stage: 'test-restore', error: testRestore.err || testRestore.out };
  }
  onStep('test-restore');

  const dbAuth = runTandem(cwd, ['store', 'authority', 'store']);
  if (!dbAuth.ok) {
    return { ok: false, stage: 'set-authority', error: dbAuth.err || dbAuth.out };
  }
  onStep('set-authority');

  try {
    recordMigratedNotes(cwd);
    writeWorkspaceAuthority(cwd, 'store');
  } catch (err) {
    runTandem(cwd, ['store', 'authority', 'files']);
    return { ok: false, stage: 'set-authority', error: err.message };
  }

  for (const folder of existingFolders) {
    rmSync(join(cwd, folder), { recursive: true, force: true });
  }
  onStep('cleanup');

  if (hasTrackedFactoryFiles(cwd)) {
    return { ok: false, stage: 'factory-guard', error: 'Refusing to commit because .factory/ is tracked or staged.' };
  }

  const record = {
    migratedAt: new Date().toISOString(),
    authority: 'store',
    branch,
    preCommit,
    createdRepo,
    backupOutput: backup.out,
    undo: 'tandem store export .',
  };
  mkdirSync(join(cwd, '.agent-workspace'), { recursive: true });
  writeFileSync(join(cwd, MIGRATION_RECORD_REL), JSON.stringify(record, null, 2) + '\n', 'utf8');

  stage(cwd, ['.gitignore', MIGRATION_RECORD_REL, ...existingFolders]);
  let migrationCommit = '';
  if (runGit(cwd, ['diff', '--cached', '--quiet']).status !== 0) {
    const c2 = runGit(cwd, ['commit', '-q', '-m', 'chore: migrate specs, sprints, and knowledgebase into tandem store']);
    if (!c2.ok) return { ok: false, stage: 'migration-commit', error: c2.err };
    migrationCommit = runGit(cwd, ['rev-parse', '--short', 'HEAD']).out;
  }
  onStep('migration-commit');

  const mainBranch = validateBranchName(detectMainBranch(cwd));
  let merged = false;
  let mergeConflict = false;
  if (branch !== mainBranch) {
    const co = runGit(cwd, ['checkout', '-q', mainBranch]);
    if (co.ok) {
      const m = runGit(cwd, ['merge', '--no-ff', '--no-edit', branch]);
      if (!m.ok) {
        runGit(cwd, ['merge', '--abort']);
        runGit(cwd, ['checkout', '-q', branch]);
        mergeConflict = true;
      } else {
        merged = true;
      }
    }
  }

  return {
    ok: !mergeConflict,
    stage: mergeConflict ? 'merge-conflict' : 'done',
    branch,
    mainBranch,
    merged,
    mergeConflict,
    preCommit,
    migrationCommit,
    undo: 'tandem store export .',
  };
}

export function undoStoreMigration(cwd, { env = process.env, allowAgent = false, runTandem = defaultRunTandem, exportDir = '.tandem-export' } = {}) {
  if (env.TANDEM_ROLE && !allowAgent) {
    return { ok: false, stage: 'preflight', error: 'Refused in an agent terminal (TANDEM_ROLE is set). Run from your own terminal.' };
  }
  const exp = runTandem(cwd, ['store', 'export', exportDir, '--force']);
  if (!exp.ok) return { ok: false, stage: 'export', error: exp.err || exp.out };
  const auth = runTandem(cwd, ['store', 'authority', 'files']);
  if (!auth.ok) return { ok: false, stage: 'set-authority', error: auth.err || auth.out };
  try {
    writeWorkspaceAuthority(cwd, 'files');
    const manifestPath = join(cwd, '.agent-workspace', 'manifest.json');
    if (existsSync(manifestPath)) {
      const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
      manifest.authority = 'files';
      const tmp = join(cwd, '.agent-workspace', `.manifest.json.tmp-${process.pid}-${Date.now()}`);
      writeFileSync(tmp, JSON.stringify(manifest, null, 2) + '\n', 'utf8');
      renameSync(tmp, manifestPath);
    }
  } catch (err) {
    try { writeWorkspaceAuthority(cwd, 'store'); } catch { /* best-effort rollback */ }
    runTandem(cwd, ['store', 'authority', 'store']);
    return { ok: false, stage: 'set-authority', error: err.message };
  }
  return { ok: true, stage: 'done', authority: 'files', exportDir };
}
