//! The scanner: from the files git knows to an import graph.
//!
//! Each file's language says what the file imports (`Language::facts`) and
//! then which file imports which (`Language::link`). The facts are cached
//! under the repository's git folder, keyed by the git blob id of the file,
//! so an unchanged file is never read twice. Files changed in the working
//! tree and files git does not track yet are read every time.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::thread;

use crate::config::{Config, CONFIG_FILE};
use crate::git::Repo;
use crate::graph::Graph;
use crate::json::Json;
use crate::lang::{self, File, World, LANGUAGES};

/// Larger files are not read for imports: they are bundles or generated code.
pub const SCAN_SIZE_MAX: u64 = 8_000_000;
const CACHE_HEAD: &str = "chain-brief facts 2";
const WORKERS_MAX: usize = 16;

#[derive(Debug, Default)]
pub struct Stats {
    pub files: usize,
    pub edges: usize,
    pub cycles: usize,
    pub largest_cycle: usize,
    /// Files read from disk this run.
    pub read: usize,
    /// Files whose facts came from the cache.
    pub cached: usize,
    /// Code files left out: unreadable, too large, or reaching outside the repository.
    pub skipped: usize,
    /// Files per language, for the languages that have any.
    pub languages: Vec<(&'static str, usize)>,
}

impl Stats {
    pub fn line(&self) -> String {
        let languages: Vec<String> = self.languages.iter().map(|(name, count)| format!("{name} {count}")).collect();
        format!(
            "{} files ({}), {} import edges, {} import cycles (largest {} files); {} read, {} from cache, {} skipped",
            self.files,
            if languages.is_empty() { "none".to_string() } else { languages.join(", ") },
            self.edges,
            self.cycles,
            self.largest_cycle,
            self.read,
            self.cached,
            self.skipped
        )
    }

    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("schema", Json::num(1)),
            ("files", Json::count(self.files)),
            ("languages", Json::Obj(self.languages.iter().map(|(name, count)| (name.to_string(), Json::count(*count))).collect())),
            ("importEdges", Json::count(self.edges)),
            ("importCycles", Json::count(self.cycles)),
            ("largestCycle", Json::count(self.largest_cycle)),
            ("read", Json::count(self.read)),
            ("fromCache", Json::count(self.cached)),
            ("skipped", Json::count(self.skipped)),
        ])
    }
}

