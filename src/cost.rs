//! Cost of a change: which functions got costlier or cheaper to run between
//! two versions, and which surfaces the changed file lands on.
//!
//! Compares every changed source file between the merge base of a ref and a
//! head, function by function. Both versions are read from git (or the head
//! from the working tree). Nothing read is ever run. Tests, fixtures, type
//! declarations and migrations are not measured: tests are not shipped, and
//! a migration runs once.

use std::collections::HashSet;

use crate::brief::SIZE_MAX;
use crate::config::Config;
use crate::git::Repo;
use crate::graph::{Around, Graph};
use crate::json::Json;
use crate::lang;
use crate::shape::{compare_with, Moved, Verdict};

/// What the base is compared with.
pub enum Head<'a> {
    /// A commit, by any name git understands.
    Ref(&'a str),
    /// The files on disk, including changes not committed and files not tracked yet.
    Worktree,
}

pub struct Row {
    pub path: String,
    pub moved: Moved,
    pub reach: Option<Around>,
    /// Severity, multiplied by the number of surfaces the file lands on.
    pub rank: i64,
}

pub struct Report {
    /// The commit both sides are compared from: the merge base.
    pub base: String,
    /// The head commit, or `working tree`.
    pub head: String,
    pub files_measured: usize,
    pub files_unread: Vec<String>,
    pub functions: Vec<Row>,
}

mod methods;
pub use methods::{method_impact, MethodReport};

fn merge_base(repo: &Repo, base: &str, head: &Head<'_>) -> Result<(String, String), String> {
    let base_id = repo.commit(base).ok_or_else(|| format!("not a commit: {base}"))?;
    let head_id = match head {
        Head::Ref(name) => repo.commit(name).ok_or_else(|| format!("not a commit: {name}"))?,
        Head::Worktree => repo.commit("HEAD").ok_or("the repository has no commit yet")?,
    };
    let fork = repo.text(&["merge-base", &base_id, &head_id]).map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
    let fork = fork.ok_or_else(|| format!("no merge base for {base} and the head"))?;
    Ok((fork, head_id))
}

/// Measure the change from the merge base of `base` and the head, up to the head.
/// `only`, when given, limits the report to these paths.
pub fn report(repo: &Repo, graph: &Graph, config: &Config, base: &str, head: Head, only: Option<&HashSet<String>>) -> Result<Report, String> {
    let (fork, head_id) = merge_base(repo, base, &head)?;
    let worktree = matches!(head, Head::Worktree);

    let mut diff = vec!["diff", "--name-status", "--no-renames", "-z", fork.as_str()];
    if !worktree {
        diff.push(head_id.as_str());
    }
    let fields = repo.list(&diff).ok_or("git diff failed")?;
    let mut changed: Vec<(bool, String)> = fields.chunks(2).filter(|pair| pair.len() == 2 && pair[0] != "D").map(|pair| (pair[0] == "A", pair[1].clone())).collect();
    if worktree {
        let untracked = repo.list(&["ls-files", "-o", "--exclude-standard", "-z"]).unwrap_or_default();
        changed.extend(untracked.into_iter().map(|path| (true, path)));
    }

    let changed: Vec<(bool, String)> =
        changed.into_iter().filter(|(_, path)| config.measurable(path) && only.is_none_or(|only| only.contains(path))).collect();
    // Every version needed from git, asked for in one go.
    let mut requests: Vec<(&str, &str)> = Vec::new();
    for (added, path) in &changed {
        if !worktree {
            requests.push((&head_id, path));
        }
        if !added {
            requests.push((&fork, path));
        }
    }
    let mut blobs = repo.blobs(&requests).into_iter();
    let sized = |bytes: Option<Vec<u8>>| bytes.filter(|bytes| bytes.len() as u64 <= SIZE_MAX);

    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    let mut functions: Vec<Row> = Vec::new();
    let mut unread: Vec<String> = Vec::new();
    let mut measured = 0;
    for (added, path) in &changed {
        let path = path.clone();
        let after = if worktree { repo.read(&path, SIZE_MAX) } else { sized(blobs.next().flatten()) };
        let before = if *added { Some(None) } else { sized(blobs.next().flatten()).map(Some) };
        let (Some(after), Some(before)) = (after, before) else {
            unread.push(path);
            continue;
        };
        let Some(rows) = compare_with(|source| lang::measure(&path, source), before.map(text).as_deref(), &text(after), config.limits) else {
            unread.push(path);
            continue;
        };
        measured += 1;
        for moved in rows {
            let reach = graph.number(&path).map(|number| graph.reach(number, config));
            let surfaces = reach.as_ref().map_or(1, |reach| reach.surfaces.len().max(1));
            functions.push(Row { path: path.clone(), rank: moved.severity * surfaces as i64, moved, reach });
        }
    }
    functions.sort_by(|a, b| {
        (a.moved.verdict != Verdict::Degraded, -a.rank, &a.path, a.moved.line).cmp(&(b.moved.verdict != Verdict::Degraded, -b.rank, &b.path, b.moved.line))
    });
    unread.sort();
    Ok(Report { base: fork, head: if worktree { "working tree".to_string() } else { head_id }, files_measured: measured, files_unread: unread, functions })
}

