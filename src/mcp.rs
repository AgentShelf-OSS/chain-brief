//! The MCP face: a Model Context Protocol server on standard input and
//! output, so a harness can offer `brief`, `cost` and `twins` to a model as tools.
//!
//! Transport: one JSON-RPC 2.0 message per line, as MCP's stdio transport
//! defines. Nothing but protocol messages is written to standard output.

use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use crate::cost::Head;
use crate::face::{Session, SessionCache};
use crate::json::{self, Json};

/// Protocol revisions this server answers to, newest first.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// A longer line is answered with a parse error instead of being held in memory.
const MESSAGE_MAX: u64 = 16_000_000;
const INSTRUCTIONS: &str = "chain-brief computes facts about TypeScript/JavaScript code from the import graph and git history; \
it does not guess. Call `brief` before changing a file or folder to learn what imports it, the nearest tests, functions that are \
already costly, and files that usually change with it. Call `cost` after a change to learn which functions got costlier to run. \
Call `twins` to find structural and lexical copies before adding or fixing logic. \
All inform only: they never select tests and never block.";

fn text_property(description: &str) -> Json {
    Json::obj(vec![("type", Json::str("string")), ("description", Json::str(description))])
}

fn tools() -> Json {
    let root = text_property("Folder inside the repository to read. Default: the folder the server was started in.");
    Json::Arr(vec![
        Json::obj(vec![
            ("name", Json::str("brief")),
            (
                "description",
                Json::str(
                    "Before changing code: what a file or folder touches. For each path: how many files import it directly or through \
                     others, by product surface; whether it is a hub or in an import cycle; the nearest tests to run and extend; \
                     functions in it that already nest loops or await inside a loop; files that usually change in the same commit. \
                     For TS/JS instance calls and shortest static test paths give one file and symbol Class.method. A folder is one subject. Read-only.",
                ),
            ),
            (
                "inputSchema",
                Json::obj(vec![
                    ("type", Json::str("object")),
                    (
                        "properties",
                        Json::obj(vec![
                            (
                                "paths",
                                Json::obj(vec![
                                    ("type", Json::str("array")),
                                    ("items", Json::obj(vec![("type", Json::str("string"))])),
                                    ("minItems", Json::num(1)),
                                    ("description", Json::str("Files or folders, absolute or relative to the repository root.")),
                                ]),
                            ),
                            ("symbol", text_property("Optional Class.method for one TS/JS file. Shows calls, shortest test paths, uncertainty and file reach.")),
                            ("depth", Json::obj(vec![("type", Json::str("integer")), ("minimum", Json::num(1)), ("maximum", Json::num(32))])),
                            ("nodes", Json::obj(vec![("type", Json::str("integer")), ("minimum", Json::num(1)), ("maximum", Json::num(2048))])),
                            ("json", Json::obj(vec![("type", Json::str("boolean")), ("description", Json::str("Return the CLI method export as JSON text. Requires symbol."))])),
                            ("root", root.clone()),
                        ]),
                    ),
                    ("required", Json::strings(["paths"])),
                ]),
            ),
        ]),
        Json::obj(vec![
            ("name", Json::str("cost")),
            (
                "description",
                Json::str(
                    "After changing code: which functions got costlier or cheaper to run since the merge base of a ref. Counts \
                     loop nesting, awaits inside loops and decision points per function; reports only functions whose numbers \
                     moved. It measures shape, not big-O. Read-only.",
                ),
            ),
            (
                "inputSchema",
                Json::obj(vec![
                    ("type", Json::str("object")),
                    (
                        "properties",
                        Json::obj(vec![
                            ("base", text_property("The ref to compare from, such as main or HEAD.")),
                            ("head", text_property("The commit to compare to. Leave out to compare to the files on disk, committed or not.")),
                            ("root", root.clone()),
                        ]),
                    ),
                    ("required", Json::strings(["base"])),
                ]),
            ),
        ]),
        Json::obj(vec![
            ("name", Json::str("twins")),
            ("description", Json::str("Find structural and lexical copies: functions first, then files, same language only. Includes call-presence and parameter-order differences. paths restricts comparisons to the named file/folder; files/functions can narrow the view. Read-only.")),
            ("inputSchema", Json::obj(vec![
                ("type", Json::str("object")),
                ("properties", Json::obj(vec![
                    ("paths", Json::obj(vec![("type", Json::str("array")), ("items", Json::obj(vec![("type", Json::str("string"))]))])),
                    ("min", Json::obj(vec![("type", Json::str("number")), ("minimum", Json::num(1)), ("maximum", Json::num(100))])),
                    ("root", root),
                    ("files", Json::obj(vec![("type", Json::str("boolean")), ("description", Json::str("Only file groups."))])),
                    ("functions", Json::obj(vec![("type", Json::str("boolean")), ("description", Json::str("Only function groups."))])),
                ])),
            ])),
        ]),
    ])
}

