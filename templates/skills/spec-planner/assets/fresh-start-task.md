# {{task_id}}: Fresh Start: Clean, Rebuild, Test

## Description
Delete the build output, dependencies and own Docker objects of every repository in this phase, then install, build and test from scratch. No other task of this phase starts before this one is Done, so development begins on a build that is known to work.

## Branches
- **Working Branch**: {{branch}}
- **Merge Target**: {{target}}

## Objectives
- [ ] In the checkout this phase will be developed in, on the working branch, list what will be deleted: `python3 .agents/skills/spec-planner/scripts/fresh_start.py --root <checkout> scan`.
- [ ] Clean, rebuild and test it, and record the result below: `python3 .agents/skills/spec-planner/scripts/fresh_start.py --root <checkout> run --record <this file>`.
- [ ] Do the same for every other repository in Repository Scope that this phase changes.
- [ ] If anything fails, mark this task `Blocked`, report the failure to the user, and start no other task.

## Fresh Start Result
- Not run yet

## Testing
- [ ] Every project installs, builds and passes its tests from the clean checkout

## Security
- [ ] Only the paths and Docker objects listed by `scan` were removed

## Status
- [ ] Pending