impl Report {
    fn count(&self, verdict: Verdict) -> usize {
        self.functions.iter().filter(|row| row.moved.verdict == verdict).count()
    }

    pub fn text(&self) -> String {
        let mut lines = vec![format!(
            "Chain cost: {} function(s) costlier, {} cheaper, {} file(s) measured, {} unread.",
            self.count(Verdict::Degraded),
            self.count(Verdict::Improved),
            self.files_measured,
            self.files_unread.len()
        )];
        for row in &self.functions {
            let place = match &row.reach {
                Some(reach) => reach.surfaces.keys().cloned().collect::<Vec<_>>().join(", "),
                None => "reach unknown".to_string(),
            };
            lines.push(format!(
                "- {}: {}:{} {}: {} [{place}]",
                row.moved.verdict.word(),
                row.path,
                row.moved.line,
                row.moved.function,
                row.moved.reasons.join("; ")
            ));
        }
        for path in &self.files_unread {
            lines.push(format!("- unread: {path} (brackets do not balance, or the file is too large)"));
        }
        format!("{}\n", lines.join("\n"))
    }

    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("schema", Json::num(1)),
            ("base", Json::str(&self.base)),
            ("head", Json::str(&self.head)),
            ("filesMeasured", Json::count(self.files_measured)),
            ("filesUnread", Json::strings(self.files_unread.iter().cloned())),
            ("degraded", Json::count(self.count(Verdict::Degraded))),
            ("improved", Json::count(self.count(Verdict::Improved))),
            (
                "functions",
                Json::Arr(
                    self.functions
                        .iter()
                        .map(|row| {
                            Json::obj(vec![
                                ("path", Json::str(&row.path)),
                                ("function", Json::str(&row.moved.function)),
                                ("line", Json::num(row.moved.line)),
                                ("verdict", Json::str(row.moved.verdict.word())),
                                ("reasons", Json::strings(row.moved.reasons.iter().cloned())),
                                ("severity", Json::Num(row.moved.severity as f64)),
                                ("rank", Json::Num(row.rank as f64)),
                                ("before", row.moved.before.as_ref().map_or(Json::Null, |shape| shape.json())),
                                ("after", row.moved.after.json()),
                                ("reach", row.reach.as_ref().map_or(Json::Null, Around::json)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_is_one_line_when_nothing_moved() {
        let report = Report { base: "a".into(), head: "b".into(), files_measured: 4, files_unread: Vec::new(), functions: Vec::new() };
        assert_eq!(report.text(), "Chain cost: 0 function(s) costlier, 0 cheaper, 4 file(s) measured, 0 unread.\n");
        assert_eq!(report.json().get("schema").unwrap().as_f64(), Some(1.0));
    }
}
