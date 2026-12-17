//! Python imports and indentation-based function shapes, without loading code.
//! Strings, including whole f-strings, are opaque. Resolution uses repository
//! paths only; dynamic imports and runtime changes to the search path are unknown.

use std::collections::{HashMap, HashSet};

use crate::lang::{folder, join, Language, World};
use crate::shape::{Event, Recorder, Shape};

pub struct Python;

impl Language for Python {
    fn name(&self) -> &'static str { "python" }

    /// Continued CRLF strings are now fully opaque to cached import facts.
    fn version(&self) -> u32 { 2 }

    fn suffixes(&self) -> &'static [&'static str] { &[".py"] }

    fn facts(&self, data: &[u8]) -> Vec<String> {
        let source = String::from_utf8_lossy(data);
        let (text, _) = clean(&source);
        let (words, lines) = tokens(&text);
        let statements = statements(&text, &words, &lines);
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        for (start, end) in statements {
            let statement = &words[start..end];
            // An inline suite can contain an import, as can a semicolon suite.
            let start = if matches!(statement.first(), Some(&"import" | &"from")) {
                0
            } else if let Some(colon) = statement.iter().position(|word| *word == ":") {
                colon + 1
            } else {
                continue;
            };
            import_facts(statement.get(start..).unwrap_or(&[]), &mut found, &mut seen);
        }
        found
    }

    fn link(&self, world: &World, mine: &[usize]) -> Vec<(usize, usize)> {
        let paths: HashMap<&str, usize> = mine.iter().filter_map(|&number| world.files.get(number).map(|file| (file.path, number))).collect();
        let mut edges = Vec::new();
        for &number in mine {
            let Some(file) = world.files.get(number) else { continue };
            for fact in file.facts {
                if let Some(module) = fact.strip_prefix("i:") {
                    if let Some(target) = resolve(&paths, file.path, module) {
                        edges.push((number, target));
                    }
                } else if let Some((base, members)) = fact.strip_prefix("f:").and_then(|fact| fact.split_once(':')) {
                    let target = match resolution(&paths, file.path, base) {
                        Resolution::Found(target) => Some(target),
                        Resolution::Missing => None,
                        Resolution::Ambiguous => continue,
                    };
                    if let Some(target) = target { edges.push((number, target)); }
                    let package = target.and_then(|target| world.files.get(target)).and_then(|file| {
                        file.path.strip_suffix("/__init__.py").or_else(|| file.path.strip_suffix(".py"))
                    });
                    // A single statement cannot fan out without bound.
                    for member in members.split(',').filter(|member| member.len() <= 4096 && identifier(member)).take(256) {
                        let target = if let Some(package) = package {
                            candidate(&paths, &join(package, member))
                        } else {
                            let separator = if base.ends_with('.') { "" } else { "." };
                            resolve(&paths, file.path, &format!("{base}{separator}{member}"))
                        };
                        if let Some(target) = target { edges.push((number, target)); }
                    }
                }
            }
        }
        edges
    }

    fn measure(&self, source: &str) -> Option<Vec<(String, Shape)>> { measure(source) }

    fn tests(&self) -> &'static [&'static str] {
        &["**/test_*.py", "**/*_test.py", "**/tests/**/*.py", "**/conftest.py"]
    }
}

/// Blank strings and comments in one pass, retaining byte positions and lines.
/// A marker keeps a string-only suite from disappearing from the function.
fn clean(source: &str) -> (String, bool) {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut at = 0;
    let mut complete = true;
    while let Some(&byte) = bytes.get(at) {
        let start = at;
        if byte == b'#' {
            while bytes.get(at).is_some_and(|byte| *byte != b'\n') { at += 1; }
        } else if matches!(byte, b'\'' | b'"') {
            let (end, closed) = string_end(bytes, at);
            at = end;
            complete &= closed;
        } else {
            at += 1;
            continue;
        }
        for value in &mut out[start..at] {
            if *value != b'\n' && *value != b'\r' { *value = b' '; }
        }
        if byte != b'#' { out[start] = b'~'; }
    }
    // Every removed non-ASCII character was removed in full.
    (String::from_utf8(out).unwrap_or_default(), complete)
}

