---
name: kb-forget
description: Delete an erroneous or obsolete knowledgebase note or section from the workspace store via /kb-forget.
---

# KB Forget

Remove erroneous or obsolete knowledge from the shared workspace store (`tandem mcp` / `tandem kb`). Deletions keep immutable revision history for recovery while purging search chunks so forgotten knowledge never reappears in `kb_search` or `/kb-ask`.

## Workflow

1. **Locate**: Search with `kb_search` (or `kb_list`) and read the exact target note with `kb_read` to inspect its current `revision` and sections.
2. **Scope the removal**:
   - **Section removal** (preferred when only part of a note is wrong): identify the exact Markdown heading to drop.
   - **Whole-note deletion**: confirm with the user before deleting an entire note unless the user explicitly named that exact note for deletion.
3. **Delete with concurrency check**:
   - Call `kb_delete` with `id`, `base_revision` from `kb_read`, optional `section` (for section-level removal), and `reason`.
   - On a conflict error, re-read with `kb_read` and retry only after verifying the target text still matches.
4. **Verify**: Run `kb_search` for a distinctive term from the removed text and confirm it no longer returns hits.

## Mandates
- **Search and read first**: never delete blindly without reading the note and its `base_revision`.
- **Confirm whole-note deletion**: ask before removing an entire note when the target is ambiguous.
- **No direct file deletion**: in store mode, always use `kb_delete` or `tandem kb delete`.

## Store Access
- **MCP**: `kb_list`, `kb_search`, `kb_read`, `kb_delete`
- **CLI**: `tandem kb list | search | show | delete --confirm`
