//! Rust modules and cost shapes, read without expanding macros or running Cargo.
//! Ambiguous module files and crate names deliberately produce no edge.

use std::collections::{HashMap, HashSet};

use crate::lang::{folder, join, normal, Language, World};
use crate::shape::{Event, Recorder, Shape};

pub struct Rust;

impl Language for Rust {
    fn version(&self) -> u32 {
        2
    }
    fn name(&self) -> &'static str {
        "rust"
    }
    fn suffixes(&self) -> &'static [&'static str] {
        &[".rs"]
    }
    fn facts(&self, data: &[u8]) -> Vec<String> {
        facts(&String::from_utf8_lossy(data))
    }
    fn link(&self, world: &World, mine: &[usize]) -> Vec<(usize, usize)> {
        link(world, mine)
    }
    fn measure(&self, source: &str) -> Option<Vec<(String, Shape)>> {
        measure(source)
    }
    fn tests(&self) -> &'static [&'static str] {
        &["**/tests/**/*.rs", "**/benches/**/*.rs", "**/*_test.rs", "**/*_tests.rs"]
    }
}

#[derive(Clone, Copy)]
struct Token<'a> {
    text: &'a str,
    line: u32,
    literal: bool,
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 128
}

/// Strings remain opaque tokens, so only a path attribute may read their contents.
/// Lifetimes are not strings. Nested comments and raw-string hashes use counters.
fn lex(source: &str) -> (Vec<Token<'_>>, bool) {
    let bytes = source.as_bytes();
    let mut result = Vec::new();
    let mut at = 0;
    let mut line = 1;
    let mut complete = true;
    while at < bytes.len() {
        let start = at;
        let first_line = line;
        if bytes[at].is_ascii_whitespace() {
            line += u32::from(bytes[at] == b'\n');
            at += 1;
            continue;
        }
        if bytes.get(at..at + 2) == Some(b"//") {
            while at < bytes.len() && bytes[at] != b'\n' {
                at += 1;
            }
            continue;
        }
        if bytes.get(at..at + 2) == Some(b"/*") {
            let mut depth = 1usize;
            at += 2;
            while at < bytes.len() && depth > 0 {
                if bytes.get(at..at + 2) == Some(b"/*") {
                    depth += 1;
                    at += 2;
                } else if bytes.get(at..at + 2) == Some(b"*/") {
                    depth -= 1;
                    at += 2;
                } else {
                    line += u32::from(bytes[at] == b'\n');
                    at += 1;
                }
            }
            complete &= depth == 0;
            continue;
        }
        let mut quote = at;
        if matches!(bytes.get(quote), Some(b'b' | b'c')) {
            quote += 1;
        }
        let raw = bytes.get(quote) == Some(&b'r');
        let mut hashes = 0;
        if raw {
            quote += 1;
            while bytes.get(quote) == Some(&b'#') {
                hashes += 1;
                quote += 1;
            }
        }
        if bytes.get(quote) == Some(&b'"') {
            at = quote + 1;
            let mut closed = false;
            while at < bytes.len() {
                if bytes[at] == b'"' {
                    let mut end = at + 1;
                    if raw {
                        while bytes.get(end) == Some(&b'#') {
                            end += 1;
                        }
                    }
                    if !raw || end - at > hashes {
                        at += 1 + if raw { hashes } else { 0 };
                        closed = true;
                        break;
                    }
                    at = end;
                } else if !raw && bytes[at] == b'\\' {
                    at += 1;
                    if let Some(&byte) = bytes.get(at) {
                        line += u32::from(byte == b'\n');
                        at += 1;
                    }
                } else {
                    line += u32::from(bytes[at] == b'\n');
                    at += 1;
                }
            }
            complete &= closed;
            result.push(Token {
                text: &source[start..at],
                line: first_line,
                literal: true,
            });
            continue;
        }
        // A char has exactly one scalar or one escape. A lifetime has no closing quote.
        let char_start = if bytes[at] == b'b' { at + 1 } else { at };
        if bytes.get(char_start) == Some(&b'\'') {
            let content = char_start + 1;
            let end = if bytes.get(content) == Some(&b'\\') {
                bytes
                    .get(content + 1..bytes.len().min(content + 16))
                    .and_then(|tail| tail.iter().position(|&b| b == b'\''))
                    .map(|offset| content + 1 + offset)
            } else {
                source
                    .get(content..)
                    .and_then(|tail| tail.chars().next())
                    .map(|ch| content + ch.len_utf8())
                    .filter(|&end| bytes.get(end) == Some(&b'\''))
            };
            if let Some(end) = end {
                at = end + 1;
                result.push(Token {
                    text: &source[start..at],
                    line: first_line,
                    literal: true,
                });
                continue;
            }
        }
        if word(bytes[at]) {
            at += 1;
            while at < bytes.len() && word(bytes[at]) {
                at += 1;
            }
        } else if matches!(bytes.get(at..at + 2), Some(b"::" | b"=>" | b"&&" | b"||" | b"->")) {
            at += 2;
        } else {
            at += 1;
        }
        result.push(Token {
            text: &source[start..at],
            line: first_line,
            literal: false,
        });
    }
    (result, complete)
}

