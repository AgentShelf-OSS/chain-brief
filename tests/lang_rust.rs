//! Synthetic Rust repositories exercise the complete CLI, without compiling fixture code.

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
    fn new() -> Self {
        let home = std::env::temp_dir().join(format!("chain-brief-rust-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let root = home.join("repo");
        fs::create_dir_all(&root).unwrap();
        let fixture = Self { home, root };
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
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().into()
    }
    fn write(&self, path: &str, body: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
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
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    }
    fn edges(&self) -> Vec<(String, String)> {
        let mut edges: Vec<_> = self
            .run(&["scan", "--edges"])
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(a, b)| (a.into(), b.into()))
            .collect();
        edges.sort();
        edges
    }
}

#[test]
fn rust_graph_brief_and_cost_use_real_cli_output() {
    let fixture = Fixture::new();
    fixture.write("Cargo.toml", "[package]\nname = \"synthetic-store\"\nversion = \"0.1.0\"\n");
    fixture.write("src/lib.rs", "pub mod leaf; mod a; mod b;\n");
    fixture.write(
        "src/leaf.rs",
        "pub async fn fetch() { for item in items { send(item).await; } }\npub fn stable() { answer(); }\n",
    );
    fixture.write("src/a.rs", "use crate::b::B;\n");
    fixture.write("src/b.rs", "use crate::a::A;\nuse std::collections::HashMap;\n");
    fixture.write("tests/smoke.rs", "use synthetic_store::leaf::fetch;\n");
    let base = fixture.commit("start");
    let mut expected: Vec<(String, String)> = [
        ("src/lib.rs", "src/leaf.rs"),
        ("src/lib.rs", "src/a.rs"),
        ("src/lib.rs", "src/b.rs"),
        ("src/a.rs", "src/b.rs"),
        ("src/b.rs", "src/a.rs"),
        ("tests/smoke.rs", "src/leaf.rs"),
    ]
    .into_iter()
    .map(|(a, b)| (a.into(), b.into()))
    .collect();
    expected.sort();
    assert_eq!(fixture.edges(), expected);
    let scan = fixture.run(&["scan"]);
    assert!(scan.contains("5 files (rust 5), 6 import edges, 1 import cycles (largest 2 files)"), "{scan}");
    let brief = fixture.run(&["brief", "src/leaf.rs"]);
    assert!(brief.contains("- Reach: 1 file(s) import it"), "{brief}");
    assert!(brief.contains("- Nearest tests: `tests/smoke.rs`."), "{brief}");
    assert!(brief.contains("- Already costly: `fetch`"), "{brief}");
    fixture.write(
        "src/leaf.rs",
        "pub async fn fetch() { for item in items { for part in item { send(part).await; } } }\npub fn stable() { answer(); }\n",
    );
    fixture.write("src/broken.rs", "fn broken() { [ }\n");
    fixture.commit("nested loop");
    let cost = fixture.run(&["cost", "--base", &base]);
    assert!(cost.contains("1 function(s) costlier, 0 cheaper"), "{cost}");
    assert!(cost.contains("fetch: iteration nesting 1 -> 2"), "{cost}");
    assert!(!cost.contains("stable"), "{cost}");
    assert!(cost.contains("- unread: src/broken.rs"), "{cost}");
}

#[test]
fn rust_module_layout_relative_paths_cross_crates_and_ambiguity() {
    let fixture = Fixture::new();
    fixture.write("Cargo.toml", "[package]\nname = \"local-app\"\n");
    fixture.write("src/lib.rs", "mod a; #[path = \"special.rs\"] mod chosen;\nmod ambiguous;\n");
    fixture.write("src/a.rs", "mod child; use self::child::C; use super::chosen::X;\n");
    fixture.write("src/a/child.rs", "use super::super::a::A; use other_lib::deep::D;\n");
    fixture.write("src/special.rs", "");
    fixture.write("src/ambiguous.rs", "");
    fixture.write("src/ambiguous/mod.rs", "");
    fixture.write("other/Cargo.toml", "[package]\nname = \"other-lib\"\n");
    fixture.write("other/src/lib.rs", "mod deep;\n");
    fixture.write("other/src/deep/mod.rs", "");
    fixture.write("examples/demo.rs", "use local_app::a::child::C; use crate::not_a_module::X;\n");
    fixture.commit("modules");
    let edges = fixture.edges();
    for (a, b) in [
        ("src/lib.rs", "src/a.rs"),
        ("src/lib.rs", "src/special.rs"),
        ("src/a.rs", "src/a/child.rs"),
        ("src/a.rs", "src/special.rs"),
        ("src/a/child.rs", "src/a.rs"),
        ("src/a/child.rs", "other/src/deep/mod.rs"),
        ("other/src/lib.rs", "other/src/deep/mod.rs"),
        ("examples/demo.rs", "src/a/child.rs"),
    ] {
        assert!(edges.iter().any(|(from, to)| from == a && to == b), "{a} -> {b}: {edges:?}");
    }
    assert!(!edges.iter().any(|(_, to)| to.contains("ambiguous")), "{edges:?}");
}

