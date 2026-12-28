import { existsSync, readFileSync, lstatSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { parse as parseFm } from '../core/frontmatter.js';
import { resolve as resolveModel, agents as allAgents } from '../core/models.js';
import { getProvider } from '../core/providers.js';
import { load as loadManifest } from '../core/manifest.js';
import { log, configure } from '../core/log.js';
import { listAgents, listSkills } from '../core/assets.js';
import { CANONICAL_SKILLS, LEGACY_GEMINI_SKILLS, isOwnSkill, staleSkills } from '../core/skills.js';
import { PROVIDER_MCP_FILES } from '../core/mcp-config.js';
import { countWaitingNotes, waitingNotesMessage } from '../core/knowledge.js';
import { isStoreAuthorized, MIGRATION_RECORD_REL, STORE_FOLDERS } from '../core/store-migration.js';

function check(passed, label) {
  if (passed) log.ok(label);
  else log.error(label);
  return passed;
}

export async function run({ flags, cwd }) {
  if (!flags._internal) {
    configure({ quiet: flags.quiet, verbose: flags.verbose, json: flags.json });
    log.step('Doctor — workspace verification');
  }

  const manifest = loadManifest(cwd);
  const providers = manifest?.providers ?? ['claude'];
  const results = [];

  const inStore = isStoreAuthorized(cwd);
  for (const dir of ['.agents/agents', '.agents/skills', ...(inStore ? [] : ['knowledgebase', 'specs'])]) {
    results.push(check(existsSync(join(cwd, dir)), `Dir exists: ${dir}`));
  }
  results.push(check(existsSync(join(cwd, 'AGENTS.md')), 'AGENTS.md present'));

  const defaultWorkflowPath = join(cwd, 'workflows', 'default-delivery.yaml');
  if (!existsSync(defaultWorkflowPath)) {
    log.warn('Workflow missing: workflows/default-delivery.yaml (run `agent-workspace update` or `tandem factory workflow default`)');
  } else {
    results.push(check(true, 'Workflow exists: workflows/default-delivery.yaml'));
  }

  const templateSkills = new Set(listSkills());
  const reportStaleSkills = (place) => {
    const stale = staleSkills(cwd, place, manifest, templateSkills);
    if (stale.length === 0) results.push(check(true, `No stale skills in ${place}`));
    for (const name of stale) results.push(check(false, `No stale skill: ${place}/${name}`));
  };
  for (const skillName of listSkills()) {
    const skillPath = join(cwd, '.agents', 'skills', skillName, 'SKILL.md');
    results.push(check(existsSync(skillPath), `Skill exists: .agents/skills/${skillName}`));
  }

  reportStaleSkills(CANONICAL_SKILLS);

  for (const providerName of providers) {
    const provider = getProvider(providerName);
    if (!provider) {
      results.push(check(false, `Provider "${providerName}" is recognized`));
      continue;
    }

    const agentsDir = join(cwd, provider.agentsDir);

    for (const agentName of listAgents()) {
      const agentPath = provider.native
        ? join(agentsDir, agentName, 'AGENT.md')
        : join(agentsDir, `${agentName}.md`);

      const exists = existsSync(agentPath);
      results.push(check(exists, `[${providerName}] agent exists: ${agentName}`));

      if (exists) {
        const content = readFileSync(agentPath, 'utf8');
        const { frontmatter } = parseFm(content);
        results.push(check(!!frontmatter.name, `[${providerName}] ${agentName}: has name`));
        results.push(check(!!frontmatter.description, `[${providerName}] ${agentName}: has description`));
        results.push(check(!!frontmatter.model, `[${providerName}] ${agentName}: has model`));
        for (const [key, value] of Object.entries(provider.expectedFrontmatter ?? {})) {
          results.push(check(
            frontmatter[key] === value,
            `[${providerName}] ${agentName}: ${key} is ${value}`
          ));
        }

        const expectedModel = resolveModel(agentName, providerName);
        if (expectedModel && frontmatter.model) {
          results.push(check(
            frontmatter.model === expectedModel,
            `[${providerName}] ${agentName}: model matches models.json (${expectedModel})`
          ));
        }
      }
    }

    if (!provider.native && provider.doc !== 'AGENTS.md') {
      const docPath = join(cwd, provider.doc);
      let docOk = false;
      try {
        const stat = lstatSync(docPath);
        if (stat.isSymbolicLink()) {
          docOk = true;
        } else if (!existsSync(docPath)) {
          docOk = true;
        }
      } catch {
        docOk = true;
      }
      results.push(check(docOk, `[${providerName}] compat doc is symlink or absent: ${provider.doc}`));
    }

    if (!provider.nativeSkills) {
      for (const skillName of listSkills()) {
        if (isOwnSkill(cwd, manifest, skillName)) continue;
        const skillPath = join(cwd, provider.skillsDir, skillName, 'SKILL.md');
        results.push(check(existsSync(skillPath), `[${providerName}] skill exists: ${skillName}`));
      }

      reportStaleSkills(provider.skillsDir);
    }
  }

  results.push(check(staleSkills(cwd, LEGACY_GEMINI_SKILLS, manifest, new Set()).length === 0, 'No legacy .gemini/skills directory'));

  if (inStore) {
    log.ok('Workspace store authority: store');
    const migPath = join(cwd, MIGRATION_RECORD_REL);
    if (existsSync(migPath)) {
      try {
        const rec = JSON.parse(readFileSync(migPath, 'utf8'));
        log.ok(`Store migrated at ${rec.migratedAt ?? 'unknown'} (undo: ${rec.undo ?? 'tandem store export .'})`);
        let lastBackup = 'unknown';
        if (typeof rec.backupOutput === 'string' && rec.backupOutput.trim()) {
          try {
            const parsed = JSON.parse(rec.backupOutput);
            lastBackup = parsed.path ?? parsed.dir ?? rec.backupOutput.trim();
          } catch {
            lastBackup = rec.backupOutput.trim();
          }
        }
        log.ok(`Last store backup: ${lastBackup}`);
      } catch {
        log.warn(`Could not parse ${MIGRATION_RECORD_REL}`);
      }
    } else {
      log.ok('Last store backup: none recorded yet');
    }
    if (existsSync(join(cwd, '.agent-workspace', 'seed'))) {
      log.info('Starter seed waiting in .agent-workspace/seed/ (imported on first store open)');
    }
    const waiting = countWaitingNotes(cwd);
    if (waiting > 0) log.warn(waitingNotesMessage(waiting));
    for (const folder of STORE_FOLDERS.filter((name) => name !== 'knowledgebase' || waiting === 0)) {
      if (existsSync(join(cwd, folder))) {
        log.warn(`Leftover folder present in store mode: ${folder}/ (run /workspace-sync to check)`);
      }
    }
  }

  for (const providerName of providers) {
    const mcpRel = PROVIDER_MCP_FILES[providerName];
    if (!mcpRel) continue;
    const mcpPath = join(cwd, mcpRel);
    if (!existsSync(mcpPath)) continue;
    if (mcpRel.endsWith('.json')) {
      let valid = false;
      try {
        JSON.parse(readFileSync(mcpPath, 'utf8'));
        valid = true;
      } catch {
        valid = false;
      }
      results.push(check(valid, `[${providerName}] MCP config valid JSON: ${mcpRel}`));
    } else {
      results.push(check(true, `[${providerName}] MCP config present: ${mcpRel}`));
    }
  }

  const knownAgents = allAgents();
  const templateAgents = listAgents();
  for (const agent of templateAgents) {
    results.push(check(knownAgents.includes(agent), `models.json covers agent: ${agent}`));
  }

  const symlinkRoot = join(cwd, 'codebase-symlinks');
  if (existsSync(symlinkRoot)) {
    for (const name of readdirSync(symlinkRoot)) {
      const p = join(symlinkRoot, name);
      let resolves = false;
      try { lstatSync(p); resolves = existsSync(p); } catch { /* */ }
      results.push(check(resolves, `codebase-symlinks/${name} resolves`));
    }
  }

  const passed = results.every(Boolean);
  const passCount = results.filter(Boolean).length;

  if (!flags._internal) {
    log.summary([
      `${passCount}/${results.length} checks passed`,
      passed ? '✓ Workspace is healthy' : '✗ Workspace has issues',
    ]);
  }

  return passed;
}
