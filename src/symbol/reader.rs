//! Turn locations from the direct-call reader into declaration identities.
//! Secondary lookups inspect only a reached function's own file and possible
//! importers. These projections never persist across requests.
use super::{method, Graph, Language, Script, SCAN_SIZE_MAX};
use crate::lexer::clean_checked;
use method::{Kind, Record, Syntax, ROOT};
use std::collections::{HashMap, HashSet};
use std::thread;

/// Hard bounds on additional work after the direct query. Direct site totals
/// remain available even when the optional path projection runs out of room.
pub(super) const READS: usize = 1024;
pub(super) const BYTES: usize = 16 * 1024 * 1024;
// A very wide layer can request many distinct names in a single file.
// Charge the size of that file per distinct target as well as per read.
pub(super) const ANALYSIS_BYTES: usize = 32 * 1024 * 1024;
pub(super) const PAIRS: usize = 8192;

#[derive(Clone)]
pub(super) struct Node {
    pub id: String,
    pub file: usize,
    pub line: u32,
    pub name: String,
    pub test: bool,
    pub public: bool,
    pub kind: KindOfCall,
}

#[derive(Clone)]
pub(super) enum KindOfCall {
    Function,
    Instance(String, String),
    Entry,
    Block,
    Unknown,
}

pub(super) struct Edge {
    pub caller: Node,
    pub line: u32,
    pub evidence: &'static str,
}

pub(super) struct File<'a> {
    pub graph: &'a Graph,
    pub file: usize,
    pub raw: &'a str,
    pub clean: &'a str,
    pub syntax: &'a Syntax<'a>,
    pub runners: std::cell::OnceCell<[bool; 2]>,
}

fn exported(s: &Syntax<'_>, decl: &Record) -> bool {
    decl.owner == 0
        && s.t[..decl.name]
            .iter()
            .rev()
            .take_while(|&&x| matches!(x, "function" | "const" | "async" | "export" | "class" | "abstract"))
            .any(|&x| x == "export")
}

