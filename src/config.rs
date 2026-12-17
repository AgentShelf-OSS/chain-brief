//! Settings: built-in defaults plus an optional `chain-brief.json` at the
//! root of the scanned repository.
//!
//! Nothing about any particular repository is compiled in. The config file
//! may come from an untrusted merge request, so it is data only: numbers,
//! path prefixes and glob patterns, matched in bounded time.

use crate::json::{self, Json};
use crate::lang::{self, LANGUAGES};
use crate::shape::Limits;

pub const CONFIG_FILE: &str = "chain-brief.json";
const PATTERN_MAX: usize = 200;
const PATTERNS_MAX: usize = 100;

/// Folders whose files are not measured in any language. Each language adds its own test-file patterns.
const DEFAULT_SKIP: [&str; 8] = [
    "**/__tests__/**",
    "**/__mocks__/**",
    "**/test/**",
    "**/tests/**",
    "**/e2e/**",
    "**/fixtures/**",
    "**/migrations/**",
    "**/*migrations*/**",
];
const DEFAULT_SURFACE_PREFIXES: [&str; 3] = ["packages", "apps", "libs"];

/// An import prefix that stands for a folder, for repositories whose build
/// maps one that no `tsconfig.json` or `package.json` declares.
#[derive(Clone, Debug)]
pub struct Alias {
    /// What the import starts with, such as `@/` or `src/`.
    pub prefix: String,
    /// The folder it stands for, relative to the repository root.
    pub target: String,
    /// Only for importing files under this folder. Empty: everywhere.
    pub within: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// A subject with this many importing files is a hub.
    pub hub_importers: usize,
    pub limits: Limits,
    /// Under these top folders a surface is two path segments, not one.
    pub surface_prefixes: Vec<String>,
    /// Files that are tests: nodes of the graph, counted and listed as tests.
    pub tests: Vec<Glob>,
    /// Files whose cost is not measured: tests, fixtures, type declarations, migrations.
    pub skip: Vec<Glob>,
    pub aliases: Vec<Alias>,
    pub twins: crate::twins::Settings,
    pub twins_function_min_tokens: usize,
    pub twins_drift_min_shared: usize,
}

impl Default for Config {
    fn default() -> Self {
        let globs = |patterns: Vec<&str>| -> Vec<Glob> { patterns.into_iter().map(|pattern| Glob::new(pattern).expect("default pattern")).collect() };
        let tests: Vec<&str> = LANGUAGES.iter().flat_map(|language| language.tests().iter().copied()).collect();
        let mut skip = tests.clone();
        skip.extend(LANGUAGES.iter().flat_map(|language| language.skip().iter().copied()));
        skip.extend(DEFAULT_SKIP);
        Config {
            hub_importers: 100,
            limits: Limits::default(),
            surface_prefixes: DEFAULT_SURFACE_PREFIXES.iter().map(|prefix| prefix.to_string()).collect(),
            tests: globs(tests),
            skip: globs(skip),
            aliases: Vec::new(),
            twins: crate::twins::Settings::default(),
            twins_function_min_tokens: 35,
            twins_drift_min_shared: 2,
        }
    }
}

