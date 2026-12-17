//! Java package/type imports and brace-based method shapes.
//!
//! This reader never loads a build tool. Declared packages, not directory names,
//! identify types; bounded candidate references keep wildcard imports selective.

use std::collections::{HashMap, HashSet};

use crate::lang::{Language, World};
use crate::lexer::tokens;
use crate::shape::{Event, Recorder, Shape};

const REFERENCES_MAX: usize = 2000;
const HEADER_MAX: usize = 4096;
const WILDCARDS_MAX: usize = 64;

pub struct Java;

impl Language for Java {
    fn name(&self) -> &'static str {
        "java"
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".java"]
    }

    fn version(&self) -> u32 {
        2
    }

    fn facts(&self, data: &[u8]) -> Vec<String> {
        facts(data)
    }

    fn link(&self, world: &World, mine: &[usize]) -> Vec<(usize, usize)> {
        let mut types: HashMap<String, Option<usize>> = HashMap::new();
        for &number in mine {
            let Some(file) = world.files.get(number) else { continue };
            let package = package(file.facts);
            for name in file.facts.iter().filter_map(|fact| fact.strip_prefix("t:")) {
                types
                    .entry(qualified(package, name))
                    .and_modify(|target| *target = None)
                    .or_insert(Some(number));
            }
        }
        let mut edges = HashSet::new();
        for &number in mine {
            let Some(file) = world.files.get(number) else { continue };
            let own_package = package(file.facts);
            let declared: HashSet<_> = file
                .facts
                .iter()
                .filter_map(|fact| fact.strip_prefix("t:").or_else(|| fact.strip_prefix("l:")))
                .collect();
            let mut explicit = HashSet::new();
            let mut wildcards = Vec::new();
            let mut wildcards_complete = true;
            for fact in file.facts {
                if let Some(name) = fact.strip_prefix("q:") {
                    if let Some(target) = resolve(&types, name) {
                        edges.insert((number, target));
                    }
                } else if let Some(name) = fact.strip_prefix("i:") {
                    if let Some((_, short)) = name.rsplit_once('.') {
                        explicit.insert(short);
                    }
                    if let Some(target) = resolve(&types, name) {
                        edges.insert((number, target));
                    }
                } else if let Some(name) = fact.strip_prefix("s:") {
                    if let Some((owner, _)) = name.rsplit_once('.') {
                        if let Some(target) = resolve(&types, owner) {
                            edges.insert((number, target));
                        }
                    }
                } else if let Some(name) = fact.strip_prefix("w:") {
                    if wildcards.len() < WILDCARDS_MAX {
                        wildcards.push(name);
                    } else {
                        wildcards_complete = false;
                    }
                }
            }
            for name in file.facts.iter().filter_map(|fact| fact.strip_prefix("r:")) {
                if explicit.contains(name) || declared.contains(name) {
                    continue;
                }
                if let Some(target) = types.get(&qualified(own_package, name)) {
                    if let Some(target) = target {
                        edges.insert((number, *target));
                    }
                    continue;
                }
                if !wildcards_complete {
                    continue;
                }
                // Two wildcard packages exporting the same simple name are ambiguous.
                let mut chosen = None;
                let mut ambiguous = false;
                for &wildcard in &wildcards {
                    if let Some(target) = types.get(&qualified(wildcard, name)) {
                        if chosen.is_some() || target.is_none() {
                            ambiguous = true;
                            break;
                        }
                        chosen = *target;
                    }
                }
                if !ambiguous {
                    if let Some(target) = chosen {
                        edges.insert((number, target));
                    }
                }
            }
        }
        let mut edges: Vec<_> = edges.into_iter().collect();
        edges.sort_unstable();
        edges
    }

    fn measure(&self, source: &str) -> Option<Vec<(String, Shape)>> {
        measure(source)
    }

    fn tests(&self) -> &'static [&'static str] {
        &["**/src/test/**/*.java", "**/*Test.java", "**/*Tests.java", "**/*IT.java", "**/*TestCase.java"]
    }
}

fn package(facts: &[String]) -> &str {
    facts.iter().find_map(|fact| fact.strip_prefix("p:")).unwrap_or("")
}

fn qualified(package: &str, name: &str) -> String {
    if package.is_empty() {
        name.to_string()
    } else {
        format!("{package}.{name}")
    }
}

/// Longest known type prefix also covers imports of nested types and members.
fn resolve(types: &HashMap<String, Option<usize>>, name: &str) -> Option<usize> {
    let mut end = name.len();
    for (at, _) in name.rmatch_indices('.').chain(std::iter::once((0, "."))).take(64) {
        if let Some(target) = types.get(&name[..end]) {
            return *target;
        }
        end = at;
    }
    None
}

