//! The brief: what a file or folder touches, as a few lines.
//!
//! For each subject it says, from the import graph and git history, what
//! cannot be seen by reading the file:
//!
//! - who imports it, directly or through other files, grouped by surface,
//!   and how many tests sit on that chain
//! - whether it is a hub (many importers) or part of an import cycle
//! - the nearest tests: the ones to run and to extend
//! - functions in it that are already costly to run
//! - files that usually change in the same commit
//!
//! The facts are reach and shape, not behaviour.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::config::Config;
use crate::git::Repo;
use crate::graph::{Around, Graph};
use crate::json::Json;
use crate::outline::is_test_block;
use crate::lang::measure;
use crate::shape::Shape;

/// Larger files are not measured.
pub const SIZE_MAX: u64 = 1_000_000;
const SOURCES_READ: usize = 400;
const TESTS_SHOWN: usize = 6;
const FUNCTIONS_SHOWN: usize = 5;
const COMPANIONS_SHOWN: usize = 5;
const HISTORY_COMMITS: usize = 60;
const WIDE_COMMIT: usize = 40;
const COMPANION_MIN: usize = 3;

/// A function that already nests iteration or awaits inside a loop.
#[derive(Debug)]
pub struct Costly {
    pub path: String,
    pub function: String,
    pub shape: Shape,
}

/// A file that changed in the same commits as the subject.
#[derive(Debug, PartialEq)]
pub struct Companion {
    pub path: String,
    pub together: usize,
    pub commits: usize,
}

#[derive(Debug)]
pub struct Cycle {
    /// Files in the largest cycle that a member of the subject is in.
    pub size: usize,
    /// The member that is in it.
    pub via: String,
    /// How many members of the subject are in any cycle.
    pub members: usize,
}

#[derive(Debug)]
pub struct LogicElsewhere {
    pub name: String,
    pub copies: usize,
    pub locations: Vec<(String, u32)>,
    pub drifted: bool,
    pub sibling_strength: usize,
}

/// The brief for one subject: a file, or a folder standing for the source files under it.
#[derive(Debug)]
pub struct Subject {
    pub label: String,
    pub folder: bool,
    /// False: nothing in the import graph answers to this path.
    pub known: bool,
    pub members: usize,
    pub around: Around,
    pub hub: bool,
    pub cycle: Option<Cycle>,
    pub costly: Vec<Costly>,
    /// Members whose brackets do not balance, so their functions were not measured.
    pub unread: Vec<String>,
    pub companions: Vec<Companion>,
    pub same_logic: Vec<LogicElsewhere>,
}

/// Functions of a file that already nest iteration or await inside a loop. `None`: unread.
pub fn costly(path: &str, source: &str) -> Option<Vec<(String, Shape)>> {
    let shapes = measure(path, source)?;
    Some(shapes.into_iter().filter(|(name, shape)| (shape.depth >= 2 || shape.seq_await > 0) && !is_test_block(name)).collect())
}

/// Files that changed in the same commits as `path`.
///
/// `log` is `git log --format=%x01 --name-only` for the commits that touched
/// `path`. Commits wider than 40 files (merges of long branches, mass
/// renames) say nothing about what belongs together and are skipped. A file
/// must appear 3 times to count as a pattern.
pub fn companions(log: &str, path: &str) -> Vec<Companion> {
    let mut together: HashMap<&str, usize> = HashMap::new();
    let mut commits = 0;
    for block in log.split('\u{1}') {
        let names: Vec<&str> = block.split('\n').filter(|name| !name.trim().is_empty()).collect();
        if names.is_empty() || names.len() > WIDE_COMMIT {
            continue;
        }
        commits += 1;
        for name in names {
            if name != path {
                *together.entry(name).or_insert(0) += 1;
            }
        }
    }
    let mut rows: Vec<Companion> = together
        .into_iter()
        .filter(|&(_, count)| count >= COMPANION_MIN)
        .map(|(name, count)| Companion { path: name.to_string(), together: count, commits })
        .collect();
    rows.sort_by(|a, b| b.together.cmp(&a.together).then_with(|| a.path.cmp(&b.path)));
    rows
}

