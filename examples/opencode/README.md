# Optional OpenCode adapter

`chain-brief.mjs` is a local example for the OpenCode v2 server plugin interface.
It registers `execute.after` and appends advice to successful `read`, `edit`,
`write` and `apply_patch` results. It expects a Chain Brief executable at
`~/.local/bin/chain-brief`. The example does not install itself.

## Keeping the editor responsive

- One event gets a **75 ms timer** for all work, including up to three source
  paths in a patch. The performance target is under 100 ms p95 of added wait.
  A busy event loop can delay a timer.
- If analysis times out, the adapter cancels the worker and supplies a short
  notice. On POSIX it cancels the whole process group, including Git. On
  Windows it cancels only the direct child. Ordinary empty output, missing
  executables and skipped work are quiet.
- After a full analysis times out, the next eligible requests in this workspace
  ask the CLI for **file-only evidence** for 30 seconds. The adapter sends
  `chain_brief_file_only: true` with the same time limit. This can still show
  code structure or edit cost. It cannot establish callers or tests. Older
  binaries may ignore the flag. Slow file-only requests never extend the window.
- One automatic job runs at a time in the plugin process. Concurrent events
  skip analysis instead of building a queue. An edit in the same workspace
  cancels pending advice. A file whose revision changes during analysis also
  loses its pending advice.
- Up to 512 session and file pairs are remembered in memory by file metadata.
  A repeat read of an unchanged revision is quiet. A timed-out read can retry
  after five seconds, and file-only evidence expires with the 30-second window.
  Restarting the plugin clears these entries. The CLI handles duplicate cost
  warnings separately.

For full results, request `brief` or `cost` through MCP or run the CLI directly.
For example, use `chain-brief brief src/hook.rs` or
`chain-brief cost --base HEAD --worktree`.

## Check the adapter

Run `node --test examples/opencode/chain-brief.test.mjs` from the project root
on Linux or macOS. The tests use Node's built-in test runner, a temporary
workspace and a synthetic CLI. Testing live OpenCode is a separate step.
