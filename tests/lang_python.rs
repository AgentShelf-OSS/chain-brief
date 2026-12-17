//! Python CLI contracts against synthetic repositories; no fixture is executed.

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
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.home); }
}

impl Fixture {
    fn new() -> Fixture {
        let home = std::env::temp_dir().join(format!("chain-brief-python-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let root = home.join("repo");
        fs::create_dir_all(&root).unwrap();
        let fixture = Fixture { home: fs::canonicalize(&home).unwrap(), root: fs::canonicalize(&root).unwrap() };
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git").arg("-C").arg(&self.root)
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

const BEFORE: &str = "class Shelf:\n    async def fetch(self, rows):\n        for row in rows:\n            await send(row)\n        return rows\n\n    def stable(self):\n        return value\n";
const AFTER: &str = "class Shelf:\n    async def fetch(self, rows):\n        for row in rows:\n            for item in row:\n                await send(item)\n        return rows\n\n    def stable(self):\n        return other\n";

#[test]
fn graph_brief_cost_and_unread_work_through_the_real_cli() {
    let fixture = Fixture::new();
    fixture.write("pkg/__init__.py", "");
    fixture.write("pkg/core.py", BEFORE);
    fixture.write("pkg/route.py", "from . import core\nimport absent_external\n");
    fixture.write("pkg/test_core.py", "from .core import Shelf\n");
    fixture.write("pkg/cycle_a.py", "from .cycle_b import b\n");
    fixture.write("pkg/cycle_b.py", "from .cycle_a import a\n");
    fixture.write("types.pyi", "import pkg.core\n");
    let base = fixture.commit("start");
    assert_eq!(fixture.edges(), [
        ("pkg/cycle_a.py".to_string(), "pkg/cycle_b.py".to_string()),
        ("pkg/cycle_b.py".to_string(), "pkg/cycle_a.py".to_string()),
        ("pkg/route.py".to_string(), "pkg/__init__.py".to_string()),
        ("pkg/route.py".to_string(), "pkg/core.py".to_string()),
        ("pkg/test_core.py".to_string(), "pkg/core.py".to_string()),
    ]);
    let scan = fixture.run(&["scan"]);
    assert!(scan.contains("6 files (python 6), 5 import edges, 1 import cycles (largest 2 files)"), "{scan}");
    let brief = fixture.run(&["brief", "pkg/core.py"]);
    assert!(brief.contains("- Reach: 1 file(s) import it"), "{brief}");
    assert!(brief.contains("1 test file(s) on that chain."), "{brief}");
    assert!(brief.contains("- Nearest tests: `pkg/test_core.py`."), "{brief}");
    assert!(brief.contains("- Already costly: `Shelf.fetch` (line 2: nesting 1, 1 await(s) in a loop)"), "{brief}");
    fixture.write("pkg/core.py", AFTER);
    fixture.write("pkg/broken.py", "def broken():\n    return (]\n");
    fixture.commit("deeper");
    let cost = fixture.run(&["cost", "--base", &base]);
    assert!(cost.contains("1 function(s) costlier, 0 cheaper, 1 file(s) measured, 1 unread."), "{cost}");
    assert!(cost.contains("Shelf.fetch: iteration nesting 1 -> 2"), "{cost}");
    assert!(cost.contains("- unread: pkg/broken.py"), "{cost}");
    assert!(!cost.contains("Shelf.stable"), "{cost}");
}

#[test]
fn absolute_relative_submodule_source_root_and_shadowing_resolution() {
    let fixture = Fixture::new();
    for path in [
        "src/shared/__init__.py", "src/shared/sub.py", "pkg/__init__.py",
        "pkg/nested/__init__.py", "pkg/nested/local.py", "pkg/local.py", "local.py",
        "pkg/data/__init__.py", "pkg/data/child/__init__.py",
    ] {
        fixture.write(path, "");
    }
    fixture.write("pkg/nested/use.py", "import local as nearer\nfrom ..data import (\n    child as alias,\n)\nfrom . import local\nfrom .. import local\nfrom shared import sub\nfrom unknown import missing\nfrom .... import local\n");
    fixture.commit("start");
    let edges = fixture.edges();
    let expected = [
        "local.py", "pkg/nested/local.py", "pkg/data/__init__.py", "pkg/data/child/__init__.py",
        "pkg/nested/__init__.py", "pkg/__init__.py", "pkg/local.py",
        "src/shared/__init__.py", "src/shared/sub.py",
    ];
    assert_eq!(edges.len(), expected.len(), "{edges:?}");
    for target in expected {
        assert!(edges.iter().any(|(source, destination)| source == "pkg/nested/use.py" && destination == target), "{target}: {edges:?}");
    }
}

#[test]
fn from_import_members_do_not_fall_back_past_a_nearer_package() {
    let fixture = Fixture::new();
    fixture.write("pkg/shadowed/__init__.py", "");
    fixture.write("src/shadowed/child.py", "");
    fixture.write("pkg/use.py", "from shadowed import child\n");
    fixture.commit("start");
    assert_eq!(fixture.edges(), [("pkg/use.py".to_string(), "pkg/shadowed/__init__.py".to_string())]);
}

#[test]
fn unicode_names_and_same_quote_f_strings_stay_whole() {
    let fixture = Fixture::new();
    fixture.write("élan.py", "def élan():\n    return f\"{mapping[\"(\"]}\"\n");
    fixture.write("lan.py", "");
    fixture.write("use.py", "import élan\ntext = f\"{mapping[\"import lan\"]}\"\n");
    fixture.commit("start");
    assert_eq!(fixture.edges(), [("use.py".to_string(), "élan.py".to_string())]);
    let brief = fixture.run(&["brief", "élan.py"]);
    assert!(!brief.contains("Unread"), "{brief}");
}

#[test]
fn absolute_imports_use_source_roots_not_package_siblings() {
    let fixture = Fixture::new();
    for path in ["helper.py", "pkg/__init__.py", "pkg/helper.py", "src/source_only.py", "scripts/helper.py", "scripts/unique.py"] {
        fixture.write(path, "");
    }
    fixture.write("pkg/use.py", "import helper\nimport source_only\nfrom . import helper\n");
    fixture.write("scripts/use.py", "import helper\nimport unique\n");
    fixture.commit("start");
    assert_eq!(fixture.edges(), [
        ("pkg/use.py".to_string(), "helper.py".to_string()),
        ("pkg/use.py".to_string(), "src/source_only.py".to_string()),
        ("pkg/use.py".to_string(), "pkg/__init__.py".to_string()),
        ("pkg/use.py".to_string(), "pkg/helper.py".to_string()),
        ("scripts/use.py".to_string(), "scripts/unique.py".to_string()),
    ]);
}

#[test]
fn package_directory_wins_over_module_at_the_same_search_root() {
    let fixture = Fixture::new();
    fixture.write("target.py", "");
    fixture.write("target/__init__.py", "");
    fixture.write("use.py", "import target\n");
    fixture.commit("start");
    assert_eq!(fixture.edges(), [("use.py".to_string(), "target/__init__.py".to_string())]);
}

#[test]
fn unfinished_single_and_triple_strings_are_reported_unread() {
    let fixture = Fixture::new();
    let base = fixture.commit("start");
    fixture.write("single.py", "def single():\n    return \"unterminated\n");
    fixture.write("triple.py", "def triple():\n    return '''unterminated\n");
    fixture.commit("unfinished literals");
    let cost = fixture.run(&["cost", "--base", &base]);
    assert!(cost.contains("0 file(s) measured, 2 unread."), "{cost}");
    assert!(cost.contains("- unread: single.py"), "{cost}");
    assert!(cost.contains("- unread: triple.py"), "{cost}");
}

#[test]
fn ambiguous_absolute_packages_do_not_leak_member_edges() {
    let fixture = Fixture::new();
    fixture.write("pkg/__init__.py", "");
    fixture.write("src/pkg/__init__.py", "");
    fixture.write("src/pkg/child.py", "");
    fixture.write("use.py", "from pkg import child\n");
    fixture.commit("start");
    assert!(fixture.edges().is_empty());
}