impl File<'_> {
    fn path(&self) -> &str {
        &self.graph.paths[self.file]
    }

    pub fn declared(&self, decl: &Record) -> Node {
        let s = self.syntax;
        let name = s.t[decl.name];
        let mut public = exported(s, decl);
        let mut label = name.to_owned();
        let mut kind = KindOfCall::Unknown;
        if decl.owner == 0 && matches!(decl.kind, Kind::Function | Kind::Arrow) && s.parent[decl.name] == ROOT {
            kind = KindOfCall::Function;
        } else if decl.kind == Kind::Method && decl.owner > 0 {
            let class = &s.records[decl.owner - 1];
            let owner = s.t[class.name];
            label = format!("{owner}.{name}");
            public = exported(s, class);
            if s.instance(owner, name).is_ok() {
                kind = KindOfCall::Instance(owner.to_owned(), name.to_owned());
            }
        }
        let meta = s.describe(self.path(), self.raw, self.clean, decl);
        Node {
            id: meta
                .get("id")
                .and_then(super::Json::as_str)
                .expect("declaration identity")
                .to_owned(),
            name: label,
            line: s.lines[decl.name],
            file: self.file,
            test: self.graph.is_test[self.file],
            public,
            kind,
        }
    }

    /// Use the indexed lexical owner, unless an inline test callback is
    /// closer. Never copy a test label, which may contain arbitrary source.
    pub fn caller(&self, i: usize) -> Node {
        let s = self.syntax;
        let mut k = s.records.partition_point(|r| r.name <= i);
        while k > 0 {
            let decl = &s.records[k - 1];
            if decl.body <= i && i <= decl.end && !matches!(decl.kind, Kind::Class | Kind::Signature) {
                break;
            }
            k = decl.owner;
        }
        let mut p = s.parent[i];
        while p != ROOT && (k == 0 || p > s.records[k - 1].body) {
            if s.t[p] == "("
                && p > 0
                && matches!(s.t[p - 1], "test" | "it")
                && !matches!(s.at(p.wrapping_sub(2)), "." | "?.")
                && s.at(p + 1) == "\""
                && s.at(p + 2) == "\""
                && s.at(p + 3) == ","
                && self.runners.get_or_init(|| test_names(s))[usize::from(s.t[p - 1] == "test")]
            {
                return self.block(p - 1, "test", true, KindOfCall::Block);
            }
            p = s.parent[p];
        }
        if k > 0 {
            return self.declared(&s.records[k - 1]);
        }
        self.block(i, "module", self.graph.is_test[self.file], KindOfCall::Entry)
    }

    fn block(&self, i: usize, label: &str, test: bool, kind: KindOfCall) -> Node {
        let path = self.path();
        Node {
            id: format!("{}:{path}/{label}:{i}", path.len()),
            file: self.file,
            line: self.syntax.lines[i],
            name: label.into(),
            test,
            public: false,
            kind,
        }
    }

    /// Accept only named local calls and named imports bound to this file.
    /// A competing declaration, shadowing parameter or write anywhere in the
    /// module is grounds to abstain. Member names never establish a link.
    fn functions(&self, node: &Node) -> Vec<(usize, &'static str)> {
        let s = self.syntax;
        let local = node.file == self.file;
        let names = if local {
            HashSet::from([node.name.as_str()])
        } else {
            s.imported(
                self.raw,
                self.clean,
                self.path(),
                &self.graph.paths[node.file],
                &node.name,
                self.graph,
            )
        };
        if names.is_empty() {
            return vec![];
        }
        let mut calls = Vec::new();
        let mut declared = 0;
        let mut uncertain = HashSet::new();
        for (i, &name) in s.t.iter().enumerate().filter(|(_, name)| names.contains(**name)) {
            let after = s.at(i + 1);
            let before = s.at(i.wrapping_sub(1));
            if matches!(before, "." | "?.") {
                continue;
            }
            if matches!(before, "function" | "const" | "let" | "var" | "class") {
                declared += 1;
                continue;
            }
            if matches!(after, "=" | "=>" | ":") || binding_pattern(s, i) {
                uncertain.insert(name);
            }
            let next = i + 1 + usize::from(after == "?.");
            if s.at(next) != "(" || matches!(before, "new" | "*" | "get" | "set") {
                continue;
            }
            if matches!(s.at(s.pair[next] + 1), "{" | "=>") {
                continue;
            }
            calls.push((i, if local { "local function" } else { "named function import" }));
        }
        if declared != usize::from(local) {
            return vec![];
        }
        calls.retain(|&(i, _)| !uncertain.contains(s.t[i]));
        calls
    }

    fn instances(&self, request: &method::Request<'_>, node: &Node, class: &str, name: &str) -> Vec<(usize, &'static str)> {
        let s = self.syntax;
        let q = method::Request {
            repo: request.repo,
            graph: self.graph,
            target: &self.graph.paths[node.file],
            class,
            method: name,
            cache: method::Cache::new(&request.repo.git_dir),
        };
        let hits = if self.file == node.file {
            let Ok((_, _, hits)) = q.definition_syntax(self.raw, self.clean, s) else {
                return Vec::new();
            };
            hits
        } else {
            q.inspect_syntax(self.raw, self.clean, s, self.path(), true)
        };
        hits.offsets
            .into_iter()
            .zip(hits.calls)
            .map(|(i, (_, why, _))| (i, why))
            .collect()
    }
}

/// Local declarations can use test runner names. When one is present,
/// conservatively decline to infer that name as a runner in this module.
/// A file's independent test classification remains available.
fn test_names(s: &Syntax<'_>) -> [bool; 2] {
    let mut allowed = [true; 2];
    for (i, &name) in s.t.iter().enumerate() {
        if !matches!(name, "it" | "test") {
            continue;
        }
        let before = s.at(i.wrapping_sub(1));
        if matches!(before, "." | "?.") {
            continue;
        }
        if matches!(before, "function" | "const" | "let" | "var" | "class")
            || matches!(s.at(i + 1), "=" | "=>")
            || binding_pattern(s, i)
        {
            allowed[usize::from(name == "test")] = false;
        }
    }
    allowed
}

