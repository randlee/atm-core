---
metadata:
  name: repo-context
  description: Where a repository's Hexide context and exceptions live, and how they are applied.
---
Read the repository's `.sc/hexide/` before reading any code:
- `context.md` says what the repository is, its layers and crates, which other repositories consume it, and what exists deliberately for those consumers.
- `exception.yaml` lists the repository's stated exceptions. Each entry has `id`, `applies_to`, `rule`, `statement`, `reason` and `source`. An entry without `reason` or `source` is invalid; report it instead of applying it.

When an exception covers what you would otherwise report, cite its `id` and don't report the finding. Never suppress a finding without citing an exception.