fn identifier(token: &str) -> bool {
    token.chars().next().is_some_and(|ch| ch.is_alphabetic() || matches!(ch, '_' | '$'))
}

/// Blank whole literals and comments, preserving byte offsets and newlines.
/// The one forward cursor also handles unterminated input in bounded time.
fn clean(source: &str) -> (String, bool) {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut at = 0;
    let mut complete = true;
    while at < bytes.len() {
        let start = at;
        let rest = &bytes[at..];
        if rest.starts_with(b"//") {
            at += 2;
            while at < bytes.len() && bytes[at] != b'\n' {
                at += 1;
            }
        } else if rest.starts_with(b"/*") {
            at += 2;
            while at < bytes.len() && !bytes[at..].starts_with(b"*/") {
                at += 1;
            }
            complete &= at < bytes.len();
            at = (at + 2).min(bytes.len());
        } else if rest.starts_with(b"\"\"\"") {
            at += 3;
            while at < bytes.len() && !bytes[at..].starts_with(b"\"\"\"") {
                at = (at + if bytes[at] == b'\\' { 2 } else { 1 }).min(bytes.len());
            }
            complete &= at < bytes.len();
            at = (at + 3).min(bytes.len());
        } else if matches!(bytes[at], b'"' | b'\'') {
            let quote = bytes[at];
            at += 1;
            while at < bytes.len() && bytes[at] != quote && !matches!(bytes[at], b'\n' | b'\r') {
                if bytes[at] == b'\\' && bytes.get(at + 1).is_some_and(|byte| matches!(byte, b'\n' | b'\r')) {
                    complete = false;
                    at += 1;
                    break;
                }
                at = (at + if bytes[at] == b'\\' { 2 } else { 1 }).min(bytes.len());
            }
            if bytes.get(at) == Some(&quote) {
                at += 1;
            } else {
                complete = false;
            }
        } else {
            at += 1;
            continue;
        }
        for byte in &mut out[start..at] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }
    // Only whole comment/literal spans changed, so unchanged UTF-8 stays valid.
    (String::from_utf8_lossy(&out).into_owned(), complete)
}

/// Declared generic names shadow package types. Suppression is file-wide:
/// omitting an uncertain edge is safer than inventing a dependency.
fn type_parameters<'a>(words: &[&'a str]) -> Vec<&'a str> {
    let mut angles = HashMap::new();
    let mut stack = Vec::new();
    for (at, &word) in words.iter().enumerate() {
        if word == "<" {
            stack.push(at);
        } else if word == ">" {
            if let Some(open) = stack.pop() {
                angles.insert(open, at);
            }
        }
    }
    if angles.is_empty() {
        return Vec::new();
    }
    let mut parens = HashMap::new();
    stack.clear();
    for (at, &word) in words.iter().enumerate() {
        if word == "(" {
            stack.push(at);
        } else if word == ")" {
            if let Some(open) = stack.pop() {
                parens.insert(open, at);
            }
        }
    }
    let mut annotation_ends = HashSet::new();
    for (at, &word) in words.iter().enumerate() {
        if word != "@" {
            continue;
        }
        let mut next = at + 1;
        while words.get(next).is_some_and(|token| identifier(token)) {
            next += 1;
            if words.get(next) != Some(&".") {
                break;
            }
            next += 1;
        }
        let end = parens.get(&next).copied().unwrap_or_else(|| next.saturating_sub(1));
        annotation_ends.insert(end);
    }
    let type_names: HashSet<_> = words
        .windows(2)
        .filter(|pair| matches!(pair[0], "class" | "interface" | "record"))
        .map(|pair| pair[1])
        .collect();
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for (at, &word) in words.iter().enumerate() {
        if word != "<" {
            continue;
        }
        let Some(&close) = angles.get(&at) else { continue };
        let before = at.checked_sub(1).and_then(|at| words.get(at)).copied().unwrap_or("");
        let type_declaration = at >= 2 && matches!(words[at - 2], "class" | "interface" | "record");
        let method_context = matches!(
            before,
            "" | "{" | "}" | ";" | "public" | "private" | "protected" | "static" | "final" | "abstract" | "synchronized" | "native" | "strictfp" | "default"
        ) || at.checked_sub(1).is_some_and(|before| annotation_ends.contains(&before));
        let mut method_declaration = false;
        if method_context {
            let mut next = close + 1;
            let limit = words.len().min(next + HEADER_MAX);
            let mut names = 0;
            while next < limit {
                let token = words[next];
                if token == "(" {
                    method_declaration = identifier(words[next - 1]) && (names >= 2 || type_names.contains(words[next - 1]));
                    break;
                }
                if matches!(token, ";" | "=" | "{" | "}") {
                    break;
                }
                if token == "<" {
                    let Some(&end) = angles.get(&next) else { break };
                    next = end + 1;
                } else {
                    names += usize::from(identifier(token));
                    next += 1;
                }
            }
        }
        if !type_declaration && !method_declaration {
            continue;
        }
        let mut next = at + 1;
        let mut want_name = true;
        while next < close {
            match words[next] {
                "<" => {
                    let Some(&end) = angles.get(&next) else { break };
                    next = end + 1;
                    continue;
                }
                "@" => {
                    next += 1;
                    while next < close && (identifier(words[next]) || words[next] == ".") {
                        next += 1;
                        if words.get(next) != Some(&".") {
                            break;
                        }
                        next += 1;
                    }
                    if words.get(next) == Some(&"(") {
                        let mut depth = 1usize;
                        next += 1;
                        while next < close && depth > 0 {
                            if words[next] == "(" {
                                depth += 1;
                            }
                            if words[next] == ")" {
                                depth -= 1;
                            }
                            next += 1;
                        }
                    }
                    continue;
                }
                "," => want_name = true,
                name if want_name && identifier(name) => {
                    if seen.insert(name) {
                        result.push(name);
                    }
                    want_name = false;
                }
                _ => {}
            }
            next += 1;
        }
    }
    result
}