/// A binding may be nested inside an object or array pattern, including
/// a renamed field. Walk through those delimiters to its declaration.
fn binding_pattern(s: &Syntax<'_>, i: usize) -> bool {
    if !matches!(s.at(i + 1), "," | ")" | "?" | "=" | ":" | "}" | "]") {
        return false;
    }
    let mut p = s.parent[i];
    while matches!(s.at(p), "{" | "[") {
        if matches!(s.at(p.wrapping_sub(1)), "const" | "let" | "var") || s.at(s.pair[p] + 1) == "=" {
            return true;
        }
        p = s.parent[p];
    }
    s.at(p) == "(" && matches!(s.at(s.pair[p] + 1), "{" | "=>" | ":")
}

/// Only reject impossible member names. A newline can hide an intervening
/// line comment. Keep bracketed string literals for uncertainty reporting.
pub(super) fn member(raw: &str, name: &str) -> bool {
    raw.match_indices(name).any(|(at, _)| {
        let before = raw[..at].trim_end_matches([' ', '\t', '\r']);
        let after = raw[at + name.len()..].trim_start();
        if before.ends_with(['\'', '"']) && after.starts_with(['\'', '"']) {
            return before[..before.len() - 1].trim_end().ends_with(['[', '/']);
        }
        before.ends_with(['.', '/', '\n']) && after.starts_with(['(', '?', '/'])
    })
}

pub(super) fn declarations(s: &Syntax<'_>) -> usize {
    s.records
        .iter()
        .filter(|r| !matches!(r.kind, Kind::Signature | Kind::Class))
        .count()
}

struct Job {
    id: usize,
    raw: String,
    targets: Vec<usize>,
}

struct ResultSet {
    id: usize,
    count: Option<usize>,
    edges: Vec<(usize, Edge)>,
    cut: bool,
}

impl Job {
    fn lookup(&self, request: &method::Request<'_>, nodes: &[Node], room: usize) -> ResultSet {
        let mut result = ResultSet {
            id: self.id,
            count: None,
            edges: Vec::new(),
            cut: false,
        };
        let Some(clean) = clean_checked(&self.raw) else {
            return result;
        };
        let Some(s) = Syntax::parse(&self.raw, &clean, &request.cache) else {
            return result;
        };
        result.count = Some(declarations(&s));
        let file = File {
            graph: request.graph,
            file: self.id,
            raw: &self.raw,
            clean: &clean,
            syntax: &s,
            runners: Default::default(),
        };
        for &n in &self.targets {
            let node = &nodes[n];
            let sites = match &node.kind {
                KindOfCall::Function => file.functions(node),
                KindOfCall::Instance(class, method) => file.instances(request, node, class, method),
                _ => continue,
            };
            for (i, evidence) in sites {
                if result.edges.len() >= room {
                    result.cut = true;
                    return result;
                }
                result.edges.push((
                    n,
                    Edge {
                        caller: file.caller(i),
                        line: s.lines[i],
                        evidence,
                    },
                ));
            }
        }
        result
    }
}

