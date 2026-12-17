//! Opt-in TS/JS call evidence, separate from ordinary file briefs.
mod reader;
mod tree;

use crate::config::Config;
use crate::git::Repo;
use crate::graph::{Around, Graph};
use crate::json::Json;
use crate::lang::{
    script::{method, Script},
    Language,
};
use crate::lexer::clean_checked;
use crate::scan::SCAN_SIZE_MAX;
use reader::{Edge, File, Reader};
use std::fmt::Write;
use std::thread;
use tree::Tree;

#[derive(Clone, Copy)]
pub struct Limits {
    pub depth: usize,
    pub nodes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { depth: 8, nodes: 512 }
    }
}

impl Limits {
    pub fn checked(depth: Option<usize>, nodes: Option<usize>) -> Result<Self, String> {
        let defaults = Self::default();
        let limits = Self {
            depth: depth.unwrap_or(defaults.depth),
            nodes: nodes.unwrap_or(defaults.nodes),
        };
        if !(1..=32).contains(&limits.depth) || !(1..=2048).contains(&limits.nodes) {
            return Err("depth must be 1..32 and nodes 1..2048".into());
        }
        Ok(limits)
    }
}

struct Site<'a> {
    path: &'a str,
    test: bool,
    line: u32,
    evidence: &'static str,
    caller: Option<String>,
    caller_id: String,
}

struct Candidate<'a> {
    path: &'a str,
    line: u32,
    confidence: &'static str,
    reason: &'static str,
    caller: Option<String>,
}

struct Direct<'a> {
    sites: Vec<Site<'a>>,
    uncertain: Vec<Candidate<'a>>,
    edges: Vec<Edge>,
    declarations: usize,
    unresolved: usize,
}

fn direct<'a>(graph: &'a Graph, n: usize, raw: &str, clean: &str, s: &method::Syntax<'_>, hits: method::Hits) -> Direct<'a> {
    let file = File {
        graph,
        file: n,
        raw,
        clean,
        syntax: s,
        runners: Default::default(),
    };
    let path = &graph.paths[n];
    let mut sites = Vec::new();
    let mut edges = Vec::new();
    for ((line, evidence, caller), i) in hits.calls.into_iter().zip(hits.offsets) {
        let node = file.caller(i);
        sites.push(Site {
            path,
            test: graph.is_test[n],
            line,
            evidence,
            caller,
            caller_id: node.id.clone(),
        });
        edges.push(Edge {
            caller: node,
            line,
            evidence,
        });
    }
    let uncertain = hits
        .uncertain
        .into_iter()
        .map(|(line, confidence, reason, caller)| Candidate {
            path,
            line,
            confidence,
            reason,
            caller,
        })
        .collect();
    let declarations = reader::declarations(s);
    Direct {
        sites,
        uncertain,
        edges,
        declarations,
        unresolved: hits.unresolved,
    }
}

pub struct Impact<'a> {
    graph: &'a Graph,
    tree: Tree,
    uncertain: Vec<Candidate<'a>>,
    path: &'a str,
    symbol: &'a str,
    line: u32,
    declaration: Json,
    reach: Around,
    sites: Vec<Site<'a>>,
    unresolved: usize,
    skipped: Vec<&'a str>,
    test_files: usize,
    source_files: usize,
}

