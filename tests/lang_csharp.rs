//! Synthetic C# repositories exercise the real command-line graph and reports.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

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
        let home = std::env::temp_dir().join(format!("chain-brief-csharp-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let root = home.join("repo");
        fs::create_dir_all(&root).unwrap();
        let fixture = Fixture { home: fs::canonicalize(&home).unwrap(), root: fs::canonicalize(&root).unwrap() };
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C").arg(&self.root)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
            .args(args).output().unwrap();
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
        let output = Command::new(env!("CARGO_BIN_EXE_chain-brief")).current_dir(&self.root).args(args).output().unwrap();
        assert!(output.status.success(), "chain-brief {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    }

    fn edges(&self) -> Vec<(String, String)> {
        self.run(&["scan", "--edges"]).split_terminator('\n').filter_map(|line| line.split_once('\t')).map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }
}

const BEFORE: &str = "namespace Store;\npublic class Depot {\n public async Task Fetch() { foreach (var item in items) { await Send(item); } }\n public int Still() => 1;\n}\n";
const AFTER: &str = "namespace Store;\npublic class Depot {\n public async Task Fetch() { foreach (var item in items) { foreach (var part in parts) { await Send(part); } } }\n public int Still() => 2;\n}\n";

#[test]
fn graph_brief_and_cost_share_csharp_semantics() {
    let fixture = Fixture::new();
    fixture.write("src/Depot.cs", BEFORE);
    fixture.write("src/Route.cs", "using Store; using System.Text; namespace Api; class Route { Depot depot; StringBuilder external; }");
    fixture.write("src/Unused.cs", "namespace Store; class Unused {}");
    fixture.write("tests/DepotTests.cs", "using Store; namespace Checks; class DepotTests { Depot depot; }");
    fixture.write("cycle/A.cs", "using Cycle; namespace Cycle; class A { B other; }");
    fixture.write("cycle/B.cs", "namespace Cycle { class B { A other; } }");
    let base = fixture.commit("start");
    let edges = fixture.edges();
    assert_eq!(edges, vec![
        ("cycle/A.cs".to_string(), "cycle/B.cs".to_string()),
        ("cycle/B.cs".to_string(), "cycle/A.cs".to_string()),
        ("src/Route.cs".to_string(), "src/Depot.cs".to_string()),
        ("tests/DepotTests.cs".to_string(), "src/Depot.cs".to_string()),
    ]);
    let scan = fixture.run(&["scan"]);
    assert!(scan.contains("6 files (csharp 6), 4 import edges, 1 import cycles (largest 2 files)"), "{scan}");
    let brief = fixture.run(&["brief", "src/Depot.cs"]);
    assert!(brief.contains("Reach: 1 file(s) import it"), "{brief}");
    assert!(brief.contains("1 test file(s) on that chain"), "{brief}");
    assert!(brief.contains("Nearest tests: `tests/DepotTests.cs`"), "{brief}");
    assert!(brief.contains("Already costly: `Depot.Fetch`") && brief.contains("1 await(s) in a loop"), "{brief}");
    fixture.write("src/Depot.cs", AFTER);
    fixture.write("src/Broken.cs", "class Broken { void M() { return (value; } }");
    fixture.write("src/Auto.g.cs", "class Auto { void M() { for(;;) await Send(); } }");
    fixture.commit("deeper");
    let cost = fixture.run(&["cost", "--base", &base]);
    assert!(cost.contains("1 function(s) costlier, 0 cheaper, 1 file(s) measured, 1 unread"), "{cost}");
    assert!(cost.contains("Depot.Fetch: iteration nesting 1 -> 2"), "{cost}");
    assert!(!cost.contains("Depot.Still") && cost.contains("- unread: src/Broken.cs"), "{cost}");
}

#[test]
fn aliases_static_global_parent_scopes_partials_and_ambiguity_are_precise() {
    let fixture = Fixture::new();
    for (path, body) in [
        ("types/One.cs", "namespace Lib; public class One {}"),
        ("types/Two.cs", "namespace Lib; public class Two {}"),
        ("types/P1.cs", "namespace Lib; public partial class Split {}"),
        ("types/P2.cs", "namespace Lib; public partial class Split {}"),
        ("types/Dup1.cs", "namespace Bad; class Duplicate {}"),
        ("types/Dup2.cs", "namespace Bad; class Duplicate {}"),
        ("types/Other.cs", "namespace Other; class One {}"),
        ("types/Global.cs", "namespace Shared; class Everywhere {}"),
        ("Global.cs", "global using Shared;"),
        ("Alias.cs", "using Alias = global::Lib.One; class AliasUser {}"),
        ("Static.cs", "using static Lib.Two; class StaticUser {}"),
        ("Parent.cs", "namespace Lib.Child; class ParentUser { One item; }"),
        ("Partial.cs", "using Lib; class PartialUser { Split item; }"),
        ("Ambiguous.cs", "using Lib; using Other; class AmbiguousUser { One item; }"),
        ("Duplicate.cs", "using Bad; class DuplicateUser { Duplicate item; }"),
        ("GlobalUser.cs", "class GlobalUser { Everywhere item; }"),
        ("Unmentioned.cs", "using Lib; class Unmentioned {}"),
        ("Mixed.ts", "export class One {}"),
    ] {
        fixture.write(path, body);
    }
    fixture.commit("start");
    assert_eq!(fixture.edges(), vec![
        ("Alias.cs".into(), "types/One.cs".into()),
        ("GlobalUser.cs".into(), "types/Global.cs".into()),
        ("Parent.cs".into(), "types/One.cs".into()),
        ("Partial.cs".into(), "types/P1.cs".into()),
        ("Partial.cs".into(), "types/P2.cs".into()),
        ("Static.cs".into(), "types/Two.cs".into()),
    ]);
}

#[test]
fn excessive_partial_fanout_is_rejected_instead_of_truncated() {
    let fixture = Fixture::new();
    for index in 0..21 {
        fixture.write(&format!("parts/P{index}.cs"), "namespace Lib; partial class Many {}");
    }
    fixture.write("User.cs", "using Lib; using Alias = Lib.Many; class User { Many field; }");
    fixture.commit("start");
    assert!(fixture.edges().is_empty());
}

#[test]
fn qualified_references_and_shadowed_names_never_link_to_unrelated_types() {
    let fixture = Fixture::new();
    for (path, body) in [
        ("Lib.cs", "namespace Lib; class Widget {}"),
        ("Other.cs", "namespace Other; class Widget {}"),
        ("Use.cs", "using Lib; class Use { Other.Widget value; }"),
        ("GlobalUse.cs", "using Lib; class GlobalUse { global::Other.Widget value; }"),
        ("Missing.cs", "using Lib; class Missing { Unknown.Widget value; }"),
        ("Nested.cs", "using Lib; class Nested { class Widget {} Widget value; }"),
        ("TopLevel.cs", "using Lib; namespace Local; class TopLevel { Widget value; } class Widget {}"),
        ("TypeParameter.cs", "using Lib; class TypeParameter<Widget> { Widget value; }"),
        ("MethodParameter.cs", "using Lib; class MethodParameter { void M<Widget>(Widget value) {} }"),
        ("Plain.cs", "using Lib; class Plain { Widget value; }"),
    ] {
        fixture.write(path, body);
    }
    fixture.commit("start");
    assert_eq!(fixture.edges(), vec![
        ("GlobalUse.cs".into(), "Other.cs".into()),
        ("Plain.cs".into(), "Lib.cs".into()),
        ("Use.cs".into(), "Other.cs".into()),
    ]);
    // The second run must keep the same behavior when facts come from cache.
    assert_eq!(fixture.edges().len(), 3);
}

#[test]
fn do_condition_scan_changes_cost_and_incomplete_lexemes_are_unread() {
    let fixture = Fixture::new();
    fixture.write("Condition.cs", "class C { void F() { do {} while (Ready()); } }");
    let base = fixture.commit("start");
    fixture.write("Condition.cs", "class C { void F() { do {} while (items.Contains(x)); } }");
    for (path, tail) in [
        ("Comment.cs", "/*"), ("String.cs", "\"unfinished"), ("Verbatim.cs", "@\"unfinished"),
        ("Raw.cs", "\"\"\"unfinished"), ("Char.cs", "'unfinished"), ("Interpolation.cs", "$\"unfinished {x}"),
    ] {
        fixture.write(path, &format!("class Broken {{ void F() {{}} }}\n{tail}"));
    }
    fixture.commit("change");
    let cost = fixture.run(&["cost", "--base", &base]);
    assert!(cost.contains("1 function(s) costlier, 0 cheaper, 1 file(s) measured, 6 unread"), "{cost}");
    assert!(cost.contains("C.F: iteration nesting 1 -> 2"), "{cost}");
    for path in ["Comment.cs", "String.cs", "Verbatim.cs", "Raw.cs", "Char.cs", "Interpolation.cs"] {
        assert!(cost.contains(&format!("- unread: {path}")), "{cost}");
    }
}
