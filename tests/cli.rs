//! End-to-end contract: the built program against throwaway git repositories.
//!
//! Every fixture here is synthetic code written for this project.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use chain_brief::json::{self, Json};

const BODY_SENTINEL: &str = "SENTINEL_FILE_BODY_41c7";
const ENV_SENTINEL: &str = "CHAIN_BRIEF_SECRET_MARKER=do-not-leak";
const OUTSIDE_SENTINEL: &str = "OUTSIDE_SENTINEL_41c7";
const HOSTILE_HTML_NAME: &str = "bad\"</script>.ts";
const HOSTILE_LINE_NAME: &str = "odd,\"name\n.ts";

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A git repository in a fresh temporary folder, removed when dropped.
struct Fixture {
    home: PathBuf,
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

impl Fixture {
    fn new() -> Fixture {
        let home = std::env::temp_dir().join(format!("chain-brief-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&home);
        let root = home.join("repo");
        fs::create_dir_all(&root).unwrap();
        let fixture = Fixture { home: fs::canonicalize(&home).unwrap(), root: fs::canonicalize(&root).unwrap() };
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write(&self, path: &str, body: &str) {
        let full = self.root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, body).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn run_with(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_chain-brief"))
            .current_dir(&self.root)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Standard output of a run that must succeed.
    fn run(&self, args: &[&str]) -> String {
        let output = self.run_with(args, "");
        assert!(output.status.success(), "chain-brief {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    }

    fn edges(&self) -> Vec<(String, String)> {
        self.run(&["scan", "--edges"]).split_terminator('\n').filter_map(|line| line.split_once('\t')).map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }
}

fn has_edge(edges: &[(String, String)], importer: &str, imported: &str) -> bool {
    edges.iter().any(|(a, b)| a == importer && b == imported)
}

#[test]
fn script_comments_and_ambiguous_package_names_never_resolve() {
    let fixture = Fixture::new();
    fixture.write("a/package.json", r#"{"name":"same"}"#);
    fixture.write("b/package.json", r#"{"name":"same"}"#);
    fixture.write("c/package.json", r#"{"name":"same"}"#);
    fixture.write("root-copy/package.json", r#"{"name":"root-name"}"#);
    fixture.write("package.json", r#"{"name":"root-name"}"#);
    fixture.write("unique/package.json", r#"{"name":"unique"}"#);
    for path in ["a/index.ts", "b/index.ts", "c/index.ts", "root-copy/index.ts", "unique/index.ts", "hidden.ts", "real.ts"] {
        fixture.write(path, "");
    }
    fixture.write("use.ts", "import 'same'; import 'root-name'; import 'unique';\n// import './hidden';\n/* require('./hidden') */\nimport './real';\n");
    fixture.commit("script resolver regressions");
    assert_eq!(fixture.edges(), [("use.ts".into(), "unique/index.ts".into()), ("use.ts".into(), "real.ts".into())]);
}

/// A chain of three, an unrelated file, an import cycle, two mocked imports,
/// two hostile file names, a secret that is not code, and two symlinks that leave the tree.
fn scanner_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.write("src/leaf.ts", &format!("export const leaf = 1;\n// {BODY_SENTINEL}\n"));
    fixture.write("src/mid.ts", "import { leaf } from \"./leaf\";\nexport const mid = leaf;\n");
    fixture.write("src/top.ts", "import { mid } from \"./mid\";\nexport const top = mid;\n");
    fixture.write("src/unrelated.ts", "export const unrelated = 1;\n");
    fixture.write("src/cycle-a.ts", "import { b } from \"./cycle-b\";\nexport const a = b;\n");
    fixture.write("src/cycle-b.ts", "import { a } from \"./cycle-a\";\nexport const b = a;\n");
    fixture.write("src/mocked.ts", "export const mocked = 1;\n");
    fixture.write("src/mocker.spec.ts", "jest.mock(\"./mocked\");\n");
    fixture.write("src/vitest-target.ts", "export const vitestTarget = 1;\n");
    fixture.write("src/vitest-mocker.test.ts", "vi.mock(\"./vitest-target\");\n");
    // The name holds a slash, so git sees a folder `bad"<` with a file `script>.ts` in it.
    fixture.write(&format!("src/{HOSTILE_HTML_NAME}"), "import { leaf } from '../leaf';\nexport const hostileHtml = leaf;\n");
    fixture.write(&format!("src/{HOSTILE_LINE_NAME}"), "import { leaf } from './leaf';\nexport const hostileLine = leaf;\n");
    fixture.write(".env", &format!("{ENV_SENTINEL}\n"));
    let secret = fixture.home.join("secret.ts");
    fs::write(&secret, format!("import {{ leaf }} from './leaf';\nexport const leaked = '{OUTSIDE_SENTINEL}';\n")).unwrap();
    std::os::unix::fs::symlink(&secret, fixture.root.join("src/escape.ts")).unwrap();
    fixture.commit("start");
    std::os::unix::fs::symlink(&secret, fixture.root.join("src/escape-untracked.ts")).unwrap();
    fixture
}

#[test]
fn chain_of_three_cycle_and_mocks_are_edges_and_unrelated_is_not() {
    let fixture = scanner_fixture();
    let edges = fixture.edges();
    assert!(has_edge(&edges, "src/mid.ts", "src/leaf.ts"));
    assert!(has_edge(&edges, "src/top.ts", "src/mid.ts"));
    assert!(has_edge(&edges, "src/cycle-a.ts", "src/cycle-b.ts") && has_edge(&edges, "src/cycle-b.ts", "src/cycle-a.ts"));
    assert!(has_edge(&edges, "src/mocker.spec.ts", "src/mocked.ts"));
    assert!(has_edge(&edges, "src/vitest-mocker.test.ts", "src/vitest-target.ts"));
    assert!(!has_edge(&edges, "src/vitest-mocker.test.ts", "src/mocked.ts"));
    assert!(!edges.iter().any(|(a, b)| a == "src/unrelated.ts" || b == "src/unrelated.ts"));
    let summary = fixture.run(&["scan"]);
    assert!(summary.contains("12 files (script 12), 8 import edges, 1 import cycles (largest 2 files)"), "{summary}");
}

#[test]
fn reads_only_code_inside_the_repository_and_prints_no_contents() {
    let fixture = scanner_fixture();
    let edges = fixture.run(&["scan", "--edges"]);
    assert!(!edges.contains("escape"), "a symlink out of the tree was read: {edges}");
    let everything = [
        edges,
        fixture.run(&["scan", "--json"]),
        fixture.run(&["brief", "src", "--json"]),
        fixture.run(&["brief", "src/leaf.ts", "src/escape.ts", ".env"]),
        fixture.run(&["cost", "--base", "HEAD", "--worktree"]),
    ];
    for text in &everything {
        for secret in [BODY_SENTINEL, ENV_SENTINEL, OUTSIDE_SENTINEL] {
            assert!(!text.contains(secret), "{secret} leaked into: {text}");
        }
    }
    // The symlink and the secret are named as unknown, not followed.
    assert!(everything[3].contains("### src/escape.ts\n- Not in the import graph"), "{}", everything[3]);
    assert!(everything[3].contains("### .env\n- Not in the import graph"), "{}", everything[3]);
}

#[test]
fn hostile_file_names_stay_data() {
    let fixture = scanner_fixture();
    let edges = fixture.edges();
    assert!(has_edge(&edges, &format!("src/{HOSTILE_HTML_NAME}"), "src/leaf.ts"));
    let value = json::parse(&fixture.run(&["brief", "src/leaf.ts", &format!("src/{HOSTILE_LINE_NAME}"), "--json"])).expect("valid JSON whatever the names");
    let subjects = value.get("subjects").unwrap().as_arr().unwrap();
    assert_eq!(subjects[0].get("reach").unwrap().get("files").unwrap().as_f64(), Some(4.0)); // mid, top and both hostile names
    assert_eq!(subjects[1].get("path").unwrap().as_str(), Some(format!("src/{HOSTILE_LINE_NAME}").as_str()));
    assert_eq!(subjects[1].get("kind").unwrap().as_str(), Some("file"));
}

#[test]
fn the_cache_is_reused_and_a_changed_or_new_file_is_read_again() {
    let fixture = scanner_fixture();
    assert!(fixture.run(&["scan"]).contains("12 read, 0 from cache"));
    assert!(fixture.run(&["scan"]).contains("0 read, 12 from cache"));
    assert_eq!(fixture.git(&["status", "--porcelain", "--ignored"]).lines().filter(|line| !line.contains("escape-untracked")).count(), 0, "the cache must not show up in the working tree");

    // An uncommitted edit: read from disk, and its new import is an edge at once.
    fixture.write("src/unrelated.ts", "import { top } from './top';\nexport const unrelated = top;\n");
    // A file git does not track yet is part of the graph too.
    fixture.write("src/fresh.ts", "import { unrelated } from './unrelated';\n");
    let summary = fixture.run(&["scan"]);
    assert!(summary.contains("13 files (script 13), 10 import edges") && summary.contains("2 read, 11 from cache"), "{summary}");
    let edges = fixture.edges();
    assert!(has_edge(&edges, "src/unrelated.ts", "src/top.ts") && has_edge(&edges, "src/fresh.ts", "src/unrelated.ts"));

    // Committed: cached under the new blob ids. A corrupt cache is ignored, not trusted.
    fixture.commit("more");
    assert!(fixture.run(&["scan"]).contains("2 read, 11 from cache"));
    assert!(fixture.run(&["scan"]).contains("0 read, 13 from cache"));
    fs::write(fixture.root.join(".git/chain-brief/facts"), "garbage\n\u{0}").unwrap();
    assert!(fixture.run(&["scan"]).contains("13 files (script 13), 10 import edges"));

    // Two files with the same content share one blob id: both come from the cache.
    fixture.write("src/twin_a.ts", "import { top } from './top';\nexport const twin = top;\n");
    fixture.write("src/twin_b.ts", "import { top } from './top';\nexport const twin = top;\n");
    fixture.commit("twins");
    fixture.run(&["scan"]);
    assert!(fixture.run(&["scan"]).contains("0 read, 15 from cache"));
    let edges = fixture.edges();
    assert!(has_edge(&edges, "src/twin_a.ts", "src/top.ts") && has_edge(&edges, "src/twin_b.ts", "src/top.ts"));
}

#[test]
fn imports_resolve_through_tsconfig_package_names_and_configured_aliases() {
    let fixture = Fixture::new();
    fixture.write("packages/units/package.json", "{\"name\": \"@acme/units\"}\n");
    fixture.write("packages/units/src/index.ts", "export * from './length.js';\n");
    fixture.write("packages/units/src/length.ts", "export const metre = 1;\n");
    fixture.write("web/tsconfig.json", "{\n  // comments are legal here\n  \"compilerOptions\": { \"paths\": { \"@/*\": [\"./*\"], \"#lib\": [\"./lib/index.ts\"] }, },\n}\n");
    fixture.write("web/lib/index.ts", "export const lib = 1;\n");
    fixture.write("web/views/list/index.tsx", "export const List = null;\n");
    fixture.write("web/app.tsx", "import { List } from '@/views/list';\nimport { lib } from '#lib';\nimport { metre } from '@acme/units';\nimport deep from '@acme/units/length';\nimport React from 'react';\n");
    fixture.write("api/tsconfig.json", "{ \"compilerOptions\": { \"baseUrl\": \"./\" } }\n");
    fixture.write("api/src/stock/shelf.ts", "export const shelf = 1;\n");
    fixture.write("api/src/main.ts", "import { shelf } from 'src/stock/shelf';\nimport { tool } from '~tools/tool';\n");
    fixture.write("tools/tool.ts", "export const tool = 1;\n");
    fixture.write("chain-brief.json", "{ \"aliases\": [{ \"prefix\": \"~tools/\", \"target\": \"tools\", \"within\": \"api\" }] }\n");
    fixture.commit("start");
    let edges = fixture.edges();
    for (importer, imported) in [
        ("packages/units/src/index.ts", "packages/units/src/length.ts"), // a .js import names the .ts file
        ("web/app.tsx", "web/views/list/index.tsx"),
        ("web/app.tsx", "web/lib/index.ts"),
        ("web/app.tsx", "packages/units/src/index.ts"),
        ("web/app.tsx", "packages/units/src/length.ts"),
        ("api/src/main.ts", "api/src/stock/shelf.ts"),
        ("api/src/main.ts", "tools/tool.ts"),
    ] {
        assert!(has_edge(&edges, importer, imported), "{importer} -> {imported} missing in {edges:?}");
    }
    assert_eq!(edges.len(), 7, "{edges:?}"); // 'react' is outside the repository: no edge
}

const BEFORE: &str = "export class Depot {
  async fetch(codes: string[]) {
    const bins = await this.store.find({ where: { code: In(codes) } });
    return bins.map((bin) => bin.code);
  }

  weigh(pallets: Pallet[]) {
    let total = 0;
    for (const pallet of pallets) {
      for (const crate of pallet.crates) {
        total += crate.weight;
      }
    }
    return total;
  }
}
";

const AFTER: &str = "export class Depot {
  async fetch(codes: string[]) {
    const bins = [];
    for (const code of codes) {
      const bin = await this.store.findOne({ where: { code } });
      if (!bins.includes(bin)) bins.push(bin);
    }
    return bins;
  }

  weigh(pallets: Pallet[]) {
    return pallets.flatMap((pallet) => pallet.crates).reduce((total, crate) => total + crate.weight, 0);
  }
}
";

/// api/depot.ts imported by api/route.ts and web/panel.ts, tested by api/depot.spec.ts.
fn cost_fixture() -> (Fixture, String) {
    let fixture = Fixture::new();
    fixture.write("api/depot.ts", BEFORE);
    fixture.write("api/depot.spec.ts", "import { Depot } from './depot';\n");
    fixture.write("api/route.ts", "import { Depot } from './depot';\n");
    fixture.write("web/panel.ts", "import { Depot } from '../api/depot';\n");
    fixture.write("api/fixtures/sample.ts", "export const sample = [];\n");
    fixture.write("api/still.ts", "export function still() {\n  return 1;\n}\n");
    let base = fixture.commit("start");
    (fixture, base)
}

#[test]
fn cost_reports_only_functions_that_moved_between_two_commits() {
    let (fixture, base) = cost_fixture();
    fixture.write("api/depot.ts", AFTER);
    fixture.write("api/still.ts", "export function still() {\n  return 2;\n}\n");
    fixture.write("api/fixtures/sample.ts", "export const sample = [1].map((a) => [2].map((b) => a + b));\n");
    fixture.write("api/depot.spec.ts", "import { Depot } from './depot';\nfor (const a of []) for (const b of []) await a(b);\n");
    fixture.write("api/broken.ts", "export function broken() {\n  return (1;\n}\n");
    fixture.commit("change");

    let text = fixture.run(&["cost", "--base", &base]);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Chain cost: 1 function(s) costlier, 1 cheaper, 2 file(s) measured, 1 unread.");
    assert_eq!(lines[1], "- degraded: api/depot.ts:2 Depot.fetch: iteration nesting 1 -> 2; awaits inside a loop 0 -> 1 [api, web]");
    assert_eq!(lines[2], "- improved: api/depot.ts:11 Depot.weigh: iteration nesting 2 -> 1 [api, web]");
    assert!(lines[3].starts_with("- unread: api/broken.ts"));
    assert_eq!(lines.len(), 4, "tests and fixtures are not measured, and an unmoved file says nothing: {text}");

    let value = json::parse(&fixture.run(&["cost", "--base", &base, "--head", "HEAD", "--json"])).unwrap();
    assert_eq!(value.get("schema").unwrap().as_f64(), Some(1.0));
    assert_eq!(value.get("base").unwrap().as_str(), Some(base.as_str()));
    assert_eq!(value.get("filesUnread").unwrap().as_arr().unwrap().len(), 1);
    let first = &value.get("functions").unwrap().as_arr().unwrap()[0];
    assert_eq!(first.get("function").unwrap().as_str(), Some("Depot.fetch"));
    assert_eq!(first.get("before").unwrap().get("depth").unwrap().as_f64(), Some(1.0));
    assert_eq!(first.get("after").unwrap().get("seqAwait").unwrap().as_f64(), Some(1.0));
    assert_eq!(first.get("reach").unwrap().get("tests").unwrap().as_f64(), Some(1.0));
    assert_eq!(first.get("reach").unwrap().get("surfaces").unwrap().get("web").unwrap().as_f64(), Some(1.0));

    // --only limits the report to the listed files.
    fixture.write("only.txt", "api/still.ts\n");
    assert_eq!(fixture.run(&["cost", "--base", &base, "--only", "only.txt"]), "Chain cost: 0 function(s) costlier, 0 cheaper, 1 file(s) measured, 0 unread.\n");
    // Same commit on both sides: nothing changed, nothing measured.
    assert_eq!(fixture.run(&["cost", "--base", "HEAD"]), "Chain cost: 0 function(s) costlier, 0 cheaper, 0 file(s) measured, 0 unread.\n");
}

#[test]
fn cost_of_the_working_tree_sees_uncommitted_and_untracked_files() {
    let (fixture, _) = cost_fixture();
    assert!(fixture.run(&["cost", "--base", "HEAD", "--worktree"]).starts_with("Chain cost: 0 function(s) costlier, 0 cheaper, 0 file(s) measured"));
    fixture.write("api/depot.ts", AFTER);
    fixture.write("api/new.ts", "export async function drain(queue: Job[]) {\n  for (const job of queue) {\n    await job.run();\n  }\n}\n");
    let text = fixture.run(&["cost", "--base", "HEAD", "--worktree"]);
    assert!(text.starts_with("Chain cost: 2 function(s) costlier, 1 cheaper, 2 file(s) measured, 0 unread."), "{text}");
    assert!(text.contains("- degraded: api/new.ts:1 drain: new function has 1 await site in loops [api]"), "{text}");
    // Committed history alone has not changed.
    assert!(fixture.run(&["cost", "--base", "HEAD"]).starts_with("Chain cost: 0 function(s) costlier"));
}

#[test]
fn a_ref_cannot_smuggle_an_option_and_failures_exit_non_zero() {
    let (fixture, _) = cost_fixture();
    for args in [
        &["cost", "--base", "--output=/tmp/x"][..],
        &["cost", "--base=-n1"],
        &["cost", "--base", "no-such-ref"],
        &["cost"],
        &["cost", "--base", "HEAD", "--head", "HEAD", "--worktree"],
        &["brief"],
        &["frobnicate"],
        &["scan", "--no-such-option"],
        &["scan", "--root", "/"],
        &["hook"],
        &["hook", "--harness", "someone-else"],
    ] {
        let output = fixture.run_with(args, "");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&output.stderr).starts_with("chain-brief: "), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    fixture.write("chain-brief.json", "{ \"hubImporter\": 3 }");
    let output = fixture.run_with(&["scan"], "");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown key \"hubImporter\""));
}

/// A service touched in four commits, three of them together with its shape file.
fn brief_fixture() -> Fixture {
    let fixture = Fixture::new();
    fixture.write("packages/units/src/length.ts", "export const metre = 1;\n");
    fixture.write(
        "api/src/stock/stock.service.ts",
        "import { metre } from '../../../packages/units/src/length';\nexport class StockService {\n  async fetch(codes: string[]) {\n    for (const code of codes) {\n      await this.store.findOne({ where: { code } });\n    }\n  }\n\n  title(bin: Bin) {\n    return bin.title;\n  }\n}\n",
    );
    fixture.write("api/src/stock/stock.route.ts", "import { StockService } from './stock.service';\n");
    fixture.write("api/src/stock/stock.service.spec.ts", "import { StockService } from './stock.service';\n");
    fixture.write("api/src/stock/stock.shape.ts", "export interface Bin { title: string }\n");
    fixture.write("web/clients/stockClient.ts", "import { metre } from '../../packages/units/src/length';\n");
    fixture.write("web/clients/stockClient.test.ts", "import './stockClient';\n");
    fixture.write("api/src/ping.ts", "import './pong';\n");
    fixture.write("api/src/pong.ts", "import './ping';\n");
    fixture.write("NOTES.md", "notes\n");
    fixture.commit("start");
    for round in 0..2 {
        fixture.write("api/src/stock/stock.shape.ts", &format!("export interface Bin {{ title: string; round{round}: number }}\n"));
        fs::OpenOptions::new().append(true).open(fixture.root.join("api/src/stock/stock.service.ts")).unwrap().write_all(format!("// round {round}\n").as_bytes()).unwrap();
        fixture.commit("together");
    }
    fs::OpenOptions::new().append(true).open(fixture.root.join("api/src/stock/stock.service.ts")).unwrap().write_all(b"// alone\n").unwrap();
    fixture.write("NOTES.md", "more notes\n");
    fixture.commit("with notes");
    fixture
}

#[test]
fn brief_for_one_file_reads_the_graph_the_source_and_the_history() {
    let fixture = brief_fixture();
    let text = fixture.run(&["brief", "api/src/stock/stock.service.ts"]);
    let expected = "## Chain brief

Computed from the import graph and git history, not written by a model. It shows what the named files can reach and what shape they are in, not how they behave.

Surfaces reached: api. Widest test chain: 1 test file(s).

### api/src/stock/stock.service.ts
- Reach: 1 file(s) import it, directly or through others (api 1); 1 test file(s) on that chain.
- Nearest tests: `api/src/stock/stock.service.spec.ts`.
- Already costly: `StockService.fetch` (line 3: nesting 1, 1 await(s) in a loop). Do not add work inside these loops without a reason.
- Usually changes with: `api/src/stock/stock.shape.ts` (3 of 4 commits). If the task does not name them, ask why.
";
    assert_eq!(text, expected);
}

#[test]
fn brief_takes_folders_shared_files_cycles_unknown_paths_and_any_way_of_naming_them() {
    let fixture = brief_fixture();
    let absolute = fixture.root.join("packages/units/src/length.ts");
    let text = fixture.run(&["brief", "./api/src/stock/", absolute.to_str().unwrap(), "api/src/ping.ts", "api/src/stock", "docs/nothing.ts"]);
    assert!(text.contains("Surfaces reached: api, web. Widest test chain: 2 test file(s)."), "{text}");
    assert_eq!(text.matches("### api/src/stock/ (3 source files)").count(), 1, "a folder is one subject, named once: {text}");
    assert!(text.contains("- Reach: 0 other file(s) import these, directly or through others (none); 1 test file(s) on that chain."), "{text}");
    assert!(text.contains("(stock.service.ts:3: nesting 1, 1 await(s) in a loop)"), "{text}");
    assert!(text.contains("### packages/units/src/length.ts\n- Reach: 3 file(s) import it, directly or through others (api 2, web 1); 2 test file(s) on that chain.\n- Note: shared by 2 surfaces."), "{text}");
    assert!(text.contains("- Nearest tests: `api/src/stock/stock.service.spec.ts`, `web/clients/stockClient.test.ts`."), "{text}");
    assert!(text.contains("- Note: `api/src/ping.ts` is in an import cycle of 2 files."), "{text}");
    assert!(text.contains("- Nearest tests: none import this."), "{text}");
    assert!(text.contains("### docs/nothing.ts\n- Not in the import graph"), "{text}");

    // From a subfolder, paths are relative to where the caller stands.
    let output = Command::new(env!("CARGO_BIN_EXE_chain-brief")).current_dir(fixture.root.join("api/src")).args(["brief", "stock/stock.route.ts", "../../web/clients"]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("### api/src/stock/stock.route.ts\n") && text.contains("### web/clients/ (1 source files)"), "{text}");

    // The settings file moves the hub threshold; the surfaces follow its prefixes.
    fixture.write("chain-brief.json", "{ \"hubImporters\": 3, \"surfacePrefixes\": [\"api\"] }\n");
    let text = fixture.run(&["brief", "packages/units/src/length.ts"]);
    assert!(text.contains("(api/src 2, web 1)") && text.contains("- Note: hub: a change here reaches 3 files. Plan for a wide test run."), "{text}");
}

fn rpc(fixture: &Fixture, lines: &[&str]) -> Vec<Json> {
    let output = fixture.run_with(&["mcp"], &format!("{}\n", lines.join("\n")));
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().lines().map(|line| json::parse(line).expect("each reply is one JSON line")).collect()
}

fn tool_text(reply: &Json) -> (&str, bool) {
    let result = reply.get("result").unwrap();
    (result.get("content").unwrap().as_arr().unwrap()[0].get("text").unwrap().as_str().unwrap(), result.get("isError").unwrap().as_bool().unwrap())
}

#[test]
fn the_mcp_server_answers_brief_and_cost() {
    let (fixture, _) = cost_fixture();
    fixture.write("api/depot.ts", AFTER);
    let replies = rpc(
        &fixture,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["api/depot.ts"]}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"cost","arguments":{"base":"HEAD"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"cost","arguments":{"base":"--exec=x"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"cost","arguments":{"base":"HEAD","head":"HEAD"}}}"#,
        ],
    );
    assert_eq!(replies.len(), 5, "the notification gets no reply");
    assert_eq!(replies[0].get("result").unwrap().get("protocolVersion").unwrap().as_str(), Some("2025-06-18"));
    let (brief, failed) = tool_text(&replies[1]);
    assert!(!failed && brief.contains("### api/depot.ts\n- Reach: 2 file(s) import it, directly or through others (api 1, web 1); 1 test file(s)"), "{brief}");
    let (cost, failed) = tool_text(&replies[2]);
    assert!(!failed && cost.contains("- degraded: api/depot.ts:2 Depot.fetch"), "with no head, cost reads the files on disk: {cost}");
    let (refused, failed) = tool_text(&replies[3]);
    assert!(failed && refused.contains("not a commit"), "{refused}");
    let (committed, failed) = tool_text(&replies[4]);
    assert!(!failed && committed.starts_with("Chain cost: 0 function(s) costlier"), "{committed}");
}

fn context(output: &Output) -> Option<(String, String)> {
    assert_eq!(output.status.code(), Some(0), "a hook never fails the edit: {}", String::from_utf8_lossy(&output.stderr));
    if output.stdout.is_empty() {
        return None;
    }
    let value = json::parse(std::str::from_utf8(&output.stdout).unwrap()).expect("hook output is JSON");
    let specific = value.get("hookSpecificOutput").unwrap();
    Some((specific.get("hookEventName").unwrap().as_str().unwrap().to_string(), specific.get("additionalContext").unwrap().as_str().unwrap().to_string()))
}

fn claude_event(root: &Path, event: &str, session: &str, tool: &str, path: &str) -> String {
    Json::obj(vec![
        ("session_id", Json::str(session)),
        ("cwd", Json::str(root.to_str().unwrap())),
        ("hook_event_name", Json::str(event)),
        ("tool_name", Json::str(tool)),
        ("tool_input", Json::obj(vec![("file_path", Json::str(root.join(path).to_str().unwrap())), ("old_string", Json::str("a")), ("new_string", Json::str("b"))])),
    ])
    .compact()
}

#[test]
fn the_claude_code_hook_briefs_once_before_an_edit_and_reports_cost_after() {
    let (fixture, _) = cost_fixture();
    let hook = |event: &str| fixture.run_with(&["hook", "--harness", "claude-code"], event);

    let before = claude_event(&fixture.root, "PreToolUse", "s-1", "Edit", "api/depot.ts");
    let (name, text) = context(&hook(&before)).expect("a brief before the first edit");
    assert_eq!(name, "PreToolUse");
    assert!(text.starts_with("chain-brief, computed from the import graph and git history"), "{text}");
    assert!(text.contains("### api/depot.ts\n- Reach: 2 file(s) import it"), "{text}");
    assert!(text.contains("- Nearest tests: `api/depot.spec.ts`.") && text.contains("`Depot.weigh` (line 7: nesting 2)"), "{text}");
    assert!(context(&hook(&before)).is_none(), "the same file in the same session is briefed once");
    assert!(context(&hook(&claude_event(&fixture.root, "PreToolUse", "s-2", "Write", "api/depot.ts"))).is_some(), "another session is briefed again");

    // Nothing to say: a file that is not code, a new file, a tool that edits nothing.
    assert!(context(&hook(&claude_event(&fixture.root, "PreToolUse", "s-1", "Write", "README.md"))).is_none());
    assert!(context(&hook(&claude_event(&fixture.root, "PreToolUse", "s-1", "Write", "api/not-yet.ts"))).is_none());
    assert!(context(&hook(r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#)).is_none());

    // After an edit that did not move any cost: silence. After one that did: the functions, once.
    let after = claude_event(&fixture.root, "PostToolUse", "s-1", "Edit", "api/depot.ts");
    assert!(context(&hook(&after)).is_none());
    fixture.write("api/depot.ts", AFTER);
    let (name, text) = context(&hook(&after)).expect("the edit made a function costlier");
    assert_eq!(name, "PostToolUse");
    assert!(text.contains("- api/depot.ts:2 `Depot.fetch`: iteration nesting 1 -> 2; awaits inside a loop 0 -> 1"), "{text}");
    assert!(!text.contains("Depot.weigh"), "a function that got cheaper is not a warning: {text}");
    assert!(context(&hook(&after)).is_none(), "the same finding is not repeated");

    // Whatever goes wrong, the edit is not blocked and standard output stays empty.
    for broken in ["", "not json", "[]", r#"{"hook_event_name":"PreToolUse","cwd":"/nonexistent","tool_input":{"file_path":"/nonexistent/a.ts"}}"#] {
        assert!(context(&hook(broken)).is_none(), "{broken}");
    }
}

#[test]
fn the_codex_hook_reads_the_files_from_the_patch() {
    let (fixture, _) = cost_fixture();
    let patch = "*** Begin Patch\n*** Update File: api/route.ts\n@@\n-old\n+new\n*** Update File: api/depot.ts\n@@\n-old\n+new\n*** Add File: api/brand-new.ts\n+export {};\n*** End Patch\n";
    let event = Json::obj(vec![
        ("session_id", Json::str("thr_1")),
        ("turn_id", Json::str("turn_1")),
        ("cwd", Json::str(fixture.root.to_str().unwrap())),
        ("hook_event_name", Json::str("PreToolUse")),
        ("tool_name", Json::str("apply_patch")),
        ("tool_input", Json::obj(vec![("command", Json::str(patch))])),
    ])
    .compact();
    let (name, text) = context(&fixture.run_with(&["hook", "--harness", "codex"], &event)).expect("a brief for the patched files");
    assert_eq!(name, "PreToolUse");
    assert!(text.contains("### api/route.ts\n") && text.contains("### api/depot.ts\n"), "{text}");
    assert!(!text.contains("brand-new"), "a file the patch creates has nothing known yet: {text}");
    assert!(context(&fixture.run_with(&["hook", "--harness", "codex"], &event)).is_none());
}

#[test]
fn symbol_uses_the_named_class_and_traces_calls_without_counting_strings_or_mocks() {
    let f = Fixture::new();
    f.write("store.ts", "export class Store {\n  save() {}\n  flush() { this.save(); }\n}\nclass Other { save() {} go(){ this.save() } }");
    f.write("use.ts", r#"import { Store as Cache } from './store.js';
class Client {
  constructor(private readonly repo: Cache) {}
  close() { this.repo?.save(); }
}
function use(repo: Cache) { repo.save?.() }
function unrelated(repo: Other) { repo.save() }
const mock = { save() {} };
mock.save();
const s = 'mock.save()'; // mock.save()
const r = /mock.save()/;
"#);
    f.write("use.test.js", "import { Store } from './store';\nconst storage = new Store();\nstorage.save(); new Store().save();");
    f.write("other.ts", "export class Store { save() {} }");
    f.write("both.ts", "import './store'; import { Store } from './other'; const storage = new Store(); storage.save();");
    f.write("indirect.ts", "import './use'; x.save();");
    f.commit("store");
    let result = json::parse(&f.run(&["brief", "store.ts", "--symbol", "Store.save", "--json"])).unwrap();
    assert_eq!(result.get("line"), Some(&Json::num(2)));
    assert_eq!(result.get("sourceCalls"), Some(&Json::num(3)));
    assert_eq!(result.get("testCalls"), Some(&Json::num(2)));
    assert_eq!(result.get("testFiles"), Some(&Json::num(1)));
    assert_eq!(result.get("unresolved"), Some(&Json::num(5)));
    assert_eq!(result.get("fileReach").unwrap().get("files"), Some(&Json::num(3)));
    assert!(result.get("calls").unwrap().as_arr().unwrap().iter().all(|c| c.get("evidence").is_some()));
    let plain = f.run(&["brief", "store.ts", "--json"]);
    assert!(!plain.contains("sourceCalls"));
    f.write("use.test.js", "import './store';");
    let text = f.run(&["brief", "store.ts", "--symbol=Store.save"]);
    assert!(text.contains("0 test calls") && text.contains("store.ts:3"), "{text}");
}

#[test]
fn symbol_rejects_bad_owners_files_and_arguments_and_works_over_stdio() {
    let f = Fixture::new();
    f.write("a.js", "export class A { run(){} } class B { stop() {} }");
    f.write("b.py", "class B: pass");
    f.write("ambiguous.ts", "class A { run() {} } class A { run() {} }");
    f.commit("small");
    for args in [
        vec!["brief","a.js","--symbol","run"], vec!["brief","a.js","--symbol","A.stop"],
        vec!["brief","a.js","--symbol","A.nope"], vec!["brief","a.js","a.js","--symbol","A.run"],
        vec!["brief","b.py","--symbol","B.run"], vec!["brief",".","--symbol","A.run"],
        vec!["brief","ambiguous.ts","--symbol","A.run"], vec!["scan","--symbol","A.run"],
        vec!["brief","a.js","--symbol","A.run","--symbol","B.stop"],
    ] { assert!(!f.run_with(&args, "").status.success(), "{args:?}"); }
    let lines = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["a.js"],"symbol":"A.run"}}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["a.js"],"symbol":false}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["a.js",null],"symbol":"A.run"}}}
"#;
    let output = f.run_with(&["mcp"], lines);
    let text = String::from_utf8(output.stdout).unwrap();
    let replies: Vec<_> = text.lines().map(|line| json::parse(line).unwrap().get("result").unwrap().clone()).collect();
    assert!(replies[0].pretty().contains("\"symbol\""));
    assert_eq!(replies[1].get("isError"), Some(&Json::Bool(false)));
    assert!(replies[1].pretty().contains("A.run"));
    assert_eq!(replies[2].get("isError"), Some(&Json::Bool(true)));
    assert_eq!(replies[3].get("isError"), Some(&Json::Bool(true)));
}

#[test]
fn symbol_only_claims_supported_receivers_and_reports_parse_gaps() {
    let f = Fixture::new();
    f.write("a.ts", r#"export class A {
  save() {}
  static other() { this.save(); }
  run() {
    const arrow = () => this.save();
    function nested() { this.save(); }
  }
}"#);
    f.write("use.ts", r#"/* ✓ */ import type { A as Store } from './a';
function visit(value: Store): Promise<void> {
  return value.save();
}
"#);
    f.write("dirty.js", "import {A} from './a'; let x = new A(); x = other(); x.save();");
    f.write("bad.ts", "import {A} from './a'; new A().save( ;");
    f.write("a/index.ts", "export class A {save() {}}");
    f.write("collision.ts", "import './a/index'; import { A } from './a'; new A().save();");
    f.commit("scope");
    let result = json::parse(&f.run(&["brief", "a.ts", "--symbol", "A.save", "--json"])).unwrap();
    assert_eq!(result.get("sourceCalls"), Some(&Json::num(3)));
    assert_eq!(result.get("unresolved"), Some(&Json::num(3)));
    assert_eq!(result.get("skipped"), Some(&Json::strings(["bad.ts"])));
    assert!(result.pretty().contains("A.run"));
    let other = json::parse(&f.run(&["brief", "a/index.ts", "--symbol", "A.save", "--json"])).unwrap();
    assert_eq!(other.get("sourceCalls"), Some(&Json::num(0)));
    assert_eq!(other.get("unresolved"), Some(&Json::num(1)));
}

#[test]
fn symbol_index_tracks_dirty_lines() {
    let f = Fixture::new();
    let body = "export class Store {\n  save() {}\n}\n";
    f.write("store.ts", body);
    f.commit("store");
    let cache = f.root.join(".git/chain-brief/symbols");
    f.run(&["brief", "store.ts"]);
    assert!(!cache.exists());
    let args = ["brief", "store.ts", "--symbol", "Store.save", "--json"];
    let first = f.run(&args);
    assert!(cache.exists());
    assert_eq!(f.run(&args), first);
    f.write("store.ts", &format!("\n{body}"));
    let edited = json::parse(&f.run(&args)).unwrap();
    assert_eq!(edited.get("line"), Some(&Json::num(3)));
}

#[test]
fn symbol_index_reuses_content_and_rebinds_ranges_and_paths() {
    let f = Fixture::new();
    let body = format!("/* ✓ */ export class Store {{\n  @log()\n  save() {{\n    return '{BODY_SENTINEL}'\n  }}\n}}");
    f.write("store.ts", &body);
    f.write("other.ts", &body);
    f.commit("equal sources");
    let lookup = |path| {
        let output = json::parse(&f.run(&["brief", path, "--symbol", "Store.save", "--json"])).unwrap();
        output.get("declaration").unwrap().clone()
    };
    let first = lookup("store.ts");
    assert_eq!(first.get("startLine"), Some(&Json::num(3)));
    assert_eq!(first.get("endLine"), Some(&Json::num(5)));
    assert_eq!(first.get("offset"), Some(&Json::count(body.find("save").unwrap())));
    let second = lookup("other.ts");
    assert_ne!(second.get("id"), first.get("id"));
    let folder = f.root.join(".git/chain-brief/symbols");
    let files: Vec<_> = fs::read_dir(&folder).unwrap().map(|v| v.unwrap().path()).collect();
    assert_eq!(files.len(), 1);
    assert!(!String::from_utf8_lossy(&fs::read(&files[0]).unwrap()).contains(BODY_SENTINEL));
    fs::write(&files[0], "corrupt").unwrap();
    assert_eq!(first, lookup("store.ts"));
    assert_ne!(fs::read(&files[0]).unwrap(), b"corrupt");
    f.write("store.ts", &format!("\n{body}"));
    let shifted = lookup("store.ts");
    assert_eq!(shifted.get("id"), first.get("id"));
    assert_eq!(shifted.get("startLine"), Some(&Json::num(4)));
    assert_eq!(lookup("other.ts"), second);
    fs::rename(f.root.join("store.ts"), f.root.join("new.tsx")).unwrap();
    let renamed = lookup("new.tsx");
    assert_ne!(renamed.get("id"), first.get("id"));
    assert!(!f.run_with(&["brief","store.ts","--symbol","Store.save"], "").status.success());
    f.write("new.tsx", &body.replace("save", "load"));
    assert!(!f.run_with(&["brief","new.tsx","--symbol","Store.save"], "").status.success());
    fs::remove_dir_all(&folder).unwrap();
    fs::write(&folder, "unwritable directory").unwrap();
    assert_eq!(lookup("other.ts"), second);
}

#[test]
fn symbol_index_handles_overloads_collisions_and_malformed_sources() {
    let f = Fixture::new();
    f.write("nested.ts", "function make() { class A { save(x: string): void; save(x: number): void; save(x: unknown) {} } }");
    let args = ["brief","nested.ts","--symbol","A.save","--json"];
    let result = json::parse(&f.run(&args)).unwrap();
    let declaration = result.get("declaration").unwrap();
    assert_eq!(declaration.get("owners"), Some(&Json::strings(["make","A"])));
    assert_eq!(declaration.get("kind"), Some(&Json::str("method")));
    f.write("nested.ts", "class A { save() {} save() {} }");
    let collision = f.run_with(&args, "");
    assert!(!collision.status.success());
    assert!(String::from_utf8_lossy(&collision.stderr).contains("ambiguous"));
    f.write("nested.ts", "class A { save(){");
    assert!(!f.run_with(&args, "").status.success());
    f.write("nested.ts", "class A { static save() {} }");
    assert!(!f.run_with(&args, "").status.success());
}

#[test]
fn symbol_index_uses_the_current_git_directory_and_matches_fresh_edits() {
    let f = Fixture::new();
    f.write("store.jsx", "export class Store { save() {} }");
    f.commit("store");
    let args = ["brief", "store.jsx", "--symbol", "Store.save", "--json"];
    let original = f.run(&args);
    let linked = f.home.join("linked");
    // A temporary linked checkout lives entirely inside this test fixture.
    f.git(&["worktree", "add", "-q", "--detach", linked.to_str().unwrap()]);
    let repo = chain_brief::git::Repo::open(&linked).unwrap();
    let cache = repo.git_dir.join("chain-brief/symbols");
    assert_ne!(repo.git_dir, f.root.join(".git"));
    assert!(!cache.exists());
    let query = || {
        let r = Command::new(env!("CARGO_BIN_EXE_chain-brief")).current_dir(&linked).args(args).output().unwrap();
        assert!(r.status.success(), "{:?}", r.stderr);
        String::from_utf8(r.stdout).unwrap()
    };
    assert_eq!(query(), original);
    assert!(cache.is_dir());
    let caller = linked.join("consumer.js");
    fs::write(&caller, "import { Store } from './store.jsx'; new Store().save();").unwrap();
    let with_caller = query();
    assert_eq!(json::parse(&with_caller).unwrap().get("sourceCalls"), Some(&Json::num(1)));
    fs::write(linked.join("store.jsx"), "\nclass Store { save() {} }\nexport { Store };").unwrap();
    let edited = query();
    assert_eq!(json::parse(&edited).unwrap().get("line"), Some(&Json::num(2)));
    fs::remove_dir_all(&cache).unwrap();
    assert_eq!(query(), edited);
    fs::remove_file(caller).unwrap();
    let no_caller = query();
    assert_eq!(json::parse(&no_caller).unwrap().get("sourceCalls"), Some(&Json::num(0)));
    assert_eq!(f.run(&args), original);
}

#[test]
fn symbol_index_semicolon_free_arrow_field_cannot_own_the_next_member() {
    let f = Fixture::new();
    let mut id = None;
    for member in ["save() {}", "async save() {}", "@log()\n  save() {}", "@log()\n  public async save() {}"] {
        for expr in [
            "true;", "true", "0;", "0", "value!;", "value!", "this.count ?? 0", "-1", "1.2",
            "this.value\n    ?? -1.2 /* save() {} */", "'1.2 save() {}'", "this.rows\n    .map(row => row.amount)\n    .at(0) // save() {}",
        ] {
            f.write("store.ts", &format!("export class Store {{\n  label = () => {expr}\n  {member}\n}}"));
            let args = ["brief", "store.ts", "--symbol", "Store.save", "--json"];
            let output = json::parse(&f.run(&args)).unwrap();
            let decl = output.get("declaration").unwrap();
            assert_eq!(decl.get("owners"), Some(&Json::strings(["Store"])), "{member}, {expr:?}");
            let current = decl.get("id").unwrap();
            assert_eq!(id.get_or_insert_with(|| current.clone()), current);
        }
    }
}

#[test]
fn symbol_orders_test_paths() {
    let f = Fixture::new();
    f.write("store.ts", "export class Store { save() {} }");
    f.write("helper.ts", "import { Store } from './store';\nexport function go() { new Store().save(); }");
    f.write("a.spec.ts", "import { go } from './helper';\ngo();");
    f.write("z.spec.ts", "import { Store } from './store';\nnew Store().save();");
    f.commit("two paths");
    let raw = f.run(&["brief","store.ts","--symbol","Store.save","--json"]);
    let result = json::parse(&raw).unwrap();
    let paths = result.get("testPaths").and_then(Json::as_arr).expect("test paths");
    assert_eq!(paths.len(),2);
    assert_eq!(paths[0].get("path"),Some(&Json::str("z.spec.ts")));
    assert_eq!(paths[0].get("hops"),Some(&Json::num(1)));
    assert_eq!(paths[1].get("hops"),Some(&Json::num(2)));
    assert_eq!(paths[1].get("steps").unwrap().as_arr().unwrap().len(),3);
}

#[test]
fn missing_symbol_suggests_file_brief() {
    let f = Fixture::new();
    f.write("store.ts", "export class Store { save() {} }");
    f.commit("store");
    let out = f.run_with(&["brief", "store.ts", "--symbol", "Store.missing"], "");
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("omit") && err.contains("--symbol"), "{err}");
    let replies = rpc(&f, &[
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["store.ts"],"symbol":"Store.missing"}}}"#
    ]);
    let (text, failed) = tool_text(&replies[0]);
    assert!(failed && text.contains("omit") && text.contains("symbol"), "{text}");
}

#[test]
fn symbol_diamond_cycle_and_cutoff_are_bounded_and_match_stdio() {
    let f = Fixture::new();
    f.write("store.ts","export class Store { save() {} }");
    f.write("logic.ts",r#"import { Store } from './store';
export function left() { new Store().save(); midway(); }
export function right() { new Store().save(); }
function midway() { left(); }
function disconnected() { unrelated(); }
function unrelated() { disconnected(); }
"#);
    f.write("case.test.ts",r#"import { left as first, right } from './logic';
it('label sentinel', () => { first(); right(); });
it('other sentinel', () => first());
"#);
    f.write("mock.test.ts","import './store'; const mock = {save() {}}; mock.save();");
    f.commit("shared");
    let args = ["brief","store.ts","--symbol","Store.save","--json"];
    let raw = f.run(&args);
    assert_eq!(raw,f.run(&args));
    assert!(!raw.contains("sentinel"));
    assert!(!raw.contains("disconnected"));
    let full = json::parse(&raw).unwrap();
    let paths = full.get("testPaths").expect("paths").as_arr().unwrap();
    assert_eq!(paths.len(),2, "{raw}");
    assert_eq!(paths[0].get("line"),Some(&Json::num(2)));
    assert_eq!(paths[1].get("line"),Some(&Json::num(3)));
    let step = &paths[0].get("steps").unwrap().as_arr().unwrap()[1];
    assert_eq!(step.get("name"), Some(&Json::str("left")));
    let links = full.get("links").unwrap().as_arr().unwrap();
    for kind in ["cycle","shared"] {
        assert_eq!(links.iter().filter(|e| e.get("reference")==Some(&Json::str(kind))).count(),1);
    }
    assert_eq!(full.get("coverage"),Some(&Json::str("unknown")));
    assert_eq!(full.get("truncated"),Some(&Json::Bool(false)));
    let brief = f.run(&["brief","store.ts"]);
    let replies = rpc(&f,&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["store.ts"],"symbol":"Store.save","json":true}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["store.ts"],"symbol":"Store.save","json":true,"depth":1}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["store.ts"]}}}"#,
    ]);
    assert!(replies[1].pretty().contains("\"depth\""));
    assert_eq!(json::parse(tool_text(&replies[2]).0).unwrap(),full);
    let limited = json::parse(&f.run(&[&args[..],&["--depth","1"]].concat())).unwrap();
    assert_eq!(limited.get("truncated"), Some(&Json::Bool(true)));
    assert_eq!(limited.get("testPaths"), Some(&Json::Arr(vec![])));
    assert_eq!(json::parse(tool_text(&replies[3]).0).unwrap(),limited);
    assert_eq!(tool_text(&replies[4]),(brief.as_str(), false));
    let cut = json::parse(&f.run(&[&args[..],&["--nodes","2"]].concat())).unwrap();
    assert_eq!(cut.get("nodes").unwrap().as_arr().unwrap().len(),2);
    assert_eq!(cut.get("truncated"),Some(&Json::Bool(true)));
    f.write("case.test.ts","import { right } from './logic';\nit('new', () => right());");
    let newer = f.run(&args);
    assert_ne!(raw,newer);
    fs::remove_dir_all(f.root.join(".git/chain-brief")).unwrap();
    assert_eq!(newer,f.run(&args));
}