/// Strongly connected components, Tarjan's algorithm without recursion.
/// Each group is the files of one import cycle, or one file alone.
pub fn tarjan(out_edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    const UNSEEN: usize = usize::MAX;
    let count = out_edges.len();
    let mut order = vec![UNSEEN; count];
    let mut low = vec![0usize; count];
    let mut on = vec![false; count];
    let mut stack: Vec<usize> = Vec::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut counter = 0;
    let mut work: Vec<(usize, usize)> = Vec::new();
    for root in 0..count {
        if order[root] != UNSEEN {
            continue;
        }
        work.push((root, 0));
        while let Some(&(node, position)) = work.last() {
            if position == 0 {
                order[node] = counter;
                low[node] = counter;
                counter += 1;
                stack.push(node);
                on[node] = true;
            }
            if position < out_edges[node].len() {
                work.last_mut().unwrap().1 += 1;
                let next = out_edges[node][position];
                if order[next] == UNSEEN {
                    work.push((next, 0));
                } else if on[next] {
                    low[node] = low[node].min(order[next]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[node]);
            }
            if low[node] == order[node] {
                let mut members = Vec::new();
                loop {
                    let item = stack.pop().unwrap();
                    on[item] = false;
                    members.push(item);
                    if item == node {
                        break;
                    }
                }
                groups.push(members);
            }
        }
    }
    groups
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// cache key -> facts, from the cache file. Anything unreadable is an empty cache.
fn load_cache(repo: &Repo) -> HashMap<String, Vec<String>> {
    let mut cache = HashMap::new();
    let Ok(text) = fs::read_to_string(repo.git_dir.join("chain-brief").join("facts")) else { return cache };
    let mut lines = text.split('\n');
    if lines.next() != Some(CACHE_HEAD) {
        return cache;
    }
    for line in lines {
        let mut fields = line.split('\t');
        if let Some(key) = fields.next().filter(|key| !key.is_empty()) {
            cache.insert(key.to_string(), fields.map(unescape).collect());
        }
    }
    cache
}

fn store_cache(repo: &Repo, entries: &[(&str, &[String])]) {
    let mut text = String::from(CACHE_HEAD);
    for (key, facts) in entries {
        text.push('\n');
        text.push_str(key);
        for fact in *facts {
            text.push('\t');
            text.push_str(&escape(fact));
        }
    }
    let folder = repo.git_dir.join("chain-brief");
    let staged = folder.join(format!("facts.{}", std::process::id()));
    // The cache only saves time. If it cannot be written, the next run reads the files again.
    if fs::create_dir_all(&folder).is_ok() && fs::write(&staged, text).is_ok() && fs::rename(&staged, folder.join("facts")).is_err() {
        let _ = fs::remove_file(&staged);
    }
}

/// The repository's settings: `chain-brief.json` at its root, or the defaults.
pub fn config(repo: &Repo) -> Result<Config, String> {
    parse_config(repo.read(CONFIG_FILE, 1_000_000).as_deref())
}

pub(crate) fn parse_config(bytes: Option<&[u8]>) -> Result<Config, String> {
    match bytes {
        Some(bytes) => Config::parse(&String::from_utf8_lossy(bytes)),
        None => Ok(Config::default()),
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct Listed {
    pub(crate) path: String,
    /// The git blob id when the working-tree file is known to match it.
    pub(crate) blob: Option<String>,
}

/// Every file git tracks or would track (not ignored), with blob ids for the unchanged ones.
pub(crate) fn listing(repo: &Repo) -> Result<Vec<Listed>, String> {
    let staged = repo.list(&["ls-files", "-s", "-z"]).ok_or("git ls-files failed")?;
    let changed: HashSet<String> = repo.list(&["diff-files", "--name-only", "-z"]).ok_or("git diff-files failed")?.into_iter().collect();
    let untracked = repo.list(&["ls-files", "-o", "--exclude-standard", "-z"]).ok_or("git ls-files --others failed")?;
    let mut files: Vec<Listed> = Vec::with_capacity(staged.len() + untracked.len());
    for entry in &staged {
        // "<mode> <blob> <stage>\t<path>"
        let Some((meta, path)) = entry.split_once('\t') else { continue };
        let mut fields = meta.split(' ');
        let (Some(mode), Some(blob), Some(stage)) = (fields.next(), fields.next(), fields.next()) else { continue };
        if mode == "120000" || mode == "160000" {
            continue; // a symlink or a submodule, not a file of this repository
        }
        if files.last().is_some_and(|last| last.path == path) {
            continue; // a merge conflict lists one path several times
        }
        let clean = stage == "0" && !changed.contains(path);
        files.push(Listed { path: path.to_string(), blob: clean.then(|| blob.to_string()) });
    }
    files.extend(untracked.into_iter().map(|path| Listed { path, blob: None }));
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    Ok(files)
}

/// Build the import graph of the working tree, reusing and refreshing the cache.
pub fn scan(repo: &Repo, config: &Config) -> Result<(Graph, Stats), String> {
    scan_listed(repo, config, &listing(repo)?)
}

/// Build from the same listing that a persistent caller just validated.
pub(crate) fn scan_listed(repo: &Repo, config: &Config, files: &[Listed]) -> Result<(Graph, Stats), String> {
    let cache = load_cache(repo);
    let mut stats = Stats::default();

    // The facts of each code file: from the cache, or by reading it.
    let code: Vec<(&Listed, usize)> = files.iter().filter_map(|file| Some((file, lang::of(&file.path)?))).collect();
    // The same content read as two languages is two entries, and a language that changes its facts starts afresh.
    let keys: Vec<Option<String>> = code
        .iter()
        .map(|(file, language)| file.blob.as_ref().map(|blob| format!("{}.{}:{blob}", LANGUAGES[*language].name(), LANGUAGES[*language].version())))
        .collect();
    let mut facts: Vec<Option<Vec<String>>> = vec![None; code.len()];
    let mut to_read: Vec<usize> = Vec::new();
    let mut used: HashSet<&str> = HashSet::new();
    for number in 0..code.len() {
        // Looked up, not taken out: two files with the same content share one blob id and one entry.
        match keys[number].as_ref().and_then(|key| cache.get_key_value(key)) {
            Some((key, found)) => {
                facts[number] = Some(found.clone());
                used.insert(key.as_str());
                stats.cached += 1;
            }
            None => to_read.push(number),
        }
    }
    let workers = thread::available_parallelism().map_or(1, |count| count.get()).clamp(1, WORKERS_MAX);
    let share = to_read.len().div_ceil(workers).max(1);
    let read: Vec<(usize, Option<Vec<String>>)> = thread::scope(|scope| {
        let code = &code;
        let handles: Vec<_> = to_read
            .chunks(share)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|&number| {
                            let (file, language) = code[number];
                            (number, repo.read(&file.path, SCAN_SIZE_MAX).map(|data| LANGUAGES[language].facts(&data)))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|handle| handle.join().unwrap_or_default()).collect()
    });
    let fresh = !read.is_empty();
    for (number, found) in read {
        match found {
            Some(found) => {
                facts[number] = Some(found);
                stats.read += 1;
            }
            None => stats.skipped += 1,
        }
    }
    // Entries nobody used belong to blobs that are gone: writing only what was seen drops them.
    if fresh || used.len() < cache.len() {
        let mut written: HashSet<&str> = HashSet::new();
        let entries: Vec<(&str, &[String])> =
            keys.iter().zip(&facts).filter_map(|(key, facts)| Some((key.as_deref()?, facts.as_deref()?))).filter(|(key, _)| written.insert(key)).collect();
        store_cache(repo, &entries);
    }

    let kept: Vec<File> = code
        .iter()
        .zip(&facts)
        .filter_map(|((file, language), facts)| Some(File { path: file.path.as_str(), facts: facts.as_deref()?, language: *language }))
        .collect();
    let index: HashMap<&str, usize> = kept.iter().enumerate().map(|(number, file)| (file.path, number)).collect();
    let listed: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let world = World { repo, config, listed: &listed, files: &kept, index: &index };

    let mut imports_of: Vec<Vec<usize>> = vec![Vec::new(); kept.len()];
    // taken_by[target] == importer + 1: that importer already imports `target`.
    let mut taken_by = vec![0usize; kept.len()];
    for (position, language) in LANGUAGES.iter().enumerate() {
        let mine: Vec<usize> = (0..kept.len()).filter(|&number| kept[number].language == position).collect();
        if mine.is_empty() {
            continue;
        }
        stats.languages.push((language.name(), mine.len()));
        let mut edges = language.link(&world, &mine);
        edges.retain(|&(importer, imported)| importer < kept.len() && imported < kept.len() && importer != imported);
        // Grouped by importer, so one marker per target is enough to drop repeats; the first mention keeps its place.
        edges.sort_by_key(|&(importer, _)| importer);
        for (importer, imported) in edges {
            if taken_by[imported] != importer + 1 {
                taken_by[imported] = importer + 1;
                imports_of[importer].push(imported);
            }
        }
    }

    let paths: Vec<String> = kept.iter().map(|file| file.path.to_string()).collect();
    let graph = Graph::new(paths, imports_of, config);
    stats.files = graph.paths.len();
    stats.edges = graph.imports.iter().map(Vec::len).sum();
    stats.cycles = graph.cycles;
    stats.largest_cycle = graph.largest_cycle;
    Ok((graph, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tarjan_groups_a_cycle_and_leaves_the_rest_alone() {
        // 0 -> 1 -> 2 -> 0, 3 -> 0, 4 alone
        let mut groups = tarjan(&[vec![1], vec![2], vec![0], vec![0], vec![]]);
        for group in &mut groups {
            group.sort();
        }
        groups.sort();
        assert_eq!(groups, [vec![0, 1, 2], vec![3], vec![4]]);
    }

    #[test]
    fn cache_fields_survive_tabs_and_newlines() {
        for name in ["plain", "tab\there", "line\nbreak", "back\\slash\\n", ""] {
            assert_eq!(unescape(&escape(name)), name);
            assert!(!escape(name).contains(['\t', '\n']));
        }
    }
}
