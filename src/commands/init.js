import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname } from 'node:path';
import { log, configure } from '../core/log.js';
import { gatherInitInfo } from '../core/prompts.js';
import { ensureDirs, initStarterFiles, seedStarterFiles } from '../core/scaffold.js';
import { installCanonicalAssets, syncAllProviders } from '../core/sync.js';
import { load as loadManifest, save as saveManifest, create as createManifest, bump as bumpManifest } from '../core/manifest.js';
import { installRuntime } from '../core/runtime.js';
import { refreshInstalledWebOnUpdate } from './web.js';
import { linkCodebases } from '../core/link-codebases.js';
import { repoState, initRepo, gitAvailable } from '../core/git.js';
import { confirm } from '../core/prompts.js';
import { run as runDoctor } from './doctor.js';
import {
  ensureRootGitignore,
  isStoreAuthorized,
  STORE_FOLDERS,
  writeWorkspaceAuthority,
} from '../core/store-migration.js';

const __dirname = dirname(fileURLToPath(import.meta.url));

export async function run({ flags, cwd }) {
  configure({ quiet: flags.quiet, verbose: flags.verbose, json: flags.json });

  const existing = loadManifest(cwd);
  if (existing && !flags.yes && !flags.force) {
    log.warn('This directory already has an agent-workspace manifest.');
    log.info('Run `agent-workspace update` to refresh, or use --force to re-initialize.');
    return;
  }

  const wantsRepo = await decideRepo(flags, cwd);

  const { projectName, providers, linkCodebases: doLink, linkAll } = await gatherInitInfo(flags);

  const pkg = JSON.parse(readFileSync(join(__dirname, '..', '..', 'package.json'), 'utf8'));
  const manifest = createManifest({ projectName, providers, version: pkg.version });
  if (existing) Object.assign(manifest, { managedFiles: existing.managedFiles, updatedAt: existing.updatedAt });

  if (process.platform === 'win32') {
    log.warn('The shared tandem store uses Unix domain sockets; on native Windows, run tandem inside WSL.');
  }

  const existingStoreFolders = STORE_FOLDERS.filter((f) => existsSync(join(cwd, f)));
  const wsCfgPath = join(cwd, '.factory', 'workspace.json');
  let explicitFilesMode = false;
  if (existsSync(wsCfgPath)) {
    try {
      const parsed = JSON.parse(readFileSync(wsCfgPath, 'utf8'));
      explicitFilesMode = parsed?.authority === 'files';
    } catch (err) {
      throw new Error(`Invalid JSON in .factory/workspace.json: ${err.message}`);
    }
  }
  const alreadyStore = isStoreAuthorized(cwd);
  const startOnStore = alreadyStore || (!explicitFilesMode && existingStoreFolders.length === 0);

  if (!alreadyStore && existingStoreFolders.length > 0) {
    log.warn(`Found existing ${existingStoreFolders.join(', ')} folder(s); keeping folder mode so nothing is ignored.`);
    log.info('Run `agent-workspace update --migrate-store` to migrate them into the shared tandem store.');
  }

  log.step('Creating directory structure');
  if (!flags.dryRun) {
    ensureRootGitignore(cwd);
    if (startOnStore) {
      manifest.authority = 'store';
      if (!existsSync(wsCfgPath)) {
        writeWorkspaceAuthority(cwd, 'store');
      }
    }
    ensureDirs(cwd, { inStore: startOnStore });
  }

  log.step('Creating starter files');
  initStarterFiles(cwd, flags.dryRun, { inStore: startOnStore });
  if (startOnStore) seedStarterFiles(cwd, flags.dryRun, { inStore: startOnStore });

  installCanonicalAssets(cwd, manifest, flags.dryRun, { skipKnowledgebase: startOnStore });

  installRuntime(cwd, manifest, flags.dryRun);
  refreshInstalledWebOnUpdate({ dryRun: flags.dryRun });

  syncAllProviders(cwd, providers, manifest, flags.dryRun);

  if (doLink) {
    log.step('Linking sibling codebases');
    await linkCodebases(cwd, { linkAll, dryRun: flags.dryRun });
  }

  if (!flags.dryRun) saveManifest(cwd, bumpManifest(manifest, pkg.version));

  if (wantsRepo) {
    log.step('Creating a local git repository');
    if (!flags.dryRun) initRepo(cwd);
    log.created('.git (blank local repository; link a remote later with `git remote add origin <url>`)');
  }

  log.step('Verifying workspace');
  const ok = await runDoctor({ flags: { ...flags, _internal: true }, cwd });

  const lines = [
    `Workspace initialized: ${cwd}`,
    `Project: ${projectName || '(unnamed)'}`,
    `Providers: ${providers.join(', ')}`,
    `Agents: ${manifest.managedFiles.filter(f => /^\.\w+[\\/]agents[\\/]/.test(f)).length} files`,
    `Skills: ${manifest.managedFiles.filter(f => /^\.\w+[\\/]skills[\\/][^\\/]+$/.test(f)).length} directories`,
    ok ? '✓ doctor passed' : '⚠ doctor reported issues (see above)',
    '',
    'Next steps:',
    '  • Edit AGENTS.md → set your project overview',
    '  • Run `agent-workspace update` after changing canonical files',
  ];
  log.summary(lines);
}

async function decideRepo(flags, cwd) {
  const state = repoState(cwd);
  if (state === 'own') return false;
  if (state === 'nested') {
    log.info('This folder is inside another git repository; not creating a nested one.');
    return false;
  }
  if (!gitAvailable()) {
    if (flags.git) log.warn('git was not found; skipping repository creation.');
    return false;
  }
  if (flags.git !== null) return flags.git;
  if (flags.yes) return false;
  return confirm('This folder is not a git repository. Create a blank local one? (you can add a remote later)', false);
}