struct StringState {
    quote: u8,
    width: usize,
    formatted: bool,
    fields: Vec<Replacement>,
}

#[derive(Default)]
struct Replacement {
    format: bool,
    parens: usize,
    squares: usize,
    braces: usize,
}

fn string_state(bytes: &[u8], at: usize, quote: u8) -> StringState {
    let width = if bytes.get(at + 1) == Some(&quote) && bytes.get(at + 2) == Some(&quote) { 3 } else { 1 };
    // Prefixes have at most two characters. Inspecting only these keeps even
    // a long malformed word before each quote bounded.
    let mut start = at;
    for _ in 0..3 {
        if start > 0 && bytes[start - 1].is_ascii_alphabetic() { start -= 1; } else { break; }
    }
    let prefix = bytes.get(start..at).unwrap_or(&[]);
    let formatted = prefix.eq_ignore_ascii_case(b"f") || prefix.eq_ignore_ascii_case(b"fr") || prefix.eq_ignore_ascii_case(b"rf");
    StringState { quote, width, formatted, fields: Vec::new() }
}

fn escaped_end(bytes: &[u8], at: usize) -> usize {
    let width = if bytes.get(at + 1) == Some(&b'\r') && bytes.get(at + 2) == Some(&b'\n') { 3 } else { 2 };
    (at + width).min(bytes.len())
}

/// F-string replacement expressions can contain strings using the outer
/// quote (Python 3.12). An explicit stack hides those expressions as well,
/// without mistaking their quotes for the end of the outer string.
fn string_end(bytes: &[u8], start: usize) -> (usize, bool) {
    let Some(&quote) = bytes.get(start) else { return (start, false) };
    let first = string_state(bytes, start, quote);
    let mut at = start + first.width;
    let mut stack = vec![first];
    while let (Some(state), Some(&byte)) = (stack.last_mut(), bytes.get(at)) {
        if let Some(field) = state.fields.last_mut() {
            if field.format {
                // Quotes and '#' are ordinary format text, not strings or
                // comments. A nested replacement field returns to expression mode.
                if byte == b'{' { state.fields.push(Replacement::default()); }
                if byte == b'}' { state.fields.pop(); }
                at += 1;
            } else if byte == b'\\' {
                at = escaped_end(bytes, at);
            } else if matches!(byte, b'\'' | b'"') {
                let nested = string_state(bytes, at, byte);
                at += nested.width;
                stack.push(nested);
            } else if byte == b'#' {
                while bytes.get(at).is_some_and(|byte| *byte != b'\n') { at += 1; }
            } else {
                match byte {
                    b'(' => field.parens += 1,
                    b')' => field.parens = field.parens.saturating_sub(1),
                    b'[' => field.squares += 1,
                    b']' => field.squares = field.squares.saturating_sub(1),
                    b'{' => field.braces += 1,
                    b'}' if field.braces > 0 => field.braces -= 1,
                    b'}' => { state.fields.pop(); }
                    b':' if field.parens == 0 && field.squares == 0 && field.braces == 0 => field.format = true,
                    _ => {}
                }
                at += 1;
            }
        } else if byte == b'\\' {
            // Even raw f-strings use braces for replacement fields; a
            // preceding backslash cannot escape those braces.
            let next_is_brace = matches!(bytes.get(at + 1), Some(b'{' | b'}'));
            at = if state.formatted && next_is_brace { at + 1 } else { escaped_end(bytes, at) };
        } else if byte == state.quote && (state.width == 1 || (bytes.get(at + 1) == Some(&byte) && bytes.get(at + 2) == Some(&byte))) {
            at += state.width;
            stack.pop();
        } else if matches!(byte, b'\n' | b'\r') && state.width == 1 {
            return (at, false);
        } else if state.formatted && byte == b'{' {
            if bytes.get(at + 1) == Some(&b'{') {
                at += 2;
            } else {
                state.fields.push(Replacement::default());
                at += 1;
            }
        } else {
            at += 1;
        }
    }
    (at, stack.is_empty())
}

