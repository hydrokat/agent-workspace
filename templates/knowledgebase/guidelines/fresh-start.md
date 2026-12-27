# Fresh Start

Every development phase begins from a clean, freshly built checkout. This proves the project still builds from nothing before new work is added, and it is the first task of every phase planned with `/spec-planner`.

It is for local development only. CI already starts clean, and the script refuses to run there.

## Run It

```bash
python3 .agents/skills/spec-planner/scripts/fresh_start.py --root <checkout> scan
python3 .agents/skills/spec-planner/scripts/fresh_start.py --root <checkout> run --record specs/<phase>/t-001.md
```

`scan` only lists. `run` deletes what `scan` lists, installs from the lockfiles, builds, runs the full tests, and writes the result to the task. `<checkout>` is the top folder of the repository or worktree the phase will be developed in.

Run both from the agent workspace, not from inside the other repository: only folders of this project and its `codebase-symlinks/` are accepted.

## What Is Deleted

- Build output and dependencies that sit beside their manifest: `target`, `node_modules`, `vendor`, `.venv`, `dist`, `build`, `.next`, `coverage` and similar, plus Python caches.
- The containers, networks and locally built images of the checkout's own Docker Compose projects. They are rebuilt without cache.

A folder must also be ignored by git, hold no tracked file, and not be a symlink. Anything else is kept and reported.

## What Is Never Deleted

- Tracked files, `.env` files, `.agent-workspace` and anything the script does not recognize.
- Docker volumes and pulled images, and every other project's Docker objects.
- Other worktrees, and the download caches all your projects share (`~/.npm`, `~/.cargo/registry`, Composer). npm, pnpm, yarn, bun, Composer, uv, pip and Go download into an empty temporary cache instead. Cargo, Poetry, Gradle and Maven still read their shared cache.

Never use `docker system prune` or `git clean -X` as a substitute. The first deletes other projects' images, and the second deletes `.env` and tandem's database.

## When It Fails

The phase stops: mark the task `Blocked`, report the failure, and start no other task. Fix the build first, then run it again.

| Message | What to do |
|---|---|
| no lockfile | Commit the lockfile, or set the `install` step in `.fresh-start.json` |
| not ignored by git | Add the folder to `.gitignore` |
| symlink, holds a git checkout, holds .env | Look at the folder and move what matters, then delete it yourself |
| another session is working in this checkout | Pass `--session` with your own id if it is yours. Otherwise ask the user before `--allow-shared` |
| the Compose project name is also used by another folder | Remove that project's containers, rename one of the projects, or turn Docker off |

## Change The Steps

Commit a `.fresh-start.json` in the repository. Every key is optional, and commands are argument lists that never go through a shell:

```json
{
  "skip": ["demo"],
  "remove": ["generated"],
  "timeout_seconds": 3600,
  "docker": true,
  "projects": {
    "api": { "install": [["make", "deps"]], "build": [], "test": [["make", "test"]] }
  }
}
```

A step set here replaces the automatic one. Folders named `fixtures`, `testdata`, `templates` or `examples` are not built unless they are listed. Docker images carry only the Compose project name, so give each project its own name.