impl<'a> Impact<'a> {
    pub fn json(&self) -> Json {
        let tests = self.sites.iter().filter(|s| s.test).count();
        let calls = self
            .sites
            .iter()
            .map(|s| {
                Json::obj(vec![
                    ("path", Json::str(s.path)),
                    ("line", Json::num(s.line)),
                    ("test", Json::Bool(s.test)),
                    ("evidence", Json::str(s.evidence)),
                    ("callerHint", s.caller.as_ref().map_or(Json::Null, Json::str)),
                    ("callerId", Json::str(&s.caller_id)),
                    ("confidence", Json::str("resolved")),
                    ("calleeId", Json::str(&self.tree.nodes[0].id)),
                ])
            })
            .collect();
        let uncertain = self
            .uncertain
            .iter()
            .map(|u| {
                Json::obj(vec![
                    ("path", Json::str(u.path)),
                    ("line", Json::num(u.line)),
                    ("confidence", Json::str(u.confidence)),
                    ("reason", Json::str(u.reason)),
                    ("callerHint", u.caller.as_ref().map_or(Json::Null, Json::str)),
                    ("target", Json::str(&self.tree.nodes[0].id)),
                ])
            })
            .collect();
        let mut fields = vec![
            ("uncertain", Json::Arr(uncertain)),
            ("schema", Json::num(1)),
            ("path", Json::str(self.path)),
            ("symbol", Json::str(self.symbol)),
            ("line", Json::num(self.line)),
            ("declaration", self.declaration.clone()),
            ("sourceCalls", Json::count(self.sites.len() - tests)),
            ("sourceFiles", Json::count(self.source_files)),
            ("testCalls", Json::count(tests)),
            ("testFiles", Json::count(self.test_files)),
            ("unresolved", Json::count(self.unresolved)),
            ("skipped", Json::strings(self.skipped.iter().copied())),
            ("calls", Json::Arr(calls)),
            ("fileReach", self.reach.json()),
            ("nearestFileTests", Json::strings(self.reach.nearest.iter().cloned())),
        ];
        fields.extend(self.tree.fields(self.graph));
        Json::obj(fields)
    }

    pub fn text(&self) -> String {
        let tests = self.sites.iter().filter(|s| s.test).count();
        let files = |n| if n == 1 { "file" } else { "files" };
        let mut text = format!(
            "{} in {:?}:{}\n{} source calls in {} {}, {} test calls in {} {}.\n",
            self.symbol,
            self.path,
            self.line,
            self.sites.len() - tests,
            self.source_files,
            files(self.source_files),
            tests,
            self.test_files,
            files(self.test_files)
        );
        // Keep the MCP response bounded, showing both source and test evidence.
        for test in [false, true] {
            let kind = if test { "test" } else { "source" };
            let n = if test { tests } else { self.sites.len() - tests };
            for site in self.sites.iter().filter(|s| s.test == test).take(12) {
                let path: String = site.path.chars().flat_map(|c| c.escape_debug()).collect();
                let hint = site.caller.as_deref().map_or(String::new(), |name| format!(" in {name}"));
                let _ = writeln!(text, "  {kind} {path}:{}{hint} ({})", site.line, site.evidence);
            }
            if n > 12 {
                let _ = writeln!(text, "  {} more {kind} calls in CLI --json", n - 12);
            }
        }
        let _ = writeln!(
            text,
            "{} unresolved same-name calls, {} skipped files. File reach: {} source files and {} tests.",
            self.unresolved,
            self.skipped.len(),
            self.reach.files,
            self.reach.tests
        );
        if tests == 0 && !self.reach.nearest.is_empty() {
            let _ = writeln!(text, "Nearest tests by file imports: {:?}", self.reach.nearest);
        }
        let tree = &self.tree;
        let _ = writeln!(
            text,
            "{} resolved callers, {} test evidence paths ({} inline blocks). Limits: {} hops, {} nodes.",
            tree.nodes.len() - 1,
            tree.tests.len(),
            tree.test_blocks(),
            tree.limits.depth,
            tree.limits.nodes
        );
        for &i in tree.tests.iter().take(4) {
            let node = &tree.nodes[i];
            let _ = writeln!(
                text,
                "  {:?}:{} ({} hops)",
                self.graph.paths[node.file],
                node.line,
                tree.hops(i)
            );
        }
        if !tree.reasons.is_empty() {
            let _ = writeln!(text, "Partial results: {:?}.", tree.reasons);
        }
        if let Some(u) = self.uncertain.first() {
            let _ = writeln!(text, "  {} {:?}:{} ({})", u.confidence, u.path, u.line, u.reason);
        }
        text.push_str("Static evidence only. Coverage unknown. Test calls do not prove coverage.\n");
        text
    }
}

pub fn query<'a>(repo: &Repo, graph: &'a Graph, config: &Config, path: &'a str, symbol: &'a str) -> Result<Impact<'a>, String> {
    bounded(repo, graph, config, path, symbol, Limits::default())
}

