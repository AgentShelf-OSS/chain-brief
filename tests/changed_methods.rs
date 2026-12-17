//! Cost evidence on synthetic git histories.
use chain_brief::json::{self, Json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Fixture {
    fn new() -> Self {
        let f = Self(std::env::temp_dir().join(format!(
            "cost-meth-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        )));
        fs::create_dir(&f.0).unwrap();
        f.git(&["init", "-q"]);
        f
    }
    fn git(&self, args: &[&str]) -> String {
        let o = Command::new("git")
            .current_dir(&self.0)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().into()
    }
    fn commit(&self) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "fixture"]);
        self.git(&["rev-parse", "HEAD"])
    }
    fn write(&self, path: &str, body: &str) {
        fs::write(self.0.join(path), body).unwrap();
    }
    fn run(&self, args: &[&str]) -> Json {
        let o = Command::new(env!("CARGO_BIN_EXE_chain-brief"))
            .current_dir(&self.0)
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        json::parse(&String::from_utf8(o.stdout).unwrap()).unwrap()
    }
    fn impact(&self) -> Json {
        self.run(&["cost", "--base", "HEAD", "--worktree", "--method-impact"])
    }
}
const CODE: &str = r#"export class Prices {
  total(rows, factor) {
    let sum = 0;
    for (const row of rows) {
      if (!row.active) continue;
      const amount = row.count * factor;
      if (amount > 10) sum += amount;
      else sum -= row.fee;
    }
    return Math.round(sum / Math.max(1, rows.length));
  }
}
"#;
fn arr<'a>(doc: &'a Json, key: &str) -> &'a [Json] {
    doc.get(key).unwrap().as_arr().unwrap()
}

#[test]
fn changed_copy_without_cost_delta() {
    let f = Fixture::new();
    for p in ["a.ts", "b.ts"] {
        f.write(p, CODE);
    }
    f.commit();
    f.write("a.ts", &CODE.replace("> 10", "> 11"));
    let doc = f.impact();
    let rows = arr(&doc, "changedSymbols");
    assert_eq!(rows.len(), 1);
    let twins = arr(&rows[0], "untouchedTwins");
    assert_eq!(twins.len(), 1);
    assert_eq!(twins[0].get("path").unwrap().as_str(), Some("b.ts"));
    assert_eq!(rows[0].get("before"), rows[0].get("after"));
    f.write("b.ts", &CODE.replace("> 10", "> 12"));
    let doc = f.impact();
    let both = arr(&doc, "changedSymbols");
    assert_eq!(both.len(), 2);
    assert!(both.iter().all(|r| arr(r, "untouchedTwins").is_empty()));
    assert_eq!(doc.get("comparisonPasses").unwrap().as_f64(), Some(1.));
}

#[test]
fn committed_snapshot_rename_delete_add_and_skip() {
    let f = Fixture::new();
    for path in ["old.ts", "copy.ts", "ignored.spec.ts"] {
        f.write(path, CODE);
    }
    // Give Git a unique source for the rename even though two paths disappear.
    f.write("gone.js", "function departing() { return false; }\n");
    let base = f.commit();
    f.git(&["mv", "old.ts", "new.ts"]);
    f.write("new.ts", &CODE.replace("> 10", "> 11"));
    f.write("ignored.spec.ts", &CODE.replace("> 10", "> 11"));
    f.write("added.js", "function greet() { return 3; }\n");
    fs::remove_file(f.0.join("gone.js")).unwrap();
    let head = f.commit();
    f.write("copy.ts", "// gone from worktree\n");
    f.write("new.ts", "// gone from worktree\n");
    let doc = f.run(&["cost", "--method-impact", "--base", &base, "--head", &head]);
    let rows = arr(&doc, "changedSymbols");
    assert_eq!(rows.len(), 3, "{}", doc.pretty());
    let paths: Vec<_> = rows
        .iter()
        .map(|r| r.get("path").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(paths, ["added.js", "gone.js", "new.ts"]);
    assert_eq!(rows[0].get("before"), Some(&Json::Null));
    assert_eq!(rows[1].get("after"), Some(&Json::Null));
    assert_eq!(
        rows[2]
            .get("beforeSymbol")
            .unwrap()
            .get("path")
            .unwrap()
            .as_str(),
        Some("old.ts")
    );
    assert_eq!(
        arr(&rows[2], "untouchedTwins")[0]
            .get("path")
            .unwrap()
            .as_str(),
        Some("copy.ts")
    );
}

#[test]
fn changes_outside_bodies_and_plain_commands_do_no_comparison() {
    let f = Fixture::new();
    f.write("a.ts", CODE);
    f.commit();
    for body in [
        CODE.to_string(),
        format!("import 'x';\n{CODE}"),
        format!("{CODE}const other=3;\n"),
    ] {
        f.write("a.ts", &body);
        let doc = f.impact();
        assert_eq!(arr(&doc, "changedSymbols").len(), 0, "{}", doc.pretty());
        assert_eq!(doc.get("comparisonPasses").unwrap().as_f64(), Some(0.));
    }
    for args in [
        vec!["brief", "a.ts"],
        vec!["cost", "--base", "HEAD", "--worktree"],
    ] {
        let doc = f.run(&args);
        assert!(doc.get("changedSymbols").is_none() && doc.get("comparisonPasses").is_none());
    }
}

#[test]
fn structural_change_and_same_file_untouched_copy() {
    let f = Fixture::new();
    let copies = format!("{CODE}{}", CODE.replace("Prices", "Costs"));
    f.write("a.ts", &copies);
    f.commit();
    f.write("a.ts", &copies.replacen("> 10", "> 11", 1));
    let doc = f.impact();
    let rows = arr(&doc, "changedSymbols");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        arr(&rows[0], "untouchedTwins")[0]
            .get("line")
            .unwrap()
            .as_f64(),
        Some(14.)
    );
    f.write(
        "a.ts",
        &copies.replacen(
            "sum += amount;",
            "{ for (const fee of row.fees) sum += fee; }",
            1,
        ),
    );
    let doc = f.impact();
    let row = &arr(&doc, "changedSymbols")[0];
    assert_eq!(row.get("verdict").unwrap().as_str(), Some("degraded"));
    assert!(arr(row, "reasons")
        .iter()
        .any(|x| x.as_str().unwrap().contains("nesting")));
}