impl Config {
    /// Defaults overridden by the keys present in `text`. Unknown keys and wrong types are errors:
    /// a setting that silently does nothing is worse than a refusal.
    pub fn parse(text: &str) -> Result<Config, String> {
        let root = json::parse_lenient(text).map_err(|error| format!("{CONFIG_FILE}: {error}"))?;
        let pairs = root.as_obj().ok_or_else(|| format!("{CONFIG_FILE}: expected an object"))?;
        let mut config = Config::default();
        for (key, value) in pairs {
            let bad = |what: &str| format!("{CONFIG_FILE}: \"{key}\" must be {what}");
            match key.as_str() {
                "$schema" | "schema" => {}
                "hubImporters" => {
                    config.hub_importers = whole(value).filter(|&count| count >= 1).ok_or_else(|| bad("a whole number, 1 or more"))?
                }
                "complexityStep" => {
                    config.limits.complexity_step = whole(value).ok_or_else(|| bad("a whole number"))? as u32;
                }
                "complexityRatio" => {
                    config.limits.complexity_ratio = value.as_f64().filter(|ratio| *ratio >= 1.0).ok_or_else(|| bad("a number, 1 or more"))?
                }
                "surfacePrefixes" => {
                    config.surface_prefixes =
                        strings(value).ok_or_else(|| bad("a list of folder names"))?.iter().map(|name| name.trim_matches('/').to_string()).collect()
                }
                "tests" => config.tests = globs(value, key)?,
                "skip" => config.skip = globs(value, key)?,
                "twinsK" | "twinsWindow" | "twinsMinTokens" | "twinsBucketCap" => {
                    let number = whole(value).ok_or_else(|| bad("a whole number"))?;
                    let (slot, low, high) = match key.as_str() {
                        "twinsK" => (&mut config.twins.k, 3, 64),
                        "twinsWindow" => (&mut config.twins.window, 1, 128),
                        "twinsMinTokens" => (&mut config.twins.min_tokens, 20, 200_000),
                        _ => (&mut config.twins.bucket_cap, 2, 100),
                    };
                    if !(low..=high).contains(&number) { return Err(bad(&format!("between {low} and {high}"))); }
                    *slot = number;
                }
                "twinsMin" => config.twins.min = crate::twins::percentage(value.as_f64().ok_or_else(|| bad("a percentage"))?)?,
                "twinsFunctionMinTokens" => {
                    config.twins_function_min_tokens = whole(value).filter(|number| (20..=200_000).contains(number))
                        .ok_or_else(|| bad("a whole number between 20 and 200000"))?;
                }
                "twinsDriftMinShared" => {
                    config.twins_drift_min_shared = whole(value).filter(|number| (1..=512).contains(number))
                        .ok_or_else(|| bad("a whole number between 1 and 512"))?;
                }
                "aliases" => {
                    let items = value.as_arr().filter(|items| items.len() <= PATTERNS_MAX).ok_or_else(|| bad("a list"))?;
                    config.aliases.clear();
                    for item in items {
                        let field = |name: &str| item.get(name).and_then(Json::as_str).map(str::to_string);
                        let (Some(prefix), Some(target)) = (field("prefix"), field("target")) else {
                            return Err(bad("a list of {\"prefix\", \"target\", \"within\"?} objects"));
                        };
                        if prefix.is_empty() {
                            return Err(bad("a list whose prefixes are not empty"));
                        }
                        let within = field("within").unwrap_or_default();
                        config.aliases.push(Alias { prefix, target: target.trim_matches('/').to_string(), within: within.trim_matches('/').to_string() });
                    }
                }
                _ => return Err(format!("{CONFIG_FILE}: unknown key \"{key}\"")),
            }
        }
        Ok(config)
    }

    /// The product part a path belongs to: its first segment, or its first two under a surface prefix.
    pub fn surface<'a>(&self, path: &'a str) -> &'a str {
        let mut cuts = path.match_indices('/').map(|(at, _)| at);
        let Some(first) = cuts.next() else { return "(root)" };
        match cuts.next() {
            Some(second) if self.surface_prefixes.iter().any(|prefix| prefix == &path[..first]) => &path[..second],
            _ => &path[..first],
        }
    }

    pub fn is_test(&self, path: &str) -> bool {
        self.tests.iter().any(|glob| glob.matches(path))
    }

    /// True for source whose cost is measured: code, and not a test, fixture, declaration or migration.
    pub fn measurable(&self, path: &str) -> bool {
        lang::of(path).is_some() && !self.skip.iter().any(|glob| glob.matches(path))
    }
}

fn whole(value: &Json) -> Option<usize> {
    value.as_f64().filter(|number| *number >= 0.0 && number.fract() == 0.0 && *number < 1e9).map(|number| number as usize)
}

