//! Bounded reverse BFS. Only one predecessor per reached declaration is
//! needed to show a shortest path. Non-tree links are classified separately.
use super::reader::{self, Edge, KindOfCall, Node};
use super::{method, Graph, Json, Limits};
use crate::scan::tarjan;
use std::collections::{BTreeSet, HashMap};

const MAX_LINKS: usize = 4096;

struct Link {
    from: usize,
    to: usize,
    line: u32,
    evidence: &'static str,
    reference: &'static str,
}

struct Visit {
    depth: usize,
    via: Option<usize>,
    terminal: bool,
    cut: bool,
}

pub(super) struct Tree {
    pub nodes: Vec<Node>,
    visits: Vec<Visit>,
    links: Vec<Link>,
    pub limits: Limits,
    pub reasons: BTreeSet<&'static str>,
    omitted: usize,
    pruned: usize,
    pub tests: Vec<usize>,
    pub files: BTreeSet<usize>,
    unresolved: bool,
}

impl Tree {
    pub fn walk(root: Node, first: Vec<Edge>, limits: Limits, mut layer: impl FnMut(&[Node], usize) -> Vec<Vec<Edge>>) -> Self {
        let mut reached = HashMap::from([(root.id.clone(), 0)]);
        let mut tree = Self {
            files: BTreeSet::from([root.file]),
            nodes: vec![root],
            links: Vec::new(),
            visits: vec![Visit {
                depth: 0,
                via: None,
                terminal: true,
                cut: false,
            }],
            limits,
            reasons: BTreeSet::new(),
            omitted: 0,
            pruned: 0,
            tests: Vec::new(),
            unresolved: false,
        };
        tree.expand(0, first, &mut reached);
        let mut start = 1;
        while start < tree.nodes.len() {
            let end = tree.nodes.len();
            let next = layer(&tree.nodes[start..end], MAX_LINKS - tree.links.len());
            for (offset, edges) in next.into_iter().enumerate() {
                tree.expand(start + offset, edges, &mut reached);
            }
            start = end;
        }
        tree.references();
        let key = |&i: &usize| {
            (
                tree.visits[i].depth,
                tree.nodes[i].file,
                tree.nodes[i].line,
                &tree.nodes[i].id,
            )
        };
        tree.tests.sort_by(|a, b| key(a).cmp(&key(b)));
        tree
    }

    fn expand(&mut self, to: usize, mut edges: Vec<Edge>, reached: &mut HashMap<String, usize>) {
        edges.sort_by(|a, b| (a.caller.file, a.line, &a.caller.id).cmp(&(b.caller.file, b.line, &b.caller.id)));
        let depth = self.visits[to].depth + 1;
        for edge in edges {
            let existing = reached.get(&edge.caller.id).copied();
            let reason = if self.links.len() >= MAX_LINKS {
                Some("links")
            } else if existing.is_none() && depth > self.limits.depth {
                Some("depth")
            } else if existing.is_none() && self.nodes.len() >= self.limits.nodes {
                Some("nodes")
            } else {
                None
            };
            if let Some(why) = reason {
                self.visits[to].cut = true;
                self.reasons.insert(why);
                self.omitted += 1;
                continue;
            }
            let from = existing.unwrap_or_else(|| {
                let i = self.nodes.len();
                reached.insert(edge.caller.id.clone(), i);
                if edge.caller.test {
                    self.tests.push(i);
                }
                self.files.insert(edge.caller.file);
                self.nodes.push(edge.caller);
                self.visits.push(Visit {
                    depth,
                    via: Some(self.links.len()),
                    terminal: true,
                    cut: false,
                });
                i
            });
            self.visits[to].terminal = false;
            self.links.push(Link {
                from,
                to,
                line: edge.line,
                evidence: edge.evidence,
                reference: if existing.is_some() { "shared" } else { "tree" },
            });
        }
    }

    /// An alternate edge within a strongly connected component closes a
    /// cycle. Other alternates are references to already reached callers.
    fn references(&mut self) {
        if self.links.len() + 1 == self.nodes.len() {
            return;
        }
        let mut graph = vec![Vec::new(); self.nodes.len()];
        for e in &self.links {
            graph[e.from].push(e.to);
        }
        let mut component = vec![0; self.nodes.len()];
        for (id, group) in tarjan(&graph).into_iter().enumerate() {
            for v in group {
                component[v] = id;
            }
        }
        for e in &mut self.links {
            if e.reference == "shared" && component[e.from] == component[e.to] {
                e.reference = "cycle";
            }
        }
    }

