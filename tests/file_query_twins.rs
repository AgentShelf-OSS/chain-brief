//! Synthetic query contracts for early file-candidate pruning.
use chain_brief::json::{self, Json};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp/claude-1000/cb-lanes/twins-scratch")
            .join(format!("file-query-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&root).unwrap();
        assert!(Command::new("git").args(["init", "-q"]).arg(&root).status().unwrap().success());
        Self(root)
    }

    fn write(&self, path: &str, source: &str) {
        fs::write(self.0.join(path), source).unwrap();
    }

    fn stage(&self) {
        assert!(Command::new("git").arg("-C").arg(&self.0)
            .args(["add", "-A"]).status().unwrap().success());
    }

    fn query(&self, paths: &[&str]) -> Json {
        let output = Command::new(env!("CARGO_BIN_EXE_chain-brief"))
            .current_dir(&self.0).args(["twins", "--files", "--json"])
            .args(paths).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        json::parse(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn pairs(value: &Json) -> BTreeMap<(String, String), String> {
    value.get("groups").unwrap().as_arr().unwrap().iter()
        .flat_map(|group| group.get("pairs").unwrap().as_arr().unwrap())
        .map(|pair| (
            (pair.get("a").unwrap().as_str().unwrap().into(),
             pair.get("b").unwrap().as_str().unwrap().into()),
            pair.pretty(),
        )).collect()
}

#[test]
fn multiple_query_paths_keep_each_qualifying_pair_with_unchanged_scores_and_spans() {
    let fixture = Fixture::new();
    let collection = r#"export function collect(rows) {
let total = 0;
for (const row of rows) {
    if (row.active) { total += row.amount; }
    else { total -= row.fee; }
}
return total / rows.length;
}"#;
    let decoding = r#"export function decode(input) {
try {
    const parsed = JSON.parse(input);
    switch (parsed.kind) {
    case "ready": return { value: parsed.payload, valid: true };
    case "retry": throw new Error(String(parsed.reason));
    default: return { value: null, valid: false };
    }
} catch (error) { return { message: String(error), valid: false }; }
}"#;
    fixture.write("a.ts", collection);
    fixture.write("b.ts", &collection.replace("collect", "summarize").replace("total", "balance"));
    fixture.write("z.ts", decoding);
    fixture.write("y.ts", &decoding.replace("decode", "parseEnvelope").replace("parsed", "envelope"));
    fixture.stage();
    let mut expected = pairs(&fixture.query(&["a.ts"]));
    expected.extend(pairs(&fixture.query(&["z.ts"])));
    assert!(expected.contains_key(&("a.ts".into(), "b.ts".into())));
    assert!(expected.contains_key(&("y.ts".into(), "z.ts".into())));
    for _ in 0..2 {
        assert_eq!(pairs(&fixture.query(&["a.ts", "z.ts"])), expected);
    }
}

#[test]
fn exact_blob_query_survives_when_all_shared_fingerprints_exceed_the_bucket_cap() {
    let fixture = Fixture::new();
    fixture.write("chain-brief.json", r#"{"twinsBucketCap":2}"#);
    let source = r#"export function collect(rows) {
let result = [];
for (const row of rows) {
    if (row.active && row.amount > 0) { result.push(row.amount); }
    else { result.push(-row.fee); }
}
return result.sort((left, right) => left - right);
}"#;
    fixture.write("a.ts", source);
    fixture.write("b.ts", source);
    fixture.write("c.ts", source);
    fixture.stage();
    for _ in 0..2 {
        let value = fixture.query(&["a.ts"]);
        let found = pairs(&value);
        assert_eq!(found.len(), 2, "{}", value.pretty());
        for encoded in found.values() {
            let pair = json::parse(encoded).unwrap();
            assert_eq!(pair.get("identicalBlob").unwrap().as_bool(), Some(true));
            assert_eq!(pair.get("structure").unwrap().as_f64(), Some(100.0));
        }
    }
}