fn strings(value: &Json) -> Option<Vec<String>> {
    let items = value.as_arr().filter(|items| items.len() <= PATTERNS_MAX)?;
    items.iter().map(|item| item.as_str().map(str::to_string)).collect()
}

fn globs(value: &Json, key: &str) -> Result<Vec<Glob>, String> {
    let patterns = strings(value).ok_or_else(|| format!("{CONFIG_FILE}: \"{key}\" must be a list of patterns"))?;
    patterns.iter().map(|pattern| Glob::new(pattern).map_err(|error| format!("{CONFIG_FILE}: \"{key}\": {error}"))).collect()
}

#[derive(Clone, Debug, PartialEq)]
enum Part {
    Literal(u8),
    /// `?`: one character that is not `/`
    One,
    /// `*`: any run of characters that are not `/`
    Run,
    /// `**`: anything
    Any,
    /// `**/`: nothing, or anything that ends with `/`
    Folders,
}

/// A path pattern: `*` stays inside one path segment, `**` crosses segments,
/// `**/` also matches no folder at all, `?` is one character. The whole path
/// must match. Matching is a table walk, so a hostile pattern cannot make it
/// slow.
#[derive(Clone, Debug)]
pub struct Glob {
    parts: Vec<Part>,
    required: String,
}

impl Glob {
    pub fn new(pattern: &str) -> Result<Glob, String> {
        if pattern.is_empty() || pattern.len() > PATTERN_MAX {
            return Err(format!("a pattern must be 1 to {PATTERN_MAX} characters"));
        }
        let pattern = pattern.trim_start_matches("./");
        let bytes = pattern.as_bytes();
        let mut parts = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at..].starts_with(b"**/") && (at == 0 || bytes[at - 1] == b'/') {
                parts.push(Part::Folders);
                at += 3;
            } else if bytes[at..].starts_with(b"**") {
                parts.push(Part::Any);
                at += 2;
            } else {
                parts.push(match bytes[at] {
                    b'*' => Part::Run,
                    b'?' => Part::One,
                    byte => Part::Literal(byte),
                });
                at += 1;
            }
        }
        // A **/ part can disappear, slash included. Only choose a literal
        // inside one segment, so this quick rejection never changes a match.
        let required = pattern.split(['*', '?', '/']).max_by_key(|s| s.len()).unwrap_or("").to_owned();
        Ok(Glob { parts, required })
    }

    pub fn matches(&self, path: &str) -> bool {
        if !self.required.is_empty() && !path.contains(&self.required) {
            return false;
        }
        let text = path.as_bytes();
        let size = text.len();
        // reach[i]: the parts so far can match exactly the first i bytes
        let mut reach = vec![false; size + 1];
        reach[0] = true;
        let mut next = vec![false; size + 1];
        for part in &self.parts {
            next.fill(false);
            match part {
                Part::Literal(byte) => {
                    for at in 0..size {
                        next[at + 1] = reach[at] && text[at] == *byte;
                    }
                }
                Part::One => {
                    for at in 0..size {
                        next[at + 1] = reach[at] && text[at] != b'/';
                    }
                }
                Part::Run => {
                    next[0] = reach[0];
                    for at in 1..=size {
                        next[at] = reach[at] || (next[at - 1] && text[at - 1] != b'/');
                    }
                }
                Part::Any => {
                    let mut open = false;
                    for at in 0..=size {
                        open |= reach[at];
                        next[at] = open;
                    }
                }
                Part::Folders => {
                    let mut open = false;
                    for at in 0..=size {
                        next[at] = reach[at] || (open && text[at - 1] == b'/');
                        open |= reach[at];
                    }
                }
            }
            std::mem::swap(&mut reach, &mut next);
            if !reach.contains(&true) {
                return false;
            }
        }
        reach[size]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_keep_a_star_inside_one_segment() {
        let glob = |pattern: &str| Glob::new(pattern).unwrap();
        assert!(glob("**/*.spec.*").matches("shelf.spec.ts"));
        assert!(glob("**/*.spec.*").matches("api/stock/shelf.spec.ts"));
        assert!(!glob("**/*.spec.*").matches("api/stock/shelf.ts"));
        assert!(!glob("*.ts").matches("api/shelf.ts"));
        assert!(glob("**/fixtures/**").matches("fixtures/a.ts"));
        assert!(glob("**/fixtures/**").matches("web/fixtures/deep/a.ts"));
        assert!(!glob("**/fixtures/**").matches("web/myfixtures/a.ts"));
        assert!(glob("api/**").matches("api/a/b.ts"));
        assert!(glob("a?c/**/x.ts").matches("abc/x.ts"));
        assert!(!glob("a?c/**/x.ts").matches("a/c/x.ts"));
        assert!(Glob::new("").is_err());
        assert!(Glob::new(&"*a".repeat(200)).is_err());
    }

    #[test]
    fn tests_fixtures_declarations_and_migrations_are_not_measured() {
        let config = Config::default();
        assert!(config.measurable("api/src/modules/stock/shelf.service.ts"));
        for path in [
            "api/src/modules/stock/shelf.service.spec.ts",
            "web/hooks/__tests__/useShelf.test.ts",
            "api/src/database/migrations/1700000000-Start.ts",
            "backup-migrations/generated.ts",
            "db/legacy-migrations-backup/generated.ts",
            "web/types/shelf.d.ts",
            "api/src/modules/stock/shelf.sql",
            "api/test/boot.ts",
            "fixtures/shelf.ts",
            "api/src/shelf.e2e-spec.ts",
        ] {
            assert!(!config.measurable(path), "{path}");
        }
        assert!(config.is_test("api/shelf.spec.ts"));
        assert!(config.is_test("shelf.test.tsx"));
        assert!(!config.is_test("api/test/boot.ts")); // a helper in a test folder is not itself a test
    }

    #[test]
    fn a_surface_is_one_segment_or_two_under_a_prefix() {
        let config = Config::default();
        assert_eq!(config.surface("api/src/shelf.ts"), "api");
        assert_eq!(config.surface("packages/core/src/unit.ts"), "packages/core");
        assert_eq!(config.surface("packages/readme.ts"), "packages");
        assert_eq!(config.surface("build.js"), "(root)");
    }

    #[test]
    fn the_file_overrides_defaults_and_refuses_what_it_does_not_know() {
        let config = Config::parse(
            r#"{
              // comments are allowed
              "hubImporters": 40, "complexityStep": 6, "complexityRatio": 2,
              "surfacePrefixes": ["modules/"], "tests": ["**/*_test.ts"],
              "aliases": [{"prefix": "~/", "target": "web/src", "within": "web"}],
            }"#,
        )
        .unwrap();
        assert_eq!(config.hub_importers, 40);
        assert_eq!(config.limits.complexity_step, 6);
        assert_eq!(config.limits.complexity_ratio, 2.0);
        assert_eq!(config.surface("modules/pay/a.ts"), "modules/pay");
        assert!(config.is_test("a/b_test.ts") && !config.is_test("a/b.spec.ts"));
        assert_eq!(config.aliases[0].target, "web/src");
        assert_eq!(config.skip.len(), Config::default().skip.len());
        assert!(Config::parse(r#"{"hubImporter": 4}"#).unwrap_err().contains("unknown key"));
        assert!(Config::parse(r#"{"hubImporters": "many"}"#).is_err());
        assert!(Config::parse("[]").is_err());
        assert_eq!(Config::parse(r#"{"twinsFunctionMinTokens":60}"#).unwrap().twins_function_min_tokens, 60);
        assert!(Config::parse(r#"{"twinsFunctionMinTokens":0}"#).is_err());
        assert!(Config::parse(r#"{"twinsFunctionMinToken":35}"#).is_err());
        assert_eq!(Config::parse(r#"{"twinsDriftMinShared":3}"#).unwrap().twins_drift_min_shared, 3);
        assert!(Config::parse(r#"{"twinsDriftMinShared":0}"#).is_err());
        assert!(Config::parse(r#"{"twinsDriftMinShared":513}"#).is_err());
    }
}