/// Run one tool. `Err` is a message for the model, not a protocol error.
fn call(name: &str, arguments: &Json, start: &Path, cache: &mut SessionCache) -> Result<String, String> {
    let folder = arguments.get("root").and_then(Json::as_str).map_or_else(|| start.to_path_buf(), PathBuf::from);
    match name {
        "twins" => {
            let paths = match arguments.get("paths") {
                None => Vec::new(),
                Some(value) => value.as_arr().ok_or("twins paths must be an array")?.iter()
                    .map(|item| item.as_str().map(str::to_string).ok_or("twins paths must contain strings")).collect::<Result<Vec<_>, _>>()?,
            };
            let min = arguments.get("min").map(|value| value.as_f64().ok_or("twins min must be a percentage")
                .and_then(|number| crate::twins::percentage(number).map_err(|_| "twins min must be between 1 and 100"))).transpose()?;
            let repo = crate::git::Repo::open(&folder)?;
            let config = crate::scan::config(&repo)?;
            let relative: Vec<String> = paths.iter().map(|path| repo.relative(&repo.root, path)).collect();
            let flag = |key| arguments.get(key).map(|value| value.as_bool().ok_or("files/functions must be booleans")).transpose();
            let files = flag("files")?.unwrap_or(false);
            let functions = flag("functions")?.unwrap_or(false);
            if files && functions { return Err("give files or functions, not both".into()); }
            Ok(crate::function_twins::combined(&repo, &config, &relative, min, !files, !functions)?.text())
        }
        "brief" => {
            let items = arguments.get("paths").and_then(Json::as_arr).filter(|items| !items.is_empty())
                .ok_or("brief needs paths with at least one file or folder")?;
            let paths = items.iter().map(|item| item.as_str().filter(|p|!p.is_empty()).map(str::to_owned)
                .ok_or("brief paths must contain nonempty strings")).collect::<Result<Vec<_>,_>>()?;
            let symbol = arguments.get("symbol").map(|v| v.as_str().ok_or("symbol must be Class.method")).transpose()?;
            if symbol.is_some() && paths.len() != 1 { return Err("symbol needs exactly one file".into()); }
            if symbol.is_none() && ["depth","nodes","json"].iter().any(|key|arguments.get(key).is_some()) {
                return Err("depth, nodes and json require a symbol".into());
            }
            let number = |key| arguments.get(key).map(|value| value.as_f64().filter(|n| n.fract()==0.0 && *n>0.0)
                .map(|n|n as usize).ok_or("method limits must be positive integers")).transpose();
            let limits=crate::symbol::Limits::checked(number("depth")?,number("nodes")?)?;
            let json=arguments.get("json").map(|v|v.as_bool().ok_or("json must be boolean")).transpose()?.unwrap_or(false);
            cache.with_session(&folder, |session| {
                if let Some(symbol) = symbol {
                    let path = session.repo.relative(&session.repo.root, &paths[0]);
                    let impact=crate::symbol::bounded(&session.repo,&session.graph,&session.config,&path,symbol,limits)
                        .map_err(|e|format!("{e}. For a file brief, omit the symbol field and method options."))?;
                    return Ok(if json {impact.json().compact()} else {impact.text()});
                }
                Ok(session.brief(&session.repo.root, &paths).text())
            })?
        }
        _ => {
            let base = arguments.get("base").and_then(Json::as_str).ok_or("cost needs \"base\": a ref such as main")?;
            let head = arguments.get("head").and_then(Json::as_str).map_or(Head::Worktree, Head::Ref);
            let session = Session::open(&folder)?;
            Ok(session.cost(base, head, None)?.text())
        }
    }
}

fn failure(id: Json, code: i32, message: &str) -> Json {
    Json::obj(vec![
        ("jsonrpc", Json::str("2.0")),
        ("id", id),
        ("error", Json::obj(vec![("code", Json::num(code)), ("message", Json::str(message))])),
    ])
}

/// The reply to one message, or `None` when it needs none (a notification).
pub fn answer(line: &str, start: &Path) -> Option<Json> {
    answer_with_cache(line, start, &mut SessionCache::default())
}

