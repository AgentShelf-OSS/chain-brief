# Use Chain Brief when working on Chain Brief

Use the local binary or the Chain Brief MCP tools during development. OpenCode can supply the file brief on the first read. Skip duplicate queries when the tool result already includes it.

- Before editing, run `chain-brief brief` on the files in scope. Review callers, cycles and nearby tests. Check inline Rust tests and CLI fixtures in `tests/` even when no tests import a module.
- During refactors, run `chain-brief twins --functions` on the affected paths. Check whether similar implementations should change together.
- After editing, run `chain-brief cost --base HEAD --worktree` and inspect the flagged functions against the diff. This covers all uncommitted edits. Measure runtime separately for performance claims.
- Exercise changes to the analyzer with the binary built from the current checkout. Run `cargo test --locked` for Rust changes. Method queries using `--symbol Class.method` currently apply to TypeScript and JavaScript fixtures.

For example, from the repository root, check the hook and its CLI contract with the current source.

```sh
cargo run --quiet --locked -- brief src/hook.rs tests/cli.rs
cargo run --quiet --locked -- twins src/hook.rs --functions
cargo run --quiet --locked -- cost --base HEAD --worktree
cargo test --locked --test cli hook
```
