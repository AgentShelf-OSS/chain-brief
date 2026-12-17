//! The import graph: one node per code file, one edge from a file to each
//! file it imports, and the questions asked of it.

use std::collections::{BTreeMap, HashMap};

use crate::config::Config;
use crate::json::Json;
use crate::scan::tarjan;

pub struct Graph {
    /// Every code file, sorted by path. A file's position is its number.
    pub paths: Vec<String>,
    pub is_test: Vec<bool>,
    /// For each file, the files it imports.
    pub imports: Vec<Vec<usize>>,
    /// For each file, the files that import it, in path order.
    pub importers: Vec<Vec<usize>>,
    /// For each file, the size of the import cycle it is in. 0: none.
    pub cycle: Vec<usize>,
    pub cycles: usize,
    pub largest_cycle: usize,
    index: HashMap<String, usize>,
}

/// What imports a subject, directly or through other files.
#[derive(Debug, Default, PartialEq)]
pub struct Around {
    /// Source files that reach the subject, not counting the subject itself.
    pub files: usize,
    /// Test files that reach it.
    pub tests: usize,
    /// Those source files, counted by surface.
    pub surfaces: BTreeMap<String, usize>,
    /// The first tests met walking outward from the subject, nearest first.
    pub nearest: Vec<String>,
}

impl Around {
    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("files", Json::count(self.files)),
            ("tests", Json::count(self.tests)),
            ("surfaces", Json::Obj(self.surfaces.iter().map(|(name, count)| (name.clone(), Json::count(*count))).collect())),
        ])
    }
}

impl Graph {
    /// `paths` must be sorted; `imports[n]` are the files `paths[n]` imports.
    pub fn new(paths: Vec<String>, imports: Vec<Vec<usize>>, config: &Config) -> Graph {
        let mut importers: Vec<Vec<usize>> = vec![Vec::new(); paths.len()];
        for (importer, targets) in imports.iter().enumerate() {
            for &target in targets {
                importers[target].push(importer);
            }
        }
        let mut cycle = vec![0; paths.len()];
        let (mut cycles, mut largest_cycle) = (0, 0);
        for group in tarjan(&imports) {
            if group.len() > 1 {
                cycles += 1;
                largest_cycle = largest_cycle.max(group.len());
                for &member in &group {
                    cycle[member] = group.len();
                }
            }
        }
        let is_test = paths.iter().map(|path| config.is_test(path)).collect();
        let index = paths.iter().enumerate().map(|(number, path)| (path.clone(), number)).collect();
        Graph { paths, is_test, imports, importers, cycle, cycles, largest_cycle, index }
    }

    pub fn number(&self, path: &str) -> Option<usize> {
        self.index.get(path).copied()
    }

    /// Everything that imports any of `starts`: counts by surface, tests, and
    /// the nearest tests. A breadth-first walk over importers, so the tests
    /// found first are the closest. The starting files are not counted.
    pub fn around(&self, starts: &[usize], tests_wanted: usize, config: &Config) -> Around {
        self.summarize(&self.importer_closure(starts), tests_wanted, config)
    }

    pub(crate) fn summarize(&self, importers: &[usize], tests_wanted: usize, config: &Config) -> Around {
        let mut around = Around::default();
        for &importer in importers {
            let path = &self.paths[importer];
            if self.is_test[importer] {
                around.tests += 1;
                if around.nearest.len() < tests_wanted {
                    around.nearest.push(path.clone());
                }
            } else {
                around.files += 1;
                *around.surfaces.entry(config.surface(path).to_string()).or_insert(0) += 1;
            }
        }
        around
    }

    /// Breadth-first, excluding the starting files even in import cycles.
    pub(crate) fn importer_closure(&self, starts: &[usize]) -> Vec<usize> {
        let mut seen = vec![false; self.paths.len()];
        let mut queue = starts.to_vec();
        for &start in starts {
            seen[start] = true;
        }
        let mut at = 0;
        while at < queue.len() {
            for &importer in &self.importers[queue[at]] {
                if !seen[importer] {
                    seen[importer] = true;
                    queue.push(importer);
                }
            }
            at += 1;
        }
        queue.drain(..starts.len());
        queue
    }

    /// The surfaces a changed file lands on: the file itself and everything that imports it.
    /// Unlike `around`, the file counts, because a change to it is a change to its own surface.
    pub fn reach(&self, start: usize, config: &Config) -> Around {
        let mut reach = self.around(&[start], 0, config);
        if self.is_test[start] {
            reach.tests += 1;
        } else {
            reach.files += 1;
            *reach.surfaces.entry(config.surface(&self.paths[start]).to_string()).or_insert(0) += 1;
        }
        reach
    }