pub fn bounded<'a>(
    repo: &Repo,
    graph: &'a Graph,
    config: &Config,
    path: &'a str,
    symbol: &'a str,
    limits: Limits,
) -> Result<Impact<'a>, String> {
    let (class, method) = method::split(symbol)?;
    if !Script.accepts(path) {
        return Err("symbol needs one TypeScript or JavaScript file".into());
    }
    let id = graph.number(path).ok_or("file is absent from the import graph")?;
    let read = |n: usize| String::from_utf8(repo.read(&graph.paths[n], SCAN_SIZE_MAX)?).ok();
    let source = read(id).ok_or("cannot read symbol file as UTF-8")?;
    let request = method::Request {
        repo,
        graph,
        target: path,
        class,
        method,
        cache: method::Cache::new(&repo.git_dir),
    };
    let mut scope = graph.importer_closure(&[id]);
    let reach = graph.summarize(&scope, 3, config);
    let incomplete = "cannot parse the symbol file (incomplete syntax)";
    let clean = clean_checked(&source).ok_or(incomplete)?;
    let s = method::Syntax::parse(&source, &clean, &request.cache).ok_or(incomplete)?;
    let (line, declaration, own) = request.definition_syntax(&source, &clean, &s)?;
    let root = File {
        graph,
        file: id,
        raw: &source,
        clean: &clean,
        syntax: &s,
        runners: Default::default(),
    }
    .declared(s.instance(class, method)?);
    let mut reader = Reader::default();
    let mut sites = Vec::new();
    let mut edges = Vec::new();
    let mut uncertain = Vec::new();
    let mut unresolved = 0;
    let mut source_files = 0;
    let mut test_files = 0;
    let mut add = |n: usize, found: Direct<'a>| {
        if !found.sites.is_empty() {
            if graph.is_test[n] {
                test_files += 1;
            } else {
                source_files += 1;
            }
        }
        reader.declarations.insert(n, found.declarations);
        sites.extend(found.sites);
        edges.extend(found.edges);
        uncertain.extend(found.uncertain);
        unresolved += found.unresolved;
    };
    add(id, direct(graph, id, &source, &clean, &s, own));
    let inspect = |&n: &usize| {
        let raw = read(n)?;
        if !reader::member(&raw, method) {
            return Some(None);
        }
        let clean = clean_checked(&raw)?;
        let s = method::Syntax::parse(&raw, &clean, &request.cache)?;
        let hits = request.inspect_syntax(&raw, &clean, &s, &graph.paths[n], graph.imports[n].contains(&id));
        Some(Some(direct(graph, n, &raw, &clean, &s, hits)))
    };
    scope.retain(|&n| Script.accepts(&graph.paths[n]));
    let workers = thread::available_parallelism().map_or(1, usize::from).min(8);
    let chunk = scope.len().div_ceil(workers).max(16);
    thread::scope(|pool| -> Result<(), String> {
        let handles: Vec<_> = scope
            .chunks(chunk)
            .map(|part| pool.spawn(|| part.iter().map(|n| (*n, inspect(n))).collect::<Vec<_>>()))
            .collect();
        for handle in handles {
            for (n, found) in handle.join().map_err(|_| "method reader failed")? {
                match found {
                    Some(Some(hits)) => add(n, hits),
                    Some(None) => {}
                    None => {
                        reader.skipped.insert(n);
                    }
                }
            }
        }
        Ok(())
    })?;
    let mut tree = Tree::walk(root, edges, limits, |nodes, room| reader.layer(&request, nodes, room));
    tree.finish(&reader, unresolved > 0, !reader.skipped.is_empty());
    let mut skipped: Vec<_> = reader.skipped.iter().map(|&n| graph.paths[n].as_str()).collect();
    skipped.sort_unstable();
    Ok(Impact {
        graph,
        tree,
        path,
        symbol,
        line,
        declaration,
        reach,
        sites,
        uncertain,
        unresolved,
        skipped,
        source_files,
        test_files,
    })
}