// Each worker gets a local budget. Merge by file index before applying the
// global limit, so scheduling and CPU count do not affect emitted edges.
fn parallel(jobs: &[Job], request: &method::Request<'_>, nodes: &[Node], room: usize) -> Vec<ResultSet> {
    let workers = thread::available_parallelism().map_or(1, usize::from).min(8).min(jobs.len());
    let mut output = thread::scope(|pool| {
        let handles: Vec<_> = (0..workers)
            .map(|offset| {
                pool.spawn(move || {
                    let mut left = room;
                    jobs.iter()
                        .skip(offset)
                        .step_by(workers)
                        .map(|job| {
                            let result = job.lookup(request, nodes, left);
                            left -= result.edges.len();
                            result
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|worker| worker.join().expect("caller worker"))
            .collect::<Vec<_>>()
    });
    output.sort_unstable_by_key(|result| result.id);
    output
}

#[derive(Default)]
pub(super) struct Reader {
    reads: usize,
    bytes: usize,
    analysis_bytes: usize,
    pairs: usize,
    pub declarations: HashMap<usize, usize>,
    pub skipped: HashSet<usize>,
    pub cut: bool,
}

impl Reader {
    /// For each BFS layer, inspect a candidate source file once even when
    /// several reached declarations have the same set of importers.
    pub fn layer(&mut self, request: &method::Request<'_>, nodes: &[Node], remaining: usize) -> Vec<Vec<Edge>> {
        let graph = request.graph;
        let mut jobs = std::collections::BTreeMap::<usize, Vec<usize>>::new();
        let mut found: Vec<Vec<Edge>> = (0..nodes.len()).map(|_| Vec::new()).collect();
        'jobs: for (n, node) in nodes.iter().enumerate() {
            if !matches!(node.kind, KindOfCall::Function | KindOfCall::Instance(..)) {
                continue;
            }
            if self.pairs >= PAIRS {
                self.cut = true;
                break;
            }
            self.pairs += 1;
            jobs.entry(node.file).or_default().push(n);
            if node.public {
                for &id in &graph.importers[node.file] {
                    if id != node.file && Script.accepts(&graph.paths[id]) {
                        if self.pairs >= PAIRS {
                            self.cut = true;
                            break 'jobs;
                        }
                        self.pairs += 1;
                        jobs.entry(id).or_default().push(n);
                    }
                    if jobs.len() > READS {
                        self.cut = true;
                        break;
                    }
                }
            }
        }
        let mut pending = Vec::new();
        for (id, mut targets) in jobs {
            if self.reads >= READS || self.bytes >= BYTES || remaining == 0 {
                self.cut = true;
                break;
            }
            self.reads += 1;
            let read = || String::from_utf8(request.repo.read(&graph.paths[id], SCAN_SIZE_MAX)?).ok();
            let Some(raw) = read() else {
                self.skipped.insert(id);
                continue;
            };
            self.bytes += raw.len();
            if self.bytes > BYTES {
                self.cut = true;
                break;
            }
            targets.retain(|&n| match &nodes[n].kind {
                KindOfCall::Instance(_, name) => member(&raw, name),
                _ => raw.contains(&nodes[n].name),
            });
            let available = (ANALYSIS_BYTES - self.analysis_bytes) / raw.len().max(1);
            if targets.len() > available {
                self.cut = true;
                targets.truncate(available);
            }
            self.analysis_bytes += raw.len() * targets.len();
            if !targets.is_empty() {
                pending.push(Job { id, raw, targets });
            }
        }
        let mut room = remaining;
        for result in parallel(&pending, request, nodes, remaining) {
            self.cut |= result.cut;
            let Some(count) = result.count else {
                self.skipped.insert(result.id);
                continue;
            };
            self.declarations.insert(result.id, count);
            for (n, edge) in result.edges {
                if room == 0 {
                    self.cut = true;
                    return found;
                }
                found[n].push(edge);
                room -= 1;
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefilter_keeps_optional_commented_and_computed_members() {
        for raw in [
            "x.save()",
            "x ?. save?.()",
            "x.save /* detail */ ()",
            "x. /* comment */ save()",
            "x. // old\n save()",
            "x['save']()",
        ] {
            assert!(member(raw, "save"), "{raw}");
        }
        for raw in [
            "save()",
            "saveAll()",
            "x.autosave()",
            "x.saved()",
            "export const saver = true",
        ] {
            assert!(!member(raw, "save"), "{raw}");
        }
    }
}