    /// The measurable source files under a folder. The empty folder is the whole repository.
    pub fn under(&self, folder: &str, config: &Config) -> Vec<usize> {
        let folder = folder.trim_end_matches('/');
        let inside = |path: &str| folder.is_empty() || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'));
        (0..self.paths.len()).filter(|&number| inside(&self.paths[number]) && config.measurable(&self.paths[number])).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A graph from paths and (importer, imported) pairs, whatever order the paths are given in.
    pub(crate) fn graph(paths: &[&str], edges: &[(&str, &str)]) -> Graph {
        let mut sorted: Vec<String> = paths.iter().map(|path| path.to_string()).collect();
        sorted.sort();
        let number = |path: &str| sorted.iter().position(|other| other == path).unwrap_or_else(|| panic!("no file {path}"));
        let mut imports = vec![Vec::new(); sorted.len()];
        for (importer, imported) in edges {
            imports[number(importer)].push(number(imported));
        }
        Graph::new(sorted, imports, &Config::default())
    }

    /// api: route -> service -> packages/units/length; service.spec -> service
    /// web: client -> packages/units/length; client.test -> client
    /// api: ping <-> pong (an import cycle); web/lonely imports nothing
    pub(crate) fn fixture() -> Graph {
        graph(
            &[
                "packages/units/src/length.ts",
                "api/src/stock/stock.service.ts",
                "api/src/stock/stock.route.ts",
                "api/src/stock/stock.service.spec.ts",
                "web/clients/stockClient.ts",
                "web/clients/stockClient.test.ts",
                "api/src/ping.ts",
                "api/src/pong.ts",
                "web/lonely.ts",
            ],
            &[
                ("api/src/stock/stock.service.ts", "packages/units/src/length.ts"),
                ("api/src/stock/stock.route.ts", "api/src/stock/stock.service.ts"),
                ("api/src/stock/stock.service.spec.ts", "api/src/stock/stock.service.ts"),
                ("web/clients/stockClient.ts", "packages/units/src/length.ts"),
                ("web/clients/stockClient.test.ts", "web/clients/stockClient.ts"),
                ("api/src/ping.ts", "api/src/pong.ts"),
                ("api/src/pong.ts", "api/src/ping.ts"),
            ],
        )
    }

    #[test]
    fn reach_counts_importers_by_surface_and_not_the_file_itself() {
        let graph = fixture();
        let around = graph.around(&[graph.number("packages/units/src/length.ts").unwrap()], 6, &Config::default());
        assert_eq!(around.files, 3);
        assert_eq!(around.surfaces, BTreeMap::from([("api".to_string(), 2), ("web".to_string(), 1)]));
        assert_eq!(around.tests, 2);
        assert_eq!(around.nearest, ["api/src/stock/stock.service.spec.ts", "web/clients/stockClient.test.ts"]);
    }

    #[test]
    fn nearest_tests_come_closest_first_and_stop_at_the_number_wanted() {
        let graph = fixture();
        let start = [graph.number("packages/units/src/length.ts").unwrap()];
        assert_eq!(graph.around(&start, 1, &Config::default()).nearest, ["api/src/stock/stock.service.spec.ts"]);
        assert_eq!(graph.around(&start, 1, &Config::default()).tests, 2);
    }

    #[test]
    fn a_changed_file_lands_on_its_own_surface_too() {
        let graph = fixture();
        let reach = graph.reach(graph.number("packages/units/src/length.ts").unwrap(), &Config::default());
        assert_eq!(reach.files, 4);
        assert_eq!(reach.tests, 2);
        assert_eq!(reach.surfaces, BTreeMap::from([("api".to_string(), 2), ("packages/units".to_string(), 1), ("web".to_string(), 1)]));
        assert_eq!(graph.number("not/in/graph.ts"), None);
    }

    #[test]
    fn cycles_are_sized_and_counted() {
        let graph = fixture();
        assert_eq!(graph.cycle[graph.number("api/src/ping.ts").unwrap()], 2);
        assert_eq!(graph.cycle[graph.number("api/src/pong.ts").unwrap()], 2);
        assert_eq!(graph.cycle[graph.number("web/lonely.ts").unwrap()], 0);
        assert_eq!((graph.cycles, graph.largest_cycle), (1, 2));
    }

    #[test]
    fn a_folder_holds_its_source_files_and_not_its_tests() {
        let graph = fixture();
        let members: Vec<&str> = graph.under("api/src/stock/", &Config::default()).into_iter().map(|number| graph.paths[number].as_str()).collect();
        assert_eq!(members, ["api/src/stock/stock.route.ts", "api/src/stock/stock.service.ts"]);
        assert!(graph.under("api/src/sto", &Config::default()).is_empty());
        assert_eq!(graph.under("", &Config::default()).len(), 7);
    }
}
