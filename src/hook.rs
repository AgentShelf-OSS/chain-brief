//! The hook face: a harness runs this around a file edit, so the model gets
//! the brief without having to ask for it.
//!
//! It reads the harness's event JSON on standard input and writes the reply
//! that harness expects on standard output. It never blocks the edit: every
//! outcome, including a failure to run, leaves the tool call alone.
//!
//! - Before an edit (`PreToolUse`): the brief for the file, once per file per session.
//! - After an edit (`PostToolUse`): the functions of that file the edit made
//!   costlier than the last commit, when there are any.
//!
//! Adapters, each written from the harness's own hook documentation:
//!
//! - `claude-code`: the path is `tool_input.file_path`; context goes back as
//!   `hookSpecificOutput.additionalContext`.
//! - `codex`: the same reply shape; the paths are read from the patch text in
//!   `tool_input.command`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::brief::SIZE_MAX;
use crate::cost::Head;
use crate::face::Session;
use crate::json::{self, Json};
use crate::git::Repo;
use crate::shape::{compare_with, Moved, Verdict};
use crate::{lang, scan};

pub const HARNESSES: [&str; 2] = ["claude-code", "codex"];
/// A patch that touches more files than this gets a brief for the first ones only.
const FILES_MAX: usize = 3;
const SESSION_KEPT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The files a Codex patch names: `*** Update File: PATH` and its kin, or `+++ b/PATH` of a unified diff.
fn patch_paths(patch: &str) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for line in patch.lines() {
        let named = ["*** Update File: ", "*** Add File: ", "*** Move to: ", "+++ b/"].iter().find_map(|mark| line.strip_prefix(mark));
        if let Some(path) = named.map(str::trim).filter(|path| !path.is_empty()) {
            if !paths.iter().any(|other| other == path) {
                paths.push(path.to_string());
            }
        }
    }
    paths
}

/// The files the event's tool call edits.
fn edited(harness: &str, event: &Json) -> Vec<String> {
    let input = event.get("tool_input");
    let field = |name: &str| input.and_then(|input| input.get(name)).and_then(Json::as_str);
    if let Some(path) = field("file_path") {
        return vec![path.to_string()];
    }
    if harness == "codex" {
        return field("command").map(patch_paths).unwrap_or_default();
    }
    Vec::new()
}

/// What this session was already told, so the same text is not sent twice.
struct Told {
    file: Option<PathBuf>,
    lines: HashSet<String>,
}

impl Told {
    fn load(git_dir: &Path, session_id: Option<&str>) -> Told {
        let name: String = session_id.unwrap_or("").chars().filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')).take(80).collect();
        if name.is_empty() {
            return Told { file: None, lines: HashSet::new() };
        }
        let file = git_dir.join("chain-brief").join("sessions").join(name);
        let lines = fs::read_to_string(&file).unwrap_or_default().lines().map(str::to_string).collect();
        Told { file: Some(file), lines }
    }

