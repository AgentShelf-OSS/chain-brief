//! Synthetic Lua repositories exercise the real CLI, never a Lua runtime.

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
            "chain-brief-lua-test-{}-{}",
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
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write(&self, path: &str, source: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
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
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
}

#[test]
fn lua_graph_brief_and_cost_use_blocks_and_literal_imports() {
    let fixture = Fixture::new();
    let before = "function Depot.work(items)\n for i=1,#items do step(items[i]) end\nend\nfunction Depot.still() return 1 end\n";
    fixture.write("src/depot.lua", before);
    fixture.write(
        "src/route.lua",
        "local depot = require 'depot'\nrequire 'socket'\n",
    );
    fixture.write("tests/depot_spec.lua", "local depot = require [[depot]]\n");
    fixture.write("src/a.lua", "require('b')\n");
    fixture.write("src/b.lua", "pcall(require, 'a')\n");
    let base = fixture.commit("start");
    assert_eq!(fixture.run(&["scan", "--edges"]), "src/a.lua\tsrc/b.lua\nsrc/b.lua\tsrc/a.lua\nsrc/route.lua\tsrc/depot.lua\ntests/depot_spec.lua\tsrc/depot.lua\n");
    let scan = fixture.run(&["scan"]);
    assert!(
        scan.contains("5 files (lua 5), 4 import edges, 1 import cycles (largest 2 files)"),
        "{scan}"
    );
    fixture.write("src/depot.lua", "function Depot.work(items)\n for i=1,#items do\n  for j=1,#items do step(items[i], items[j]) end\n end\nend\nfunction Depot.still() return 2 end\n");
    fixture.write(
        "src/broken.lua",
        "function broken() if ready then step() end\n",
    );
    fixture.commit("nested");
    let brief = fixture.run(&["brief", "src/depot.lua"]);
    assert!(brief.contains("Reach: 1 file(s) import it"), "{brief}");
    assert!(brief.contains("1 test file(s) on that chain"), "{brief}");
    assert!(
        brief.contains("Nearest tests: `tests/depot_spec.lua`"),
        "{brief}"
    );
    assert!(
        brief.contains("Already costly: `Depot.work` (line 1: nesting 2)"),
        "{brief}"
    );
    let cost = fixture.run(&["cost", "--base", &base]);
    assert!(
        cost.contains("1 function(s) costlier, 0 cheaper, 1 file(s) measured, 1 unread"),
        "{cost}"
    );
    assert!(
        cost.contains("Depot.work: iteration nesting 1 -> 2"),
        "{cost}"
    );
    assert!(!cost.contains("Depot.still"), "{cost}");
    assert!(cost.contains("- unread: src/broken.lua"), "{cost}");
}

#[test]
fn lua_resolution_is_nearest_bounded_and_ambiguity_aware() {
    let fixture = Fixture::new();
    for path in [
        "app/lib/pkg/init.lua",
        "app/near.lua",
        "near.lua",
        "vendor/unique/thing.lua",
        "one/dup.lua",
        "two/dup.lua",
        "root.lua",
        "app/local.lua",
        "same.lua",
        "app/same.lua",
        "lua/common.lua",
        "src/common.lua",
    ] {
        fixture.write(path, "return {}\n");
    }
    fixture.write("app/main.lua", "require 'pkg'; require 'near'; require 'unique.thing'; require 'dup'; require 'common'\ndofile('root.lua'); loadfile('local.lua'); dofile('same.lua'); require 'socket'\n");
    fixture.commit("start");
    let edges = fixture.run(&["scan", "--edges"]);
    assert_eq!(edges, "app/main.lua\tapp/lib/pkg/init.lua\napp/main.lua\tapp/near.lua\napp/main.lua\tvendor/unique/thing.lua\napp/main.lua\tlua/common.lua\napp/main.lua\troot.lua\napp/main.lua\tapp/local.lua\n");
}

#[test]
fn rebound_lua_import_helpers_never_create_edges() {
    let fixture = Fixture::new();
    fixture.write("hidden.lua", "return {}\n");
    for (helper, target) in [
        ("require", "hidden"),
        ("dofile", "hidden.lua"),
        ("loadfile", "hidden.lua"),
    ] {
        for (number, binding) in [
            format!("local {helper} = function(x) return x end"),
            format!("{helper} = function(x) return x end"),
            format!("local function {helper}(x) return x end"),
            format!("function {helper}(x) return x end"),
            format!("function use(first, {helper}, last) return first end"),
            format!("local unrelated, {helper}"),
            format!("{helper}, unrelated = proxy, proxy"),
            format!("unrelated, {helper} = proxy, proxy"),
            format!("{helper}, object.field = proxy, proxy"),
            format!("{helper}, object[key] = proxy, proxy"),
            format!("{helper}, factory()[key].field = proxy, proxy"),
            format!("{helper}, (object).field = proxy, proxy"),
        ]
        .iter()
        .enumerate()
        {
            fixture.write(&format!("{helper}_{number}.lua"),
                &format!("{helper}('{target}'); {binding}; {helper}('{target}'); pcall({helper}, '{target}')\n"));
        }
    }
    fixture.write(
        "untouched.lua",
        "require('hidden'); dofile('hidden.lua'); loadfile('hidden.lua')\n",
    );
    fixture.write(
        "independent.lua",
        "local dofile = proxy; require('hidden')\n",
    );
    fixture.write("lookalikes.lua", "-- local require = proxy\nlocal text = 'require = proxy'; object.require = proxy; require('hidden')\n");
    fixture.commit("shadowed helpers");
    let expected =
        "independent.lua\thidden.lua\nlookalikes.lua\thidden.lua\nuntouched.lua\thidden.lua\n";
    assert_eq!(fixture.run(&["scan", "--edges"]), expected);
    // Repeating the scan also checks the revised facts cache.
    assert_eq!(fixture.run(&["scan", "--edges"]), expected);
}
