import { mkdirSync, existsSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { log } from './log.js';
import { readTemplate } from './assets.js';
import { STORE_FOLDERS, isStoreAuthorized } from './store-migration.js';

/** In a migrated workspace the database holds these folders, so they are not created again. */
function keptAsFiles(target, inStoreOverride) {
  const inStore = inStoreOverride ?? isStoreAuthorized(target);
  return (rel) => !inStore || !STORE_FOLDERS.includes(rel.split('/')[0]);
}

export function ensureDir(target, rel) {
  const full = join(target, rel);
  mkdirSync(full, { recursive: true });
  return full;
}

export function ensureDirs(target, { inStore } = {}) {
  const dirs = [
    '.agents/agents',
    '.agents/skills',
    'knowledgebase/guidelines',
    'knowledgebase/best-practices',
    'knowledgebase/business-flows',
    'knowledgebase/context-history',
    'knowledgebase/api-design',
    'knowledgebase/architecture-decisions',
    'knowledgebase/coding-standards',
    'knowledgebase/db-schema',
    'specs',
    'sprints',
    'workflows',
    '.agent-workspace',
    '.tmp',
  ];
  for (const dir of dirs.filter(keptAsFiles(target, inStore))) ensureDir(target, dir);
}

export function createIfMissing(target, rel, content, dryRun = false) {
  const full = join(target, rel);
  if (existsSync(full)) {
    log.unchanged(rel);
    return false;
  }
  if (!dryRun) {
    mkdirSync(join(target, rel.split('/').slice(0, -1).join('/')), { recursive: true });
    writeFileSync(full, content, 'utf8');
  }
  log.created(rel);
  return true;
}

const STARTER_FILES = () => [
  ['AGENTS.md', readTemplate('AGENTS.md')],
  ['WORKFLOW.md', readTemplate('WORKFLOW.md')],
  ['knowledgebase/README.md', readTemplate('knowledgebase', 'README.md')],
  ['knowledgebase/guidelines/README.md', readTemplate('knowledgebase', 'guidelines', 'README.md')],
  ['knowledgebase/best-practices/README.md', readTemplate('knowledgebase', 'best-practices', 'README.md')],
  ['knowledgebase/business-flows/README.md', readTemplate('knowledgebase', 'business-flows', 'README.md')],
  ['knowledgebase/context-history/README.md', readTemplate('knowledgebase', 'context-history', 'README.md')],
  ['knowledgebase/api-design/README.md', readTemplate('knowledgebase', 'api-design', 'README.md')],
  ['knowledgebase/architecture-decisions/README.md', readTemplate('knowledgebase', 'architecture-decisions', 'README.md')],
  ['knowledgebase/coding-standards/README.md', readTemplate('knowledgebase', 'coding-standards', 'README.md')],
  ['knowledgebase/db-schema/README.md', readTemplate('knowledgebase', 'db-schema', 'README.md')],
  ['specs/README.md', readTemplate('specs', 'README.md')],
  ['specs/in-progress.md', readTemplate('specs', 'in-progress.md')],
  ['sprints/README.md', readTemplate('sprints', 'README.md')],
  ['workflows/default-delivery.yaml', readTemplate('workflows', 'default-delivery.yaml')],
  ['.agent-workspace/.gitignore', 'tandem-session.json\ncoordination/\n*.bak\n'],
];

export const SEED_DIR_REL = '.agent-workspace/seed';

export function initStarterFiles(target, dryRun = false, { inStore } = {}) {
  const isKept = keptAsFiles(target, inStore);
  for (const [rel, content] of STARTER_FILES()) {
    if (isKept(rel)) createIfMissing(target, rel, content, dryRun);
  }
}

export function seedStarterFiles(target, dryRun = false, { inStore } = {}) {
  const active = inStore ?? isStoreAuthorized(target);
  if (!active) return;
  for (const [rel, content] of STARTER_FILES()) {
    if (STORE_FOLDERS.includes(rel.split('/')[0])) {
      createIfMissing(target, `${SEED_DIR_REL}/${rel}`, content, dryRun);
    }
  }
}
