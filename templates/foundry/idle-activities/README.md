# Idle activities

Each `.toml` file here is one thing a dwarf does when no work is assigned. They
cost no tokens: nothing in them is run, and no model reads or writes them.

- **Quarters** activities (`room = "quarters"`) play for dismissed dwarves.
- **Pub** activities (`room = "pub"`) play for idle dwarves.

To add one, copy any file, give it a new name and a new `id`, and save it in
`.factory/idle-activities/`. It is picked up while `tandem foundry` runs. Files
already there are never overwritten; delete one to get the shipped copy back at
the next start.

## Fields

| Field | Meaning |
|---|---|
| `id` | Unique, lowercase letters, digits and `-` |
| `name` | What the activity is called |
| `room` | `quarters` or `pub` |
| `icon` | One emoji |
| `weight` | 1 to 100: how often it is picked |
| `min_repeat`, `max_repeat` | 1 to 20: how many times the steps play |
| `participants` | 1, or 2 to take turns step by step |
| `steps` | 1 to 64 steps, played in order |

Each step has `duration_ticks` (1 to 600, 80 ms each), `frames` (1 to 16
sprites), and optionally `prop`, `bubble` and `mood_variants` (a bubble for
`proud`, `upbeat`, `weary`, `determined` or `relieved`).

## Tokens

In a bubble these are replaced with plain text. Anything else stays as written.

`{dwarf_name}` `{other_dwarf}` `{dwarf_role}` `{tech_role}` `{last_task}`
`{retry_count}` `{prs_merged}` `{mood}`

## Limits

A file over 64 KiB, a symlink, an unknown field or a value outside the ranges
above is skipped and reported in the chat. At most 128 activities are loaded.