    pub fn finish(&mut self, reader: &reader::Reader, unresolved: bool, skipped: bool) {
        let visited = self
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, KindOfCall::Function | KindOfCall::Instance(..) | KindOfCall::Unknown))
            .count();
        self.pruned = reader.declarations.values().sum::<usize>().saturating_sub(visited);
        self.unresolved = unresolved;
        if reader.cut {
            self.reasons.insert("reader");
        }
        if skipped {
            self.reasons.insert("skipped");
        }
    }

    fn leaf(&self, i: usize) -> Option<&'static str> {
        let v = &self.visits[i];
        let node = &self.nodes[i];
        if v.cut {
            return Some("limit");
        }
        if !v.terminal {
            return None;
        }
        Some(if node.test {
            "test"
        } else if matches!(node.kind, KindOfCall::Entry) {
            "entry"
        } else if self.reasons.contains("reader") || self.reasons.contains("skipped") {
            "limit"
        } else if (i == 0 && self.unresolved) || matches!(node.kind, KindOfCall::Unknown) {
            "unresolved"
        } else if node.public {
            "external"
        } else {
            "no-known-caller"
        })
    }

    pub fn hops(&self, i: usize) -> usize {
        self.visits[i].depth
    }

    fn witness(&self, graph: &Graph, mut i: usize) -> Json {
        let start = &self.nodes[i];
        let mut steps = Vec::new();
        loop {
            let node = &self.nodes[i];
            let via = self.visits[i].via.map(|j| &self.links[j]);
            steps.push(Json::obj(vec![
                ("id", Json::str(&node.id)),
                ("name", Json::str(&node.name)),
                ("path", Json::str(&graph.paths[node.file])),
                ("line", Json::num(via.map_or(node.line, |e| e.line))),
            ]));
            if let Some(e) = via {
                i = e.to;
            } else {
                break;
            }
        }
        Json::obj(vec![
            ("path", Json::str(&graph.paths[start.file])),
            ("line", Json::num(start.line)),
            ("hops", Json::count(steps.len() - 1)),
            ("steps", Json::Arr(steps)),
            ("confidence", Json::str("resolved")),
        ])
    }

    pub fn test_blocks(&self) -> usize {
        self.tests
            .iter()
            .filter(|&&id| matches!(self.nodes[id].kind, KindOfCall::Block))
            .count()
    }

    pub fn fields(&self, graph: &Graph) -> Vec<(&'static str, Json)> {
        let blocks = self.test_blocks();
        let nodes = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                Json::obj(vec![
                    ("id", Json::str(&n.id)),
                    ("path", Json::str(&graph.paths[n.file])),
                    ("name", Json::str(&n.name)),
                    ("line", Json::num(n.line)),
                    ("hops", Json::count(self.hops(i))),
                    ("test", Json::Bool(n.test)),
                    ("testBlock", Json::Bool(matches!(n.kind, KindOfCall::Block))),
                    ("leaf", self.leaf(i).map_or(Json::Null, Json::str)),
                    ("via", self.visits[i].via.map_or(Json::Null, Json::count)),
                ])
            })
            .collect();
        let links = self
            .links
            .iter()
            .map(|e| {
                Json::obj(vec![
                    ("from", Json::str(&self.nodes[e.from].id)),
                    ("to", Json::str(&self.nodes[e.to].id)),
                    ("type", Json::str("call")),
                    ("reference", Json::str(e.reference)),
                    ("path", Json::str(&graph.paths[self.nodes[e.from].file])),
                    ("line", Json::num(e.line)),
                    ("confidence", Json::str("resolved")),
                    ("evidence", Json::str(e.evidence)),
                ])
            })
            .collect();
        let mut imports = Vec::new();
        for &file in &self.files {
            for &target in &graph.imports[file] {
                if self.files.contains(&target) {
                    imports.push(Json::obj(vec![
                        ("type", Json::str("import")),
                        ("from", Json::str(&graph.paths[file])),
                        ("to", Json::str(&graph.paths[target])),
                    ]));
                }
            }
        }
        let callers = |direct| {
            Json::strings(
                self.nodes
                    .iter()
                    .enumerate()
                    .skip(1)
                    .filter(|(i, _)| (self.hops(*i) == 1) == direct)
                    .map(|(_, n)| &n.id),
            )
        };
        vec![
            ("root", Json::str(&self.nodes[0].id)),
            ("nodes", Json::Arr(nodes)),
            ("links", Json::Arr(links)),
            ("imports", Json::Arr(imports)),
            ("directCallers", callers(true)),
            ("indirectCallers", callers(false)),
            (
                "testPaths",
                Json::Arr(self.tests.iter().map(|&i| self.witness(graph, i)).collect()),
            ),
            ("coverage", Json::str("unknown")),
            ("truncated", Json::Bool(!self.reasons.is_empty())),
            ("reasons", Json::strings(self.reasons.iter().copied())),
            (
                "counts",
                Json::obj(vec![
                    ("callers", Json::count(self.nodes.len() - 1)),
                    ("tests", Json::count(self.tests.len())),
                    ("testBlocks", Json::count(blocks)),
                    ("otherTestNodes", Json::count(self.tests.len() - blocks)),
                    ("files", Json::count(self.files.len())),
                    ("paths", Json::count(self.tests.len())),
                    ("visited", Json::count(self.nodes.len())),
                    ("pruned", Json::count(self.pruned)),
                    ("reused", Json::count(self.links.len() + 1 - self.nodes.len())),
                    ("omitted", Json::count(self.omitted)),
                ]),
            ),
            (
                "limits",
                Json::obj(vec![
                    ("depth", Json::count(self.limits.depth)),
                    ("nodes", Json::count(self.limits.nodes)),
                    ("links", Json::count(MAX_LINKS)),
                    ("helperDepth", Json::count(method::HELPER_DEPTH)),
                    ("reads", Json::count(reader::READS)),
                    ("bytes", Json::count(reader::BYTES)),
                    ("analysisBytes", Json::count(reader::ANALYSIS_BYTES)),
                    ("pairs", Json::count(reader::PAIRS)),
                ]),
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(file: usize) -> Node {
        Node {
            id: file.to_string(),
            file,
            line: 1,
            name: format!("n{file}"),
            test: file == 3,
            public: true,
            kind: KindOfCall::Function,
        }
    }

    /// A full scan of all caller/callee pairs is affordable on this tiny
    /// graph only. Compare it with the adjacency lookup and count expands.
    #[test]
    fn pruned_diamond_and_recursive_component_agree_with_all_pairs() {
        let pairs = [(1, 0), (2, 0), (3, 1), (3, 2), (4, 2), (2, 4), (5, 6), (6, 5)];
        let mut index = vec![Vec::new(); 7];
        for &(caller, callee) in &pairs {
            index[callee].push(caller);
        }
        let lookup = |key: usize, full: bool| {
            let mut names = if full {
                pairs.iter().filter(|(_, y)| *y == key).map(|(x, _)| *x).collect::<Vec<_>>()
            } else {
                index[key].clone()
            };
            if full {
                names.reverse();
            }
            names
                .into_iter()
                .map(|id| Edge {
                    caller: node(id),
                    line: 2,
                    evidence: "local function",
                })
                .collect::<Vec<_>>()
        };
        for limits in [
            Limits::default(),
            Limits { depth: 1, nodes: 10 },
            Limits { depth: 5, nodes: 3 },
        ] {
            let run = |full| {
                let mut expanded = BTreeSet::new();
                let tree = Tree::walk(node(0), lookup(0, full), limits, |nodes, _| {
                    nodes
                        .iter()
                        .map(|n| {
                            assert!(n.file < 5 && expanded.insert(n.file));
                            lookup(n.file, full)
                        })
                        .collect()
                });
                let visits = tree
                    .nodes
                    .iter()
                    .enumerate()
                    .map(|(i, n)| (n.file, tree.hops(i), tree.leaf(i)))
                    .collect::<Vec<_>>();
                let edges = tree
                    .links
                    .into_iter()
                    .map(|e| (e.from, e.to, e.reference))
                    .collect::<Vec<_>>();
                (visits, edges, tree.tests, tree.reasons)
            };
            assert_eq!(run(false), run(true));
        }
    }
}
