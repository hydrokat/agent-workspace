import { describe, it, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { makeTmp, cleanup, runCli, fileExists, readFile, writeFile } from './helpers.js';

let hasPython = true;
try { execFileSync('python3', ['--version'], { stdio: 'ignore' }); } catch { hasPython = false; }

describe('script-first skills ship their scripts and templates', () => {
  let dir;
  before(async () => {
    dir = makeTmp();
    writeFile(dir, '.factory/workspace.json', JSON.stringify({ authority: 'files' }));
    await runCli(['init', '--yes', '--providers', 'claude', '--no-link'], dir);
  });
  after(() => cleanup(dir));

  const skill = (name) => readFile(dir, `.agents/skills/${name}/SKILL.md`);
  const has = (rel) => assert.ok(fileExists(dir, `.agents/skills/${rel}`), rel);

  it('workspace-cleanup calls scan_workspace.py and ships the candidate layout', () => {
    has('workspace-cleanup/scripts/scan_workspace.py');
    has('workspace-cleanup/assets/candidates.md');
    const text = skill('workspace-cleanup');
    assert.ok(text.includes('scan_workspace.py --delete'));
    assert.match(text, /never deletes on its own/);
  });

  it('pull-request keeps its description template in assets', () => {
    has('pull-request/assets/pr-body.md');
    const body = readFile(dir, '.agents/skills/pull-request/assets/pr-body.md');
    for (const heading of ['## Summary', '## Changes Made', '## Testing Plan', '## Revert Plan', '## Other Remarks']) {
      assert.ok(body.includes(heading), heading);
    }
    assert.ok(skill('pull-request').includes('assets/pr-body.md'));
    assert.ok(!skill('pull-request').includes('## Thinking Process'));
  });

  it('kb-add, kb-ask, kb-forget, and tandem-mode replace knowledge with templates and strict rules', () => {
    assert.ok(!fileExists(dir, '.agents/skills/knowledge/SKILL.md'), 'knowledge retired');
    for (const name of ['decision', 'context-note', 'best-practice', 'business-flow']) {
      has(`kb-add/assets/${name}.md`);
      assert.ok(skill('kb-add').includes(`assets/${name}.md`), name);
    }
    for (const name of ['kb-add', 'kb-ask', 'kb-forget', 'tandem-mode']) {
      has(`${name}/SKILL.md`);
      has(`${name}/agents/openai.yaml`);
      assert.ok(skill(name).includes('## Store Access'), `${name} has Store Access`);
      assert.ok(readFile(dir, `.agents/skills/${name}/agents/openai.yaml`).includes(`default_prompt: "/${name}"`), name);
    }
    assert.match(skill('kb-ask'), /knowledgebase does not have this information/i);
    assert.match(skill('kb-forget'), /kb_delete/);
    assert.match(skill('tandem-mode'), /tandem_mode_switch/);
  });

  it('cleanup is wired into spec-implement and the delivery task', () => {
    assert.ok(skill('spec-implement').includes('/code-cleanup --diff'));
    assert.ok(skill('spec-planner').includes('/code-cleanup --diff'));
    assert.ok(readFile(dir, '.agents/skills/spec-planner/assets/delivery-task.md').includes('/code-cleanup --diff {{target}}'));
  });

  it('cleanup-tests is wired into the delivery task and spec-planner mandates', () => {
    const deliveryTask = readFile(dir, '.agents/skills/spec-planner/assets/delivery-task.md');
    assert.ok(deliveryTask.includes('/cleanup-tests'), 'delivery-task.md references /cleanup-tests');
    const plannerText = skill('spec-planner');
    assert.ok(plannerText.includes('/cleanup-tests'), 'spec-planner SKILL.md references /cleanup-tests');
    assert.ok(plannerText.includes('Test Cleanup'), 'spec-planner SKILL.md has Test Cleanup mandate');
  });

  it('spec-planner threat-models with STRIDE where applicable and scaffolds it in the templates', () => {
    const plannerText = skill('spec-planner');
    const categories = ['Spoofing', 'Tampering', 'Repudiation', 'Information Disclosure', 'Denial of Service', 'Elevation of Privilege'];
    const workflow = plannerText.split('### 3b. Threat Model With STRIDE (Where Applicable)')[1]?.split('\n### ')[0];
    assert.ok(workflow, 'Workflow 3b exists');
    for (const category of categories) assert.ok(workflow.includes(`**${category}**`), category);
    assert.match(workflow, /\*\*When STRIDE applies\*\*/);
    assert.match(workflow, /\*\*When `N\/A` applies\*\*/);
    assert.ok(workflow.includes('## Threat Model (STRIDE)') && workflow.includes('malicious-payloads.md'));
    assert.match(plannerText.split('\n---\n')[0], /description:.*STRIDE threat modeling/);
    assert.match(plannerText, /- \*\*Threat Modeling \(STRIDE\)\*\*:/);
    for (const workflowName of ['### 5. Creating a New Phase', '### 6. Adding a Task to an Existing Phase']) {
      assert.ok(plannerText.split(workflowName)[1].split('\n### ')[0].includes('**Threat Model With STRIDE (Where Applicable)**'), workflowName);
    }
    const impl = readFile(dir, '.agents/skills/spec-planner/assets/impl.md');
    assert.ok(impl.indexOf('## Threat Model (STRIDE)') > 0 && impl.indexOf('## Threat Model (STRIDE)') < impl.indexOf('## UI Mockups'));
    for (const category of categories) assert.ok(impl.includes(`${category} (`), category);
    const task = readFile(dir, '.agents/skills/spec-planner/assets/task.md');
    assert.ok(task.includes('- [ ] STRIDE threat model reviewed (or N/A'));
    assert.ok(task.includes('- **STRIDE Mitigations & Sad-Path Tests**: ['));
  });

  const NEW_SKILLS = {
    'spec-explain': { command: '/spec-explain', files: ['assets/explanation.md'] },
    explain: { command: '/explain', files: ['scripts/locate.py', 'assets/technical.md', 'assets/non-technical.md'] },
    feasibility: { command: '/feasibility', files: ['assets/report.md'] },
    idea: { command: '/idea', files: ['scripts/idea.py', 'assets/result.md'] },
    'code-cleanup': { command: '/code-cleanup', files: ['scripts/comments.py', 'assets/candidates.md'] },
    'cleanup-tests': { command: '/cleanup-tests', files: [] },
    symlink: { command: '/symlink', files: ['scripts/symlink.py'] },
  };

  const PM_SKILLS = {
    'pm-new-sprint': {
      command: '/pm-new-sprint',
      files: [
        'scripts/sprints.py',
        'assets/sprint.md',
        'assets/business-requirements-document.html',
        'assets/functional-requirements-document.html',
        'assets/functional-specification-document.html',
        'assets/sprint-retrospective.html',
        'assets/minutes-of-the-meeting.html',
      ],
    },
    'pm-sprint-explain': { command: '/pm-sprint-explain', files: ['assets/explanation.md'] },
    'pm-sprint-lock': { command: '/pm-sprint-lock', files: ['assets/lock-summary.md'] },
    'pm-sprint-unlock': { command: '/pm-sprint-unlock', files: ['assets/unlock-warning.md'] },
    'pm-sprint-close': { command: '/pm-sprint-close', files: ['assets/close-report.md', 'assets/meeting-brief.md'] },
    'pm-sprint-cleanup': { command: '/pm-sprint-cleanup', files: ['assets/cleanup-report.md'] },
    'pm-sprint-implement': { command: '/pm-sprint-implement', files: ['assets/execution-plan.md'] },
    'pm-sprint-status': { command: '/pm-sprint-status', files: ['assets/status.md'] },
    'pm-sprint-list': { command: '/pm-sprint-list', files: ['assets/list.md'] },
    'pm-commands': { command: '/pm-commands', files: ['assets/commands.md'] },
    'pm-backlogs': { command: '/pm-backlogs', files: ['assets/backlog.md'] },
  };

  for (const [name, spec] of Object.entries({ ...NEW_SKILLS, ...PM_SKILLS })) {
    it(`installs ${name} with its interface, scripts, and templates`, () => {
      has(`${name}/SKILL.md`);
      has(`${name}/agents/openai.yaml`);
      for (const file of spec.files) has(`${name}/${file}`);
      const text = skill(name);
      assert.match(text, new RegExp(`^---\\nname: ${name}\\n`));
      assert.ok(text.split('---')[1].includes(spec.command), 'description names the command');
      assert.ok(readFile(dir, `.agents/skills/${name}/agents/openai.yaml`).includes(`default_prompt: "${spec.command}"`));
    });
  }

  it('symlink reuses the workspace-init map writer and never overwrites links', () => {
    assert.ok(skill('symlink').includes('symlink.py --siblings'));
    assert.ok(skill('symlink').includes('workspace-init/scripts/link_codebases.py'));
    assert.match(skill('symlink'), /Never replace, retarget, or delete/);
  });

  it('the new skills call each other by path and keep their read-only mandates', () => {
    assert.ok(skill('spec-explain').includes('spec-planner/scripts/specs.py'));
    assert.ok(skill('feasibility').includes('explain/scripts/locate.py'));
    assert.ok(skill('code-cleanup').includes('explain/scripts/locate.py stack'));
    for (const name of ['spec-explain', 'explain', 'feasibility']) assert.match(skill(name), /Read-Only/);
    assert.match(skill('code-cleanup'), /Approval First/);
  });

  it('spec-planner ships specs.py with its templates and the spec skills call it', () => {
    has('spec-planner/scripts/specs.py');
    for (const name of ['spec-implement', 'spec-compile', 'spec-explain']) {
      assert.ok(skill(name).includes('spec-planner/scripts/specs.py'), name);
    }
  });

  it('ships the test-failures skill with its runner', () => {
    has('test-failures/SKILL.md');
    has('test-failures/agents/openai.yaml');
    has('test-failures/scripts/run_tests.py');
    has('test-failures/scripts/watch.py');
  });

  it('points agent rules and implementation skills at the watcher for development feedback', () => {
    const watcher = 'test-failures/scripts/watch.py';
    for (const name of ['spec-implement', 'pm-sprint-implement', 'factory-implementer', 'factory-test-engineer']) {
      assert.ok(skill(name).includes(watcher), `${name} mentions the watcher`);
      assert.ok(skill(name).includes('test-failures/scripts/run_tests.py'), `${name} keeps the gate runner`);
    }
    for (const doc of ['AGENTS.md', 'WORKFLOW.md']) {
      const text = readFile(dir, doc);
      assert.ok(text.includes(watcher), `${doc} mentions the watcher`);
      assert.match(text, /gates?/i, `${doc} keeps the full run at gates`);
    }
    assert.match(skill('test-failures'), /## Watch Mode/);
  });

  it('routes agent test runs through the failed-tests-only runner', () => {
    const runner = 'test-failures/scripts/run_tests.py';
    for (const name of ['code-cleanup', 'code-review-remediation', 'pull-request', 'spec-implement', 'pm-sprint-implement']) {
      assert.ok(skill(name).includes(runner), `${name} uses the runner`);
    }
    for (const doc of ['AGENTS.md', 'WORKFLOW.md']) {
      const text = readFile(dir, doc);
      assert.ok(text.includes(runner), `${doc} states the rule`);
      assert.match(text, /only the failures|only what failed|read only the failures/i, `${doc} says to read only failures`);
    }
  });

  it('installed scripts run from the workspace with python3', { skip: !hasPython }, () => {
    const run = (rel, ...args) => JSON.parse(execFileSync('python3', [`${dir}/.agents/skills/${rel}`, ...args], { cwd: dir, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 }));
    assert.equal(run('spec-planner/scripts/specs.py', 'next-phase').next, '001');
    const phase = run('spec-planner/scripts/specs.py', 'new-phase', '--repo', 'demo', '--title', 'Demo', '--branch', 'feat/demo', '--target', 'trunk');
    assert.equal(phase.phase, 'p-001-demo');
    const task = run('spec-planner/scripts/specs.py', 'new-task', 'p-001', '--title', 'Do it', '--type', 'Enhancement', '--paths', 'a.js');
    assert.deepEqual([task.task, task.delivery], ['t-002', 't-003']);
    assert.deepEqual(run('spec-planner/scripts/specs.py', 'waves', 'p-001').waves, [['t-001'], ['t-002'], ['t-003']]);
    assert.match(readFile(dir, 'specs/p-001-demo/t-001.md'), /^# t-001: Fresh Start: /);
    const deliveryText = readFile(dir, 'specs/p-001-demo/t-003.md');
    assert.match(deliveryText, /\/cleanup-tests`? on the tests added or changed in this phase \(`git diff trunk`\)/, 'delivery task renders /cleanup-tests with the merge target');
    assert.ok(deliveryText.indexOf('/code-cleanup --diff trunk') < deliveryText.indexOf('/cleanup-tests'), '/cleanup-tests runs after /code-cleanup');
    assert.ok(!deliveryText.includes('{{target}}'), 'no unrendered target placeholder');
    let lint;
    try {
      lint = run('spec-planner/scripts/specs.py', 'lint', 'p-001');
    } catch (error) {
      lint = JSON.parse(error.stdout);
    }
    assert.deepEqual(lint.problems.filter((problem) => ['t-001.md', 't-003.md'].includes(problem.file)), [], 'rendered fresh start and delivery tasks have no lint problems');
    assert.equal(run('workspace-cleanup/scripts/scan_workspace.py').root.length > 0, true);
    assert.ok(Array.isArray(run('symlink/scripts/symlink.py', '--siblings').siblings));
    assert.equal(run('pm-new-sprint/scripts/sprints.py', 'next-sprint').next, '001');
    const catalog = run('pm-new-sprint/scripts/sprints.py', 'commands');
    assert.ok(Array.isArray(catalog.commands) && catalog.commands.length >= 9);
  });

  it('idea chains feasibility and spec-planner with unattended defaults and machine-readable output', () => {
    const ideaText = skill('idea');
    for (const token of [
      '/feasibility',
      '/spec-planner',
      'idea.py gate',
      '--auto',
      'idea_result',
      'idea.py mode',
      'factory.py ensure-idea',
      'factory-map',
      'select-direction',
    ]) {
      assert.ok(ideaText.includes(token), `idea SKILL.md includes ${token}`);
    }
    const orchText = skill('factory-orchestrator');
    assert.ok(orchText.includes('/idea'), 'factory-orchestrator SKILL.md references /idea');
    assert.ok(orchText.includes('ensure-idea'), 'factory-orchestrator SKILL.md references ensure-idea');
    const plannerText = skill('spec-planner');
    assert.ok(plannerText.includes('Unattended Mode'));
    assert.ok(plannerText.includes('Always ask the user to choose the working branch'));
    const feasText = skill('feasibility');
    assert.ok(feasText.includes('<!-- feasibility:'));
    assert.match(feasText, /Read-Only/);
    assert.ok(readFile(dir, '.agents/skills/feasibility/assets/report.md').includes('<!-- feasibility:'));
  });

  it('installs factory-orchestrator with valid front matter, provider sync, and AGENTS.md rule', () => {
    has('factory-orchestrator/SKILL.md');
    has('factory-orchestrator/agents/openai.yaml');
    has('factory-orchestrator/scripts/factory.py');
    assert.ok(fileExists(dir, '.claude/skills/factory-orchestrator/SKILL.md'), 'installed for claude provider');

    const text = skill('factory-orchestrator');
    assert.match(text, /^---\nname: factory-orchestrator\n/);
    assert.ok(text.split('---')[1].includes('TANDEM_ROLE=orchestrator'));
    assert.ok(text.includes('scripts/factory.py'));
    assert.ok(text.includes('target-recommend'));
    assert.ok(text.includes('target_choices'));
    assert.ok(text.includes('codebase-map.md'));
    assert.ok(text.includes('one idea per repo'));
    assert.match(text, /Never run `tandem factory idea ready` or `revoke-ready`/);
    assert.match(text, /Never run `tandem factory run target`/);

    const agentsMd = readFile(dir, 'AGENTS.md');
    assert.ok(agentsMd.includes('### 10. Factory Mode'));
    assert.ok(agentsMd.includes('TANDEM_ROLE'));
    assert.ok(agentsMd.includes('factory-orchestrator'));
  });

  it('marks the Factory skills and the --factory path deprecated without changing their rules', () => {
    const factorySkills = [
      'factory-orchestrator', 'factory-planner', 'factory-implementer',
      'factory-reviewer', 'factory-test-engineer', 'factory-demo-maker',
    ];
    for (const name of factorySkills) {
      const text = skill(name);
      const front = text.split('\n---\n')[0];
      assert.match(front, /\ndescription: "Deprecated \(Factory Mode\): /, name);
      const body = text.split('\n---\n').slice(1).join('\n---\n');
      assert.match(body, /Deprecated: the Foundry \(`\.\/run\.sh foundry`\) replaces Factory Mode/, name);
      assert.match(body, /Factory sessions keep following this skill/, name);
      const yaml = readFile(dir, `.agents/skills/${name}/agents/openai.yaml`);
      assert.match(yaml, /short_description: "Deprecated \(Factory Mode\): /, name);
    }
    assert.ok(skill('factory-orchestrator').split('---')[1].includes('TANDEM_ROLE=orchestrator'));

    const idea = skill('idea');
    assert.match(idea, /- `--factory`: \(deprecated\)/);

    const agentsMd = readFile(dir, 'AGENTS.md');
    const section = agentsMd.split('### 10. Factory Mode')[1].split('\n## ')[0];
    assert.ok(section.includes(
      'When `TANDEM_ROLE` is `orchestrator`, load the `factory-orchestrator` skill before answering and follow its hard rules. Non-orchestrator sessions must not load `factory-orchestrator`.'
    ));
    assert.match(section, /Factory Mode is deprecated: the Foundry \(`\.\/run\.sh foundry`\) replaces it/);
  });

  it('installs the 6 marketing and design skills with openai.yaml and assets', () => {
    for (const [name, asset] of [
      ['ui-ux-pro-max', 'assets/design-system-brief.md'],
      ['marketing-plan', 'assets/marketing-plan.md'],
      ['pricing', 'assets/pricing-strategy.md'],
      ['sales-enablement', 'assets/sales-enablement.md'],
      ['social', 'assets/social-campaign.md'],
      ['offers', 'assets/offer-design.md'],
    ]) {
      has(`${name}/SKILL.md`);
      has(`${name}/agents/openai.yaml`);
      has(`${name}/${asset}`);
      assert.ok(fileExists(dir, `.claude/skills/${name}/SKILL.md`), `${name} claude`);
    }
  });

  it('installs factory-planner with valid front matter, provider sync, and specs.py reuse', () => {
    has('factory-planner/SKILL.md');
    has('factory-planner/agents/openai.yaml');
    assert.ok(fileExists(dir, '.claude/skills/factory-planner/SKILL.md'), 'installed for claude provider');

    const text = skill('factory-planner');
    assert.match(text, /^---\nname: factory-planner\n/);
    assert.ok(text.includes('spec-planner/scripts/specs.py'), 'reuses specs.py');
    assert.ok(text.includes('--root "$TANDEM_FACTORY_RUN_DIR/artifacts"'), 'points specs.py at artifact dir');
    assert.ok(text.includes('slices.json'), 'documents slices.json');
    assert.ok(text.includes('result.json'), 'documents result.json');
  });

  it('installs foundry-planner: unattended, specs-only, with the tasks.json manifest', () => {
    has('foundry-planner/SKILL.md');
    has('foundry-planner/agents/openai.yaml');
    assert.ok(fileExists(dir, '.claude/skills/foundry-planner/SKILL.md'), 'installed for claude provider');

    const text = skill('foundry-planner');
    assert.match(text, /^---\nname: foundry-planner\n/);
    assert.ok(!text.split('\n---\n')[0].includes('Deprecated'), 'the Foundry skill is not deprecated');
    assert.match(text, /Nobody can answer you/);
    assert.match(text, /Write only under `specs\/` and `sprints\/`/);
    assert.ok(text.includes('Unattended Mode'), 'plans unattended');
    assert.ok(text.includes('tasks.json'), 'documents the manifest');
    for (const field of ['"code"', '"title"', '"owned_paths"', '"depends_on"', '"verify_cmd"']) {
      assert.ok(text.includes(field), field);
    }
    assert.ok(text.includes('specs.py lint'), 'lints the phase');
    assert.ok(text.includes('Open Questions'), 'asks through Open Questions');
  });

  for (const name of ['factory-test-engineer', 'factory-implementer']) {
    it(`installs ${name} with valid front matter, provider sync, and spec-implement reuse`, () => {
      has(`${name}/SKILL.md`);
      has(`${name}/agents/openai.yaml`);
      assert.ok(fileExists(dir, `.claude/skills/${name}/SKILL.md`), `${name} installed for claude provider`);

      const text = skill(name);
      assert.match(text, new RegExp(`^---\\nname: ${name}\\n`));
      assert.ok(text.includes('slices.json'), `${name} reads slices.json`);
      assert.ok(text.includes('result.json'), `${name} writes result.json`);
      assert.ok(text.includes('hypothesis'), `${name} requires hypothesis on retry`);
      assert.match(text, /do not commit|never commit/i, `${name} forbids committing`);
      assert.ok(text.includes('spec-implement'), `${name} reuses spec-implement rules by reference`);
    });
  }

  it('installs factory-reviewer with valid front matter, provider sync, read-only mandate, and code-review reuse', () => {
    has('factory-reviewer/SKILL.md');
    has('factory-reviewer/agents/openai.yaml');
    assert.ok(fileExists(dir, '.claude/skills/factory-reviewer/SKILL.md'), 'installed for claude provider');

    const text = skill('factory-reviewer');
    assert.match(text, /^---\nname: factory-reviewer\n/);
    assert.ok(text.includes('repo_read'), 'mentions repo_read');
    assert.ok(text.includes('diff_review'), 'mentions diff_review');
    assert.ok(text.includes('code-review'), 'reuses code-review checklist');
    assert.ok(text.includes('findings.json'), 'writes findings.json');
    assert.ok(text.includes('result.json'), 'writes result.json');
    assert.match(text, /Read-Only/i, 'enforces read-only mandate');
  });

  it('installs factory-demo-maker with valid front matter, provider sync, and local-only screenshot contract', () => {
    has('factory-demo-maker/SKILL.md');
    has('factory-demo-maker/agents/openai.yaml');
    assert.ok(fileExists(dir, '.claude/skills/factory-demo-maker/SKILL.md'), 'installed for claude provider');

    const text = skill('factory-demo-maker');
    assert.match(text, /^---\nname: factory-demo-maker\n/);
    assert.ok(text.includes('demo.json'), 'writes demo.json');
    assert.ok(text.includes('result.json'), 'writes result.json');
    assert.match(text, /never uploaded/i, 'enforces local-only screenshots');
  });

  it('keeps spec-* and pm-* skills on the workspace store without direct specs/sprints git commits', () => {
    const names = [
      'spec-planner', 'spec-implement', 'spec-explain', 'spec-compile',
      'pm-backlogs', 'pm-commands', 'pm-new-sprint', 'pm-sprint-cleanup',
      'pm-sprint-close', 'pm-sprint-explain', 'pm-sprint-implement',
      'pm-sprint-list', 'pm-sprint-lock', 'pm-sprint-status', 'pm-sprint-unlock',
    ];
    for (const name of names) {
      const text = skill(name);
      assert.ok(text.includes('## Store Access'), `${name} has ## Store Access`);
      assert.ok(!/stay git-managed/i.test(text), `${name} must not require committing specs to git`);
      assert.ok(!/git add .*specs\//i.test(text), `${name} must not tell agents to git add specs/`);
      assert.ok(!/git add .*sprints\//i.test(text), `${name} must not tell agents to git add sprints/`);
    }
  });
});
