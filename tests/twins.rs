//! All code is synthetic and all repositories live in the lane's scratch folder.
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use chain_brief::json::{self, Json};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture { root: PathBuf }
impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp/claude-1000/cb-lanes/twins-scratch").join(format!("test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&root).unwrap();
        let found = Self { root };
        found.git(&["init", "-q"]);
        found
    }
    fn write(&self, path: &str, body: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    fn git(&self, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(&self.root).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    fn stage(&self) { self.git(&["add", "-A"]); }
    fn run(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_chain-brief")).current_dir(&self.root).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }
    fn json(&self, paths: &[&str]) -> Json {
        let mut args = vec!["twins", "--json"];
        args.extend_from_slice(paths);
        json::parse(&self.run(&args)).unwrap()
    }
}
impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }
fn groups(value: &Json) -> &[Json] { value.get("groups").unwrap().as_arr().unwrap() }
fn pairs(value: &Json) -> Vec<&Json> {
    groups(value).iter().flat_map(|group| group.get("pairs").unwrap().as_arr().unwrap()).collect()
}
fn service(name: &str, tweak: usize) -> String {
    let mut text = format!("import {{ Dependency }} from './unused';\nexport class {name} {{\n async collect{tweak}(items) {{\n let answer = [];\n");
    for at in 0..12 {
        text.push_str(&format!("if (items.length > {at}) {{ for (const entry of items) {{ if (entry.active && entry.amount > {at}) answer.push(await this.store.lookup(entry.code)); }} }}\n"));
    }
    if tweak == 5 { text.push_str("answer = answer.slice();\n"); }
    text.push_str("return answer.filter(item => item !== null);\n}\n}\n");
    text
}

#[test]
fn six_renamed_services_are_one_group_and_have_evidence() {
    let f = Fixture::new();
    for n in 0..6 { f.write(&format!("feature{n}/service.ts"), &service(&format!("Service{n}"), n)); }
    f.stage();
    let value = f.json(&[]);
    assert_eq!(value.get("schema").unwrap().as_f64(), Some(1.0));
    assert_eq!(groups(&value).len(), 1, "{}", value.pretty());
    assert_eq!(groups(&value)[0].get("files").unwrap().as_arr().unwrap().len(), 6);
    assert_eq!(pairs(&value).len(), 15);
    for pair in pairs(&value) {
        assert!(pair.get("structure").unwrap().as_f64().unwrap() > 94.0);
        let spans = pair.get("spans").unwrap().as_arr().unwrap();
        assert!(!spans.is_empty() && spans.len() <= 3);
    }
    let path = f.json(&["feature0"]);
    assert_eq!(pairs(&path).len(), 5);
}

#[test]
fn names_distinguish_renaming_and_identical_blobs_share_cache() {
    let f = Fixture::new();
    let body = "export function calculate(values) {\n let total = 0;\n for (const value of values) {\n if (value.enabled) { total += value.amount; } else { total -= value.penalty; }\n }\n return total / values.length;\n}\n";
    f.write("a.ts", body);
    f.write("b.ts", &body.replace("calculate", "summarize").replace("values", "rows").replace("value", "row").replace("total", "balance").replace("enabled", "active").replace("amount", "weight").replace("penalty", "fee").replace("length", "size"));
    f.write("copy.ts", body);
    f.stage();
    let first = f.json(&[]);
    let renamed = pairs(&first).into_iter().find(|pair| pair.get("b").unwrap().as_str() == Some("b.ts")).unwrap();
    assert_eq!(renamed.get("structure").unwrap().as_f64(), Some(100.0));
    assert!(renamed.get("names").unwrap().as_f64().unwrap() < 30.0, "{}", renamed.pretty());
    assert!(pairs(&first).iter().any(|p| p.get("identicalBlob").unwrap().as_bool() == Some(true)));
    let second = f.json(&[]);
    assert_eq!(second.get("stats").unwrap().get("read").unwrap().as_f64(), Some(0.0));
    assert_eq!(second.get("stats").unwrap().get("fromCache").unwrap().as_f64(), Some(3.0));
    f.write("b.ts", "export const tiny = 1;");
    assert_eq!(pairs(&f.json(&[])).len(), 1, "dirty file must be reread");
    fs::write(f.root.join(".git/chain-brief/twins"), "corrupt").unwrap();
    let rebuilt = f.json(&[]);
    assert!(rebuilt.get("stats").unwrap().get("read").unwrap().as_f64().unwrap() >= 2.0);
}

#[test]
fn boilerplate_imports_and_unrelated_logic_are_not_twins() {
    let f = Fixture::new();
    let imports = "import { FrameworkController, FrameworkRequest, FrameworkResponse } from 'framework';\n".repeat(100);
    f.write("a.ts", &format!("{imports}\n{}", service("ControllerA", 0)));
    f.write("b.ts", &format!("{imports}\nexport function transform(source) {{\n{}\nreturn source;\n}}\n",
        "source = source.slice().reverse().join('-').split(':').map(x => x.trim());\n".repeat(30)));
    f.stage();
    assert!(groups(&f.json(&[])).is_empty());
}

#[test]
fn about_eighty_percent_shared_tokens_give_about_eighty_percent_scores() {
    let f = Fixture::new();
    // Shared block: 30 tokens, left tail: 24, right tail: 27.
    // Expected token Dice = 4800 / (4800 + 600 + 675) = 79.01%.
    // Winnowing samples those runs, so allow ten percentage points either way.
    let expected = 100.0 * (2.0 * 80.0 * 30.0) / (2.0 * 80.0 * 30.0 + 25.0 * 24.0 + 25.0 * 27.0);
    let shared = "if (input.active) { output.push(input.value * factor + offset); } else { output.pop(); }\n".repeat(80);
    let left = "while (queue.length) { let item = queue.shift(); queue.push(item); }\n".repeat(25);
    let right = "try { record.update(field, source); record.flush(); } catch (error) { throw error; }\n".repeat(25);
    f.write("a.ts", &format!("export function run(input) {{\n{shared}{left}\n}}\n"));
    f.write("b.ts", &format!("export function run(input) {{\n{shared}{right}\n}}\n"));
    f.stage();
    let value = f.json(&["--min", "60"]);
    let found = pairs(&value);
    assert_eq!(found.len(), 1, "{}", value.pretty());
    for key in ["structure", "names"] {
        let score = found[0].get(key).unwrap().as_f64().unwrap();
        assert!((score - expected).abs() < 10.0, "{key} {score}, expected near {expected}");
        eprintln!("{key}: {score:.2}% (constructed token share {expected:.2}%)");
    }
}

#[test]
fn duplicate_data_shapes_and_skips_and_hostile_inputs() {
    let f = Fixture::new();
    let shape = "export interface TransferRecord {\n identifier: string;\n label: string;\n amount: number;\n currency: string;\n created: Date;\n approved: boolean;\n tags: string[];\n metadata: Record<string, string>;\n}\n";
    f.write("a.ts", shape);
    f.write("b.ts", &shape.replace("TransferRecord", "RequestRecord"));
    f.write("a.spec.ts", shape);
    f.write("fixtures/shape.ts", shape);
    f.write("huge.ts", &"(".repeat(1_000_001));
    f.write("hostile.ts", &"/*".repeat(500_000));
    f.write("other.py", shape);
    f.stage();
    let value = f.json(&[]);
    assert_eq!(pairs(&value).len(), 1, "{}", value.pretty());
    assert_eq!(groups(&value)[0].get("files").unwrap().as_arr().unwrap().len(), 2);
    assert!(f.run(&["twins", "unknown.ts"]).contains("No comparable source"));
}

#[test]
fn mcp_offers_and_calls_twins() {
    let f = Fixture::new();
    f.write("a.ts", &service("Alpha", 0));
    f.write("b.ts", &service("Beta", 1));
    f.stage();
    let mut child = Command::new(env!("CARGO_BIN_EXE_chain-brief")).current_dir(&f.root).arg("mcp")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"twins\",\"arguments\":{\"paths\":[\"a.ts\"],\"min\":80}}}\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let replies: Vec<Json> = text.lines().map(|line| json::parse(line).unwrap()).collect();
    assert!(replies[0].compact().contains("\"twins\""));
    let result = replies[1].get("result").unwrap();
    assert_eq!(result.get("isError").unwrap().as_bool(), Some(false));
    assert!(result.compact().contains("structure 100.0%"));
}

#[test]
fn invalid_percentages_fail_and_fingerprint_settings_invalidate_cache() {
    let f = Fixture::new();
    f.write("a.ts", &service("Alpha", 0));
    f.write("b.ts", &service("Beta", 1));
    f.stage();
    f.json(&[]);
    for value in ["0", "101", "NaN", "infinity", "-1", "wrong"] {
        let output = Command::new(env!("CARGO_BIN_EXE_chain-brief")).current_dir(&f.root).args(["twins", "--min", value]).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
    }
    f.write("chain-brief.json", "{\"twinsK\":16}");
    let changed = f.json(&[]);
    assert_eq!(changed.get("stats").unwrap().get("read").unwrap().as_f64(), Some(2.0));
    let warm = f.json(&[]);
    assert_eq!(warm.get("stats").unwrap().get("read").unwrap().as_f64(), Some(0.0));
    let cache = f.root.join(".git/chain-brief/twins");
    let mut bytes = fs::read(&cache).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(cache, bytes).unwrap();
    let corrupt = f.json(&[]);
    assert_eq!(corrupt.get("stats").unwrap().get("read").unwrap().as_f64(), Some(2.0));
}

#[test]
fn safety_caps_are_reported_but_identical_blobs_still_match() {
    let f = Fixture::new();
    let body = format!("export function run(v) {{\n{}return v;\n}}\n", "v.push(v.pop());\n".repeat(12_000));
    f.write("a.ts", &body);
    f.write("b.ts", &body);
    f.stage();
    for _ in 0..2 {
        let value = f.json(&[]);
        assert_eq!(value.get("stats").unwrap().get("limited").unwrap().as_bool(), Some(true));
        assert_eq!(value.get("stats").unwrap().get("skipped").unwrap().as_f64(), Some(2.0));
        let found = pairs(&value);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].get("structure").unwrap().as_f64(), Some(100.0));
        assert_eq!(found[0].get("identicalBlob").unwrap().as_bool(), Some(true));
    }
}
