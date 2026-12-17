//! Languages. Each one is a single file in this folder that answers three
//! questions, and nothing outside this folder knows any language's syntax:
//!
//! 1. `facts`: what does one file say about its imports (and whatever else
//!    the language needs to connect files, such as the package it declares)?
//! 2. `link`: given every file's facts, which file imports which?
//! 3. `measure`: what is the cost shape of each function in one file?
//!
//! Everything else is shared: the graph, reach, hubs, cycles, nearest tests,
//! change coupling, the cache, and the three faces.
//!
//! To add a language: write `src/lang/<name>.rs` with a unit struct that
//! implements `Language`, add `pub mod <name>;` below and one entry to
//! `LANGUAGES`. `script.rs` (TypeScript and JavaScript) is the model.

use std::collections::HashMap;

use crate::config::Config;
use crate::git::Repo;
use crate::shape::Shape;

pub mod cpp;
pub mod csharp;
pub mod java;
pub mod lua;
pub mod python;
pub mod rust;
pub mod script;

/// Every language the tool reads. A file belongs to the first one that accepts its path.
pub static LANGUAGES: &[&dyn Language] = &[&script::Script, &cpp::Cpp, &csharp::CSharp, &java::Java, &lua::Lua, &python::Python, &rust::Rust];

/// One file of the graph, as the linker sees it.
pub struct File<'a> {
    /// Path from the repository root, `/`-separated.
    pub path: &'a str,
    /// What `Language::facts` returned for its content.
    pub facts: &'a [String],
    /// Position of its language in `LANGUAGES`.
    pub language: usize,
}

/// Everything a linker may look at.
pub struct World<'a> {
    /// For reading manifests (`package.json`, `Cargo.toml` ...) with `Repo::read`. Never run anything.
    pub repo: &'a Repo,
    pub config: &'a Config,
    /// Every path git lists, code or not, sorted. Use it to find manifests.
    pub listed: &'a [String],
    /// Every code file of every language, sorted by path. A file's position is its number.
    pub files: &'a [File<'a>],
    pub index: &'a HashMap<&'a str, usize>,
}

impl World<'_> {
    /// The number of the code file at exactly this path.
    pub fn number(&self, path: &str) -> Option<usize> {
        self.index.get(path).copied()
    }

    /// True when git lists at least one path that starts with `prefix`.
    pub fn any_listed(&self, prefix: &str) -> bool {
        let start = self.listed.partition_point(|path| path.as_str() < prefix);
        self.listed.get(start).is_some_and(|path| path.starts_with(prefix))
    }

    /// A small text file by path, such as a manifest. `None`: missing, too large, or not a plain file inside the repository.
    pub fn text(&self, path: &str) -> Option<String> {
        self.repo.read(path, 1_000_000).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }
}

pub trait Language: Sync {
    /// Short lower-case name, such as `python`.
    fn name(&self) -> &'static str;

    /// Raise this when `facts` changes what it returns, so cached facts of the old form are not reused.
    fn version(&self) -> u32 {
        1
    }

    /// File name endings, with the dot.
    fn suffixes(&self) -> &'static [&'static str];

    /// True for the paths this language reads. The default is a suffix match.
    fn accepts(&self, path: &str) -> bool {
        self.suffixes().iter().any(|suffix| path.ends_with(suffix))
    }

    /// What one file says about how it connects to others, as strings the
    /// language chooses: import names, and declarations `link` needs.
    ///
    /// It sees only the bytes, never the path, because the result is cached
    /// by content. It must be linear in the input, must not panic on any
    /// bytes, and must never run or load what it reads.
    fn facts(&self, data: &[u8]) -> Vec<String>;

    /// The imports among files: (importing file, imported file) pairs, by
    /// number. `mine` are the numbers of this language's files. Pairs may
    /// repeat and may name a file as importing itself; the scanner drops both.
    fn link(&self, world: &World, mine: &[usize]) -> Vec<(usize, usize)>;

    /// Cost shape of each named function, in order of first appearance.
    /// `None`: the file does not balance and is reported as unread, never guessed.
    fn measure(&self, source: &str) -> Option<Vec<(String, Shape)>>;

    /// Glob patterns for this language's test files (see `config::Glob`).
    fn tests(&self) -> &'static [&'static str];

    /// More glob patterns for files whose cost is not measured, beyond tests.
    fn skip(&self) -> &'static [&'static str] {
        &[]
    }
}

/// The language of a path: its position in `LANGUAGES`.
pub fn of(path: &str) -> Option<usize> {
    LANGUAGES.iter().position(|language| language.accepts(path))
}

/// Cost shape of each function of a file, by the rules of the path's language.
/// `None`: not a language the tool reads, or the file does not balance.
pub fn measure(path: &str, source: &str) -> Option<Vec<(String, Shape)>> {
    LANGUAGES[of(path)?].measure(source)
}

/// `a/./b/../c` to `a/c`, by the text alone. A path that climbs out keeps its leading `..`.
pub fn normal(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// The folder a path is in. A file at the root is in the empty folder.
pub fn folder(path: &str) -> &str {
    path.rfind('/').map_or("", |at| &path[..at])
}

/// `folder/rest`, or `rest` alone in the empty folder.
pub fn join(folder: &str, rest: &str) -> String {
    if folder.is_empty() {
        rest.to_string()
    } else {
        format!("{folder}/{rest}")
    }
}

/// True when `path` is somewhere under `folder`. Everything is under the empty folder.
pub fn inside(path: &str, folder: &str) -> bool {
    folder.is_empty() || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_normalise_by_text() {
        assert_eq!(normal("a/./b/../c"), "a/c");
        assert_eq!(normal("a/../../c"), "../c");
        assert_eq!(normal("./a//b/"), "a/b");
        assert_eq!(folder("a/b/c.ts"), "a/b");
        assert_eq!(folder("c.ts"), "");
        assert_eq!(join("", "c.ts"), "c.ts");
        assert!(inside("a/b/c.ts", "a") && inside("c.ts", "") && !inside("ab/c.ts", "a"));
    }

    #[test]
    fn every_language_has_a_distinct_name_and_dotted_suffixes() {
        let mut names: Vec<&str> = LANGUAGES.iter().map(|language| language.name()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), LANGUAGES.len());
        for language in LANGUAGES {
            assert!(!language.suffixes().is_empty(), "{}", language.name());
            assert!(language.suffixes().iter().all(|suffix| suffix.starts_with('.')), "{}", language.name());
            assert!(!language.tests().is_empty(), "{}", language.name());
        }
    }

    #[test]
    fn no_language_panics_on_garbage() {
        let garbage: Vec<Vec<u8>> = vec![
            Vec::new(),
            vec![0xff, 0xfe, 0x00, b'"', b'\'', b'\\'],
            b"((((((((((".to_vec(),
            b"}}}}}}}}".to_vec(),
            b"\"unterminated".to_vec(),
            b"'".to_vec(),
            b"/*".to_vec(),
            b"import".to_vec(),
            "é\u{2028}\u{0}`${".as_bytes().to_vec(),
            b"\\".to_vec(),
        ];
        for language in LANGUAGES {
            for bytes in &garbage {
                let _ = language.facts(bytes);
                let _ = language.measure(&String::from_utf8_lossy(bytes));
            }
        }
    }
}
