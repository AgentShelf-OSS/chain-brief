//! Fast event handling should never build a checkout-wide graph.
use std::fs;
use std::path::Path;
use std::process::Command;

use chain_brief::hook::hook;
use chain_brief::json::{self, Json};

struct Temp(std::path::PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn event(root: &Path, file: &str, after: bool, fast: bool, session: &str) -> Option<String> {
    let name = if after { "PostToolUse" } else { "PreToolUse" };
    let event = Json::obj(vec![
        ("session_id", Json::str(session)),
        ("hook_event_name", Json::str(name)),
        ("cwd", Json::str(root.to_str().unwrap())),
        ("chain_brief_file_only", Json::Bool(fast)),
        ("tool_input", Json::obj(vec![("file_path", Json::str(file))])),
    ]);
    let raw = hook("claude-code", &event.compact()).unwrap()?;
    let reply = json::parse(&raw).unwrap();
    let output = reply.get("hookSpecificOutput").unwrap();
    assert_eq!(output.get("hookEventName").unwrap().as_str(), Some(name));
    Some(output.get("additionalContext").unwrap().as_str().unwrap().to_owned())
}

#[test]
fn single_file_hook_measures_changes_without_a_graph() {
    let home = Temp(std::env::temp_dir().join(format!("chain-brief-hook-fast-{}", std::process::id())));
    let root = home.0.join("repo");
    fs::create_dir_all(&root).unwrap();
    let git = |args: &[&str]| {
        assert!(Command::new("git").current_dir(&root)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
            .args(args).status().unwrap().success());
    };
    git(&["init", "-q"]);
    let before = "async function fetchAll(ids) { for (const id of ids) { save(id); } }";
    let after = "async function fetchAll(ids) { for (const id of ids) { await save(id); } }";
    let write = |name: &str, data: &str| fs::write(root.join(name), data).unwrap();
    write("pay.ts", before);
    write("bad.ts", "function missing(");
    write("large.ts", &" ".repeat(1_000_001));
    write(".gitignore", "skip.ts\n");
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);

    let pre = |name: &str| event(&root, name, false, true, "");
    let post = |name: &str| event(&root, name, true, true, "");
    let text = pre(root.join("pay.ts").to_str().unwrap()).unwrap();
    assert!(text.contains("Chain Brief file only") && text.contains("pay.ts"), "{text}");
    assert!(text.contains("fetchAll") && text.contains("callers") && text.contains("tests"), "{text}");
    assert!(post("pay.ts").is_none());
    assert!(pre("large.ts").is_none());
    write("pay.ts", after);
    let changed = event(&root, "pay.ts", true, true, "s1").unwrap();
    assert!(changed.contains("fetchAll") && changed.contains("awaits inside a loop 0 -> 1"), "{changed}");
    assert_eq!(event(&root, "pay.ts", true, true, "s1"), None);
    for name in ["bad.ts", "large.ts", "skip.ts", "../outside.ts", "unknown.xyz", "new[1].js", "ignored.spec.ts"] {
        write(name, after);
    }
    assert!(post("bad.ts").is_none(), "a malformed base is not a new file");
    assert!(post("large.ts").is_none(), "an oversized base is not a new file");
    assert!(post("ignored.spec.ts").is_none());
    for name in ["skip.ts", "../outside.ts", "unknown.xyz", "missing.ts", "*.ts"] {
        assert!(pre(name).is_none() && post(name).is_none(), "{name}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("pay.ts", root.join("link.ts")).unwrap();
        assert!(pre("link.ts").is_none());
        let outside_link = home.0.join("outside-link.ts");
        std::os::unix::fs::symlink(root.join("pay.ts"), &outside_link).unwrap();
        assert!(pre(outside_link.to_str().unwrap()).is_none(), "outside links must not be resolved to a tracked file");
    }
    assert!(pre("new[1].js").unwrap().contains("fetchAll"));
    assert!(post("new[1].js").unwrap().contains("new function has 1 await site in loops"));
    assert!(!root.join(".git/chain-brief/facts").exists());
    assert!(!root.join(".git/chain-brief/symbols").exists());
    assert!(!root.join(".git/chain-brief/function-twins").exists());
    assert_eq!(event(&root, "pay.ts", true, false, "s2").unwrap(), changed);
    assert!(event(&root, "pay.ts", false, false, "").unwrap().contains("computed from the import graph"));
}