#[test]
fn symbol_file_fallback_and_malformed_limits() {
    let f = Fixture::new();
    f.write("store.ts","export class Store { save() {} }");
    f.write("b.test.ts","import './store'; function run(value) { value.save(); }");
    f.commit("only imports");
    let raw=f.run(&["brief","store.ts","--symbol","Store.save","--json"]);
    let result=json::parse(&raw).unwrap();
    assert_eq!(result.get("testPaths"),Some(&Json::Arr(vec![])));
    assert_eq!(result.get("nearestFileTests"),Some(&Json::strings(["b.test.ts"])));
    assert_eq!(result.get("coverage"),Some(&Json::str("unknown")));
    assert_eq!(result.get("uncertain").unwrap().as_arr().unwrap().len(),1);
    for opts in [vec!["--nodes","0"],vec!["--nodes","1","--nodes","2"],vec!["--depth","300"]] {
        let args=[&["brief","store.ts","--symbol","Store.save"][..],&opts].concat();
        assert!(!f.run_with(&args,"").status.success());
    }
    for line in [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["store.ts",false]}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["store.ts"],"symbol":"Store.save","depth":1.3}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brief","arguments":{"paths":["store.ts"],"nodes":5}}}"#,
    ] { assert!(tool_text(&rpc(&f,&[line])[0]).1); }
}

