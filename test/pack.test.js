import { describe, it, before } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = dirname(dirname(fileURLToPath(import.meta.url)));

describe('package identity', () => {
  const pkg = JSON.parse(readFileSync(join(ROOT, 'package.json'), 'utf8'));

  it('keeps the package name and a single agent-workspace bin (branding is docs-only)', () => {
    assert.equal(pkg.name, 'agent-workspace');
    assert.deepEqual(Object.keys(pkg.bin), ['agent-workspace']);
  });

  it('presents the product as tandem (agent-workspace) in the description and keywords', () => {
    assert.match(pkg.description, /tandem \(agent-workspace\)/);
    assert.ok(pkg.keywords.includes('tandem'));
  });
});

describe('npm pack contents', () => {
  let files;
  before(() => {
    const out = execFileSync('npm', ['pack', '--dry-run', '--json'], { cwd: ROOT, encoding: 'utf8' });
    files = JSON.parse(out)[0].files.map((f) => f.path);
  });

  it('still ships the CLI, sources and templates', () => {
    for (const p of ['bin/agent-workspace.js', 'src/cli.js', 'templates/AGENTS.md',
      'templates/skills/agent-coordination/SKILL.md', 'templates/skills/agent-coordination/scripts/coord.py']) {
      assert.ok(files.includes(p), `${p} packed`);
    }
  });

  it('ships the script-first skills with their scripts and templates', () => {
    const skills = 'templates/skills';
    const required = [
      'spec-planner/scripts/specs.py', 'spec-planner/assets/impl.md', 'spec-planner/assets/task.md',
      'spec-planner/assets/delivery-task.md', 'spec-planner/assets/fresh-start-task.md',
      'spec-planner/scripts/fresh_start.py', 'spec-implement/assets/task-metadata.md',
      'spec-compile/assets/completed.md', 'spec-compile/assets/incomplete.md',
      'spec-explain/SKILL.md', 'spec-explain/agents/openai.yaml', 'spec-explain/assets/explanation.md',
      'explain/SKILL.md', 'explain/agents/openai.yaml', 'explain/scripts/locate.py',
      'explain/assets/technical.md', 'explain/assets/non-technical.md',
      'feasibility/SKILL.md', 'feasibility/agents/openai.yaml', 'feasibility/assets/report.md',
      'idea/SKILL.md', 'idea/agents/openai.yaml', 'idea/assets/result.md', 'idea/scripts/idea.py',
      'code-cleanup/SKILL.md', 'code-cleanup/agents/openai.yaml', 'code-cleanup/scripts/comments.py',
      'code-cleanup/assets/candidates.md', 'workspace-cleanup/scripts/scan_workspace.py',
      'workspace-cleanup/assets/candidates.md', 'pull-request/assets/pr-body.md',
      'symlink/SKILL.md', 'symlink/agents/openai.yaml', 'symlink/scripts/symlink.py',
      'kb-add/SKILL.md', 'kb-add/agents/openai.yaml',
      'kb-add/assets/decision.md', 'kb-add/assets/context-note.md', 'kb-add/assets/best-practice.md',
      'kb-add/assets/business-flow.md',
      'kb-ask/SKILL.md', 'kb-ask/agents/openai.yaml',
      'kb-forget/SKILL.md', 'kb-forget/agents/openai.yaml',
      'tandem-mode/SKILL.md', 'tandem-mode/agents/openai.yaml',
      'test-failures/SKILL.md', 'test-failures/agents/openai.yaml', 'test-failures/scripts/run_tests.py',
      'factory-orchestrator/SKILL.md', 'factory-orchestrator/agents/openai.yaml', 'factory-orchestrator/scripts/factory.py',
      'ui-ux-pro-max/SKILL.md', 'ui-ux-pro-max/agents/openai.yaml', 'ui-ux-pro-max/assets/design-system-brief.md',
      'marketing-plan/SKILL.md', 'marketing-plan/agents/openai.yaml', 'marketing-plan/assets/marketing-plan.md',
      'pricing/SKILL.md', 'pricing/agents/openai.yaml', 'pricing/assets/pricing-strategy.md',
      'sales-enablement/SKILL.md', 'sales-enablement/agents/openai.yaml', 'sales-enablement/assets/sales-enablement.md',
      'social/SKILL.md', 'social/agents/openai.yaml', 'social/assets/social-campaign.md',
      'offers/SKILL.md', 'offers/agents/openai.yaml', 'offers/assets/offer-design.md',
    ];
    for (const rel of required) assert.ok(files.includes(`${skills}/${rel}`), `${rel} packed`);
    for (const agent of [
      'devops-engineer',
      'marketing-executive',
      'design-executive',
      'research-agent',
      'customer-support',
    ]) {
      assert.ok(files.includes(`templates/agents/${agent}/AGENT.md`), `${agent} packed`);
    }
  });

  it('ships the generic knowledgebase notes for the script-first workflow', () => {
    for (const note of ['deterministic-skill-scripts', 'parallel-spec-execution', 'comment-classification']) {
      assert.ok(files.includes(`templates/knowledgebase/best-practices/${note}.md`), `${note} packed`);
    }
  });

  it('ships the sprint management skills, project-manager agent, and sprints scaffolding', () => {
    const required = [
      'templates/sprints/README.md',
      'templates/agents/project-manager/AGENT.md',
      'templates/knowledgebase/best-practices/sprint-planning-and-governance.md',
      'templates/skills/pm-new-sprint/SKILL.md',
      'templates/skills/pm-new-sprint/agents/openai.yaml',
      'templates/skills/pm-new-sprint/scripts/sprints.py',
      'templates/skills/pm-new-sprint/assets/sprint.md',
      'templates/skills/pm-new-sprint/assets/business-requirements-document.html',
      'templates/skills/pm-new-sprint/assets/functional-requirements-document.html',
      'templates/skills/pm-new-sprint/assets/functional-specification-document.html',
      'templates/skills/pm-new-sprint/assets/sprint-retrospective.html',
      'templates/skills/pm-new-sprint/assets/minutes-of-the-meeting.html',
      'templates/skills/pm-sprint-lock/SKILL.md',
      'templates/skills/pm-sprint-lock/agents/openai.yaml',
      'templates/skills/pm-sprint-lock/assets/lock-summary.md',
      'templates/skills/pm-sprint-unlock/SKILL.md',
      'templates/skills/pm-sprint-unlock/agents/openai.yaml',
      'templates/skills/pm-sprint-unlock/assets/unlock-warning.md',
      'templates/skills/pm-sprint-close/SKILL.md',
      'templates/skills/pm-sprint-close/agents/openai.yaml',
      'templates/skills/pm-sprint-close/assets/close-report.md',
      'templates/skills/pm-sprint-close/assets/meeting-brief.md',
      'templates/skills/pm-sprint-cleanup/SKILL.md',
      'templates/skills/pm-sprint-cleanup/agents/openai.yaml',
      'templates/skills/pm-sprint-cleanup/assets/cleanup-report.md',
      'templates/skills/pm-sprint-implement/SKILL.md',
      'templates/skills/pm-sprint-implement/agents/openai.yaml',
      'templates/skills/pm-sprint-implement/assets/execution-plan.md',
      'templates/skills/pm-sprint-status/SKILL.md',
      'templates/skills/pm-sprint-status/agents/openai.yaml',
      'templates/skills/pm-sprint-status/assets/status.md',
      'templates/skills/pm-sprint-list/SKILL.md',
      'templates/skills/pm-sprint-list/agents/openai.yaml',
      'templates/skills/pm-sprint-list/assets/list.md',
      'templates/skills/pm-commands/SKILL.md',
      'templates/skills/pm-commands/agents/openai.yaml',
      'templates/skills/pm-commands/assets/commands.md',
      'templates/skills/pm-backlogs/SKILL.md',
      'templates/skills/pm-backlogs/agents/openai.yaml',
      'templates/skills/pm-backlogs/assets/backlog.md',
    ];
    for (const p of required) assert.ok(files.includes(p), `${p} packed`);
  });

  it('ships no bytecode or test fixtures inside the skills', () => {
    assert.deepEqual(files.filter((f) => f.startsWith('templates/') && /(__pycache__|\.pyc$|\.pytest_cache)/.test(f)), []);
  });

  it('ships run.sh and the Rust crate needed to build it from source', () => {
    for (const p of ['run.sh', 'tandem/Cargo.toml', 'tandem/Cargo.lock', 'tandem/rust-toolchain.toml',
      'tandem/min-versions.env', 'tandem/README.md', 'tandem/src/main.rs', 'tandem/src/lib.rs']) {
      assert.ok(files.includes(p), `${p} packed`);
    }
  });

  it('ships CHANGELOG.md at the package root', () => {
    assert.ok(files.includes('CHANGELOG.md'), 'CHANGELOG.md packed');
  });

  it('ships both Foundry sidecars for source builds', () => {
    for (const p of [
      'tandem/sidecar/package.json',
      'tandem/sidecar/bun.lock',
      'tandem/sidecar/src/main.ts',
      'tandem/sidecar-antigravity/pyproject.toml',
      'tandem/sidecar-antigravity/uv.lock',
      'tandem/sidecar-antigravity/launch.py',
    ]) {
      assert.ok(files.includes(p), `${p} packed`);
    }
  });

  it('ships no Python outside sidecar-antigravity, build output, tests or packaging scripts under tandem/', () => {
    const tandem = files.filter((f) => f.startsWith('tandem/'));
    assert.deepEqual(
      tandem.filter(
        (f) =>
          !f.startsWith('tandem/sidecar-antigravity/') &&
          /\.py$|(^|\/)(uv\.lock|pyproject\.toml)$/.test(f)
      ),
      []
    );
    assert.deepEqual(tandem.filter((f) => /(^|\/)(target|tests|packaging|dist)(\/|$)/.test(f)), []);
    assert.deepEqual(files.filter((f) => /(^|\/)(\.venv|__pycache__|\.pytest_cache|\.mypy_cache)(\/|$)/.test(f) && !f.startsWith('templates/')), []);
  });

  it('ships only .rs files (and default-delivery.yaml) under tandem/src', () => {
    const src = files.filter((f) => f.startsWith('tandem/src/'));
    assert.ok(src.length > 0);
    assert.deepEqual(
      src.filter((f) => !f.endsWith('.rs') && f !== 'tandem/src/factory/workflow/default-delivery.yaml'),
      []
    );
  });

  it('ships byte-identical default-delivery.yaml in templates/ and tandem/src/', () => {
    const tplRel = 'templates/workflows/default-delivery.yaml';
    const srcRel = 'tandem/src/factory/workflow/default-delivery.yaml';
    assert.ok(files.includes(tplRel), `${tplRel} packed`);
    assert.ok(files.includes(srcRel), `${srcRel} packed`);
    assert.deepEqual(
      readFileSync(join(ROOT, tplRel)),
      readFileSync(join(ROOT, srcRel)),
      'templates/workflows/default-delivery.yaml must be byte-identical to tandem/src/factory/workflow/default-delivery.yaml'
    );
  });

  it('marks run.sh executable in the tarball', () => {
    const out = execFileSync('npm', ['pack', '--dry-run', '--json'], { cwd: ROOT, encoding: 'utf8' });
    const entry = JSON.parse(out)[0].files.find((f) => f.path === 'run.sh');
    assert.ok((entry.mode & 0o111) !== 0, 'run.sh executable');
  });
});