fn text<'a>(tokens: &[Token<'a>], at: usize) -> &'a str {
    tokens.get(at).filter(|token| !token.literal).map_or("", |token| token.text)
}

fn identifier(token: &str) -> bool {
    // A repeated enormous name must not multiply into enormous qualified names.
    token.len() <= 256 && lexical_identifier(token)
}

fn lexical_identifier(token: &str) -> bool {
    // Recognizing an opaque macro never stores or expands its name.
    token.as_bytes().first().is_some_and(|&byte| word(byte) && !byte.is_ascii_digit())
}

/// Expand groups only within a statement-local and file-wide byte budget.
/// Check each full path's size before joining: shared prefixes must not amplify
/// a short grouped statement into megabytes of cached facts.
fn uses(tokens: &[Token<'_>], start: usize, remaining: usize, overhead: usize) -> (usize, Vec<String>) {
    let mut end = start;
    let mut statement_bytes = 0usize;
    while end < tokens.len() && text(tokens, end) != ";" {
        statement_bytes = statement_bytes.saturating_add(tokens[end].text.len());
        end += 1;
    }
    let mut budget = remaining.min(statement_bytes.saturating_mul(4));
    let mut at = start;
    let mut path = Vec::new();
    let mut groups = Vec::new();
    let mut found = Vec::new();
    let mut aliased = false;
    let mut leaf = false;
    while at < tokens.len() {
        let token = text(tokens, at);
        if token == ";" {
            break;
        }
        match token {
            "{" => {
                groups.push(path.len());
                aliased = false;
                leaf = false;
            }
            "," | "}" => {
                if leaf && !path.is_empty() {
                    let bytes = path
                        .iter()
                        .map(|part: &&str| part.len())
                        .sum::<usize>()
                        .saturating_add(path.len().saturating_sub(1).saturating_mul(2))
                        .saturating_add(overhead);
                    if bytes > budget {
                        return (end, Vec::new());
                    }
                    budget -= bytes;
                    found.push(path.join("::"));
                }
                let base = groups.last().copied().unwrap_or(0);
                path.truncate(base);
                aliased = false;
                leaf = false;
                if token == "}" {
                    groups.pop();
                    // The group's leaves have already been emitted.
                    path.truncate(groups.last().copied().unwrap_or(0));
                }
            }
            "as" => aliased = true,
            "::" => {}
            "*" if !aliased => {
                path.push("*");
                leaf = true;
            }
            name if !aliased && identifier(name) => {
                path.push(name);
                leaf = true;
            }
            name if aliased && identifier(name) => {}
            _ => {
                while at < tokens.len() && text(tokens, at) != ";" {
                    at += 1;
                }
                return (at, Vec::new());
            }
        }
        if path.len() > 128 || groups.len() > 128 {
            // Consume the statement once, never retry each following `use` token.
            while at < tokens.len() && text(tokens, at) != ";" {
                at += 1;
            }
            return (at, Vec::new());
        }
        at += 1;
    }
    if leaf && !path.is_empty() {
        let bytes = path
            .iter()
            .map(|part| part.len())
            .sum::<usize>()
            .saturating_add(path.len().saturating_sub(1).saturating_mul(2))
            .saturating_add(overhead);
        if bytes > budget {
            return (end, Vec::new());
        }
        found.push(path.join("::"));
    }
    (at, found)
}

struct Facts {
    found: Vec<String>,
    seen: HashSet<String>,
    remaining: usize,
}

impl Facts {
    fn add(&mut self, parts: &[&str]) {
        let bytes = parts.iter().fold(0usize, |bytes, part| bytes.saturating_add(part.len()));
        if bytes > self.remaining {
            // Keep earlier complete facts, but never allocate an oversized next fact.
            self.remaining = 0;
            return;
        }
        let fact = parts.concat();
        if self.seen.insert(fact.clone()) {
            self.remaining -= bytes;
            self.found.push(fact);
        }
    }
}

/// Unexpanded macro input is syntax data, not live module declarations.
/// A malformed token tree consumes the rest rather than exposing its interior.
fn token_tree_end(tokens: &[Token<'_>], start: usize) -> usize {
    let mut stack = Vec::new();
    for at in start..tokens.len() {
        match text(tokens, at) {
            "(" | "[" | "{" => stack.push(text(tokens, at)),
            ")" | "]" | "}" => {
                let open = stack.pop();
                if !matches!((open, text(tokens, at)), (Some("("), ")") | (Some("["), "]") | (Some("{"), "}")) {
                    return tokens.len();
                }
                if stack.is_empty() {
                    return at + 1;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

fn literal_path<'a>(token: &Token<'a>) -> Option<&'a str> {
    token
        .literal
        .then_some(token.text)?
        .strip_prefix('"')?
        .strip_suffix('"')
        .filter(|path| !path.contains('\\') && !path.contains('|') && !path.starts_with('/'))
}

fn facts(source: &str) -> Vec<String> {
    let (tokens, _) = lex(source);
    let mut facts = Facts {
        found: Vec::new(),
        seen: HashSet::new(),
        remaining: source.len().saturating_mul(4),
    };
    let mut at = 0;
    let mut depth = 0usize;
    let mut scopes: Vec<(usize, &str)> = Vec::new();
    let mut attribute: Option<&str> = None;
    while at < tokens.len() && facts.remaining > 0 {
        let token = text(&tokens, at);
        let context = || scopes.iter().map(|(_, name)| *name).collect::<Vec<_>>().join("::");
        let tree = if token == "macro_rules" && text(&tokens, at + 1) == "!" {
            // Raw macro names are still opaque even though raw import names
            // are deliberately unsupported by the module resolver.
            if text(&tokens, at + 2) == "r" && text(&tokens, at + 3) == "#" && lexical_identifier(text(&tokens, at + 4)) {
                Some(at + 5)
            } else if lexical_identifier(text(&tokens, at + 2)) {
                Some(at + 3)
            } else {
                Some(at + 2)
            }
        } else if lexical_identifier(token)
            && text(&tokens, at + 1) == "!"
            && (at.checked_sub(1).is_some_and(|before| text(&tokens, before) == "#")
                || !matches!(
                    token,
                    "return" | "break" | "yield" | "if" | "while" | "match" | "let" | "else" | "as" | "in" | "true" | "false"
                ))
        {
            Some(at + 2)
        } else {
            None
        };
        if let Some(tree) = tree.filter(|&tree| matches!(text(&tokens, tree), "(" | "[" | "{")) {
            at = token_tree_end(&tokens, tree);
            attribute = None;
            continue;
        }
        if token == "#" && text(&tokens, at + 1) == "[" && text(&tokens, at + 2) == "path" && text(&tokens, at + 3) == "=" && text(&tokens, at + 5) == "]" {
            // An unsupported explicit path must not silently fall back to `name.rs`.
            attribute = Some(tokens.get(at + 4).and_then(literal_path).unwrap_or("\0"));
            at += 6;
            continue;
        }
        if token == "#" && text(&tokens, at + 1) == "[" {
            // Attributes decorate the same item; an intervening cfg/allow attribute
            // must not erase its preceding path.
            at += 2;
            let mut brackets = 1usize;
            while at < tokens.len() && brackets > 0 {
                match text(&tokens, at) {
                    "[" => brackets += 1,
                    "]" => brackets -= 1,
                    _ => {}
                }
                at += 1;
            }
            continue;
        }
        if token == "mod" && identifier(text(&tokens, at + 1)) {
            let name = text(&tokens, at + 1);
            if text(&tokens, at + 2) == ";" && scopes.len() <= 128 {
                facts.add(&["m:", &context(), "|", name, "|", attribute.take().unwrap_or("")]);
            } else if text(&tokens, at + 2) == "{" {
                if scopes.len() <= 128 {
                    facts.add(&["i:", &context(), "|", name]);
                }
                // Scope nesting is bounded for path construction, not for bracket balancing.
                if scopes.len() < 129 {
                    scopes.push((depth + 1, name));
                }
            }
            attribute = None;
        } else if token == "use" {
            let context = context();
            let (end, paths) = uses(&tokens, at + 1, facts.remaining, context.len().saturating_add(3));
            if scopes.len() <= 128 {
                for path in paths {
                    facts.add(&["u:", &context, "|", &path]);
                }
            }
            at = end;
        } else if token == "extern" && text(&tokens, at + 1) == "crate" && identifier(text(&tokens, at + 2)) {
            facts.add(&["e:", text(&tokens, at + 2)]);
        }
        if token == "{" {
            depth += 1;
        }
        if token == "}" {
            if scopes.last().is_some_and(|(scope, _)| *scope == depth) {
                scopes.pop();
            }
            depth = depth.saturating_sub(1);
        }
        if !matches!(token, "pub" | "(" | ")" | "crate" | "mod") && !identifier(token) {
            attribute = None;
        }
        at += 1;
    }
    facts.found
}

/// Only `[package] name = "..."` is read; Cargo targets and dependency aliases are not inferred.
fn package_name(source: &str) -> Option<String> {
    let mut package = false;
    let mut name = None;
    for line in source.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            package = line == "[package]";
        } else if package {
            if let Some(("name", value)) = line.split_once('=').map(|(key, value)| (key.trim(), value.trim())) {
                let value = value.strip_prefix('"')?.split('"').next()?;
                if name.is_some() || value.is_empty() || !value.bytes().all(|b| word(b) || b == b'-') {
                    return None;
                }
                name = Some(value.replace('-', "_"));
            }
        }
    }
    name
}

struct Resolver {
    files: HashMap<String, usize>,
    packages: HashMap<String, Option<usize>>,
    roots: HashMap<String, Option<usize>>,
    crate_files: HashSet<usize>,
    modules: HashMap<(Context, String), Option<Context>>,
    parents: HashMap<Context, Option<Context>>,
    ownership: HashMap<Context, Option<usize>>,
}

/// An inline module belongs to a file but has its own parent and children.
type Context = (usize, String);

impl Resolver {
    fn module(&self, directory: &str, name: &str) -> Option<usize> {
        let base = join(directory, name);
        match (self.files.get(&format!("{base}.rs")), self.files.get(&format!("{base}/mod.rs"))) {
            (Some(&number), None) | (None, Some(&number)) => Some(number),
            _ => None,
        }
    }

    fn directory(path: &str) -> String {
        let file = path.rsplit('/').next().unwrap_or(path);
        if matches!(file, "lib.rs" | "main.rs" | "mod.rs") {
            folder(path).to_string()
        } else {
            path.strip_suffix(".rs").unwrap_or(path).to_string()
        }
    }

    fn crate_root(&self, path: &str) -> Option<usize> {
        let mut ancestor = folder(path);
        loop {
            if let Some(root) = self.roots.get(ancestor) {
                return *root;
            }
            if ancestor.is_empty() {
                return None;
            }
            ancestor = folder(ancestor);
        }
    }

    fn base_directory(&self, path: &str, number: usize) -> String {
        if self.crate_files.contains(&number) {
            folder(path).to_string()
        } else {
            Self::directory(path)
        }
    }

    /// Follow declaration parents, not physical folders. Memoization and an
    /// explicit stack keep long chains and cyclic #[path] declarations bounded.
    fn owner(&mut self, world: &World, context: &Context) -> Option<usize> {
        let mut current = context.clone();
        let mut visited = HashSet::new();
        let mut chain = Vec::new();
        let root = loop {
            if let Some(root) = self.ownership.get(&current) {
                break *root;
            }
            if current.1.is_empty() && self.crate_files.contains(&current.0) {
                break Some(current.0);
            }
            if !visited.insert(current.clone()) {
                break None;
            }
            chain.push(current.clone());
            match self.parents.get(&current) {
                Some(Some(parent)) => current = parent.clone(),
                Some(None) => break None,
                None => break world.files.get(current.0).and_then(|file| self.crate_root(file.path)),
            }
        };
        for context in chain {
            self.ownership.insert(context, root);
        }
        root
    }
}

fn link(world: &World, mine: &[usize]) -> Vec<(usize, usize)> {
    let mut resolver = Resolver {
        files: HashMap::new(),
        packages: HashMap::new(),
        roots: HashMap::new(),
        crate_files: HashSet::new(),
        modules: HashMap::new(),
        parents: HashMap::new(),
        ownership: HashMap::new(),
    };
    for &number in mine {
        if let Some(file) = world.files.get(number) {
            resolver.files.insert(file.path.to_string(), number);
        }
    }
    for path in world.listed {
        if path.rsplit('/').next() != Some("Cargo.toml") {
            continue;
        }
        let home = folder(path);
        let library = resolver.files.get(&join(home, "src/lib.rs")).copied();
        let binary = resolver.files.get(&join(home, "src/main.rs")).copied();
        resolver.crate_files.extend(library);
        resolver.crate_files.extend(binary);
        let preferred = library.or(binary);
        // A disconnected file in a mixed library/binary package has no known owner.
        resolver
            .roots
            .insert(home.to_string(), if library.is_some() && binary.is_some() { None } else { preferred });
        if let Some(name) = world.text(path).and_then(|source| package_name(&source)) {
            if matches!(name.as_str(), "std" | "core" | "alloc") {
                continue;
            }
            resolver.packages.entry(name).and_modify(|entry| *entry = None).or_insert(preferred);
        }
    }
    for &number in mine {
        if let Some(file) = world.files.get(number) {
            if file
                .path
                .split('/')
                .rev()
                .nth(1)
                .is_some_and(|name| matches!(name, "tests" | "examples" | "benches"))
            {
                resolver.crate_files.insert(number);
            }
        }
    }
    let mut edges = Vec::new();
    // Declarations override conventional paths, including #[path] and inline modules.
    // A duplicate name with different targets is ambiguous rather than first-wins.
    for &number in mine {
        let Some(file) = world.files.get(number) else { continue };
        let base_dir = resolver.base_directory(file.path, number);
        for fact in file.facts {
            let (inline, rest) = if let Some(rest) = fact.strip_prefix("m:") {
                (false, rest)
            } else if let Some(rest) = fact.strip_prefix("i:") {
                (true, rest)
            } else {
                continue;
            };
            let mut fields = rest.split('|');
            let (Some(scope), Some(name)) = (fields.next(), fields.next()) else {
                continue;
            };
            let explicit = fields.next().unwrap_or("");
            let directory = normal(&join(&base_dir, &scope.replace("::", "/")));
            let target = if inline {
                Some(number)
            } else if explicit.is_empty() {
                resolver.module(&directory, name)
            } else {
                let anchor = if scope.is_empty() { folder(file.path) } else { &directory };
                resolver.files.get(&normal(&join(anchor, explicit))).copied()
            };
            let parent = (number, scope.to_string());
            let module = target.map(|target| {
                (
                    target,
                    if inline {
                        if scope.is_empty() {
                            name.to_string()
                        } else {
                            format!("{scope}::{name}")
                        }
                    } else {
                        String::new()
                    },
                )
            });
            if !inline {
                if let Some(target) = target {
                    edges.push((number, target));
                }
            }
            if let Some(module) = &module {
                resolver
                    .parents
                    .entry(module.clone())
                    .and_modify(|old| {
                        if old.as_ref() != Some(&parent) {
                            *old = None;
                        }
                    })
                    .or_insert_with(|| Some(parent.clone()));
            }
            resolver
                .modules
                .entry((parent, name.to_string()))
                .and_modify(|old| {
                    if old != &module {
                        *old = None;
                    }
                })
                .or_insert(module);
        }
    }
    for &number in mine {
        let Some(file) = world.files.get(number) else { continue };
        for fact in file.facts {
            if let Some(name) = fact.strip_prefix("e:") {
                if let Some(Some(target)) = resolver.packages.get(name) {
                    edges.push((number, *target));
                }
            } else if let Some(rest) = fact.strip_prefix("u:") {
                let Some((scope, path)) = rest.split_once('|') else { continue };
                let mut segments = path.split("::").peekable();
                let first = segments.next().unwrap_or("");
                let current = (number, scope.to_string());
                let start = match first {
                    "crate" => resolver.owner(world, &current).map(|root| (root, String::new())),
                    "self" | "super" => {
                        let mut context = if first == "super" {
                            resolver.parents.get(&current).cloned().flatten()
                        } else {
                            Some(current)
                        };
                        while segments.peek() == Some(&"super") && context.is_some() {
                            segments.next();
                            context = context.and_then(|context| resolver.parents.get(&context).cloned().flatten());
                        }
                        context
                    }
                    name => resolver.packages.get(name).copied().flatten().map(|target| (target, String::new())),
                };
                let Some(mut context) = start else { continue };
                let mut ambiguous = false;
                for segment in segments {
                    if matches!(segment, "*" | "self") {
                        break;
                    }
                    if let Some(module) = resolver.modules.get(&(context.clone(), segment.to_string())) {
                        if let Some(module) = module {
                            context = module.clone();
                        } else {
                            ambiguous = true;
                            break;
                        }
                    } else {
                        // The rest can name an item, but a physical file alone
                        // never declares a Rust module.
                        break;
                    }
                }
                if !ambiguous {
                    edges.push((number, context.0));
                }
            }
        }
    }
    edges
}

const ITERATORS: &[&str] = &[
    "map",
    "for_each",
    "filter",
    "filter_map",
    "flat_map",
    "fold",
    "any",
    "all",
    "find",
    "position",
    "find_map",
    "sort_by",
    "sort_by_key",
    "retain",
    "take_while",
    "skip_while",
    "inspect",
    "try_for_each",
    "try_fold",
];

/// Matching brackets are computed once and reused for every structural lookup.
fn pairs(tokens: &[Token<'_>]) -> Option<Vec<usize>> {
    let mut stack = Vec::new();
    let mut pairs = vec![usize::MAX; tokens.len()];
    for at in 0..tokens.len() {
        match text(tokens, at) {
            "(" | "[" | "{" => stack.push(at),
            ")" | "]" | "}" => {
                let open = stack.pop()?;
                if !matches!((text(tokens, open), text(tokens, at)), ("(", ")") | ("[", "]") | ("{", "}")) {
                    return None;
                }
                pairs[open] = at;
                pairs[at] = open;
            }
            _ => {}
        }
    }
    stack.is_empty().then_some(pairs)
}

/// Find the next body without entering parentheses or attributes. A semicolon
/// stops declarations, and a fixed header bound keeps hostile repetitions linear.
fn body(tokens: &[Token<'_>], pairs: &[usize], start: usize) -> Option<usize> {
    let mut at = start;
    let limit = tokens.len().min(start.saturating_add(512));
    while at < limit {
        match text(tokens, at) {
            "{" => return Some(at),
            ";" | "}" => return None,
            "(" | "[" => at = *pairs.get(at)?,
            _ => {}
        }
        at += 1;
    }
    None
}

/// Loop headers may contain block expressions and destructuring patterns.
/// Their matched blocks are skipped before locating the actual loop body.
fn loop_body(tokens: &[Token<'_>], pairs: &[usize], start: usize) -> Option<usize> {
    let mut at = start;
    let limit = tokens.len().min(start.saturating_add(512));
    while at < limit {
        match text(tokens, at) {
            "{" => {
                let end = *pairs.get(at)?;
                let before = at.checked_sub(1).map_or("", |index| text(tokens, index));
                let after = text(tokens, end + 1);
                if matches!(before, "in" | "while" | "=" | "unsafe" | "async" | "const" | "else") || matches!(after, "{" | "else" | "in" | "=" | "." | "?") {
                    at = end;
                } else {
                    return Some(at);
                }
            }
            "(" | "[" => at = *pairs.get(at)?,
            ";" | "}" => return None,
            _ => {}
        }
        at += 1;
    }
    None
}

fn passes_closure(tokens: &[Token<'_>], start: usize) -> bool {
    let mut at = start;
    let limit = tokens.len().min(start.saturating_add(512));
    while at < limit && text(tokens, at) == "(" {
        at += 1;
    }
    if text(tokens, at) == "async" {
        at += 1;
    }
    if text(tokens, at) == "move" {
        at += 1;
    }
    matches!(text(tokens, at), "|" | "||")
}

fn measure(source: &str) -> Option<Vec<(String, Shape)>> {
    let (tokens, complete) = lex(source);
    if !complete {
        return None;
    }
    let pairs = pairs(&tokens)?;
    let mut names: HashMap<usize, String> = HashMap::new();
    let mut contexts: Vec<(usize, String)> = Vec::new();
    let mut functions: Vec<(usize, String)> = Vec::new();
    let mut loops: Vec<(usize, bool)> = Vec::new();
    let mut starts: HashMap<usize, Vec<(usize, bool)>> = HashMap::new();
    let mut recorder = Recorder::new();
    for at in 0..tokens.len() {
        while contexts.last().is_some_and(|(end, _)| *end < at) {
            contexts.pop();
        }
        while functions.last().is_some_and(|(end, _)| *end < at) {
            functions.pop();
        }
        while loops.last().is_some_and(|(end, _)| *end < at) {
            loops.pop();
        }
        let token = text(&tokens, at);
        let before = at.checked_sub(1).map_or("", |previous| text(&tokens, previous));
        let after = text(&tokens, at + 1);
        if let Some(name) = names.remove(&at) {
            contexts.push((pairs[at], name));
        }
        if let Some(new) = starts.remove(&at) {
            loops.extend(new);
        }
        if matches!(token, "impl" | "trait" | "mod") && functions.is_empty() {
            if let Some(open) = body(&tokens, &pairs, at + 1) {
                let mut name = None;
                let mut generic_depth = 0usize;
                for index in at + 1..open {
                    match text(&tokens, index) {
                        "<" => generic_depth += 1,
                        ">" => generic_depth = generic_depth.saturating_sub(1),
                        "for" if generic_depth == 0 => name = None,
                        "where" if generic_depth == 0 => break,
                        value
                            if generic_depth == 0
                                && identifier(value)
                                && (name.is_none() || index.checked_sub(1).is_some_and(|before| text(&tokens, before) == "::"))
                                && !matches!(value, "dyn" | "unsafe")
                                && index.checked_sub(1).is_none_or(|before| text(&tokens, before) != "'") =>
                        {
                            name = Some(value)
                        }
                        _ => {}
                    }
                }
                if let Some(name) = name {
                    names.insert(open, name.to_string());
                }
            }
        }
        if token == "fn" && functions.is_empty() && identifier(after) && contexts.len() <= 128 {
            if let Some(open) = body(&tokens, &pairs, at + 2) {
                let prefix = contexts.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join("::");
                if prefix.len() > 1024 {
                    continue;
                }
                let name = if prefix.is_empty() { after.to_string() } else { format!("{prefix}::{after}") };
                functions.push((pairs[open], name));
            }
        }
        let function = functions.last().map_or("", |(_, name)| name.as_str());
        let depth = loops.len();
        let sequential = loops.last().is_some_and(|(_, sequential)| *sequential);
        let event = if token == "await" && before == "." {
            Event::Await
        } else if token == "contains" && before == "." && after == "(" && depth > 0 {
            Event::Scan
        } else if matches!(token, "if" | "while" | "match" | "&&")
            || (token == "for" && after != "<")
            || (token == "||" && !matches!(before, "(" | "," | "=" | "move" | "async"))
        {
            Event::Branch
        } else {
            Event::None
        };
        recorder.record(function, tokens[at].line, depth, event, sequential);
        if matches!(token, "for" | "while" | "loop") && after != "<" {
            if let Some(open) = loop_body(&tokens, &pairs, at + 1) {
                starts.entry(open + 1).or_default().push((pairs[open], true));
            }
        }
        if token == "(" && at >= 2 && text(&tokens, at - 2) == "." && ITERATORS.contains(&before) && passes_closure(&tokens, at + 1) {
            starts.entry(at + 1).or_default().push((pairs[at], false));
        }
    }
    Some(recorder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::{compare_with, Limits};

    #[test]
    fn import_forms_and_nested_groups_are_ordered_and_deduplicated() {
        assert_eq!(
            Rust.facts(
                br#"
            mod alpha;
            #[path = "elsewhere.rs"] pub mod beta;
            pub use crate::a::{b as Bee, c::{d, e}, self, *};
            use super::x; use self::y; use remote::Thing;
            extern crate remote as renamed;
            use super::x;
            mod inner { use self::child; mod child; }
        "#
            ),
            [
                "m:|alpha|",
                "m:|beta|elsewhere.rs",
                "u:|crate::a::b",
                "u:|crate::a::c::d",
                "u:|crate::a::c::e",
                "u:|crate::a::self",
                "u:|crate::a::*",
                "u:|super::x",
                "u:|self::y",
                "u:|remote::Thing",
                "e:remote",
                "i:|inner",
                "u:inner|self::child",
                "m:inner|child|",
            ]
        );
    }

    #[test]
    fn strings_comments_chars_and_similar_words_are_not_imports() {
        assert!(Rust
            .facts(
                br####"
            // mod nope; use crate::wrong;
            /* use bad; /* mod hidden; */ extern crate wrong; */
            const S: &str = "use fake; mod missing;";
            const R: &str = br###"mod raw; use nope; ' } ]"###;
            const C: char = '}'; const B: u8 = b'[';
            fn reuse<'a>(s: &'a str) { let unused = "extern crate oops;"; }
        "####
            )
            .is_empty());
    }

    fn one(source: &str, name: &str) -> Shape {
        measure(source)
            .expect("balanced")
            .into_iter()
            .find(|(other, _)| other == name)
            .expect("function")
            .1
    }

    #[test]
    fn structural_functions_methods_nested_functions_and_loop_events() {
        let source = r#"
trait Store { fn defaulted(&self) { loop { break; } } }
impl<T> Other<T> for Depot<T> {
  async fn fetch(&self) {
    for item in items {
      while let Some(x) = next() {
        if xs.contains(&x) && ready || waiting { send(x).await; }
      }
    }
    fn local() { loop { break; } }
  }
}
mod tests { fn check() {} }
fn stable() {}
"#;
        let shape = one(source, "Depot::fetch");
        assert_eq!((shape.depth, shape.awaits, shape.seq_await, shape.branches), (3, 1, 1, 5));
        assert_eq!(one(source, "Store::defaulted").depth, 1);
        assert!(measure(source).unwrap().iter().any(|(name, _)| name == "tests::check"));
        assert!(!measure(source).unwrap().iter().any(|(name, _)| name == "local"));
        assert!(compare_with(measure, Some(source), source, Limits::default()).unwrap().is_empty());
    }

    #[test]
    fn iterator_closures_have_nonsequential_awaits_and_do_not_double_count_position() {
        let source = "async fn work() { for a in xs { xs.map(move |x| { x.await; xs.filter(|y| y.await) }); } xs.position(|x| x.await); }";
        let shape = one(source, "work");
        assert_eq!((shape.depth, shape.awaits, shape.seq_await), (3, 3, 0));
        assert_eq!(one("fn work() { xs.map(|x| x); xs.map(named); xs.contains(x); }", "work").depth, 1);
        for adaptor in ITERATORS {
            assert_eq!(one(&format!("fn work() {{ xs.{adaptor}(|x| x.await); }}"), "work").depth, 1, "{adaptor}");
        }
    }

    #[test]
    fn tricky_literals_balance_and_bad_brackets_are_unread() {
        let source = r####"
fn tricky<'a>(x: &'a str) {
  /* nested /* } use fake; */ ] */
  let s = r###"} ] ) for while fn bogus() {"###;
  let b = b"\"}"; let c = '\''; let u = 'é'; let e = '\u{1234}';
  for x in xs { println!("{ } []"); }
}
"####;
        assert_eq!(one(source, "tricky").depth, 1);
        for source in ["fn bad() {", "fn bad() { (] }", "}", "fn bad() { \"oops", "/* /* */"] {
            assert!(measure(source).is_none(), "{source}");
        }
    }

    #[test]
    fn package_names_are_only_taken_from_package_sections() {
        assert_eq!(
            package_name("[dependencies]\nname = \"wrong\"\n[package]\nname = \"my-crate\"\n"),
            Some("my_crate".into())
        );
        assert_eq!(package_name("[workspace]\nname = \"wrong\"\n"), None);
        assert_eq!(package_name("[package]\nname=\"a\"\nname=\"b\""), None);
    }

    #[test]
    fn hostile_input_has_bounded_time_without_recursion() {
        use std::time::Instant;
        let nested = format!("fn deep() {{ {} {} }}", "loop {".repeat(140_000), "}".repeat(140_000));
        let cases = [
            ("brackets", "{".repeat(1_000_000)),
            ("unterminated", format!("\"{}", "x".repeat(999_999))),
            ("comments", "/*".repeat(500_000)),
            ("imports", "use ".repeat(250_000)),
            ("nested-loops", nested),
        ];
        let limit = if cfg!(debug_assertions) { 20 } else { 2 };
        for (name, source) in cases {
            let start = Instant::now();
            let _ = measure(&source);
            let elapsed = start.elapsed();
            eprintln!("{name}: measure {} bytes {elapsed:?}", source.len());
            assert!(elapsed.as_secs() < limit);
            let source = source.repeat(8_000_000usize.div_ceil(source.len()));
            let start = Instant::now();
            let _ = facts(&source);
            let elapsed = start.elapsed();
            eprintln!("{name}: facts {} bytes {elapsed:?}", source.len());
            assert!(elapsed.as_secs() < limit);
        }
    }

    #[test]
    fn arbitrary_bytes_and_unicode_never_panic() {
        let mut seed = 7u64;
        for _ in 0..200 {
            let bytes: Vec<u8> = (0..512)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    (seed >> 32) as u8
                })
                .collect();
            let _ = Rust.facts(&bytes);
            let _ = measure(&String::from_utf8_lossy(&bytes));
        }
    }

    #[test]
    fn oversized_names_and_excessive_module_context_are_ignored() {
        assert!(Rust.facts(format!("use {}::thing;", "a".repeat(10_000)).as_bytes()).is_empty());
        let source = format!("{} fn ignored() {{}} {}", "mod a {".repeat(5000), "}".repeat(5000));
        assert!(measure(&source).unwrap().is_empty());
        assert_eq!(Rust.facts(br#"#[path = "a\\b.rs"] mod no_fallback;"#), ["m:|no_fallback|\0"]);
    }

    #[test]
    fn loop_header_blocks_grouped_closures_and_type_bounds_keep_their_scope() {
        let source = "async fn f() { for x in { xs } { work().await; } while { ready() } { work().await; } }";
        let shape = one(source, "f");
        assert_eq!((shape.depth, shape.awaits, shape.seq_await), (1, 2, 2));
        let source = "async fn f() { xs.map((|x: for<'a> fn(&'a str)| { work().await; x })); }";
        let shape = one(source, "f");
        assert_eq!((shape.depth, shape.awaits, shape.seq_await, shape.branches), (1, 1, 0, 0));
        let shape = one("async fn f() { xs.map(async move |x| { x.await }); }", "f");
        assert_eq!((shape.depth, shape.awaits, shape.seq_await), (1, 1, 0));
    }

    #[test]
    fn qualified_implementation_types_keep_distinct_method_names() {
        let shapes = measure("impl crate::Thing { fn f() {} } impl other::Another { fn f() {} }").unwrap();
        assert_eq!(shapes.into_iter().map(|(name, _)| name).collect::<Vec<_>>(), ["Thing::f", "Another::f"]);
        assert_eq!(Rust.facts(br#"#[path="actual.rs"] #[allow(dead_code)] mod alias;"#), ["m:|alias|actual.rs"]);
    }

    #[test]
    fn grouped_use_expansion_stays_proportional_to_source_bytes() {
        let prefix = format!("{}::", "a".repeat(200)).repeat(100);
        let leaves = (0..4000).map(|number| format!("x{number}")).collect::<Vec<_>>().join(",");
        let statement = format!("use {prefix}{{{leaves}}};\n");
        assert!(statement.len() < 44_000);
        let source = format!("{statement}use crate::real::Item;\n");
        let facts = Rust.facts(source.as_bytes());
        eprintln!(
            "grouped use: {} input bytes, {} fact bytes",
            source.len(),
            facts.iter().map(String::len).sum::<usize>()
        );
        assert!(facts.iter().map(String::len).sum::<usize>() <= source.len() * 4);
        assert_eq!(facts, ["u:|crate::real::Item"], "an over-budget group is omitted as a whole");
        let source = statement.repeat(20);
        assert!(Rust.facts(source.as_bytes()).iter().map(String::len).sum::<usize>() <= source.len() * 4);

        let source = format!("{} {} {}", "mod a {".repeat(128), "mod child;".repeat(1000), "}".repeat(128));
        assert!(Rust.facts(source.as_bytes()).iter().map(String::len).sum::<usize>() <= source.len() * 4);
    }

    #[test]
    fn macro_definitions_and_invocations_do_not_declare_live_dependencies() {
        let source = br#"
            use crate::live;
            macro_rules! unused { () => { mod phantom; use crate::hidden; }; }
            macro_rules! r#use { () => { mod phantom; use crate::hidden; }; }
            r#use! { mod phantom; use crate::hidden; }
            caller! { mod phantom; use crate::hidden; nested!([{}]); }
            caller!(mod phantom; use crate::hidden; [{}]);
            path::caller![mod phantom; use crate::hidden; ({})];
            mod inner { caller! { mod phantom; } use super::live; }
            mod real;
        "#;
        assert_eq!(Rust.facts(source), ["u:|crate::live", "i:|inner", "u:inner|super::live", "m:|real|"]);
        assert_eq!(Rust.facts(b"use crate::live; caller! { mod hidden; ] use crate::wrong;"), ["u:|crate::live"]);
        let name = "m".repeat(257);
        let source = format!("macro_rules! {name} {{ () => {{ mod phantom; use crate::hidden; }}; }} {name}! {{ mod phantom; use crate::hidden; }}");
        assert!(Rust.facts(source.as_bytes()).is_empty());
    }
}
