//! TypeScript and JavaScript.
//!
//! Imports are found by pattern matching, not by the TypeScript resolver.
//! `jest.mock` and `vi.mock` targets count as imports. Module names are
//! resolved, in order: relative paths; `paths` and `baseUrl` of the nearest
//! `tsconfig.json` or `jsconfig.json`; aliases from the settings file; package
//! names from tracked `package.json` files.

pub(crate) mod method;

use std::collections::{HashMap, HashSet};

use crate::json::{self, Json};
use crate::lang::{folder, inside, join, normal, Language, World};
use crate::shape::{self, Shape};

const SUFFIXES: [&str; 9] = ["", ".ts", ".tsx", ".js", ".jsx", ".mjs", "/index.ts", "/index.tsx", "/index.js"];
const PATHS_MAX: usize = 1000;

pub struct Script;

impl Language for Script {
    fn name(&self) -> &'static str {
        "script"
    }

    fn version(&self) -> u32 {
        4
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"]
    }

    /// Type declarations are not code.
    fn accepts(&self, path: &str) -> bool {
        self.suffixes().iter().any(|suffix| path.ends_with(suffix)) && !path.ends_with(".d.ts")
    }

    fn facts(&self, data: &[u8]) -> Vec<String> {
        imports(data)
    }

    fn link(&self, world: &World, mine: &[usize]) -> Vec<(usize, usize)> {
        // A package's name stands for its folder, or its src/ folder when it has one.
        let mut packages: HashMap<String, Option<String>> = HashMap::new();
        let mut mappings: Vec<Mapping> = Vec::new();
        for path in world.listed {
            let (home, name) = path.rsplit_once('/').unwrap_or(("", path));
            if name == "package.json" {
                let declared =
                    world.text(path).and_then(|text| json::parse(&text).ok()).and_then(|root| root.get("name").and_then(Json::as_str).map(str::to_string));
                if let Some(declared) = declared.filter(|declared| !declared.is_empty()) {
                    let has_source = world.any_listed(&format!("{home}/src/"));
                    let target = if has_source { format!("{home}/src") } else { home.to_string() };
                    // Root manifests did not provide a package target before,
                    // but still make a same-named nested package ambiguous.
                    packages.entry(declared).and_modify(|home| *home = None).or_insert_with(|| (!home.is_empty()).then_some(target));
                }
            } else if name == "tsconfig.json" || name == "jsconfig.json" {
                mappings.extend(world.text(path).and_then(|text| mapping(home, &text)));
            }
        }
        let own: HashSet<usize> = mine.iter().copied().collect();
        let resolver = Resolver { world, own, packages, mappings };
        let mut edges = Vec::new();
        for &number in mine {
            let file = &world.files[number];
            for name in file.facts {
                if let Some(target) = resolver.resolve(file.path, name) {
                    edges.push((number, target));
                }
            }
        }
        edges
    }

    fn measure(&self, source: &str) -> Option<Vec<(String, Shape)>> {
        shape::measure(source)
    }

    fn tests(&self) -> &'static [&'static str] {
        &["**/*.spec.*", "**/*.test.*"]
    }

    fn skip(&self) -> &'static [&'static str] {
        &["**/*.e2e-spec.*", "**/*.steps.*", "**/*.d.ts"]
    }
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// Where the quote must be if an import form starts at `at`.
fn import_form(data: &[u8], at: usize) -> Option<usize> {
    let rest = &data[at..];
    let spaces = |from: usize| rest[from..].iter().take_while(|&&byte| is_space(byte)).count();
    let (after, need_space) = if rest.starts_with(b"from") {
        (4, true)
    } else if rest.starts_with(b"require(") {
        (8, false)
    } else if rest.starts_with(b"import(") {
        (7, false)
    } else if rest.starts_with(b"import") {
        (6, true)
    } else {
        let object = if rest.starts_with(b"jest.") {
            5
        } else if rest.starts_with(b"vi.") {
            3
        } else {
            return None;
        };
        let call = [&b"mock("[..], b"requireActual(", b"importActual("].into_iter().find(|name| rest[object..].starts_with(name))?;
        (object + call.len(), false)
    };
    let skipped = spaces(after);
    (skipped > 0 || !need_space).then_some(at + after + skipped)
}