#[test]
fn untracked_code_and_only_file_filter_exclude_all_edits_from_twins() {
    let f = Fixture::new();
    f.write("a.ts", CODE);
    f.commit();
    f.write("a.ts", &CODE.replace("> 10", "> 11"));
    f.write("b.ts", CODE);
    f.write("allow", "a.ts\n");
    let doc = f.impact();
    assert_eq!(arr(&doc, "changedSymbols").len(), 2);
    let doc = f.run(&[
        "cost",
        "--base",
        "HEAD",
        "--worktree",
        "--method-impact",
        "--only",
        "allow",
    ]);
    let rows = arr(&doc, "changedSymbols");
    assert_eq!(rows.len(), 1);
    assert!(arr(&rows[0], "untouchedTwins").is_empty());
}

#[test]
fn divergence_and_malformed_code_remain_conservative() {
    let f = Fixture::new();
    for path in ["one.ts", "two.ts"] {
        f.write(path, CODE);
    }
    f.commit();
    f.write(
        "one.ts",
        "export class Prices {\n  total(rows) { return rows.length; }\n}\n",
    );
    let doc = f.impact();
    assert!(arr(&arr(&doc, "changedSymbols")[0], "untouchedTwins").is_empty());
    f.write("one.ts", "class Oops {\n");
    let doc = f.impact();
    assert_eq!(doc.get("incomplete"), Some(&Json::Bool(true)));
    assert!(arr(&doc, "changedSymbols").is_empty());
}

#[test]
fn adjacent_method_literal_change_and_pure_rename() {
    let f = Fixture::new();
    let input = "/* ñ */ export class A { x() { return 'x' } y() { return 'y' } }\n";
    f.write("first.ts", input);
    f.commit();
    f.git(&["mv", "first.ts", "second.ts"]);
    assert_eq!(arr(&f.impact(), "changedSymbols").len(), 0);
    f.commit(); // A one-line rewrite would otherwise be a delete and add in Git.
    f.write("second.ts", &input.replace("'y'", "'z'"));
    let doc = f.impact();
    let rows = arr(&doc, "changedSymbols");
    assert_eq!(rows.len(), 1, "{}", doc.pretty());
    assert_eq!(rows[0].get("name").unwrap().as_str(), Some("y"));
}

#[test]
fn many_edits_still_have_one_pass() {
    let f = Fixture::new();
    for i in 0..12 {
        f.write(&format!("copy-{i}.ts"), CODE);
    }
    let base = f.commit();
    for i in 0..12 {
        f.write(
            &format!("copy-{i}.ts"),
            &CODE.replace("> 10", &format!("> {}", i + 20)),
        );
    }
    let head = f.commit();
    let doc = f.run(&["cost", "--method-impact", "--base", &base, "--head", &head]);
    let rows = arr(&doc, "changedSymbols");
    assert_eq!(rows.len(), 12);
    assert!(rows.iter().all(|r| arr(r, "untouchedTwins").is_empty()));
    assert_eq!(doc.get("comparisonPasses").unwrap().as_f64(), Some(1.));
    assert_eq!(doc.get("incomplete"), Some(&Json::Bool(true))); // bounded pair presentation
}