fn identifier(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|ch| ch == '_' || ch.is_alphabetic()) && chars.all(|ch| ch == '_' || ch.is_alphanumeric())
}

/// Python permits identifiers that start with non-ASCII letters. Keep those
/// whole rather than accidentally resolving their ASCII suffix as a module.
fn tokens(text: &str) -> (Vec<&str>, Vec<u32>) {
    let mut words = Vec::new();
    let mut lines = Vec::new();
    let mut line = 1u32;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch == '\n' {
            line += 1;
        } else if ch.is_alphabetic() || ch == '_' || (!ch.is_ascii() && !ch.is_whitespace()) {
            let mut end = at + ch.len_utf8();
            while let Some(&(position, next)) = chars.peek() {
                if !next.is_alphanumeric() && next != '_' && (next.is_ascii() || next.is_whitespace()) { break; }
                end = position + next.len_utf8();
                chars.next();
            }
            words.push(&text[at..end]);
            lines.push(line);
        } else if !ch.is_whitespace() && !ch.is_alphanumeric() {
            words.push(&text[at..at + ch.len_utf8()]);
            lines.push(line);
        }
    }
    (words, lines)
}

/// Read a dotted import name. Leading dots are retained for the linker.
fn module(words: &[&str], at: &mut usize) -> String {
    let mut name = String::new();
    while words.get(*at) == Some(&".") {
        name.push('.');
        *at += 1;
    }
    if let Some(word) = words.get(*at).filter(|word| identifier(word) && **word != "import") {
        name.push_str(word);
        *at += 1;
        while words.get(*at) == Some(&".") && words.get(*at + 1).is_some_and(|word| identifier(word)) {
            name.push('.');
            name.push_str(words[*at + 1]);
            *at += 2;
        }
    }
    if name.len() <= 4096 { name } else { String::new() }
}

fn add_fact(name: String, found: &mut Vec<String>, seen: &mut HashSet<String>) {
    if !name.is_empty() {
        let fact = format!("i:{name}");
        if seen.insert(fact.clone()) { found.push(fact); }
    }
}

fn import_facts(words: &[&str], found: &mut Vec<String>, seen: &mut HashSet<String>) {
    let mut at = 1;
    match words.first() {
        Some(&"import") => {
            loop {
                let name = module(words, &mut at);
                if name.is_empty() { break; }
                add_fact(name, found, seen);
                if words.get(at) == Some(&"as") { at += 2; }
                if words.get(at) != Some(&",") { break; }
                at += 1;
            }
        }
        Some(&"from") => {
            let base = module(words, &mut at);
            if base.is_empty() || words.get(at) != Some(&"import") { return; }
            // Store the base once, not once per member: a long base followed
            // by many members must not expand quadratically in the cache.
            let mut fact = format!("f:{base}:");
            at += 1;
            if words.get(at) == Some(&"(") { at += 1; }
            while let Some(word) = words.get(at).filter(|word| identifier(word)) {
                fact.push_str(word);
                fact.push(',');
                at += 1;
                if words.get(at) == Some(&"as") { at += 2; }
                if words.get(at) != Some(&",") { break; }
                at += 1;
            }
            if seen.insert(fact.clone()) { found.push(fact); }
        }
        _ => {}
    }
}

fn candidate(paths: &HashMap<&str, usize>, base: &str) -> Option<usize> {
    paths.get(join(base, "__init__.py").as_str()).copied().or_else(|| paths.get(format!("{base}.py").as_str()).copied())
}

enum Resolution {
    Found(usize),
    Missing,
    Ambiguous,
}

fn resolve(paths: &HashMap<&str, usize>, source: &str, module: &str) -> Option<usize> {
    match resolution(paths, source, module) {
        Resolution::Found(number) => Some(number),
        Resolution::Missing | Resolution::Ambiguous => None,
    }
}