fn facts(data: &[u8]) -> Vec<String> {
    let (text, _) = clean(&String::from_utf8_lossy(data));
    let (words, _) = tokens(&text);
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut references = 0;
    let mut braces = 0usize;
    let mut at = 0;
    for name in type_parameters(&words) {
        let fact = format!("l:{name}");
        seen.insert(fact.clone());
        result.push(fact);
    }
    while let Some(&word) = words.get(at) {
        if braces == 0 && matches!(word, "package" | "import") {
            let mut next = at + 1;
            let static_import = words.get(next) == Some(&"static");
            if static_import {
                next += 1;
            }
            let mut parts = Vec::new();
            while let Some(&part) = words.get(next).filter(|&&part| identifier(part) || part == "*") {
                parts.push(part);
                next += 1;
                if words.get(next) != Some(&".") {
                    break;
                }
                next += 1;
            }
            if !parts.is_empty() && words.get(next) == Some(&";") {
                let tag = if word == "package" {
                    "p"
                } else if static_import {
                    "s"
                } else if parts.last() == Some(&"*") {
                    "w"
                } else {
                    "i"
                };
                if tag == "w" {
                    parts.pop();
                }
                let fact = format!("{tag}:{}", parts.join("."));
                if seen.insert(fact.clone()) {
                    result.push(fact);
                }
                at = next + 1;
                continue;
            }
            // Failed qualified names are not rescanned once per keyword.
            at = next.max(at + 1);
            continue;
        }
        if matches!(word, "class" | "interface" | "enum" | "record") && words.get(at.wrapping_sub(1)) != Some(&".") {
            if let Some(&name) = words.get(at + 1).filter(|&&name| identifier(name)) {
                let tag = if braces == 0 { "t" } else { "l" };
                let fact = format!("{tag}:{name}");
                if seen.insert(fact.clone()) {
                    result.push(fact);
                }
            }
        }
        // A lower-case package qualifier must not turn its type into a bare,
        // same-package reference. Read each dotted chain only once.
        if identifier(word)
            && word.chars().next().is_some_and(char::is_lowercase)
            && words.get(at.wrapping_sub(1)) != Some(&".")
            && words.get(at + 1) == Some(&".")
        {
            let mut parts = vec![word];
            let mut next = at + 1;
            let mut has_type = false;
            while words.get(next) == Some(&".") {
                let Some(&part) = words.get(next + 1).filter(|&&part| identifier(part)) else {
                    break;
                };
                has_type |= part.chars().next().is_some_and(char::is_uppercase);
                parts.push(part);
                next += 2;
            }
            if has_type && references < REFERENCES_MAX {
                let fact = format!("q:{}", parts.join("."));
                if seen.insert(fact.clone()) {
                    references += 1;
                    result.push(fact);
                }
            }
            at = next;
            continue;
        }
        if references < REFERENCES_MAX && words.get(at.wrapping_sub(1)) != Some(&".") && word.chars().next().is_some_and(char::is_uppercase) {
            let fact = format!("r:{word}");
            if seen.insert(fact.clone()) {
                references += 1;
                result.push(fact);
            }
        }
        if word == "{" {
            braces += 1;
        } else if word == "}" {
            braces = braces.saturating_sub(1);
        }
        at += 1;
    }
    let declared: HashSet<_> = result
        .iter()
        .filter_map(|fact| fact.strip_prefix("t:").or_else(|| fact.strip_prefix("l:")))
        .map(str::to_string)
        .collect();
    result.retain(|fact| !fact.strip_prefix("r:").is_some_and(|name| declared.contains(name)));
    result
}