/// The module names a file imports, in order, each once.
///
/// Stands for the pattern
/// `(?:\bfrom\s+|\brequire\(\s*|\bimport\(\s*|\bimport\s+|\b(?:jest|vi)\.(?:mock|requireActual|importActual)\(\s*)['"]([^'"]+)['"]`.
pub fn imports(data: &[u8]) -> Vec<String> {
    let source = String::from_utf8_lossy(data);
    let data = source.as_bytes();
    let code = crate::lexer::code_mask(&source);
    let mut found: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new(); // a file may name hundreds of thousands of modules
    let size = data.len();
    let mut at = 0;
    while at < size {
        if code[at] && matches!(data[at], b'f' | b'r' | b'i' | b'j' | b'v') && (at == 0 || !is_word_byte(data[at - 1])) {
            if let Some(quote) = import_form(data, at).filter(|&quote| quote < size && matches!(data[quote], b'\'' | b'"')) {
                let start = quote + 1;
                let end = data[start..].iter().position(|&byte| matches!(byte, b'\'' | b'"')).map(|offset| start + offset);
                if let Some(end) = end.filter(|&end| end > start) {
                    let name = String::from_utf8_lossy(&data[start..end]).into_owned();
                    if seen.insert(name.clone()) {
                        found.push(name);
                    }
                    at = end + 1;
                    continue;
                }
            }
        }
        at += 1;
    }
    found
}

/// The `baseUrl` and `paths` of one `tsconfig.json` or `jsconfig.json`.
struct Mapping {
    /// The folder the config file is in.
    folder: String,
    base_url: Option<String>,
    /// (text before `*`, text after `*` or `None` for an exact name, targets)
    paths: Vec<(String, Option<String>, Vec<String>)>,
}

fn mapping(folder_path: &str, text: &str) -> Option<Mapping> {
    let root = json::parse_lenient(text).ok()?;
    let options = root.get("compilerOptions")?;
    let base_url = options.get("baseUrl").and_then(Json::as_str).map(|base| normal(&join(folder_path, base)));
    let mut paths = Vec::new();
    // Every import is tried against every mapping, so a config with an absurd number of them is cut short.
    for (pattern, targets) in options.get("paths").and_then(Json::as_obj).unwrap_or(&[]).iter().take(PATHS_MAX) {
        let targets: Vec<String> = targets.as_arr().unwrap_or(&[]).iter().filter_map(Json::as_str).map(str::to_string).collect();
        match pattern.split_once('*') {
            Some((before, after)) => paths.push((before.to_string(), Some(after.to_string()), targets)),
            None => paths.push((pattern.clone(), None, targets)),
        }
    }
    paths.sort_by_key(|(before, _, _)| std::cmp::Reverse(before.len())); // the longest prefix wins
    (base_url.is_some() || !paths.is_empty()).then(|| Mapping { folder: folder_path.to_string(), base_url, paths })
}

struct Resolver<'a> {
    world: &'a World<'a>,
    /// The numbers of this language's files: an import never resolves to another language's file.
    own: HashSet<usize>,
    packages: HashMap<String, Option<String>>,
    mappings: Vec<Mapping>,
}

/// The code file a base path names, trying the suffixes a bundler would.
fn resolve_file(base: &str, known: impl Fn(&str) -> Option<usize>) -> Option<usize> {
    let base = normal(base);
    if let Some(stem) = base.strip_suffix(".js") {
        if let Some(found) = known(&format!("{stem}.ts")) {
            return Some(found);
        }
    }
    SUFFIXES.iter().find_map(|suffix| known(&format!("{base}{suffix}")))
}