/// The brief for one subject. `sources` are the members' texts; `log` is the subject's history.
pub fn describe(label: &str, members: &[usize], graph: &Graph, sources: &[(String, String)], log: &str, config: &Config) -> Subject {
    let folder = members.len() > 1 || graph.number(label).is_none();
    let around = graph.around(members, TESTS_SHOWN, config);
    let in_cycle: Vec<(usize, &str)> =
        members.iter().filter(|&&member| graph.cycle[member] > 0).map(|&member| (graph.cycle[member], graph.paths[member].as_str())).collect();
    let cycle = in_cycle.iter().max().map(|&(size, via)| Cycle { size, via: via.to_string(), members: in_cycle.len() });
    let mut rows: Vec<Costly> = Vec::new();
    let mut unread: Vec<String> = Vec::new();
    for (path, source) in sources {
        match costly(path, source) {
            Some(found) => rows.extend(found.into_iter().map(|(function, shape)| Costly { path: path.clone(), function, shape })),
            None => unread.push(path.clone()),
        }
    }
    rows.sort_by(|a, b| {
        (b.shape.depth, b.shape.seq_await).cmp(&(a.shape.depth, a.shape.seq_await)).then_with(|| (&a.path, a.shape.line).cmp(&(&b.path, b.shape.line)))
    });
    let inside: HashSet<&str> = members.iter().map(|&member| graph.paths[member].as_str()).collect();
    let companions = companions(log, label).into_iter().filter(|row| !inside.contains(row.path.as_str())).collect();
    Subject {
        label: label.to_string(),
        folder,
        known: true,
        members: members.len(),
        hub: around.files >= config.hub_importers,
        around,
        cycle,
        costly: rows,
        unread,
        companions,
        same_logic: Vec::new(),
    }
}

impl Subject {
    fn unknown(label: &str) -> Subject {
        Subject {
            label: label.to_string(),
            folder: false,
            known: false,
            members: 0,
            around: Around::default(),
            hub: false,
            cycle: None,
            costly: Vec::new(),
            unread: Vec::new(),
            companions: Vec::new(),
            same_logic: Vec::new(),
        }
    }

    /// True when the brief says something a reader would act on.
    pub fn notable(&self) -> bool {
        self.known
    }

    pub fn lines(&self) -> Vec<String> {
        if !self.known {
            return vec![format!("### {}", self.label), "- Not in the import graph (not code, ignored by git, or outside the repository). Nothing known.".to_string()];
        }
        let folder = self.folder;
        let around = &self.around;
        let mut lines = vec![if folder { format!("### {}/ ({} source files)", self.label, self.members) } else { format!("### {}", self.label) }];
        let surfaces: Vec<String> = around.surfaces.iter().map(|(name, count)| format!("{name} {count}")).collect();
        let place = if surfaces.is_empty() { "none".to_string() } else { surfaces.join(", ") };
        let outside = if folder { "other file(s) import these" } else { "file(s) import it" };
        lines.push(format!(
            "- Reach: {} {outside}, directly or through others ({place}); {} test file(s) on that chain.",
            around.files, around.tests
        ));
        if self.hub {
            lines.push(format!("- Note: hub: a change here reaches {} files. Plan for a wide test run.", around.files));
        }
        if around.surfaces.len() > 1 {
            lines.push(format!("- Note: shared by {} surfaces. Check each one's use before changing a signature.", around.surfaces.len()));
        }
        if let Some(cycle) = &self.cycle {
            let which = if folder { format!("{} file(s) are, largest via `{}`", cycle.members, cycle.via) } else { format!("`{}` is", cycle.via) };
            lines.push(format!("- Note: {which} in an import cycle of {} files. Do not add an import that deepens it.", cycle.size));
        }
        if around.nearest.is_empty() {
            lines.push("- Nearest tests: none import this. By the graph's reading a change here is untested.".to_string());
        } else {
            let tests: Vec<String> = around.nearest.iter().map(|test| format!("`{test}`")).collect();
            lines.push(format!("- Nearest tests: {}.", tests.join(", ")));
        }
        if !self.costly.is_empty() {
            let shown: Vec<String> = self
                .costly
                .iter()
                .take(FUNCTIONS_SHOWN)
                .map(|row| {
                    let place = if folder { format!("{}:", row.path.rsplit('/').next().unwrap_or(&row.path)) } else { "line ".to_string() };
                    let awaits = if row.shape.seq_await > 0 { format!(", {} await(s) in a loop", row.shape.seq_await) } else { String::new() };
                    format!("`{}` ({place}{}: nesting {}{awaits})", row.function, row.shape.line, row.shape.depth)
                })
                .collect();
            let more = if self.costly.len() > FUNCTIONS_SHOWN { format!(" and {} more", self.costly.len() - FUNCTIONS_SHOWN) } else { String::new() };
            lines.push(format!("- Already costly: {}{more}. Do not add work inside these loops without a reason.", shown.join("; ")));
        }
        if !self.unread.is_empty() {
            let shown: Vec<String> = self.unread.iter().take(FUNCTIONS_SHOWN).map(|path| format!("`{path}`")).collect();
            let more = if self.unread.len() > FUNCTIONS_SHOWN { format!(" and {} more", self.unread.len() - FUNCTIONS_SHOWN) } else { String::new() };
            lines.push(format!("- Unread: brackets do not balance in {}{more}, so its functions were not measured.", shown.join(", ")));
        }
        if !self.companions.is_empty() {
            let shown: Vec<String> = self
                .companions
                .iter()
                .take(COMPANIONS_SHOWN)
                .map(|row| format!("`{}` ({} of {} commits)", row.path, row.together, row.commits))
                .collect();
            lines.push(format!("- Usually changes with: {}. If the task does not name them, ask why.", shown.join(", ")));
        }
        if !self.same_logic.is_empty() {
            let entries: Vec<_> = self.same_logic.iter().take(3).map(|logic| {
                let locations: Vec<_> = logic.locations.iter().take(3).map(|(path, line)| format!("`{path}:{line}`")).collect();
                let classification = if logic.drifted {
                    format!(" [same name, diverged; {} other shared sibling functions]", logic.sibling_strength)
                } else { String::new() };
                format!("`{}` also in {} ({} copies){classification}", logic.name, locations.join(", "), logic.copies)
            }).collect();
            lines.push(format!("- Same logic elsewhere: {}.", entries.join("; ")));
        }
        lines
    }

