//! Couple each NUL-delimited raw record to its zero-context hunk ranges.
//! Use Git's own rename detection. No quoted path or hunk title is parsed.
use super::{Config, Language, Repo, Script};
use std::{io::Read, process::Stdio};

const DIFF_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CHANGED: usize = 4096;

#[derive(Default)]
pub(super) struct Side {
    pub path: String,
    ranges: Vec<(u32, u32)>,
}
impl Side {
    pub fn touches(&self, start: u32, end: u32) -> bool {
        let first = self.ranges.partition_point(|&(_, last)| last < start);
        self.ranges.get(first).is_some_and(|&(line, _)| line <= end)
    }
    fn push(&mut self, range: &str) -> Result<(), String> {
        let (start, len) = range.split_once(',').unwrap_or((range, "1"));
        let start: u32 = start.parse().map_err(|_| "invalid hunk line")?;
        let len: u32 = len.parse().map_err(|_| "invalid hunk length")?;
        // A zero-length side is an insertion point, never an edit of the preceding line.
        if len > 0 {
            self.ranges.push((start, start.saturating_add(len - 1)));
        }
        Ok(())
    }
}

pub(super) struct Edit {
    pub old: Side,
    pub new: Side,
}

fn parse(config: &Config, bytes: &[u8]) -> Result<Vec<Edit>, String> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let boundary = bytes
        .windows(2)
        .position(|x| x == b"\0\0")
        .ok_or("invalid raw Git diff")?;
    let mut records = std::str::from_utf8(&bytes[..boundary])
        .map_err(|_| "non-UTF-8 path in Git diff")?
        .split('\0');
    let body = String::from_utf8_lossy(&bytes[boundary + 2..]);
    let mut patches = body.split("\ndiff --git ");
    let mut edits = Vec::new();
    let eligible = |p: &str| Script.accepts(p) && config.measurable(p);
    while let Some(header) = records.next() {
        let status = header
            .split_whitespace()
            .next_back()
            .ok_or("missing diff status")?;
        let first = records.next().ok_or("missing path")?;
        let second = if status.starts_with('R') {
            records.next().ok_or("missing rename path")?
        } else {
            first
        };
        let patch = patches.next().ok_or("missing Git patch")?;
        if !eligible(first) && !eligible(second) {
            continue;
        }
        if status == "U" {
            return Err("resolve merge conflicts before comparing methods".into());
        }
        let mut old = Side::default();
        let mut new = Side::default();
        if status != "A" && eligible(first) {
            old.path = first.into();
        }
        if status != "D" && eligible(second) {
            new.path = second.into();
        }
        for line in patch.lines().filter_map(|s| s.strip_prefix("@@ -")) {
            let (a, rest) = line.split_once(" +").ok_or("invalid hunk header")?;
            let (b, _) = rest.split_once(' ').ok_or("invalid new range")?;
            old.push(a)?;
            new.push(b)?;
        }
        if !old.ranges.is_empty() || !new.ranges.is_empty() || patch.contains("\nBinary files ") {
            edits.push(Edit { old, new });
        }
    }
    if patches.next().is_some() {
        return Err("raw records and Git patches disagree".into());
    }
    Ok(edits)
}

pub(super) fn changes(
    repo: &Repo,
    config: &Config,
    base: &str,
    head: Option<&str>,
) -> Result<Vec<Edit>, String> {
    let mut cmd = repo.command();
    cmd.args([
        "diff",
        "--raw",
        "-z",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--find-renames",
        "--unified=0",
        base,
    ]);
    if let Some(id) = head {
        cmd.arg(id);
    }
    let mut git = cmd
        .arg("--")
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let result = git
        .stdout
        .take()
        .ok_or("missing Git output")?
        .take(DIFF_BYTES + 1)
        .read_to_end(&mut bytes);
    let status = git.wait().map_err(|e| e.to_string())?;
    if bytes.len() as u64 > DIFF_BYTES {
        return Err("diff exceeds 16 MiB method comparison limit".into());
    }
    if result.is_err() || !status.success() {
        return Err("git diff failed".into());
    }
    let mut edits = parse(config, &bytes)?;
    if head.is_none() {
        let paths = repo
            .list(&["ls-files", "--others", "--exclude-standard", "-z"])
            .ok_or("git ls-files failed")?;
        for path in paths
            .into_iter()
            .filter(|path| Script.accepts(path) && config.measurable(path))
        {
            edits.push(Edit {
                old: Side::default(),
                new: Side {
                    path,
                    ranges: vec![(1, u32::MAX)],
                },
            });
        }
    }
    if edits.len() > MAX_CHANGED {
        return Err(format!("more than {MAX_CHANGED} changed scripts"));
    }
    Ok(edits)
}