#[test]
fn groups_inline_modules_path_overrides_and_external_crates_are_conservative() {
    let fixture = Fixture::new();
    fixture.write("Cargo.toml", "[package]\nname = \"group-app\"\n");
    fixture.write(
        "src/lib.rs",
        r#"
        #[path = "actual.rs"] mod alias;
        mod nested { mod child; }
        mod a;
    "#,
    );
    fixture.write("src/actual.rs", "pub struct Item;\n");
    fixture.write("src/nested/child.rs", "pub struct C;\n");
    fixture.write(
        "src/a.rs",
        "use crate::{alias::{Item as Name, *}, nested::child::C};\nextern crate unknown;\nuse unknown::Item;\n",
    );
    fixture.write("examples/check.rs", "extern crate group_app;\nuse group_app::alias::Item;\n");
    fixture.commit("groups");
    let mut expected: Vec<(String, String)> = [
        ("src/lib.rs", "src/actual.rs"),
        ("src/lib.rs", "src/nested/child.rs"),
        ("src/lib.rs", "src/a.rs"),
        ("src/a.rs", "src/actual.rs"),
        ("src/a.rs", "src/nested/child.rs"),
        ("examples/check.rs", "src/lib.rs"),
        ("examples/check.rs", "src/actual.rs"),
    ]
    .into_iter()
    .map(|(a, b)| (a.into(), b.into()))
    .collect();
    expected.sort();
    assert_eq!(fixture.edges(), expected);
}

#[test]
fn crate_ownership_and_relocated_module_parents_follow_declarations() {
    let fixture = Fixture::new();
    fixture.write("Cargo.toml", "[package]\nname=\"dual-crate\"\n");
    fixture.write(
        "src/lib.rs",
        r#"
        mod library; mod sibling;
        #[path="library_a.rs"] mod a;
        #[path="alt/child.rs"] #[allow(dead_code)] mod child;
    "#,
    );
    fixture.write("src/main.rs", "mod binary; #[path=\"binary_a.rs\"] mod a;\n");
    fixture.write("src/library.rs", "use crate::a::Item;\n");
    fixture.write("src/binary.rs", "use crate::a::Item; use crate::Thing;\n");
    fixture.write("src/library_a.rs", "");
    fixture.write("src/binary_a.rs", "");
    fixture.write("src/sibling.rs", "");
    fixture.write("src/alt/child.rs", "use super::sibling::Item;\n");
    fixture.write("src/alt/sibling.rs", "");
    fixture.write("src/child.rs", "");
    fixture.commit("crate parents");
    let mut expected: Vec<(String, String)> = [
        ("src/lib.rs", "src/library.rs"),
        ("src/lib.rs", "src/sibling.rs"),
        ("src/lib.rs", "src/library_a.rs"),
        ("src/lib.rs", "src/alt/child.rs"),
        ("src/main.rs", "src/binary.rs"),
        ("src/main.rs", "src/binary_a.rs"),
        ("src/library.rs", "src/library_a.rs"),
        ("src/binary.rs", "src/binary_a.rs"),
        ("src/binary.rs", "src/main.rs"),
        ("src/alt/child.rs", "src/sibling.rs"),
    ]
    .into_iter()
    .map(|(a, b)| (a.into(), b.into()))
    .collect();
    expected.sort();
    assert_eq!(fixture.edges(), expected);
}

#[test]
fn opaque_macros_and_undeclared_files_never_create_module_edges() {
    let fixture = Fixture::new();
    fixture.write("Cargo.toml", "[package]\nname=\"declared-only\"\n");
    fixture.write(
        "src/lib.rs",
        r#"
        pub mod user;
        pub enum ghost { V }
        macro_rules! unused { () => { mod phantom; use crate::hidden; } }
        unused! { mod phantom; use crate::hidden; }
    "#,
    );
    fixture.write("src/user.rs", "use crate::ghost::V;\n");
    fixture.write("src/ghost.rs", "");
    fixture.write("src/phantom.rs", "");
    fixture.write("src/hidden.rs", "");
    fixture.commit("declarations only");
    assert_eq!(
        fixture.edges(),
        [
            ("src/lib.rs".to_string(), "src/user.rs".to_string()),
            ("src/user.rs".to_string(), "src/lib.rs".to_string()),
        ]
    );
}
