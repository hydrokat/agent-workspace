import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const __dirname = dirname(fileURLToPath(import.meta.url));

const USAGE = `
tandem (agent-workspace) — initialize and maintain an AI agent workspace

Usage:
  agent-workspace <command> [options]

Commands:
  init      Initialize the current directory as an agent workspace
  update    Update an existing workspace with latest skills, agents, and guidelines
  doctor    Verify workspace correctness
  web       Start, stop, or query the remote web interface (tandem-web)

Options:
  --yes                  Non-interactive; accept all defaults
  --providers <list>     Comma-separated providers: claude,antigravity,codex,opencode (default: claude)
  --name <name>          Project name
  --no-link              Skip sibling codebase linking
  --link-all             Link all sibling codebases without prompting
  --quiet                Suppress per-file output
  --verbose              Show all actions including unchanged files
  --json                 Emit machine-readable JSON output
  --dry-run              Show what would change without writing anything
  --git / --no-git       init: create (or skip creating) a local git repo without asking
  --commit / --no-commit update: commit (or skip committing) the files the update changed without asking
  --update-clis / --no-update-clis update: update (or skip updating) the installed AI CLIs (claude, agy, codex, opencode) without asking
  --migrate-store        update: migrate specs/, sprints/, and knowledgebase/ into tandem's shared store
  --bind <ip>            web: bind IP address (e.g. VPN or localhost)
  --port <port>          web: port (default: 3940)
  --list-ips             web: list available network IPs and sources
  --status               web: check if tandem-web daemon is running
  --stop                 web: stop tandem-web daemon
  --no-qr                web: do not print the connect QR code
  --no-install-deps      web: never install bun or other dependencies; print how to install them
  --version              Print version
  --help                 Print this help

Examples:
  npx hydrokat/agent-workspace init
  npx hydrokat/agent-workspace init --yes --providers claude,codex --name "my-project"
  npx hydrokat/agent-workspace update
  npx hydrokat/agent-workspace doctor
  npx hydrokat/agent-workspace web
  npx hydrokat/agent-workspace web --status
`.trim();

function parseArgs(argv) {
  const flags = {
    yes: false,
    providers: null,
    name: null,
    noLink: false,
    linkAll: false,
    quiet: false,
    verbose: false,
    json: false,
    dryRun: false,
    git: null,
    commit: null,
    version: false,
    help: false,
    bind: null,
    port: null,
    listIps: false,
    noQr: false,
    noInstallDeps: false,
    status: false,
    stop: false,
    migrateStore: false,
  };
  const positional = [];

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--yes' || arg === '-y') { flags.yes = true; }
    else if (arg === '--no-link') { flags.noLink = true; }
    else if (arg === '--link-all') { flags.linkAll = true; }
    else if (arg === '--quiet' || arg === '-q') { flags.quiet = true; }
    else if (arg === '--verbose' || arg === '-v') { flags.verbose = true; }
    else if (arg === '--json') { flags.json = true; }
    else if (arg === '--dry-run') { flags.dryRun = true; }
    else if (arg === '--git') { flags.git = true; }
    else if (arg === '--no-git') { flags.git = false; }
    else if (arg === '--commit') { flags.commit = true; }
    else if (arg === '--no-commit') { flags.commit = false; }
    else if (arg === '--update-clis') { flags.updateClis = true; }
    else if (arg === '--no-update-clis') { flags.updateClis = false; }
    else if (arg === '--version') { flags.version = true; }
    else if (arg === '--help' || arg === '-h') { flags.help = true; }
    else if (arg === '--list-ips') { flags.listIps = true; }
    else if (arg === '--status') { flags.status = true; }
    else if (arg === '--no-qr') { flags.noQr = true; }
    else if (arg === '--no-install-deps') { flags.noInstallDeps = true; }
    else if (arg === '--stop') { flags.stop = true; }
    else if (arg === '--migrate-store') { flags.migrateStore = true; }
    else if (arg === '--bind' && argv[i + 1]) { flags.bind = argv[++i]; }
    else if (arg.startsWith('--bind=')) { flags.bind = arg.slice(7); }
    else if (arg === '--port' && argv[i + 1]) { flags.port = argv[++i]; }
    else if (arg.startsWith('--port=')) { flags.port = arg.slice(7); }
    else if (arg === '--providers' && argv[i + 1]) { flags.providers = argv[++i].split(',').map(p => p.trim()); }
    else if (arg.startsWith('--providers=')) { flags.providers = arg.slice(12).split(',').map(p => p.trim()); }
    else if (arg === '--name' && argv[i + 1]) { flags.name = argv[++i]; }
    else if (arg.startsWith('--name=')) { flags.name = arg.slice(7); }
    else if (!arg.startsWith('--')) { positional.push(arg); }
  }

  return { flags, positional };
}

export async function main(argv) {
  const { flags, positional } = parseArgs(argv);

  if (flags.version) {
    const pkg = JSON.parse(readFileSync(join(__dirname, '..', 'package.json'), 'utf8'));
    console.log(pkg.version);
    return;
  }

  const command = positional[0];

  if (flags.help || !command) {
    console.log(USAGE);
    if (!command && !flags.help) process.exit(1);
    return;
  }

  const context = { flags, cwd: process.cwd() };

  switch (command) {
    case 'init': {
      const { run } = await import('./commands/init.js');
      await run(context);
      break;
    }
    case 'update': {
      const { run } = await import('./commands/update.js');
      await run(context);
      break;
    }
    case 'doctor': {
      const { run } = await import('./commands/doctor.js');
      const ok = await run(context);
      // process.exit() would drop report lines still queued on a pipe.
      if (!ok) process.exitCode = 1;
      break;
    }
    case 'web': {
      const { run } = await import('./commands/web.js');
      await run(context);
      break;
    }
    default:
      console.error(`Unknown command: ${command}\n`);
      console.log(USAGE);
      process.exit(1);
  }
}
