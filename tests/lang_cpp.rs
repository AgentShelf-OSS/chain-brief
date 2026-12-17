//! C/C++ CLI contract, using only synthetic source files.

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
        let home = std::env::temp_dir().join(format!(
            "chain-brief-cpp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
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
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
    fn write(&self, path: &str, body: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    fn commit(&self) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "synthetic"]);
        self.git(&["rev-parse", "HEAD"])
    }
    fn run(&self, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_chain-brief"))
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
}

#[test]
fn includes_reach_tests_and_cost_survive_the_real_cli() {
    let f = Fixture::new();
    let before = "void costly() { for (;;) { for (;;) tick(); } }\nvoid stable() { return; }\nvoid grow() { for (;;) tick(); }\n";
    f.write("include/leaf.h", before);
    f.write("src/main.cpp", "#include <leaf.h>\n#include <vector>\n");
    f.write("tests/main_test.cpp", "#include \"../src/main.cpp\"\n");
    f.write("src/a.h", "#include \"b.h\"\n");
    f.write("src/b.h", "#include \"a.h\"\n");
    let base = f.commit();
    assert_eq!(f.run(&["scan", "--edges"]), "src/a.h\tsrc/b.h\nsrc/b.h\tsrc/a.h\nsrc/main.cpp\tinclude/leaf.h\ntests/main_test.cpp\tsrc/main.cpp\n");
    let scan = f.run(&["scan"]);
    assert!(
        scan.contains("5 files (cpp 5), 4 import edges, 1 import cycles (largest 2 files)"),
        "{scan}"
    );
    let brief = f.run(&["brief", "include/leaf.h"]);
    assert!(
        brief.contains("Reach: 1 file(s)")
            && brief.contains("Nearest tests: `tests/main_test.cpp`")
            && brief.contains("Already costly: `costly`"),
        "{brief}"
    );
    f.write(
        "include/leaf.h",
        &before.replace(
            "void grow() { for (;;) tick(); }",
            "void grow() { for (;;) { for (;;) tick(); } }",
        ),
    );
    f.write("src/broken.c", "void broken() {");
    f.commit();
    let cost = f.run(&["cost", "--base", &base]);
    assert!(cost.contains("grow: iteration nesting 1 -> 2"), "{cost}");
    assert!(
        !cost.contains("stable") && !cost.contains("costly:"),
        "{cost}"
    );
    assert!(cost.contains("1 unread"), "{cost}");
}

#[test]
fn malformed_lexical_tokens_are_reported_unread_by_cost() {
    let f = Fixture::new();
    f.write("start.c", "void start() {}\n");
    let base = f.commit();
    for (path, tail) in [
        ("comment.cpp", "/*"),
        ("string.cpp", "\"open"),
        ("char.c", "'x"),
        ("raw.cpp", "R\"tag(open"),
    ] {
        f.write(path, &format!("void valid() {{}}\n{tail}"));
    }
    f.commit();
    let cost = f.run(&["cost", "--base", &base]);
    assert!(cost.contains("4 unread"), "{cost}");
}

#[test]
fn do_condition_scan_degrades_cost() {
    let f = Fixture::new();
    f.write("loops.cpp", "void f() { do {} while (ready); }\n");
    let base = f.commit();
    f.write(
        "loops.cpp",
        "void f() { do {} while (std::find(a,b,c) != b); }\n",
    );
    f.commit();
    let cost = f.run(&["cost", "--base", &base]);
    assert!(cost.contains("f: iteration nesting 1 -> 2"), "{cost}");
}

#[test]
fn resolution_priorities_unique_suffixes_and_ambiguity() {
    let f = Fixture::new();
    for path in [
        "app/local.h",
        "local.h",
        "app/inc/root.h",
        "other/deep/unique.h",
        "one/duplicate.h",
        "two/duplicate.h",
        "outside.ts",
    ] {
        f.write(path, "");
    }
    f.write("app/main.c", "#include \"local.h\"\n#include <local.h>\n#include \"root.h\"\n#include \"deep/unique.h\"\n#include \"duplicate.h\"\n#include \"outside.ts\"\n#include \"../../escape.h\"\n");
    f.commit();
    let edges = f.run(&["scan", "--edges"]);
    assert_eq!(edges, "app/main.c\tapp/local.h\napp/main.c\tlocal.h\napp/main.c\tapp/inc/root.h\napp/main.c\tother/deep/unique.h\n");
}