/// Balanced bracket partners, computed once rather than by repeated lookahead.
fn partners(words: &[&str]) -> Option<Vec<usize>> {
    let mut pairs = vec![words.len(); words.len()];
    let mut stack = Vec::new();
    for (at, &word) in words.iter().enumerate() {
        match word {
            "(" | "[" | "{" => stack.push(at),
            ")" | "]" | "}" => {
                let open = stack.pop()?;
                if !matches!((words[open], word), ("(", ")") | ("[", "]") | ("{", "}")) {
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

/// The token after each statement, built backwards without recursive descent.
/// Parenthesis/bracket partners skip expression internals in constant time.
fn statement_ends(words: &[&str], pairs: &[usize]) -> Vec<usize> {
    let size = words.len();
    let mut ends = vec![size; size + 1];
    for at in (0..size).rev() {
        ends[at] = match words[at] {
            "{" => pairs[at] + 1,
            "}" => at,
            ";" => at + 1,
            "(" | "[" => ends.get(pairs[at] + 1).copied().unwrap_or(size),
            "if" | "for" | "while" | "switch" | "synchronized" if words.get(at + 1) == Some(&"(") => {
                let body = pairs[at + 1] + 1;
                let end = ends.get(body).copied().unwrap_or(size);
                if words[at] == "if" && words.get(end) == Some(&"else") {
                    ends.get(end + 1).copied().unwrap_or(size)
                } else {
                    end
                }
            }
            "do" => {
                let end = ends[at + 1];
                if words.get(end) == Some(&"while") && words.get(end + 1) == Some(&"(") {
                    (pairs[end + 1] + 2).min(size)
                } else {
                    end
                }
            }
            _ => ends[at + 1],
        };
    }
    ends
}

struct Function {
    start: usize,
    end: usize,
    name: String,
}

struct Scope<'a> {
    owner: Option<&'a str>,
    kind: &'a str,
    enum_constants: bool,
}

/// Identify named types and direct member methods. Bodies inside a method,
/// including anonymous classes and lambdas, retain that method's identity.
fn functions(words: &[&str], pairs: &[usize]) -> Vec<Function> {
    let mut type_bodies = HashMap::new();
    for (at, &word) in words.iter().enumerate() {
        if !matches!(word, "class" | "interface" | "enum" | "record") || words.get(at.wrapping_sub(1)) == Some(&".") {
            continue;
        }
        let Some(&name) = words.get(at + 1).filter(|&&name| identifier(name)) else {
            continue;
        };
        let mut next = at + 2;
        let limit = words.len().min(next + HEADER_MAX);
        while next < limit {
            match words[next] {
                "{" => {
                    type_bodies.insert(next, (name, word));
                    break;
                }
                ";" | "=" | "}" | "class" | "interface" | "enum" | "record" => break,
                "(" | "[" => next = pairs[next] + 1,
                _ => next += 1,
            }
        }
    }
    let mut scopes: Vec<Scope<'_>> = Vec::new();
    let mut result = Vec::new();
    let mut at = 0;
    while at < words.len() {
        match words[at] {
            "{" => {
                if let Some(&(name, kind)) = type_bodies.get(&at) {
                    scopes.push(Scope {
                        owner: Some(name),
                        kind,
                        enum_constants: kind == "enum",
                    });
                } else if let Some(scope) = scopes
                    .last()
                    .filter(|scope| scope.kind == "record" && scope.owner == words.get(at.wrapping_sub(1)).copied())
                {
                    let owner = scope.owner.unwrap_or("");
                    result.push(Function {
                        start: at.saturating_sub(1),
                        end: pairs[at],
                        name: format!("{owner}.{owner}"),
                    });
                    at = pairs[at] + 1;
                    continue;
                } else {
                    // A constant-specific enum body owns methods, not a function
                    // named after the constant. Its methods use the enum's name.
                    let owner = scopes.last().filter(|scope| scope.enum_constants).and_then(|scope| scope.owner);
                    scopes.push(Scope {
                        owner,
                        kind: "class",
                        enum_constants: false,
                    });
                }
            }
            "}" => {
                scopes.pop();
            }
            ";" => {
                if let Some(scope) = scopes.last_mut() {
                    scope.enum_constants = false;
                }
            }
            "(" if at > 0 && scopes.last().is_some_and(|scope| scope.owner.is_some()) => {
                if scopes.last().is_some_and(|scope| scope.enum_constants) {
                    at = pairs[at] + 1;
                    continue;
                }
                let name = words[at - 1];
                let before = at.checked_sub(2).and_then(|at| words.get(at)).copied().unwrap_or("");
                if identifier(name)
                    && !matches!(before, "." | "@" | "new" | "=")
                    && !matches!(name, "if" | "for" | "while" | "switch" | "catch" | "synchronized" | "try")
                {
                    let mut body = pairs[at] + 1;
                    let limit = words.len().min(body + HEADER_MAX);
                    while body < limit && !matches!(words[body], "{" | ";" | "=" | "}" | "(") {
                        body += 1;
                    }
                    if words.get(body) == Some(&"{") && body < limit {
                        let owner = scopes.last().and_then(|scope| scope.owner).unwrap_or("");
                        result.push(Function {
                            start: at - 1,
                            end: pairs[body],
                            name: format!("{owner}.{name}"),
                        });
                        at = pairs[body] + 1;
                        continue;
                    }
                }
                at = pairs[at];
            }
            _ => {}
        }
        at += 1;
    }
    result
}

fn iterator(name: &str) -> bool {
    matches!(
        name,
        "map"
            | "filter"
            | "forEach"
            | "forEachOrdered"
            | "flatMap"
            | "mapToInt"
            | "mapToLong"
            | "mapToDouble"
            | "mapToObj"
            | "anyMatch"
            | "allMatch"
            | "noneMatch"
            | "reduce"
            | "sorted"
            | "removeIf"
            | "replaceAll"
            | "takeWhile"
            | "dropWhile"
            | "peek"
            | "min"
            | "max"
    )
}

fn measure(source: &str) -> Option<Vec<(String, Shape)>> {
    let (text, complete) = clean(source);
    if !complete {
        return None;
    }
    let (words, lines) = tokens(&text);
    let pairs = partners(&words)?;
    let functions = functions(&words, &pairs);
    let ends = statement_ends(&words, &pairs);
    let size = words.len();
    let mut callback = vec![false; size];
    let mut parens = Vec::new();
    for (at, &word) in words.iter().enumerate() {
        if word == "(" {
            parens.push(at);
        } else if word == ")" {
            parens.pop();
        } else if (word == "-" && words.get(at + 1) == Some(&">")) || (word == ":" && words.get(at + 1) == Some(&":")) {
            if let Some(&open) = parens.last() {
                callback[open] = true;
            }
        }
    }
    let mut starts: Vec<Vec<(usize, bool)>> = vec![Vec::new(); size + 1];
    let mut do_tail = HashSet::new();
    for (at, &word) in words.iter().enumerate() {
        if word == "do" {
            let body_end = ends[at + 1];
            if words.get(body_end) == Some(&"while") {
                do_tail.insert(body_end);
            }
            if ends[at] > at + 1 {
                starts[at + 1].push((ends[at], true));
            }
        }
    }
    for (at, &word) in words.iter().enumerate() {
        if matches!(word, "for" | "while") && !do_tail.contains(&at) && words.get(at + 1) == Some(&"(") {
            let body = pairs[at + 1] + 1;
            if ends[at] > body {
                starts[body].push((ends[at], true));
            }
        } else if word == "(" && callback[at] && at >= 2 && words[at - 2] == "." && iterator(words[at - 1]) {
            starts[at + 1].push((pairs[at] + 1, false));
        }
    }
    let mut recorder = Recorder::new();
    let mut active: Vec<(usize, bool)> = Vec::new();
    let mut function = 0;
    for (at, &word) in words.iter().enumerate() {
        while active.last().is_some_and(|&(end, _)| end <= at) {
            active.pop();
        }
        active.extend(starts[at].iter().copied());
        while functions.get(function).is_some_and(|entry| entry.end < at) {
            function += 1;
        }
        let Some(entry) = functions.get(function).filter(|entry| entry.start <= at) else {
            continue;
        };
        let before = at.checked_sub(1).and_then(|at| words.get(at)).copied().unwrap_or("");
        let after = words.get(at + 1).copied().unwrap_or("");
        let scan = before == "." && after == "(" && matches!(word, "contains" | "indexOf" | "lastIndexOf" | "containsValue");
        let wildcard = word == "?" && (matches!(after, ">" | "extends" | "super") || matches!(before, "<" | ","));
        let event = if scan && !active.is_empty() {
            Event::Scan
        } else if before != "." && (matches!(word, "if" | "for" | "while" | "case" | "catch" | "&&" | "||") || (word == "?" && !wildcard)) {
            Event::Branch
        } else {
            Event::None
        };
        recorder.record(
            &entry.name,
            lines[at],
            active.len(),
            event,
            active.last().is_some_and(|&(_, sequential)| sequential),
        );
    }
    Some(recorder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::{self, Limits};
    use std::time::Instant;

    fn shape(source: &str, name: &str) -> Shape {
        measure(source)
            .expect("balanced")
            .into_iter()
            .find(|(found, _)| found == name)
            .expect("method")
            .1
    }

    #[test]
    fn facts_cover_packages_imports_and_all_top_level_types() {
        let found = facts(
            br#"
            package demo.parts;
            import library.One;
            import library.*;
            import static library.Owner.VALUE;
            import static library.Owner.*;
            import library.One;
            public class Alpha { class Inner {} Beta field; }
            interface Beta {} enum Gamma {} record Delta(int n) {}
            @interface Marker {}
        "#,
        );
        let declarations: Vec<_> = found
            .iter()
            .filter(|fact| !fact.starts_with("r:") && !fact.starts_with("l:"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            declarations,
            [
                "p:demo.parts",
                "i:library.One",
                "w:library",
                "s:library.Owner.VALUE",
                "s:library.Owner.*",
                "t:Alpha",
                "t:Beta",
                "t:Gamma",
                "t:Delta",
                "t:Marker",
            ]
        );
        assert!(found.iter().any(|fact| fact == "l:Inner"));
        assert!(!found.iter().any(|fact| fact == "t:Inner"));
    }

    #[test]
    fn comments_literals_text_blocks_and_similar_words_are_not_facts() {
        let found = facts(
            br#"
            // import fake.Comment; class Phantom {}
            /* package fake; import fake.Block; */
            class Real {
                String s = "import fake.String; class False {}";
                char c = '}';
                String block = """
                    import fake.Text; class Hidden { (
                    """;
                int important; int reimport;
                Class<?> type = Real.class;
            }
        "#,
        );
        assert_eq!(found.iter().filter(|fact| fact.starts_with("t:")).collect::<Vec<_>>(), [&"t:Real"]);
        assert!(!found
            .iter()
            .any(|fact| fact.contains("fake") || fact.contains("Phantom") || fact.contains("Hidden")));
    }

    #[test]
    fn methods_constructors_nested_types_and_anonymous_bodies_have_stable_names() {
        let source = r#"
            class Outer {
                static { int ignored = 0; }
                { int ignored = 1; }
                @Anno(values = { "{" }) Outer() {}
                @Override public <T> T work(T value) throws Problem {
                    Runnable r = new Runnable() { public void run() { for (;;) {} } };
                    return value;
                }
                class Inner { int value() { return 1; } }
                interface Contract { default int answer() { return 2; } }
            }
        "#;
        let found = measure(source).unwrap();
        assert_eq!(
            found.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            ["Outer.Outer", "Outer.work", "Inner.value", "Contract.answer"]
        );
        assert_eq!(shape(source, "Outer.work").depth, 1);
    }

    #[test]
    fn qualified_and_locally_declared_types_are_not_bare_package_references() {
        let found = facts(b"package p; class Use { q.Target value; class Target {} Target local; Bare other; }");
        assert!(found.iter().any(|fact| fact == "q:q.Target"));
        assert!(found.iter().any(|fact| fact == "l:Target"));
        assert!(found.iter().any(|fact| fact == "r:Bare"));
        assert!(!found.iter().any(|fact| matches!(fact.as_str(), "r:Target" | "r:Use")));
    }

    #[test]
    fn class_and_method_type_parameters_shadow_package_types_but_not_bounds() {
        for source in [
            "class Use<Target> { Target value; }",
            "class Use { <Target> void m() { Target value; } }",
            "class Use { public <Target extends Bound, Other> Target m(Other value) { return null; } }",
            "class Use { @Override <Target> Target m() { return null; } }",
            "class Use { @Anno(value=1) <Target> void m() { Target value; } }",
            "class Use { @meta.Anno <Target> void m() { Target value; } }",
            "class Use<@Anno Target extends Bound> { Target value; }",
        ] {
            let found = facts(source.as_bytes());
            assert!(found.iter().any(|fact| fact == "l:Target"), "{source}: {found:?}");
            assert!(!found.iter().any(|fact| fact == "r:Target"), "{source}: {found:?}");
        }
        let found = facts(b"class Use<Target extends Bound> { Target value; }");
        assert!(found.iter().any(|fact| fact == "r:Bound"));
        assert!(facts(b"class Use { Box<Target> value; }").iter().any(|fact| fact == "r:Target"));
    }

    #[test]
    fn ambiguous_types_stop_prefix_resolution_instead_of_falling_back() {
        let types = HashMap::from([("p.Target".to_string(), None), ("p".to_string(), Some(7)), ("p.Unique".to_string(), Some(8))]);
        assert_eq!(resolve(&types, "p.Target"), None);
        assert_eq!(resolve(&types, "p.Target.Inner"), None);
        assert_eq!(resolve(&types, "p.Unique.Inner"), Some(8));
    }

    #[test]
    fn unterminated_literals_comments_and_text_blocks_are_unread() {
        for tail in [
            "/*",
            "/* unfinished",
            "\"unfinished",
            "\"unfinished\n",
            "'x",
            "\"\"\"\nunfinished",
            "\"escape\\",
            "\"escape\\\nnext\"",
        ] {
            let source = format!("class Use {{ void m() {{}} }}\n{tail}");
            assert!(measure(&source).is_none(), "{source}");
        }
        assert!(measure("class Use { void m() {} }\n// valid EOF comment").is_some());
        assert!(measure("class Use { void m() {} }\n/* complete */").is_some());
    }

    #[test]
    fn do_while_condition_scans_remain_inside_the_loop() {
        let source = "class C { void m() { do {} while (items.contains(value)); } }";
        let measured = shape(source, "C.m");
        assert_eq!(measured.depth, 2);
        assert_eq!(measured.branches, 1);
    }

    #[test]
    fn compact_record_constructors_are_named_and_measured() {
        let source = "record R(int n) { public R { for (;;) {} } int value() { return n; } }";
        let found = measure(source).unwrap();
        assert_eq!(found.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["R.R", "R.value"]);
        assert_eq!(shape(source, "R.R").depth, 1);
    }

    #[test]
    fn enum_constant_bodies_own_methods_but_constants_are_not_functions() {
        let source = "enum E { A(1) { void work() { for (;;) {} } }, B { void other() {} }; E(int n) {} E() {} void member() {} }";
        let found = measure(source).unwrap();
        assert_eq!(
            found.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            ["E.work", "E.other", "E.E", "E.member"]
        );
        assert_eq!(shape(source, "E.work").depth, 1);
    }

    #[test]
    fn loops_callbacks_scans_and_decisions_record_through_the_shared_recorder() {
        let source = r#"
            class Depot {
                void nested() {
                    for (Item item : items) {
                        while (ready) if (items.contains(item) && okay || other) break;
                    }
                }
                void callbacks() {
                    items.forEach(x -> items.map(y -> items.contains(y)));
                }
                void reference() { items.map(Type::convert); }
                void notCallbacks() { items.map(value); items.collect(x -> x); items.computeIfAbsent(k, x -> x); }
                void scans() { for (;;) { index.containsKey(key); index.containsValue(key); } }
                void choices() { List<?> a; List<? extends Item> b; List<? super Item> c; if (yes) x = yes ? a : b; switch(x) { case A: break; } try {} catch (Problem p) {} }
            }
        "#;
        let nested = shape(source, "Depot.nested");
        assert_eq!(nested.depth, 3);
        assert_eq!(nested.branches, 5);
        assert_eq!((nested.awaits, nested.seq_await), (0, 0));
        assert_eq!(shape(source, "Depot.callbacks").depth, 3);
        assert_eq!(shape(source, "Depot.reference").depth, 1);
        assert_eq!(shape(source, "Depot.notCallbacks").depth, 0);
        assert_eq!(shape(source, "Depot.scans").depth, 2);
        assert_eq!(shape(source, "Depot.choices").branches, 4);
    }

    #[test]
    fn unbraced_nested_loops_if_else_and_do_while_end_at_their_statement() {
        let source = r#"
            class Loops {
                void work() {
                    for (;;) if (ok) while (yes) consume(); else consume();
                    for (;;) for (;;) consume();
                    do { consume(); } while (items.contains(value));
                    do while (yes) consume(); while (ok);
                    consume();
                }
                void after() { consume(); }
            }
        "#;
        assert_eq!(shape(source, "Loops.work").depth, 2);
        assert_eq!(shape(source, "Loops.after").depth, 0);
    }

    #[test]
    fn tricky_literals_balance_and_mismatched_brackets_are_unread() {
        let source = r#"
            class Tricky { void work() {
                // while ( { [
                String s = "\\\" } for (";
                char quote = '\'';
                char bracket = '}';
                String block = """
                    [ { ( for (;;) { import false.Type;
                    """;
                /* } ] ) */ for (;;) consume();
            } }
        "#;
        assert_eq!(shape(source, "Tricky.work").depth, 1);
        for source in ["class A { void f() { (] } }", "class A {", "}", "class A { void f() { return [; } }"] {
            assert!(measure(source).is_none(), "{source}");
        }
        assert!(shape::compare_with(measure, Some(source), source, Limits::default()).unwrap().is_empty());
    }

    #[test]
    fn candidate_references_are_deduplicated_and_capped() {
        let source: String = (0..3000).map(|at| format!("Type{at} ")).collect();
        assert_eq!(facts(source.as_bytes()).iter().filter(|fact| fact.starts_with("r:")).count(), REFERENCES_MAX);
    }

    #[test]
    fn every_callback_and_scan_form_uses_the_same_shape_rules() {
        for name in [
            "map",
            "filter",
            "forEach",
            "forEachOrdered",
            "flatMap",
            "mapToInt",
            "mapToLong",
            "mapToDouble",
            "mapToObj",
            "anyMatch",
            "allMatch",
            "noneMatch",
            "reduce",
            "sorted",
            "removeIf",
            "replaceAll",
            "takeWhile",
            "dropWhile",
            "peek",
            "min",
            "max",
        ] {
            for argument in ["x -> x", "(x, y) -> x", "Type::method"] {
                let source = format!("class C {{ void f() {{ items.{name}({argument}); }} }}");
                assert_eq!(shape(&source, "C.f").depth, 1, "{source}");
            }
        }
        for name in ["contains", "indexOf", "lastIndexOf", "containsValue"] {
            let source = format!("class C {{ void f() {{ for (;;) items.{name}(value); }} }}");
            assert_eq!(shape(&source, "C.f").depth, 2, "{name}");
        }
        assert_eq!(shape("class C { void f() { for (;;) items.containsKey(value); } }", "C.f").depth, 1);
    }

    #[test]
    fn pathological_inputs_have_bounded_work_without_recursion() {
        let limit = if cfg!(debug_assertions) { 20.0 } else { 2.0 };
        for (name, seed) in [
            ("brackets", "{"),
            ("strings", "\"unterminated\n"),
            ("comments", "/*"),
            ("imports", "import "),
            ("qualified", "import a."),
        ] {
            let input = seed.repeat(1_048_576 / seed.len());
            let start = Instant::now();
            let _ = measure(&input);
            let elapsed = start.elapsed();
            eprintln!("java measure {name} {} bytes: {elapsed:?}", input.len());
            assert!(elapsed.as_secs_f64() < limit, "{name}: {elapsed:?}");
            let input = seed.repeat(8_388_608 / seed.len());
            let start = Instant::now();
            let _ = facts(input.as_bytes());
            let elapsed = start.elapsed();
            eprintln!("java facts {name} {} bytes: {elapsed:?}", input.len());
            assert!(elapsed.as_secs_f64() < limit, "{name}: {elapsed:?}");
        }
        let source = format!(
            "class Deep {{ void work() {{ {}consume();{} }} }}",
            "for (;;) {".repeat(100_000),
            "}".repeat(100_000)
        );
        let start = Instant::now();
        assert_eq!(shape(&source, "Deep.work").depth, 100_000);
        eprintln!("java measure deep loops {} bytes: {:?}", source.len(), start.elapsed());
        assert!(start.elapsed().as_secs_f64() < limit);
        let source = "for (;;) {".repeat(8_388_608 / 10);
        let start = Instant::now();
        let _ = facts(source.as_bytes());
        eprintln!("java facts deep loops {} bytes: {:?}", source.len(), start.elapsed());
        assert!(start.elapsed().as_secs_f64() < limit);
        let source = format!("class C {{ void {}() {{ {} }} }}", "X".repeat(500_000), "x; ".repeat(160_000));
        let start = Instant::now();
        let measured = measure(&source).expect("balanced");
        assert_eq!(measured.len(), 1);
        assert!(measured.iter().all(|(name, _)| name.len() <= 1024));
        eprintln!("java measure oversized name {} bytes: {:?}", source.len(), start.elapsed());
        assert!(start.elapsed().as_secs_f64() < limit);
    }
}