#[test]
fn symbol_uses_instance_evidence_between_helpers_and_marks_leaf_types() {
    let f=Fixture::new();
    f.write("store.js",r#"export class Store {
  save() {}
  flush() { this.save(); }
}
export const sync = () => new Store().flush();
export function exposed() { new Store().save(); }
function internal() { new Store().save(); }
new Store().save();
"#);
    f.write("use.spec.js","import { sync as publish } from './store'; test('works', () => publish());");
    f.write("shadow.spec.js","import { sync } from './store'; function shadow(sync) { sync(); }");
    f.write("receiver.spec.js","import { Store } from './store'; const x = new Store(); test('ok', () => x.flush());");
    f.write("fake.spec.js","import './store'; const x = {flush() {}}; test('no', () => x.flush());");
    f.commit("instance chain");
    let raw=f.run(&["brief","store.js","--symbol","Store.save","--json"]);
    let result=json::parse(&raw).unwrap();
    let paths=result.get("testPaths").unwrap().as_arr().unwrap();
    assert_eq!(paths.len(),2,"{paths:?}");
    assert_eq!(paths[0].get("path"),Some(&Json::str("receiver.spec.js")));
    assert_eq!(paths[1].get("path"),Some(&Json::str("use.spec.js")));
    assert_eq!(paths[1].get("hops"),Some(&Json::num(3)));
    let nodes=result.get("nodes").unwrap().as_arr().unwrap();
    for (name,leaf) in [("module","entry"),("internal","no-known-caller"),("exposed","external"),("test","test")] {
        assert!(nodes.iter().any(|n| n.get("name")==Some(&Json::str(name)) && n.get("leaf")==Some(&Json::str(leaf))),"{name}");
    }
}