/// Absolute imports search common source roots, not package siblings. A script
/// folder is another possible root; conflicting readings stay unresolved.
/// Only this language's indexed files can be returned.
fn resolution(paths: &HashMap<&str, usize>, source: &str, module: &str) -> Resolution {
    let dots = module.bytes().take_while(|byte| *byte == b'.').count();
    let Some(rest) = module.get(dots..) else { return Resolution::Missing };
    if rest.split('.').any(|part| !part.is_empty() && !identifier(part)) { return Resolution::Missing; }
    let relative = rest.replace('.', "/");
    let file = |root: &str| {
        let base = if relative.is_empty() { root.to_string() } else { join(root, &relative) };
        if relative.is_empty() {
            paths.get(join(&base, "__init__.py").as_str()).copied()
        } else {
            candidate(paths, &base)
        }
    };
    let mut root = folder(source);
    if dots > 0 {
        // Relative imports require a package folder, never a root-level module.
        if root.is_empty() { return Resolution::Missing; }
        for _ in 1..dots {
            if root.is_empty() { return Resolution::Missing; }
            root = folder(root);
        }
        return file(root).map_or(Resolution::Missing, Resolution::Found);
    }
    let mut found = None;
    let package = paths.contains_key(join(root, "__init__.py").as_str());
    let script = if package { None } else { file(root) };
    for number in [file("src"), file(""), script].into_iter().flatten() {
        if found.is_some_and(|earlier| earlier != number) { return Resolution::Ambiguous; }
        found = Some(number);
    }
    found.map_or(Resolution::Missing, Resolution::Found)
}