impl Resolver<'_> {
    fn known(&self, path: &str) -> Option<usize> {
        self.world.number(path).filter(|number| self.own.contains(number))
    }

    fn file(&self, base: &str) -> Option<usize> {
        resolve_file(base, |path| self.known(path))
    }

    /// The file `spec` names when imported from `source`. `None`: outside the repository, or not code.
    fn resolve(&self, source: &str, spec: &str) -> Option<usize> {
        if spec.starts_with('.') {
            return self.file(&join(folder(source), spec));
        }
        // The nearest config file above the importing file decides its path mapping.
        if let Some(mapping) = self.mappings.iter().filter(|mapping| inside(source, &mapping.folder)).max_by_key(|mapping| mapping.folder.len()) {
            let anchor = mapping.base_url.as_deref().unwrap_or(&mapping.folder);
            for (before, after, targets) in &mapping.paths {
                let middle = match after {
                    Some(after) => match spec.strip_prefix(before.as_str()).and_then(|rest| rest.strip_suffix(after.as_str())) {
                        Some(middle) => middle,
                        None => continue,
                    },
                    None if spec == before => "",
                    None => continue,
                };
                if let Some(found) = targets.iter().find_map(|target| self.file(&join(anchor, &target.replacen('*', middle, 1)))) {
                    return Some(found);
                }
            }
            if let Some(found) = mapping.base_url.as_deref().and_then(|base| self.file(&join(base, spec))) {
                return Some(found);
            }
        }
        for alias in &self.world.config.aliases {
            if let Some(rest) = spec.strip_prefix(alias.prefix.as_str()).filter(|_| inside(source, &alias.within)) {
                if let Some(found) = self.file(&join(&alias.target, rest)) {
                    return Some(found);
                }
            }
        }
        let name_end = if spec.starts_with('@') {
            spec.match_indices('/').nth(1).map_or(spec.len(), |(at, _)| at)
        } else {
            spec.find('/').unwrap_or(spec.len())
        };
        let home = self.packages.get(&spec[..name_end])?.as_deref()?;
        self.file(&format!("{home}{}", &spec[name_end..]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_import_form_is_found_once() {
        let source = br#"
import { a } from "./a";
import type { B } from './b';
import './side-effect';
export * from "./c";
const d = require("./d");
const e = await import( './e' );
jest.mock("./f");
vi.mock('./g');
jest.requireActual("./h");
vi.importActual("./i");
import again from "./a";
import {
  wide,
} from
  "./j";
"#;
        assert_eq!(imports(source), ["./a", "./b", "./side-effect", "./c", "./d", "./e", "./f", "./g", "./h", "./i", "./j"]);
    }

    #[test]
    fn words_that_only_look_like_imports_are_not() {
        assert!(imports(b"const x = transform('./a'); reimport('./b'); notjest.mock('./c'); const from = 1; from; ''").is_empty());
        assert!(imports(b"important './a'; requires('./b'); jest.spyOn('./c'); from''").is_empty());
    }

    #[test]
    fn imports_start_only_in_code_including_template_expressions() {
        let source = r#"
// import "./line"; require("./line-require");
/* require("./block"); export { x } from "./block-export"; */
const text = "import './double';";
const other = 'require("./single");';
const template = `import "./template"; ${ import("./expression") }
  ${ `require("./nested-text"); ${vi.mock("./nested-expression")}` }`;
const pattern = /require\("\.\/regex"\)/;
// Unicode before code must not shift byte positions.
const label = "é"; import "./real";
jest.requireActual("./actual");
"#;
        assert_eq!(imports(source.as_bytes()), ["./expression", "./nested-expression", "./real", "./actual"]);
        assert_eq!(Script.version(), 4);
        assert_eq!(imports(b"\xff; import './valid'; // require('./hidden')"), ["./valid"]);
    }

    #[test]
    fn hostile_script_inputs_have_bounded_work() {
        let cases = [
            "[".repeat(1_000_000),
            "'\\\n".repeat(333_334),
            "/*".repeat(500_000),
            "import ".repeat(142_858),
            format!("function f() {{ {} {} }}", "do {".repeat(40_000), "} while (xs.includes(x));".repeat(40_000)),
            format!("function {}() {{ {} }}", "x".repeat(500_000), "x; ".repeat(160_000)),
            "if (ready) /import \"ghost\"/.test(text); ".repeat(26_316),
        ];
        for (index, source) in cases.iter().enumerate() {
            let started = std::time::Instant::now();
            let _ = Script.measure(source);
            let elapsed = started.elapsed();
            eprintln!("script measure case {index}: {elapsed:?}");
            assert!(elapsed.as_secs_f64() < if cfg!(debug_assertions) { 20.0 } else { 2.0 });
            let source = source.repeat(8);
            let started = std::time::Instant::now();
            let _ = imports(source.as_bytes());
            let elapsed = started.elapsed();
            eprintln!("script facts case {index}: {elapsed:?}");
            assert!(elapsed.as_secs_f64() < if cfg!(debug_assertions) { 20.0 } else { 2.0 });
        }
    }

    #[test]
    fn continued_crlf_strings_and_control_header_regexes_are_not_imports() {
        assert_eq!(imports("const text = \"prefix\\\r\nimport 'ghost';\"; import 'real';".as_bytes()), ["real"]);
        for header in ["if (ready)", "while ((ready))", "for (;;)","with (scope)", "switch (value)", "catch (error)"] {
            assert_eq!(imports(format!("{header} /* keep header */ /import \"ghost\"/.test(text); import 'real';").as_bytes()), ["real"]);
        }
        for call in ["fnCall()", "object.if()", "object?.while()"] {
            assert_eq!(imports(format!("{call} / require('./real') / denominator;").as_bytes()), ["./real"]);
        }
    }

    #[test]
    fn type_declarations_are_not_code() {
        assert!(Script.accepts("web/app.tsx") && Script.accepts("tool.cjs"));
        assert!(!Script.accepts("web/types/shelf.d.ts") && !Script.accepts("web/app.css"));
    }
}