#[test]
fn symbol_rejects_destructured_or_rebound_imported_helpers() {
    let f = Fixture::new();
    f.write("store.ts", "export class Store { save() {} }");
    f.write("logic.ts", "import {Store} from './store'; export function forward() { new Store().save() }");
    for (name, body) in [
        ("param", "function fake({forward}: any) { forward() }"),
        ("alias", "function fake({a:forward}: any) { forward() }"),
        ("arrow", "const fake = ([forward]) => forward()"),
        ("destructure", "function fake() { const { forward } = other; forward() }"),
    ] {
        f.write(&format!("{name}.spec.ts"), &format!("import {{forward}} from './logic'; {body}"));
    }
    f.write("good.spec.ts", "import {forward} from './logic'; it('case', () => forward())");
    f.commit("shadowed function imports");
    let output = json::parse(&f.run(&["brief", "store.ts", "--symbol", "Store.save", "--json"])).unwrap();
    let paths = output.get("testPaths").unwrap().as_arr().unwrap();
    assert_eq!(paths.len(), 1, "{paths:?}");
    assert_eq!(paths[0].get("path"), Some(&Json::str("good.spec.ts")));
}

#[test]
fn symbol_separates_test_file_evidence_from_inline_blocks_and_rejects_fake_runners() {
    let f = Fixture::new();
    f.write("store.ts", "export class Store { save() {} }");
    f.write("source.ts", r#"import {Store} from './store';
function it(a,b){ b() }
it('not a test', () => new Store().save());
function fake({test}: any) { test('neither', () => new Store().save()) }
"#);
    f.write("real.spec.ts", r#"import {Store} from './store';
function helper() { new Store().save() }
it('legit', () => { helper(); helper() })
"#);
    f.commit("local test runner names");
    let output = json::parse(&f.run(&["brief", "store.ts", "--symbol", "Store.save", "--json"])).unwrap();
    let paths = output.get("testPaths").unwrap().as_arr().unwrap();
    assert_eq!(paths.len(), 2, "{paths:?}");
    assert!(paths.iter().all(|p| p.get("path")==Some(&Json::str("real.spec.ts"))));
    let counts=output.get("counts").unwrap();
    assert_eq!(counts.get("testBlocks"),Some(&Json::num(1)));
    assert_eq!(counts.get("otherTestNodes"),Some(&Json::num(1)));
}