fn answer_with_cache(line: &str, start: &Path, cache: &mut SessionCache) -> Option<Json> {
    let Ok(message) = json::parse(line) else { return Some(failure(Json::Null, -32700, "parse error")) };
    let Some(method) = message.get("method").and_then(Json::as_str) else {
        // A response to something this server never asked, or not a request at all.
        return message.as_obj().is_none_or(|_| message.get("result").is_none() && message.get("error").is_none())
            .then(|| failure(message.get("id").cloned().unwrap_or(Json::Null), -32600, "invalid request"));
    };
    // No "id" at all is a notification and gets no reply. An id of null is still a request.
    let id = message.get("id").filter(|id| matches!(id, Json::Null | Json::Str(_) | Json::Num(_))).cloned()?;
    let empty = Json::Obj(Vec::new());
    let params = message.get("params").unwrap_or(&empty);
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Json::as_str).unwrap_or("");
            let version = VERSIONS.iter().find(|version| **version == asked).unwrap_or(&VERSIONS[0]);
            Json::obj(vec![
                ("protocolVersion", Json::str(*version)),
                ("capabilities", Json::obj(vec![("tools", Json::Obj(Vec::new()))])),
                ("serverInfo", Json::obj(vec![("name", Json::str("chain-brief")), ("version", Json::str(env!("CARGO_PKG_VERSION")))])),
                ("instructions", Json::str(INSTRUCTIONS)),
            ])
        }
        "ping" => Json::Obj(Vec::new()),
        "tools/list" => Json::obj(vec![("tools", tools())]),
        "tools/call" => {
            let name = params.get("name").and_then(Json::as_str).unwrap_or("");
            if name != "brief" && name != "cost" && name != "twins" {
                return Some(failure(id, -32602, &format!("unknown tool: {name}")));
            }
            let (text, failed) = match call(name, params.get("arguments").unwrap_or(&empty), start, cache) {
                Ok(text) => (text, false),
                Err(message) => (message, true),
            };
            Json::obj(vec![
                ("content", Json::Arr(vec![Json::obj(vec![("type", Json::str("text")), ("text", Json::str(text))])])),
                ("isError", Json::Bool(failed)),
            ])
        }
        _ => return Some(failure(id, -32601, &format!("method not found: {method}"))),
    };
    Some(Json::obj(vec![("jsonrpc", Json::str("2.0")), ("id", id), ("result", result)]))
}

/// Serve until the input ends. `start` is the folder tools read when a call names no `root`.
pub fn serve(mut input: impl BufRead, mut output: impl Write, start: &Path) -> std::io::Result<()> {
    let mut cache = SessionCache::default();
    loop {
        // One message per line, read with a bound so an endless line cannot fill memory.
        let mut bytes = Vec::new();
        if input.by_ref().take(MESSAGE_MAX).read_until(b'\n', &mut bytes)? == 0 {
            return Ok(());
        }
        let mut whole = bytes.last() == Some(&b'\n');
        let fits = whole || (bytes.len() as u64) < MESSAGE_MAX;
        while !whole {
            // Too long: drop the rest of the line, up to its end or the end of input.
            let mut rest = Vec::new();
            whole = input.by_ref().take(MESSAGE_MAX).read_until(b'\n', &mut rest)? == 0 || rest.last() == Some(&b'\n');
        }
        let line = if fits { String::from_utf8_lossy(&bytes).into_owned() } else { "message too long".to_string() };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = answer_with_cache(&line, start, &mut cache) {
            output.write_all(reply.compact().as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(line: &str) -> Option<Json> {
        answer(line, Path::new("."))
    }

    #[test]
    fn initialize_agrees_a_version_and_offers_tools() {
        let reply = ask(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{}}}"#).unwrap();
        let result = reply.get("result").unwrap();
        assert_eq!(result.get("protocolVersion").unwrap().as_str(), Some("2025-03-26"));
        assert!(result.get("capabilities").unwrap().get("tools").is_some());
        assert_eq!(reply.get("id").unwrap().as_f64(), Some(1.0));
        let reply = ask(r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#).unwrap();
        assert_eq!(reply.get("result").unwrap().get("protocolVersion").unwrap().as_str(), Some(VERSIONS[0]));
    }

    #[test]
    fn the_tool_list_names_brief_and_cost_with_schemas() {
        let reply = ask(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        let tools = reply.get("result").unwrap().get("tools").unwrap().as_arr().unwrap();
        let names: Vec<&str> = tools.iter().map(|tool| tool.get("name").unwrap().as_str().unwrap()).collect();
        assert_eq!(names, ["brief", "cost", "twins"]);
        for tool in tools {
            assert_eq!(tool.get("inputSchema").unwrap().get("type").unwrap().as_str(), Some("object"));
            assert!(!tool.get("description").unwrap().as_str().unwrap().is_empty());
        }
    }

    #[test]
    fn notifications_get_no_reply_and_bad_input_gets_an_error() {
        assert!(ask(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(ask(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#).is_none());
        let reply = ask(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#).expect("an id of null is a request, not a notification");
        assert_eq!(reply.get("id"), Some(&Json::Null));
        let code = |reply: Option<Json>| reply.unwrap().get("error").unwrap().get("code").unwrap().as_f64().unwrap();
        assert_eq!(code(ask("{not json")), -32700.0);
        assert_eq!(code(ask(r#"[1,2]"#)), -32600.0);
        assert_eq!(code(ask(r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#)), -32601.0);
        assert_eq!(code(ask(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"rm"}}"#)), -32602.0);
    }

    #[test]
    fn a_tool_that_cannot_run_says_so_to_the_model() {
        let reply = ask(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"brief","arguments":{"paths":[]}}}"#).unwrap();
        let result = reply.get("result").unwrap();
        assert_eq!(result.get("isError").unwrap().as_bool(), Some(true));
        assert!(result.get("content").unwrap().as_arr().unwrap()[0].get("text").unwrap().as_str().unwrap().contains("paths"));
    }

    #[test]
    fn every_reply_is_one_line() {
        let mut out = Vec::new();
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
        serve(input.as_bytes(), &mut out, Path::new(".")).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.lines().all(|line| json::parse(line).is_ok()));
    }
}
