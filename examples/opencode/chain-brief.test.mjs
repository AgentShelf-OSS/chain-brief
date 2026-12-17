// Run with node --test examples/opencode/chain-brief.test.mjs on Linux or macOS.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as wait } from "node:timers/promises";

// Exercise a real child and pipes without depending on an installed CLI or Git history.
async function fixture(t, body = "") {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "cb-hook-")));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, ".local", "bin", "chain-brief");
  mkdirSync(join(root, ".local", "bin"), { recursive: true });
  const repo = join(root, "repo");
  mkdirSync(repo);
  for (const file of ["a.ts", "b.ts", "c.ts", "d.ts"]) writeFileSync(join(repo, file), "// fixture");
  const log = join(repo, "calls");
  const calls = () => existsSync(log) ? readFileSync(log, "utf8").trim().split("\n") : [];
  writeFileSync(bin, `#!/bin/sh
read_input=$(cat)
case "$read_input" in
  *PreToolUse*) stage=brief ;;
  *PostToolUse*) stage=cost ;;
  *) exit 1 ;;
esac
echo "$stage" >> calls
${body}
echo '{"hookSpecificOutput":{"additionalContext":"'"$stage"'"}}'
`, {mode: 0o700});
  const old = process.env.HOME;
  let plugin;
  try {
    process.env.HOME = root;
    plugin = (await import("./chain-brief.mjs?" + encodeURIComponent(root))).default;
  } finally {
    if (old === undefined) delete process.env.HOME;
    else process.env.HOME = old;
  }
  let callback;
  await plugin.setup({
    location: { directory: repo, project: { directory: repo } },
    tool: { hook(name, fn) { assert.equal(name, "execute.after"); callback = fn; } },
  });
  const fire = async (tool = "read", path = "a.ts", sessionID = "one", changes = {}) => {
    const event = {
      tool, input: { path }, status: "completed", sessionID,
      result: { content: [{type: "text", text: "original"}], output: 123 }, ...changes,
    };
    await callback(event);
    assert.equal(event.result.content[0].text, "original");
    assert.equal(event.result.output, 123);
    return event.result.content[1]?.text ?? "";
  };
  return { fire, calls, repo, bin };
}

test("first read supplies context once per session, subsequent edits keep cost advice", async t => {
  const { fire, calls } = await fixture(t);
  assert.equal(await fire(), "brief");
  assert.equal(await fire(), "");
  assert.equal(await fire("read", "a.ts", "two"), "brief");
  assert.equal(await fire("edit"), "cost");
  assert.deepEqual(calls(), ["brief", "brief", "cost"]);
  assert.equal(await fire("write", "b.ts"), "brief\n\ncost");
});

test("ignore unsuccessful, missing, out-of-scope and symlink paths", async t => {
  const { fire, calls, repo } = await fixture(t);
  writeFileSync(join(repo, "..", "other.ts"), "");
  symlinkSync(join(repo, "..", "other.ts"), join(repo, "link.ts"));
  for (const path of ["missing.ts", "link.ts", "../other.ts", "notes.md", ".git/file.ts"]) {
    assert.equal(await fire("read", path), "");
  }
  assert.equal(await fire("read", "a.ts", "one", {status:"error"}), "");
  assert.equal(await fire("shell"), "");
  assert.deepEqual(calls(), []);
});

test("deduplicate a burst and bound other work without queueing", async t => {
  const { fire, calls } = await fixture(t, "sleep 0.02");
  const replies = await Promise.all(Array.from({length: 15}, (_, i) => fire("read", i % 2 ? "a.ts" : "b.ts")));
  assert.equal(calls().length, 1);
  assert.equal(replies.filter(Boolean).length, 1);
});

test("a stuck worker and its descendants are cancelled, with no immediate retry storm", async t => {
  const { fire, calls, repo } = await fixture(t, "(sleep 0.25; touch escaped) & wait");
  const start = performance.now();
  const reply = await fire();
  const elapsed = performance.now() - start;
  const repeated = await fire();
  await wait(280);
  assert.ok(elapsed < 100, "callback took " + elapsed + " ms");
  assert.match(reply, /Chain Brief reached its time limit\..*brief.*a\.ts/);
  assert.equal(repeated, "");
  assert.deepEqual(calls(), ["brief"]);
  assert.ok(!existsSync(join(repo, "escaped")), "descendant outlived deadline");
});