    pub fn json(&self) -> Json {
        let kind = if !self.known {
            "unknown"
        } else if self.folder {
            "folder"
        } else {
            "file"
        };
        Json::obj(vec![
            ("path", Json::str(&self.label)),
            ("kind", Json::str(kind)),
            ("sourceFiles", Json::count(self.members)),
            ("reach", self.around.json()),
            ("hub", Json::Bool(self.hub)),
            (
                "cycle",
                self.cycle.as_ref().map_or(Json::Null, |cycle| {
                    Json::obj(vec![("size", Json::count(cycle.size)), ("via", Json::str(&cycle.via)), ("members", Json::count(cycle.members))])
                }),
            ),
            ("nearestTests", Json::strings(self.around.nearest.iter().cloned())),
            (
                "costly",
                Json::Arr(
                    self.costly
                        .iter()
                        .map(|row| {
                            Json::obj(vec![
                                ("path", Json::str(&row.path)),
                                ("function", Json::str(&row.function)),
                                ("line", Json::num(row.shape.line)),
                                ("depth", Json::num(row.shape.depth)),
                                ("seqAwait", Json::num(row.shape.seq_await)),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("unread", Json::strings(self.unread.iter().cloned())),
            ("sameLogicElsewhere", Json::Arr(self.same_logic.iter().map(|logic| Json::obj(vec![
                ("function", Json::str(&logic.name)), ("copies", Json::count(logic.copies)),
                ("drifted", Json::Bool(logic.drifted)), ("siblingStrength", Json::count(logic.sibling_strength)),
                ("locations", Json::Arr(logic.locations.iter().map(|(path, line)| Json::obj(vec![("path", Json::str(path)), ("line", Json::num(*line))])).collect())),
            ])).collect())),
            (
                "changesWith",
                Json::Arr(
                    self.companions
                        .iter()
                        .map(|row| Json::obj(vec![("path", Json::str(&row.path)), ("together", Json::count(row.together)), ("commits", Json::count(row.commits))]))
                        .collect(),
                ),
            ),
        ])
    }
}

/// The files of the last non-merge commits that touched `path`, one block per commit.
fn history(repo: &Repo, path: &str) -> String {
    let limit = format!("-n{HISTORY_COMMITS}");
    let commits = repo.text(&["log", &limit, "--no-merges", "--format=%H", "--", path]).unwrap_or_default();
    let ids: Vec<&str> = commits.split_whitespace().collect();
    if ids.is_empty() {
        return String::new();
    }
    let mut args = vec!["log", "--no-walk=unsorted", "--format=%x01", "--name-only"];
    args.extend(ids);
    repo.text(&args).unwrap_or_default()
}

pub struct Brief {
    pub subjects: Vec<Subject>,
}

/// The brief for each path, in the order given, each once. Paths are relative to the repository root.
pub fn brief(repo: &Repo, graph: &Graph, config: &Config, paths: &[String]) -> Brief {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut subjects = Vec::new();
    for path in paths {
        let trimmed = path.trim_end_matches('/');
        if !seen.insert(trimmed) {
            continue;
        }
        let whole = trimmed.is_empty() || trimmed == ".";
        let label = if whole { "." } else { trimmed };
        let members = match graph.number(label) {
            Some(number) => vec![number],
            None => graph.under(if whole { "" } else { label }, config),
        };
        if members.is_empty() {
            subjects.push(Subject::unknown(label));
            continue;
        }
        let mut sources = Vec::new();
        for &member in members.iter().take(SOURCES_READ) {
            let member_path = &graph.paths[member];
            if config.measurable(member_path) {
                if let Some(bytes) = repo.read(member_path, SIZE_MAX) {
                    sources.push((member_path.clone(), String::from_utf8_lossy(&bytes).into_owned()));
                }
            }
        }
        subjects.push(describe(label, &members, graph, &sources, &history(repo, label), config));
    }
    let function_paths: Vec<_> = subjects.iter().filter(|subject| subject.known && !subject.folder).map(|subject| subject.label.clone()).collect();
    if !function_paths.is_empty() {
        // This extra fact is informational. A similarity index failure must not
        // prevent the existing import/history brief from answering.
        if let Ok(twins) = crate::function_twins::report(repo, config, &function_paths, None) {
            for subject in subjects.iter_mut().filter(|subject| subject.known && !subject.folder) {
                let mut names = HashSet::new();
                // Divergence is the fact most likely to be hidden by the
                // three-name budget; prefer it here, while the full twins
                // report keeps normal same-name matches before drifted ones.
                let groups = twins.drifted_groups.iter().map(|drift| (&drift.group, true, drift.sibling_strength))
                    .chain(twins.groups.iter().map(|group| (group, false, 0)));
                for (group, drifted, sibling_strength) in groups {
                    let Some((position, member)) = group.members.iter().enumerate().find(|(_, member)| member.path == subject.label) else { continue };
                    if !names.insert(member.simple.as_str()) { continue; }
                    let locations: Vec<_> = group.members.iter().enumerate().filter(|(other, _)| *other != position)
                        .take(3).map(|(_, other)| (other.path.clone(), other.start)).collect();
                    if locations.is_empty() { continue; }
                    subject.same_logic.push(LogicElsewhere { name: member.simple.clone(), copies: group.copies, locations, drifted, sibling_strength });
                    if subject.same_logic.len() == 3 { break; }
                }
            }
        }
    }
    Brief { subjects }
}

impl Brief {
    fn surfaces(&self) -> BTreeSet<&str> {
        self.subjects.iter().flat_map(|subject| subject.around.surfaces.keys().map(String::as_str)).collect()
    }

    fn widest(&self) -> usize {
        self.subjects.iter().map(|subject| subject.around.tests).max().unwrap_or(0)
    }

    pub fn text(&self) -> String {
        let surfaces: Vec<&str> = self.surfaces().into_iter().collect();
        let mut lines = vec![
            "## Chain brief".to_string(),
            String::new(),
            "Computed from the import graph and git history, not written by a model. \
             It shows what the named files can reach and what shape they are in, not how they behave."
                .to_string(),
            String::new(),
            format!(
                "Surfaces reached: {}. Widest test chain: {} test file(s).",
                if surfaces.is_empty() { "none".to_string() } else { surfaces.join(", ") },
                self.widest()
            ),
            String::new(),
        ];
        for subject in &self.subjects {
            lines.extend(subject.lines());
            lines.push(String::new());
        }
        format!("{}\n", lines.join("\n").trim_end())
    }

    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("schema", Json::num(1)),
            ("surfaces", Json::strings(self.surfaces())),
            ("widestTestChain", Json::count(self.widest())),
            ("subjects", Json::Arr(self.subjects.iter().map(Subject::json).collect())),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::tests::fixture;

    const SERVICE: &str = "export class StockService {
  async fetch(codes: string[]) {
    for (const code of codes) {
      await this.store.findOne({ where: { code } });
    }
  }

  title(bin: Bin) {
    return bin.title;
  }
}
";

    fn log() -> String {
        let mut log = "\u{1}\napi/src/stock/stock.service.ts\napi/src/stock/stock.shape.ts\n".repeat(3);
        log.push_str("\u{1}\napi/src/stock/stock.service.ts\nNOTES.md\n");
        log.push_str("\u{1}\n");
        for number in 0..60 {
            log.push_str(&format!("sweep/file{number}.ts\n"));
        }
        log
    }

    fn numbers(graph: &Graph, paths: &[&str]) -> Vec<usize> {
        paths.iter().map(|path| graph.number(path).unwrap()).collect()
    }

    #[test]
    fn one_file_names_surfaces_tests_costly_functions_and_companions() {
        let graph = fixture();
        let path = "api/src/stock/stock.service.ts";
        let subject = describe(path, &numbers(&graph, &[path]), &graph, &[(path.to_string(), SERVICE.to_string())], &log(), &Config::default());
        let text = subject.lines().join("\n");
        assert!(text.contains("### api/src/stock/stock.service.ts"), "{text}");
        assert!(text.contains("1 file(s) import it, directly or through others (api 1); 1 test file(s)"), "{text}");
        assert!(text.contains("`api/src/stock/stock.service.spec.ts`"), "{text}");
        assert!(text.contains("`StockService.fetch` (line 2: nesting 1, 1 await(s) in a loop)"), "{text}");
        assert!(!text.contains("StockService.title"), "{text}");
        assert!(text.contains("`api/src/stock/stock.shape.ts` (3 of 4 commits)"), "{text}");
        assert!(!text.contains("NOTES.md"), "{text}"); // together once: not a pattern
        assert!(!text.contains("sweep/file"), "{text}"); // a 60-file commit says nothing about what belongs together
    }

    #[test]
    fn shared_file_and_cycle_are_called_out() {
        let graph = fixture();
        let config = Config::default();
        let shared = "packages/units/src/length.ts";
        let lines = describe(shared, &numbers(&graph, &[shared]), &graph, &[], "", &config).lines();
        assert!(lines.contains(&"- Note: shared by 2 surfaces. Check each one's use before changing a signature.".to_string()), "{lines:?}");
        let lines = describe("api/src/ping.ts", &numbers(&graph, &["api/src/ping.ts"]), &graph, &[], "", &config).lines();
        assert!(lines.iter().any(|line| line.contains("`api/src/ping.ts` is in an import cycle of 2 files")), "{lines:?}");
        // pong imports ping, but it is a source file: no test reaches the cycle
        assert!(lines.iter().any(|line| line.contains("Nearest tests: none import this")), "{lines:?}");
    }

    #[test]
    fn a_folder_is_one_subject() {
        let graph = fixture();
        let config = Config::default();
        let members = graph.under("api/src/stock", &config);
        let service = "api/src/stock/stock.service.ts".to_string();
        let subject = describe("api/src/stock", &members, &graph, &[(service, SERVICE.to_string())], "", &config);
        let lines = subject.lines();
        assert_eq!(lines[0], "### api/src/stock/ (2 source files)");
        assert_eq!(subject.around.files, 0); // nothing outside the folder imports it
        assert_eq!(subject.around.tests, 1);
        assert!(lines.join("\n").contains("(stock.service.ts:2: nesting 1"), "{lines:?}");
    }

    #[test]
    fn a_hub_is_called_out_at_the_configured_size() {
        let graph = fixture();
        let shared = "packages/units/src/length.ts";
        let config = Config { hub_importers: 3, ..Config::default() };
        let subject = describe(shared, &numbers(&graph, &[shared]), &graph, &[], "", &config);
        assert!(subject.hub);
        assert!(subject.lines().contains(&"- Note: hub: a change here reaches 3 files. Plan for a wide test run.".to_string()));
        assert!(!describe(shared, &numbers(&graph, &[shared]), &graph, &[], "", &Config::default()).hub);
    }

    #[test]
    fn a_file_that_does_not_balance_is_named_unread() {
        let graph = fixture();
        let path = "web/lonely.ts";
        let subject = describe(path, &numbers(&graph, &[path]), &graph, &[(path.to_string(), "function open() {\n".to_string())], "", &Config::default());
        assert_eq!(subject.unread, [path]);
        assert!(subject.lines().iter().any(|line| line.starts_with("- Unread: brackets do not balance in `web/lonely.ts`")));
    }

    #[test]
    fn json_carries_the_same_facts() {
        let graph = fixture();
        let path = "api/src/stock/stock.service.ts";
        let subject = describe(path, &numbers(&graph, &[path]), &graph, &[(path.to_string(), SERVICE.to_string())], &log(), &Config::default());
        let value = Brief { subjects: vec![subject] }.json();
        assert_eq!(value.get("schema").unwrap().as_f64(), Some(1.0));
        let first = &value.get("subjects").unwrap().as_arr().unwrap()[0];
        assert_eq!(first.get("kind").unwrap().as_str(), Some("file"));
        assert_eq!(first.get("reach").unwrap().get("files").unwrap().as_f64(), Some(1.0));
        assert_eq!(first.get("costly").unwrap().as_arr().unwrap()[0].get("function").unwrap().as_str(), Some("StockService.fetch"));
        assert_eq!(first.get("changesWith").unwrap().as_arr().unwrap()[0].get("together").unwrap().as_f64(), Some(3.0));
    }
}
