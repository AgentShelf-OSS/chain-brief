//! Java end-to-end behavior against synthetic, throwaway git repositories.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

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
        let home = std::env::temp_dir().join(format!("chain-brief-java-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let root = home.join("repo");
        fs::create_dir_all(&root).unwrap();
        let fixture = Fixture {
            home: fs::canonicalize(&home).unwrap(),
            root: fs::canonicalize(&root).unwrap(),
        };
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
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

    fn run(&self, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_chain-brief"))
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "chain-brief {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    }

    fn edges(&self) -> Vec<(String, String)> {
        self.run(&["scan", "--edges"])
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }
}

const BEFORE: &str = "package demo;
public class Depot {
    void fetch() { for (Item item : items) items.contains(item); }
    int stable() { return 1; }
    void grow() { for (Item item : items) consume(item); }
}
";

#[test]
fn java_graph_brief_cost_and_unread_share_the_cli_contract() {
    let fixture = Fixture::new();
    fixture.write("source/Depot.java", BEFORE);
    fixture.write(
        "routes/Route.java",
        "package routes; import demo.Depot; import java.util.List; class Route { Depot depot; }",
    );
    fixture.write(
        "tests/src/test/java/DepotCheck.java",
        "package checks; import demo.Depot; class DepotCheck { Depot depot; }",
    );
    fixture.write("cycles/Left.java", "package cycle; class Left { Right next; }");
    fixture.write("cycles/Right.java", "package cycle; class Right { Left next; }");
    let base = fixture.commit("start");
    let expected = [
        ("cycles/Left.java", "cycles/Right.java"),
        ("cycles/Right.java", "cycles/Left.java"),
        ("routes/Route.java", "source/Depot.java"),
        ("tests/src/test/java/DepotCheck.java", "source/Depot.java"),
    ]
    .map(|(a, b)| (a.to_string(), b.to_string()));
    assert_eq!(fixture.edges(), expected);
    let summary = fixture.run(&["scan"]);
    assert!(
        summary.contains("5 files (java 5), 4 import edges, 1 import cycles (largest 2 files)"),
        "{summary}"
    );
    let brief = fixture.run(&["brief", "source/Depot.java"]);
    assert!(brief.contains("- Reach: 1 file(s) import it"), "{brief}");
    assert!(brief.contains("- Nearest tests: `tests/src/test/java/DepotCheck.java`."), "{brief}");
    assert!(brief.contains("- Already costly: `Depot.fetch`"), "{brief}");
    fixture.write(
        "source/Depot.java",
        &BEFORE.replace(
            "for (Item item : items) consume(item);",
            "for (Item item : items) for (Item other : items) consume(item);",
        ),
    );
    fixture.write("source/Broken.java", "package demo; class Broken { void broken() { (] } }");
    fixture.commit("nested");
    let cost = fixture.run(&["cost", "--base", &base]);
    assert!(cost.contains("1 function(s) costlier, 0 cheaper, 1 file(s) measured, 1 unread"), "{cost}");
    assert!(cost.contains("Depot.grow: iteration nesting 1 -> 2"), "{cost}");
    assert!(!cost.contains("Depot.stable") && !cost.contains("Depot.fetch"), "{cost}");
    assert!(cost.contains("- unread: source/Broken.java"), "{cost}");
}

#[test]
fn declarations_resolve_independent_of_layout_and_wildcards_are_selective() {
    let fixture = Fixture::new();
    fixture.write("flat/A.java", "package one; public class A { public static class Inner {} } class Extra {}");
    fixture.write("flat/B.java", "package one; interface B {}");
    fixture.write("flat/Unused.java", "package one; record Unused(int x) {}");
    fixture.write("flat/Static.java", "package helpers; class Static {}");
    fixture.write(
        "use/Explicit.java",
        "package use; import one.A.Inner; import static helpers.Static.member; import static helpers.Static.*; class Explicit { Inner value; }",
    );
    fixture.write("use/Wild.java", "package use; import one.*; class Wild { A value; B other; Extra extra; }");
    fixture.write("flat/Peer.java", "package one; class Peer { B value; }");
    fixture.write("other/B.java", "package other; class B {}");
    fixture.write("use/Ambiguous.java", "package use; import one.*; import other.*; class Ambiguous { B value; }");
    fixture.write(
        "use/External.java",
        "package use; import java.util.List; import third.party.Other; class External { List value; Other other; }",
    );
    fixture.write("use/Shadow.java", "package one; import other.B; class Shadow { B value; }");
    fixture.commit("types");
    let expected = [
        ("flat/Peer.java", "flat/B.java"),
        ("use/Explicit.java", "flat/A.java"),
        ("use/Explicit.java", "flat/Static.java"),
        ("use/Shadow.java", "other/B.java"),
        ("use/Wild.java", "flat/A.java"),
        ("use/Wild.java", "flat/B.java"),
    ]
    .map(|(a, b)| (a.to_string(), b.to_string()));
    assert_eq!(fixture.edges(), expected);
}

#[test]
fn duplicate_targets_and_excess_wildcards_have_bounded_conservative_resolution() {
    let fixture = Fixture::new();
    for at in 0..30 {
        fixture.write(&format!("modules/{at:02}/A.java"), "package one; class A {}");
    }
    fixture.write("use/Direct.java", "package use; import one.A; class Direct { A value; }");
    let mut source = String::from("package use; import one.*;");
    for at in 0..64 {
        source.push_str(&format!("import other{at}.*;"));
    }
    source.push_str("class Excess { A value; }");
    fixture.write("use/Excess.java", &source);
    fixture.write("ignore.ts", "export class A {}");
    fixture.commit("bounds");
    let edges = fixture.edges();
    assert!(edges.is_empty(), "{edges:?}");
}

#[test]
fn qualified_and_shadowed_names_never_link_to_an_unrelated_package_type() {
    let fixture = Fixture::new();
    fixture.write("p/Target.java", "package p; class Target {}");
    fixture.write("q/Target.java", "package q; class Target {}");
    fixture.write("p/Qualified.java", "package p; class Qualified { q.Target value; }");
    fixture.write("p/Local.java", "package p; class Local { class Target {} Target value; }");
    fixture.commit("qualification");
    assert_eq!(fixture.edges(), [("p/Qualified.java".to_string(), "q/Target.java".to_string())]);
}

#[test]
fn declared_generic_parameters_do_not_resolve_to_package_types() {
    let fixture = Fixture::new();
    fixture.write("p/Target.java", "package p; class Target {}");
    fixture.write("p/Bound.java", "package p; interface Bound {}");
    fixture.write("p/Use.java", "package p; class Use<Target extends Bound> { Target value; }");
    fixture.write(
        "p/Methods.java",
        "package p; class Methods { <Target> void m() { Target value; } public <Target> Target n(Target value) { return value; } }",
    );
    fixture.write(
        "p/Annotated.java",
        "package p; class Annotated { @Anno(value=1) <Target> void m() { Target value; } @meta.Anno <Target> void n() { Target value; } }",
    );
    fixture.commit("generic declarations");
    assert_eq!(fixture.edges(), [("p/Use.java".to_string(), "p/Bound.java".to_string())]);
}

#[test]
fn duplicate_qualified_types_are_unresolved_in_every_import_form() {
    let fixture = Fixture::new();
    fixture.write("a/Target.java", "package p; class Target {}");
    fixture.write("b/Target.java", "package p; class Target {}");
    fixture.write("Direct.java", "import p.Target; class Direct { Target value; }");
    fixture.write("Nested.java", "import p.Target.Inner; class Nested { Inner value; }");
    fixture.write("Static.java", "import static p.Target.member; class Static {}");
    fixture.write("Qualified.java", "class Qualified { p.Target value; }");
    fixture.write("Wild.java", "import p.*; class Wild { Target value; }");
    fixture.write("Same.java", "package p; class Same { Target value; }");
    fixture.commit("duplicate types");
    assert!(fixture.edges().is_empty());
}

#[test]
fn incomplete_java_lexemes_are_reported_unread_by_the_cli() {
    let fixture = Fixture::new();
    fixture.write("Keep.java", "class Keep { void f() {} }");
    let base = fixture.commit("balanced");
    for (file, suffix) in [("Comment.java", "/*"), ("String.java", "\"unfinished"), ("Text.java", "\"\"\"\nunfinished")] {
        fixture.write(file, &format!("class {} {{ void f() {{}} }}\n{suffix}", file.trim_end_matches(".java")));
    }
    fixture.commit("incomplete lexemes");
    let cost = fixture.run(&["cost", "--base", &base]);
    assert!(cost.contains("0 file(s) measured, 3 unread"), "{cost}");
    for file in ["Comment.java", "String.java", "Text.java"] {
        assert!(cost.contains(&format!("- unread: {file}")), "{cost}");
    }
}
