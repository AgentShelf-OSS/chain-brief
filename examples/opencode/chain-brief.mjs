// OpenCode v2 server plugin. Optional local analysis must never block a tool.
import { spawn } from "node:child_process";
import { realpath, stat } from "node:fs/promises";
import { homedir } from "node:os";
import { join, relative, resolve, sep, isAbsolute } from "node:path";

const binary = join(homedir(), ".local", "bin", "chain-brief");
const source = /\.(?:[jt]sx?|[cm]js|rs|py|cs|java|lua|cpp|cc|cxx|c|h|hpp|hh|hxx|ipp|inl)$/;
const edits = new Set(["edit", "write", "apply_patch"]);
const budgetMs = 75;
const posix = process.platform !== "win32";
let active; // One automatic job per plugin process, with no waiting queue.

async function localSource(root, cwd, name) {
  if (typeof name !== "string" || /[\0\r\n]/.test(name) || !source.test(name)) return;
  const file = resolve(cwd, name);
  const path = relative(root, file);
  if (!path || isAbsolute(path) || path.startsWith(".." + sep) || path.split(sep).includes(".git")) return;
  if (await realpath(file) !== file) return;
  const info = await stat(file, { bigint: true });
  if (info.isFile()) return { file, path, stamp: [info.dev, info.ino, info.size, info.ctimeNs, info.mtimeNs].join("/") };
}

function stop(child) {
  // The Rust CLI can have Git subprocesses. On POSIX each invocation owns a group.
  if (!child?.pid) return;
  try {
    if (posix) process.kill(-child.pid, "SIGKILL");
    else child.kill();
  } catch { /* Already exited. */ }
}

function invoke(job, cwd, session, file, event) {
  // Reuse the single-file hook JSON protocol. Only paths are sent.
  return new Promise((done) => {
    const child = spawn(binary, ["hook", "--harness", "claude-code"], {
      cwd, detached: posix, stdio: ["pipe", "pipe", "ignore"],
    });
    job.child = child;
    let output = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", chunk => {
      if (output.length > 32768) return;
      output += chunk;
      if (output.length > 32768) stop(child);
    });
    child.on("error", () => done());
    child.on("close", code => {
      job.child = undefined;
      if (code !== 0 || output.length > 32768 || job.stopped) return done();
      if (!output.trim()) return done("");
      try {
        const value = JSON.parse(output).hookSpecificOutput.additionalContext;
        done(typeof value === "string" ? value.slice(0, 3400) : undefined);
      } catch { done(); }
    });
    child.stdin.on("error", () => {});
    child.stdin.end(JSON.stringify({
      hook_event_name: event,
      chain_brief_file_only: job.fileOnly || undefined,
      // The plugin tracks reads by file revision. Rust's session cache keys only
      // on path, so use it solely for suppressing repeated cost warnings.
      session_id: event === "PostToolUse" ? "oc-" + session : undefined,
      cwd, tool_input: { file_path: file },
    }));
  });
}

function targets(event) {
  if (event.tool !== "apply_patch") return [event.input?.path ?? event.input?.filePath];
  const paths = new Set();
  for (const {file, status} of event.result.metadata?.files ?? []) {
    if (status !== "deleted" && typeof file === "string" && source.test(file)) paths.add(file);
    if (paths.size === 3) break;
  }
  return paths;
}

export default {
  id: "chain-brief",
  async setup(ctx) {
    const cwd = ctx.location.directory;
    const root = ctx.location.project?.directory || cwd;
    const seen = new Map();
    let fileOnlyUntil = 0;
    function remember(key, stamp, until = Infinity) {
      if (seen.size >= 512) seen.delete(seen.keys().next().value);
      seen.set(key, { stamp, until });
    }

    await ctx.tool.hook("execute.after", async (event) => {
      const { tool, sessionID, status, result } = event;
      if (status !== "completed" || !sessionID || !Array.isArray(result?.content)) return;
      const editing = edits.has(tool);
      if (tool !== "read" && !editing) return;
      if (active) {
        if (editing && active.root === root) active.cancel();
        return;
      }

      const notes = [];
      const job = { root, stopped: false, fileOnly: performance.now() < fileOnlyUntil };
      let timer;
      const deadline = new Promise(done => {
        job.cancel = (expired = false) => {
          if (!expired) notes.length = 0;
          job.stopped = true;
          stop(job.child);
          done();
        };
        timer = setTimeout(() => {
          if (job.current) {
            const { path, key, stamp } = job.current;
            // A slow fallback must never extend the window for another 30 s.
            const now = performance.now();
            if (!job.fileOnly) fileOnlyUntil = now + 30_000;
            if (!editing) remember(key, stamp, Math.min(now + 5000, fileOnlyUntil));
            const hint = editing ? "cost for the change" : "brief for " + JSON.stringify(path.slice(0, 200));
            notes.push("Chain Brief reached its time limit. Request " + hint + " explicitly.");
          }
          job.cancel(true);
        }, budgetMs);
      });

      async function analyze(stage) {
        const {file, stamp} = job.current;
        const reply = await invoke(job, cwd, sessionID, file, stage);
        // An external editor may have changed the file without firing a hook.
        if (job.stopped || reply === undefined) return;
        const current = await localSource(root, cwd, file).catch(() => undefined);
        if (current?.stamp !== stamp && !job.stopped) job.cancel();
        return reply;
      }

      async function collect() {
        // Keep scans serial even on a patch. All three files share one timer.
        for (const name of targets(event)) {
          const item = await localSource(root, cwd, name).catch(() => undefined);
          if (job.stopped) return;
          if (!item) continue;
          const { file, stamp } = item;
          const key = sessionID + "\0" + file;
          const prior = seen.get(key);
          job.current = { ...item, key };
          if (!prior || (!editing && (prior.stamp !== stamp || prior.until < performance.now()))) {
            const brief = await analyze("PreToolUse");
            if (job.stopped) return;
            if (brief !== undefined) remember(key, stamp, job.fileOnly ? fileOnlyUntil : Infinity);
            if (brief) notes.push(brief.replace("By the graph's reading a change here is untested.",
              "Check for inline or integration tests outside the import graph."));
          }
          if (editing) {
            const cost = await analyze("PostToolUse");
            if (job.stopped) return;
            if (cost) notes.push(cost.replace(/^chain-brief: this edit made [^\n]*/,
              "chain-brief cost compared with HEAD (includes prior uncommitted changes)"));
          }
          job.current = undefined;
        }
      }

      active = job;
      try {
        await Promise.race([collect(), deadline]);
        if (notes.length) {
          const text = notes.join("\n\n").slice(0, 6000);
          event.result = { ...result, content: [...result.content, { type: "text", text }] };
        }
      } catch { job.cancel(); }
      finally {
        clearTimeout(timer);
        active = undefined;
      }
    });
  },
};
