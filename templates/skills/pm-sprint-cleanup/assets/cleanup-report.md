# Sprint Cleanup Report

- **Range**: closed at least {{range}} ago
- **Result**: {{sprint_count}} sprints and {{spec_count}} specs deleted

## Deleted

| Sprint | Closed | Specs deleted with it |
|---|---|---|
{{deleted_rows}}

## Kept

| Sprint | Why it stays |
|---|---|
{{kept_rows}}

- **Closed too recently**: {{not_in_range}}
- **Not closed**: {{not_closed}}
- **Specs in no sprint, left alone**: {{unassigned}}

## Restore

- **Log**: `sprints/cleanup-log.md`
- **Bring one back**: `git checkout {{commit}} -- sprints/<name>` and `git checkout {{commit}} -- specs/<name>`
- **Not committed yet**: the deletion is in the working tree only
