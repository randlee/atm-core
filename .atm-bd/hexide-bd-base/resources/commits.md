# Commits on a shared worktree

## Rules (owner, 29 Nov 2026)

1. Commit every dev contribution with its bead id to identify its work in history.
2. The wave architect owns the final commit; end with a clean, building worktree.
3. The architect decides each module leftover: commit, discard, or assign a fix agent.

## Why it is hard

One worktree shares one index and lock. Concurrent commits can hit the lock; plain commits include others' staged files.

## Builds

Concurrent builds contend for the build directory. Coordinate builds/tests one at a time in the wave worktree, or give each agent a separate build directory at greater CPU/disk cost.
