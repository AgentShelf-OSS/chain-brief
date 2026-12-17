//! Exercise the actual stdio server against a changing checkout.
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use chain_brief::{json::{self, Json}, mcp};

struct Temp(std::path::PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git").current_dir(root)
        .args(["-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
               "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
        .args(args).output().unwrap();
    assert!(out.status.success(), "{args:?} {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn repeated_briefs_reuse_only_an_unchanged_graph() {
    let temp = Temp(std::env::temp_dir().join(format!("chain-brief-refresh-{}", std::process::id())));
    fs::create_dir(&temp.0).unwrap();
    let root = temp.0.join("one");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    let write = |path: &str, body: &str| fs::write(root.join(path), body).unwrap();
    let caller = "import {Store} from './store'; new Store().save();";
    let unrelated = "import {Store} from './other'; new Store().save();";
    write("store.ts", "export class Store { save() {} }");
    write("other.ts", "export class Store { save() {} }");
    write("caller.ts", caller);
    write("alias.ts", "import {Store} from '#store'; new Store().save();");
    write("tsconfig.json", "{}");
    write(".gitignore", "chain-brief.json\n");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "initial"]);

    let mut child = Command::new(env!("CARGO_BIN_EXE_chain-brief")).arg("mcp").current_dir(&root)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |dir: &Path, symbol: bool| {
        let mut args = vec![("paths", Json::strings(["store.ts"])), ("root", Json::str(dir.to_str().unwrap()))];
        if symbol {
            args.push(("symbol", Json::str("Store.save")));
        }
        let request = Json::obj(vec![
            ("jsonrpc", Json::str("2.0")), ("id", Json::num(1)), ("method", Json::str("tools/call")),
            ("params", Json::obj(vec![("name", Json::str("brief")), ("arguments", Json::obj(args))])),
        ]).compact();
        writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
        let mut response = String::new();
        output.read_line(&mut response).unwrap();
        let reply = json::parse(&response).unwrap();
        let result = reply.get("result").unwrap();
        assert_eq!(result.get("isError").unwrap().as_bool(), Some(false), "{response}");
        let text = result.get("content").unwrap().as_arr().unwrap()[0].get("text").unwrap().as_str().unwrap().to_owned();
        (request, reply, text)
    };

    let first = ask(&root, true);
    assert!(first.2.contains("caller.ts"));
    // A fresh scan would have to reconstruct the deleted import cache.
    let facts = root.join(".git/chain-brief/facts");
    fs::remove_file(&facts).unwrap();
    assert_eq!(ask(&root, true), first);
    assert!(!facts.exists(), "identical method request rebuilt the graph");
    ask(&root, false);
    assert!(!facts.exists(), "file request rebuilt the unchanged graph");

    let mut check = |dir: &Path| {
        for symbol in [false, true] {
            let (request, reply, _) = ask(dir, symbol);
            assert_eq!(reply, mcp::answer(&request, dir).unwrap(), "persistent server diverged from a fresh scan");
        }
    };
    write("caller.ts", unrelated);
    check(&root);
    write("caller.ts", &caller.replace("save", "pick"));
    check(&root);
    git(&root, &["add", "caller.ts"]);
    check(&root);
    write("new.ts", caller);
    check(&root);
    write("new.ts", unrelated);
    check(&root);
    fs::remove_file(root.join("new.ts")).unwrap();
    check(&root);
    git(&root, &["mv", "caller.ts", "moved.ts"]);
    check(&root);
    write("tsconfig.json", r##"{"compilerOptions":{"paths":{"#store":["./store.ts"]}}}"##);
    check(&root);
    write("tsconfig.json", r##"{"compilerOptions":{"paths":{"#store":["./other.ts"]}}}"##);
    check(&root);
    write("chain-brief.json", r#"{"hubImporters":1}"#);
    check(&root);
    fs::remove_file(root.join("moved.ts")).unwrap();
    check(&root);
    let second = temp.0.join("two");
    git(&temp.0, &["clone", "-q", "one", "two"]);
    check(&second);
    check(&root);
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}
