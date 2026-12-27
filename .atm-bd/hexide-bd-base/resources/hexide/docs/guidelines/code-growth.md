# Restricting code growth

Status: Proposed. Drafted 2 Dec 2026 by arch-ai, from the owner's rulings on sc-agent crate size of 1 and 2 Dec 2026. Not yet approved.

A size budget only works if the count is honest, every crate has one, and nothing merges past it unnoticed. sc-agent's phase-n reached 2 to 6 times its per-crate budgets in four days because the check only warned, the counter counted test files as production, and code moved between crates without its budget.

## 1. Every crate has a budget, and the gate fails past it

- Each repository's `sc-lint.toml` holds one production-line budget per crate. That table is the only place a budget lives.
- CI fails when a crate is over its budget or has none. There is no warning mode and no override flag.
- Only the owner raises a budget. `sc-lint.toml` is in CODEOWNERS with the owner as required reviewer, so a budget change cannot merge without the owner.
- Over budget without the owner's approval does not merge.
- Every wave close reports the table: crate, production lines, budget.

## 2. What is counted

Production lines are counted by `sc-lint lint line-counts`. Two things are excluded, and nothing else:

- **Test code.** Inline `#[cfg(test)]` blocks. A test module in its own file starts with `#![cfg(test)]` (the counter does not yet follow `#[cfg(test)] mod x;` declarations: sc-lint #993).
- **Data-only constants files.** A `constants.rs` holding only `const`, `static` and `use` items, listed by path in `[line_counts.exclusions]` with its reason. A constants file that gains a `fn`, `impl`, `struct`, `enum` or `trait` loses its exclusion.

No other path is excluded. Exclusions live only in `sc-lint.toml`, never in a gate script.

## 3. No games with formatting

- Rust: `cargo fmt --check --all` runs in CI.
- Python: `ruff format --check` runs in CI in every repository that ships Python.
- Blank and comment lines are never counted, so moving code into comments or long lines buys nothing; compressing code to fit a budget is a review finding.

## 4. Check the counter

A count nobody has checked is not evidence. When a budget is first set, and whenever a crate's count jumps, compare the counter's per-crate total with an independent count of the same commit. A test file counted as production is a counter defect: fix or file it, don't widen the budget.

## 5. The budget follows the code

- Moving code between crates moves its budget in the same commit: the source crate's budget goes down and the destination's goes up by the lines moved, and the owner approves both numbers.
- Deleting a crate does not delete its budget silently. The budget either moves with the code or is retired, and the owner approves which.

## 6. Every feature is accounted for

For each crate over or near its budget, keep a table with one row per feature:

| Feature | Lines | Source |
|---|---|---|
| what it does, in a few words | measured at a named commit | the owner's ruling with date, or the agent or team that added it |

A feature whose source is not an owner's ruling is unapproved until the owner says otherwise. Agents never extend an owner's approval to cover something it did not say, and never present their own ruling as the owner's.

## 7. Where code belongs

- **Surfaces are thin.** A CLI parses arguments and prints. A binding converts values and calls the library. Neither wires the runtime itself or holds logic.
- **One binding crate per product wheel.** The PyO3 code lives in the wheel's binding crate. CLI and library crates hold no PyO3.
- **One composition root.** The runtime is wired in one place, and every surface calls it.
- **Configuration crates are small.** They load and validate settings through sc-config. Key lookup, resolution, planning and diagnostics are not configuration; shared business logic belongs in sc-runtime.
- **Types crates hold types and port traits.** Retry engines, assembly, validation and adapter decoding are logic and live in the crate that owns that behaviour.
- **Data over code.** Tables (error ids, seed rows) are data files or data-only constants, not code.

## 8. Before adding code

Ask the first check: does this code need to exist? A dependency that already does the job, a lower layer that already offers it, or a requirement nobody stated each answer no.