    /// True the first time `key` is seen in this session.
    fn first(&mut self, key: &str) -> bool {
        self.lines.insert(key.replace('\n', "\\n"))
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let Some(folder) = file.parent() else { return };
        if fs::create_dir_all(folder).is_err() {
            return;
        }
        let mut lines: Vec<&str> = self.lines.iter().map(String::as_str).collect();
        lines.sort();
        let _ = fs::write(file, lines.join("\n"));
        // Sessions end without notice: drop the records of old ones.
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let old = entry.metadata().and_then(|meta| meta.modified()).is_ok_and(|at| SystemTime::now().duration_since(at).is_ok_and(|age| age > SESSION_KEPT));
            if old {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// The adapter may request a single-file fallback after a full graph lookup
/// timed out. Git must list this exact file, tracked or eligible for tracking.
fn file_only(cwd: &Path, given: &str, after: bool, session: Option<&str>) -> Option<Vec<String>> {
    let (repo, head) = Repo::discover(cwd, after).ok()?;
    // Check the supplied path before resolving links. An outside link can
    // point at an otherwise eligible file inside the checkout.
    let absolute = cwd.join(given);
    if !absolute.starts_with(&repo.root) || absolute.components().any(|part| part == std::path::Component::ParentDir) {
        return None;
    }
    let path = repo.relative(cwd, given);
    if path.len() > 1024 || path.chars().any(char::is_control) || path.split('/').any(|part| part == ".git") || lang::of(&path).is_none()
        || fs::canonicalize(&absolute).ok()? != fs::canonicalize(&repo.root).ok()?.join(&path)
    {
        return None;
    }
    let listed = repo.list(&["--literal-pathspecs", "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", &path])?;
    if listed.len() != 1 || listed[0] != path {
        return None;
    }
    let source = String::from_utf8(repo.read(&path, SIZE_MAX)?).ok()?;
    let config = scan::config(&repo).ok()?;
    if !after {
        let shapes = lang::measure(&path, &source)?;
        let mut lines = vec![format!("Chain Brief file only · {path} · {} measured function(s). Use a full brief for callers and tests.", shapes.len())];
        if let Some((function, shape)) = shapes.iter().max_by_key(|(_, shape)| (shape.seq_await, shape.awaits, shape.depth, shape.branches)) {
            lines.push(format!("Line {} · {function} · loop depth {} · {} await(s) inside loops", shape.line, shape.depth, shape.awaits));
        }
        return Some(lines);
    }

    if !config.measurable(&path) {
        return None;
    }
    let before = head_source(&repo, &head?, &path)?;
    if before.as_deref() == Some(source.as_str()) {
        return None;
    }
    let mut moved = compare_with(|text| lang::measure(&path, text), before.as_deref(), &source, config.limits)?;
    moved.sort_by_key(|row| (std::cmp::Reverse(row.severity), row.line));
    let mut told = Told::load(&repo.git_dir, session);
    let lines = cost_lines(moved.iter().map(|row| (path.as_str(), row)), &mut told, 3);
    if !lines.is_empty() {
        told.save();
    }
    Some(lines)
}

/// A successful empty tree lookup means a new file. On any other missing
/// evidence stay quiet. Check type and size before reading the immutable blob.
fn head_source(repo: &Repo, head: &str, path: &str) -> Option<Option<String>> {
    let entries = repo.list(&["--literal-pathspecs", "ls-tree", "-lz", head, "--", path])?;
    if entries.is_empty() {
        return Some(None);
    }
    let [entry] = entries.as_slice() else { return None };
    let (meta, name) = entry.split_once('\t')?;
    let mut parts = meta.split_whitespace();
    if name != path || !matches!(parts.next()?, "100644" | "100755") || parts.next()? != "blob" {
        return None;
    }
    let blob = parts.next()?;
    let size = parts.next()?.parse::<u64>().ok()?;
    if size > SIZE_MAX {
        return None;
    }
    let bytes = repo.bytes(&["cat-file", "blob", blob])?;
    if bytes.len() as u64 != size {
        return None;
    }
    Some(Some(String::from_utf8(bytes).ok()?))
}

fn cost_lines<'a>(rows: impl Iterator<Item = (&'a str, &'a Moved)>, told: &mut Told, limit: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for (path, moved) in rows.filter(|(_, moved)| moved.verdict == Verdict::Degraded).take(limit) {
        let line = format!("- {}:{} `{}`: {}", path, moved.line, moved.function, moved.reasons.join("; "));
        if told.first(&format!("cost\t{line}")) {
            lines.push(line);
        }
    }
    if !lines.is_empty() {
        lines.insert(0, "chain-brief: this edit made these functions costlier to run than the last commit (shape, not big-O). Keep it only if intended:".to_string());
    }
    lines
}

fn context(name: &str, lines: &[String]) -> Option<String> {
    if lines.is_empty() {
        return None;
    }
    let reply = Json::obj(vec![(
        "hookSpecificOutput",
        Json::obj(vec![("hookEventName", Json::str(name)), ("additionalContext", Json::str(lines.join("\n")))]),
    )]);
    Some(format!("{}\n", reply.compact()))
}

/// The reply to one hook event. `Ok(None)`: nothing to say, write nothing.
pub fn hook(harness: &str, event_text: &str) -> Result<Option<String>, String> {
    if !HARNESSES.contains(&harness) {
        return Err(format!("unknown harness {harness}; known: {}", HARNESSES.join(", ")));
    }
    let event = json::parse(event_text).map_err(|error| format!("hook event: {error}"))?;
    let name = event.get("hook_event_name").and_then(Json::as_str).unwrap_or("PreToolUse");
    let after = name == "PostToolUse";
    if !after && name != "PreToolUse" {
        return Ok(None);
    }
    let paths = edited(harness, &event);
    if paths.is_empty() {
        return Ok(None);
    }
    let cwd = event.get("cwd").and_then(Json::as_str).map(PathBuf::from).or_else(|| std::env::current_dir().ok()).ok_or("no current folder")?;
    if event.get("chain_brief_file_only").and_then(Json::as_bool) == Some(true) {
        let [path] = paths.as_slice() else { return Ok(None) };
        let session_id = event.get("session_id").and_then(Json::as_str);
        return Ok(file_only(&cwd, path, after, session_id).and_then(|lines| context(name, &lines)));
    }
    // The file may sit in another repository than the session's folder: its own folder decides.
    let first = Path::new(&paths[0]);
    let beside = if first.is_absolute() { first.parent().map(Path::to_path_buf) } else { None };
    let folder = beside.filter(|folder| folder.is_dir()).unwrap_or_else(|| cwd.clone());
    let session = Session::open(&folder)?;
    let mut told = Told::load(&session.repo.git_dir, event.get("session_id").and_then(Json::as_str));

    let mut lines: Vec<String> = Vec::new();
    if after {
        let relative: HashSet<String> = paths.iter().map(|path| session.repo.relative(&cwd, path)).collect();
        let report = session.cost("HEAD", Head::Worktree, Some(&relative))?;
        lines = cost_lines(report.functions.iter().map(|row| (row.path.as_str(), &row.moved)), &mut told, usize::MAX);
    } else {
        // Only the files briefed now are marked as told; the rest of a wide patch can be briefed later.
        let mut fresh: Vec<String> = Vec::new();
        for path in paths {
            let key = format!("brief\t{}", session.repo.relative(&cwd, &path));
            if fresh.len() < FILES_MAX && session.graph.number(&session.repo.relative(&cwd, &path)).is_some() && told.first(&key) {
                fresh.push(path);
            }
        }
        for subject in session.brief(&cwd, &fresh).subjects.iter().filter(|subject| subject.known) {
            lines.extend(subject.lines());
        }
        if !lines.is_empty() {
            lines.insert(0, "chain-brief, computed from the import graph and git history (reach and shape, not behaviour):".to_string());
        }
    }
    told.save();
    Ok(context(name, &lines))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_codex_patch_names_its_files_once() {
        let patch = "*** Begin Patch\n*** Update File: api/shelf.ts\n@@\n-old\n+new\n*** Add File: api/bin.ts\n+x\n*** Update File: api/shelf.ts\n*** Delete File: api/gone.ts\n*** End Patch\n";
        assert_eq!(patch_paths(patch), ["api/shelf.ts", "api/bin.ts"]);
        assert_eq!(patch_paths("--- a/web/a.ts\n+++ b/web/a.ts\n@@ -1 +1 @@\n"), ["web/a.ts"]);
        assert!(patch_paths("npm test").is_empty());
    }

    #[test]
    fn events_without_a_file_or_of_another_kind_say_nothing() {
        assert_eq!(hook("claude-code", r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#), Ok(None));
        assert_eq!(hook("claude-code", r#"{"hook_event_name":"Stop"}"#), Ok(None));
        assert_eq!(hook("codex", r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"npm test"}}"#), Ok(None));
        assert!(hook("claude-code", "not json").is_err());
        assert!(hook("someone-else", "{}").unwrap_err().contains("claude-code, codex"));
    }
}