/// Logical statements end at an uncontinued newline or a top-level semicolon.
fn statements(text: &str, words: &[&str], lines: &[u32]) -> Vec<(usize, usize)> {
    let continuations: HashSet<u32> = text.lines().enumerate().filter_map(|(line, text)| text.trim_end().ends_with('\\').then_some(line as u32 + 1)).collect();
    let mut result = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    for (at, &word) in words.iter().enumerate() {
        if at > start && depth == 0 && lines[at] != lines[at - 1] && !continuations.contains(&lines[at - 1]) {
            result.push((start, at));
            start = at;
        }
        if word == ";" && depth == 0 {
            if start < at { result.push((start, at)); }
            start = at + 1;
        }
        match word {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    if start < words.len() { result.push((start, words.len())); }
    result
}

struct Scope {
    indent: usize,
    function: Option<String>,
    class: Option<String>,
    loop_body: bool,
}

/// Precompute matching brackets, expression iteration ranges, and indentation.
/// All stacks are explicit: even deeply nested hostile files use no recursion.
fn measure(source: &str) -> Option<Vec<(String, Shape)>> {
    let (text, complete) = clean(source);
    if !complete { return None; }
    let (words, lines) = tokens(&text);
    let size = words.len();
    let mut closes = vec![None; size];
    let mut parents = vec![None; size];
    let mut stack: Vec<usize> = Vec::new();
    for (at, &word) in words.iter().enumerate() {
        parents[at] = stack.last().copied();
        match word {
            "(" | "[" | "{" => stack.push(at),
            ")" | "]" | "}" => {
                let open = stack.pop()?;
                if !matches!((words[open], word), ("(", ")") | ("[", "]") | ("{", "}")) { return None; }
                closes[open] = Some(at);
            }
            _ => {}
        }
    }
    if !stack.is_empty() { return None; }
    let statements = statements(&text, &words, &lines);
    let mut statement_loops = HashSet::new();
    for &(start, _) in &statements {
        let at = start + usize::from(words.get(start) == Some(&"async"));
        if matches!(words.get(at), Some(&"for" | &"while")) { statement_loops.insert(at); }
    }
    let mut begins = vec![0usize; size + 1];
    let mut ends = vec![0usize; size + 1];
    let mut callback_calls = HashSet::new();
    let mut pending_for = HashSet::new();
    let mut iteration_ins = HashSet::new();
    for (at, &word) in words.iter().enumerate() {
        if word == "for" {
            pending_for.insert(parents[at]);
        } else if word == "in" && pending_for.remove(&parents[at]) {
            iteration_ins.insert(at);
        }
        if word == "for" && !statement_loops.contains(&at) {
            if let Some(open) = parents[at] {
                if let Some(close) = closes[open] {
                    begins[open + 1] += 1;
                    ends[close] += 1;
                }
            }
        } else if word == "lambda" {
            if let Some(open) = parents[at] {
                let name = open.checked_sub(1).and_then(|index| words.get(index)).copied().unwrap_or("");
                let property = open.checked_sub(2).and_then(|index| words.get(index)) == Some(&".");
                let keyed = at >= 2 && words.get(at - 1) == Some(&"=") && words.get(at - 2) == Some(&"key");
                if !property && (matches!(name, "map" | "filter") || (name == "sorted" && keyed)) && callback_calls.insert(open) {
                    if let Some(close) = closes[open] {
                        begins[open + 1] += 1;
                        ends[close] += 1;
                    }
                }
            }
        }
    }
    let indents: Vec<usize> = text.lines().map(|line| {
        line.bytes().take_while(|byte| matches!(byte, b' ' | b'\t' | b'\x0c')).fold(0, |column, byte| {
            if byte == b'\t' { (column / 8 + 1) * 8 } else if byte == b'\x0c' { 0 } else { column + 1 }
        })
    }).collect();
    let mut scopes: Vec<Scope> = Vec::new();
    let mut functions: Vec<String> = Vec::new();
    let mut classes: Vec<String> = Vec::new();
    let mut statement_depth = 0usize;
    let mut expression_depth = 0usize;
    let mut recorder = Recorder::new();
    let mut previous_line = None;
    for (start, end) in statements {
        let indent = lines.get(start).and_then(|line| indents.get(*line as usize - 1)).copied().unwrap_or(0);
        while previous_line != lines.get(start).copied() && scopes.last().is_some_and(|scope| scope.indent >= indent) {
            let scope = scopes.pop()?;
            if scope.function.is_some() { functions.pop(); }
            if scope.class.is_some() { classes.pop(); }
            if scope.loop_body { statement_depth -= 1; }
        }
        let head = start + usize::from(words.get(start) == Some(&"async"));
        let declaration = words.get(head).copied().unwrap_or("");
        let mut new_scope = Scope { indent, function: None, class: None, loop_body: false };
        if declaration == "def" && functions.is_empty() {
            if let Some(name) = words.get(head + 1).filter(|word| word.len() <= 1024 && identifier(word)) {
                let name = classes.last().map_or_else(|| name.to_string(), |class| format!("{class}.{name}"));
                functions.push(name.clone());
                new_scope.function = Some(name);
            }
        } else if declaration == "class" && functions.is_empty() {
            if let Some(name) = words.get(head + 1).filter(|word| word.len() <= 1024 && identifier(word)) {
                classes.push(name.to_string());
                new_scope.class = Some(name.to_string());
            }
        }
        let loop_header = statement_loops.contains(&head);
        // Only a colon outside brackets ends a statement header. Lambda and
        // annotation colons inside argument lists do not open suites.
        let colon = (start..end).find(|&at| words[at] == ":" && parents[at].is_none());
        for at in start..end {
            expression_depth -= ends[at];
            expression_depth += begins[at];
            let word = words[at];
            let depth = statement_depth + expression_depth;
            let before = at.checked_sub(1).and_then(|index| words.get(index)).copied().unwrap_or("");
            let after = words.get(at + 1).copied().unwrap_or("");
            let event = if before == "." {
                if depth > 0 && matches!(word, "index" | "count") && after == "(" { Event::Scan } else { Event::None }
            } else if word == "await" {
                Event::Await
            } else if depth > 0 && word == "in" && !iteration_ins.contains(&at)
                && matches!(declaration, "if" | "elif") && matches!(after, "[" | "~") {
                Event::Scan
            } else if matches!(word, "if" | "elif" | "for" | "while" | "except" | "and" | "or")
                || (word == "case" && at == head && colon.is_some()) {
                Event::Branch
            } else {
                Event::None
            };
            let name = functions.first().map(String::as_str).unwrap_or("");
            recorder.record(name, lines[at], depth, event, expression_depth == 0 && statement_depth > 0);
            if loop_header && colon == Some(at) {
                statement_depth += 1;
                new_scope.loop_body = true;
            }
        }
        // Nested definitions belong to the existing function and need no
        // separate owner; their indentation still cannot end that owner.
        if new_scope.function.is_some() || new_scope.class.is_some() || new_scope.loop_body {
            scopes.push(new_scope);
        }
        previous_line = end.checked_sub(1).and_then(|at| lines.get(at)).copied();
    }
    Some(recorder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::{compare_with, Limits};
    use std::time::{Duration, Instant};

    fn measured(source: &str, name: &str) -> Shape {
        measure(source).expect("balanced").into_iter().find(|(other, _)| other == name).expect("named function").1
    }

    #[test]
    fn imports_keep_dots_aliases_lists_and_parenthesized_members() {
        assert_eq!(Python.facts(br#"
import a.b as other, c
from a.b import d as alias, e
from . import x
from .mod import y
from ..pkg import z
from wide import (
    first,
    second as alias,
)
from star import *
import a.b
import long \
    as alias
if True: import inline
"#), ["i:a.b", "i:c", "f:a.b:d,e,", "f:.:x,", "f:.mod:y,", "f:..pkg:z,", "f:wide:first,second,", "f:star:", "i:long", "i:inline"]);
    }

    #[test]
    fn strings_comments_and_similar_words_are_not_imports() {
        assert!(Python.facts(br####"
# import hidden
text = "import hidden"
other = r'from hidden import x'
doc = """from hidden import (
other
)
"""
f = f'''{import hidden}'''
important = 1
fromage = 2
obj.importer()
"####).is_empty());
        assert!(Python.accepts("app.py"));
        assert!(!Python.accepts("app.pyi"));
        assert_eq!(Python.facts("import élan\nfrom unité import pièce\n".as_bytes()), ["i:élan", "f:unité:pièce,"]);
        assert_eq!(measured("def élan():\n    return value\n", "élan").depth, 0);
    }

    #[test]
    fn statement_loops_scans_awaits_and_decisions_have_shared_meanings() {
        let source = "class Shelf:\n    async def fetch(self, rows):\n        for row in rows:\n            while row:\n                if row and rows.index(row):\n                    await send(row)\n                elif row or other:\n                    rows.count(row)\n                if row not in [one, two]:\n                    pass\n        return rows\n";
        let shape = measured(source, "Shelf.fetch");
        assert_eq!(shape.depth, 3);
        assert_eq!(shape.awaits, 1);
        assert_eq!(shape.seq_await, 1);
        assert_eq!(shape.branches, 7);
        assert_eq!(shape.line, 2);
        assert!(compare_with(measure, Some(source), source, Limits::default()).expect("read").is_empty());
    }

    #[test]
    fn comprehensions_generators_and_lambda_callbacks_are_iteration() {
        let source = "async def build(rows):\n    values = [await send(y) for x in rows for y in x]\n    return values\n";
        let shape = measured(source, "build");
        assert_eq!((shape.depth, shape.awaits, shape.seq_await), (2, 1, 0));
        for expression in [
            "map(lambda x: x, rows)",
            "filter(lambda x: x, rows)",
            "sorted(rows, key=lambda x: x)",
            "(x for x in rows)",
            "{x for x in rows}",
            "{x: x for x in rows}",
        ] {
            assert_eq!(measured(&format!("def build(rows):\n    return {expression}\n"), "build").depth, 1, "{expression}");
        }
        assert_eq!(measured("def build(rows):\n    return sorted(rows)\n", "build").depth, 0);
        assert_eq!(measured("def build(rows):\n    return mapper(lambda x: x)\n", "build").depth, 0);
        assert_eq!(measured("def build(rows):\n    if any(x for x in (one, two)):\n        pass\n", "build").depth, 1);
        assert_eq!(measured("def build(rows):\n    case = value\n    return case\n", "build").branches, 0);
        assert_eq!(measured("def build(rows):\n    for row in rows:\n        if row in (lookup):\n            pass\n", "build").depth, 1);
    }

    #[test]
    fn indentation_nested_definitions_inline_suites_and_continuations() {
        let shapes = measure("for outer in rows:\n    class Box:\n        def run(self):\n            def inner():\n                for item in rows:\n                    pass\n            return lambda: inner()\n\ndef next(): return value; other()\n").expect("read");
        assert_eq!(shapes.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["Box.run", "next"]);
        assert_eq!(shapes[0].1.depth, 1);
        assert_eq!(shapes[1].1.depth, 0);
        let shape = measured("async def run(rows):\n\tasync for row in (\n\t    rows\n\t):\n\t\tasync with acquire(row):\n\t\t\tawait send(row)\n\treturn rows\n", "run");
        assert_eq!((shape.depth, shape.awaits, shape.seq_await), (1, 1, 1));
        let shape = measured("def run(rows):\n    for row in \\\n        rows:\n        pass\n    return rows\n", "run");
        assert_eq!(shape.depth, 1);
    }

    #[test]
    fn tricky_strings_are_opaque_and_wrong_brackets_are_unread() {
        let source = "def knotty():\n    ''' import bad\nfor await ( ] }\n'''\n    text = rb\"[for await }\"\n    other = f'{[await value for value in rows]}'\n    # ) ] } for await\n    return text\n";
        assert_eq!(measured(source, "knotty").depth, 0);
        assert_eq!(measured(source, "knotty").awaits, 0);
        for source in ["def bad(): return (]\n", "def bad(): return (\n", "def bad(): return value)\n"] {
            assert!(measure(source).is_none(), "{source}");
        }
        assert!(measure("def f():\n    return 'é\\\nå'\n").is_some());
        assert_eq!(measured("def f():\n    return f\"{mapping[\"(\"]}\"\n", "f").depth, 0);
        assert!(Python.facts(b"text = f\"{mapping[\"import hidden\"]}\"\n").is_empty());
        assert_eq!(measured("def f():\n    return f\"{f\"{mapping[\"(\"]}\"}\"\n", "f").depth, 0);
        for value in ["f\"{number:#x}\"", "f\"{number:'>10}\"", "f\"{number:{width}.{precision}f}\"", "rf\"\\{mapping[\"(\"]}\""] {
            let source = format!("text = {value}\nimport visible\ndef visible():\n    return value\n");
            assert_eq!(Python.facts(source.as_bytes()), ["i:visible"], "{value}");
            assert_eq!(measured(&source, "visible").depth, 0, "{value}");
        }
    }

    #[test]
    fn path_resolution_is_nearest_and_does_not_escape() {
        let paths = HashMap::from([
            ("pkg/a.py", 0), ("a.py", 1), ("src/common/__init__.py", 2),
            ("pkg/__init__.py", 3), ("pkg/sub/x.py", 4),
        ]);
        assert_eq!(resolve(&paths, "pkg/use.py", "a"), Some(1));
        assert_eq!(resolve(&paths, "pkg/use.py", "common"), Some(2));
        assert_eq!(resolve(&paths, "pkg/use.py", "."), Some(3));
        assert_eq!(resolve(&paths, "pkg/sub/use.py", "..a"), Some(0));
        assert_eq!(resolve(&paths, "pkg/use.py", ".sub.x"), Some(4));
        assert_eq!(resolve(&paths, "pkg/use.py", "...a"), None);
        assert_eq!(resolve(&paths, "use.py", ".a"), None);
        assert_eq!(resolve(&paths, "pkg/use.py", "external"), None);
    }

    #[test]
    fn absolute_imports_exclude_package_siblings_and_reject_script_ambiguity() {
        let paths = HashMap::from([
            ("pkg/__init__.py", 0), ("pkg/helper.py", 1), ("helper.py", 2),
            ("script/helper.py", 3), ("script/unique.py", 4), ("src/shared.py", 5),
            ("shared.py", 6),
        ]);
        assert_eq!(resolve(&paths, "pkg/use.py", "helper"), Some(2));
        assert_eq!(resolve(&paths, "pkg/use.py", ".helper"), Some(1));
        assert_eq!(resolve(&paths, "script/use.py", "helper"), None);
        assert_eq!(resolve(&paths, "script/use.py", "unique"), Some(4));
        assert_eq!(resolve(&paths, "pkg/use.py", "unique"), None);
        assert_eq!(resolve(&paths, "pkg/use.py", "shared"), None);
        let only_sibling = HashMap::from([("pkg/__init__.py", 0), ("pkg/helper.py", 1)]);
        assert_eq!(resolve(&only_sibling, "pkg/use.py", "helper"), None);
    }

    #[test]
    fn packages_win_over_same_named_module_files() {
        let paths = HashMap::from([
            ("target.py", 0), ("target/__init__.py", 1),
            ("pkg/target.py", 2), ("pkg/target/__init__.py", 3),
        ]);
        assert_eq!(resolve(&paths, "use.py", "target"), Some(1));
        assert_eq!(resolve(&paths, "pkg/use.py", ".target"), Some(3));
    }

    #[test]
    fn incomplete_strings_are_unread_even_when_brackets_balance() {
        for literal in ["\"unterminated", "'unterminated", "\"\"\"unterminated", "'''unterminated", "r\"unterminated", "f\"{value", "\"ends with\\"] {
            for ending in ["", "\n", "\r\n"] {
                let source = format!("def broken():\n    return {literal}{ending}");
                assert!(measure(&source).is_none(), "{source:?}");
            }
        }
        assert!(measure("def valid():\n    return \"closed\"").is_some());
        assert!(measure("def valid():\n    return '''closed\nstring'''").is_some());
        assert!(measure("def valid():\n    return \"escaped\\\nnewline\"").is_some());
        assert!(measure("def valid():\r\n    return \"escaped\\\r\nnewline\"\r\n").is_some());
        assert!(measure("def valid():\r\n    return rf\"escaped\\\r\n{value}\"\r\n").is_some());
        assert_eq!(Python.facts(b"text = \"escaped\\\r\nimport hidden\"\r\nimport visible\r\n"), ["i:visible"]);
    }

    #[test]
    fn pathological_inputs_have_bounded_time_and_do_not_recurse() {
        let budget = Duration::from_secs(if cfg!(debug_assertions) { 20 } else { 2 });
        let inputs = [
            "(".repeat(1_000_000),
            "\"".repeat(1_000_000),
            "'text\n".repeat(166_666),
            "#".repeat(1_000_000),
            "import ".repeat(143_000),
            format!("def deep():\n    return {}x for x in rows{}\n", "[".repeat(490_000), "]".repeat(490_000)),
            format!("def {}():\n    {}\n", "x".repeat(500_000), "pass ".repeat(90_000)),
        ];
        for source in inputs {
            let started = Instant::now();
            let _ = measure(&source);
            let elapsed = started.elapsed();
            eprintln!("python measure {} bytes: {elapsed:?}", source.len());
            assert!(elapsed < budget);
        }
        for chunk in ["(", "\"", "#", "import "] {
            let source = chunk.repeat(8_000_000 / chunk.len());
            let started = Instant::now();
            let _ = Python.facts(source.as_bytes());
            let elapsed = started.elapsed();
            eprintln!("python facts {} bytes ({chunk:?}): {elapsed:?}", source.len());
            assert!(elapsed < budget);
        }
        let base = "a.".repeat(2000);
        let source = format!("from {base}b import {}\n", "member,".repeat(1_100_000));
        let started = Instant::now();
        let facts = Python.facts(source.as_bytes());
        let elapsed = started.elapsed();
        eprintln!("python facts {} bytes (wide from import): {elapsed:?}", source.len());
        assert_eq!(facts.len(), 1);
        assert!(facts[0].len() <= source.len());
        assert!(elapsed < budget);
        let mut source = String::from("def nested():\n");
        for level in 1..1000 {
            source.push_str(&" ".repeat(level));
            source.push_str("for item in rows:\n");
        }
        source.push_str(&" ".repeat(1000));
        source.push_str("await send(item)\n");
        let started = Instant::now();
        assert_eq!(measured(&source, "nested").depth, 999);
        let elapsed = started.elapsed();
        eprintln!("python measure {} bytes (999 statement loops): {elapsed:?}", source.len());
        assert!(elapsed < budget);
    }
}