test("one deadline covers all files in a patch and preserves timely notes", async t => {
  const { fire, calls } = await fixture(t, 'if [ "$stage" = cost ]; then sleep 0.18; fi');
  const files = ["a.ts", "b.ts", "c.ts"].map(file => ({file}));
  const start = performance.now();
  const reply = await fire("apply_patch", null, "patch", {
    result: { content: [{type:"text",text:"original"}], output: 123, metadata: {files} },
  });
  assert.ok(performance.now() - start < 100);
  assert.match(reply, /^brief\n\nChain Brief reached its time limit\..*cost/);
  assert.deepEqual(calls(), ["brief", "cost"]);
});

test("a concurrent edit invalidates in-flight advice", async t => {
  const { fire, calls, repo } = await fixture(t, "sleep 0.035");
  const reading = fire();
  for (let i = 0; !calls().length && i < 40; i++) await wait(1);
  assert.equal(calls().length, 1);
  writeFileSync(join(repo, "a.ts"), "export const updated = true;");
  const edit = fire("edit", "a.ts", "other");
  assert.equal(await reading, "");
  await edit;
});

test("a changed file can supply a new brief in the same session", async t => {
  const { fire, repo } = await fixture(t);
  assert.equal(await fire(), "brief");
  writeFileSync(join(repo, "a.ts"), "export const updated = true;");
  assert.equal(await fire("edit"), "cost");
  assert.equal(await fire(), "brief");
});

test("a missing executable or malformed reply leaves the event intact", async t => {
  const { fire, bin } = await fixture(t, 'echo "invalid"; exit 0');
  assert.equal(await fire(), "");
  rmSync(bin);
  assert.equal(await fire("read", "b.ts"), "");
});

test("a successful quiet worker leaves the event intact", async t => {
  const {fire, calls} = await fixture(t, "exit 0");
  assert.equal(await fire(), "");
  assert.equal(await fire(), "");
  assert.equal(await fire("edit"), "");
  assert.deepEqual(calls(), ["brief", "cost"]);
});

test("a second edit discards previously collected patch advice while cost is pending", async t => {
  const { fire, calls } = await fixture(t, 'if [ "$stage" = cost ]; then sleep 0.18; fi');
  const first = fire("edit");
  for (let i = 0; calls().length < 2 && i < 40; i++) await wait(1);
  assert.equal(calls().length, 2);
  await fire("edit", "a.ts", "other");
  assert.equal(await first, "");
});

test("a write outside OpenCode during a read invalidates the in-flight result", async t => {
  const { fire, calls } = await fixture(t, 'if [ ! -e changed ]; then echo "// update" >> a.ts; touch changed; fi');
  assert.equal(await fire(), "");
  assert.equal(await fire(), "brief");
  assert.deepEqual(calls(), ["brief", "brief"]);
});

test("after a slow full query, file evidence lasts 30s and never masks a full retry", async t => {
  const { fire, calls } = await fixture(t, `
case "$read_input" in
  *'"chain_brief_file_only":true'*)
    echo '{"hookSpecificOutput":{"additionalContext":"Chain Brief file only '"$stage"'"}}'
    exit 0 ;;
esac
if [ ! -e primed ]; then touch primed; sleep 0.18; fi`);
  let now = 1000;
  t.mock.method(performance, "now", () => now);
  assert.match(await fire(), /Chain Brief reached its time limit/);
  assert.equal(await fire(), "");
  assert.equal(await fire("read", "b.ts"), "Chain Brief file only brief");
  assert.equal(await fire("edit", "b.ts"), "Chain Brief file only cost");
  assert.equal(await fire("read", "b.ts"), "");
  now += 30001;
  assert.equal(await fire("read", "b.ts"), "brief");
  assert.deepEqual(calls(), ["brief", "brief", "cost", "brief"]);
});
