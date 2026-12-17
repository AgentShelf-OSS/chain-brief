//! Conservative C# namespace/type linking and brace-based member measurement.
//! This reader never loads assemblies or evaluates preprocessor expressions.

use std::collections::{HashMap, HashSet};

use crate::lang::{Language, World};
use crate::lexer::tokens;
use crate::shape::{Event, Recorder, Shape};

pub struct CSharp;

const REFERENCES_MAX: usize = 2000;
const PARTS_MAX: usize = 20;
const HEADER_MAX: usize = 512;
const ITERATORS: &[&str] = &[
    "Select", "Where", "Any", "All", "First", "FirstOrDefault", "Single", "SingleOrDefault", "Last", "LastOrDefault",
    "Count", "Sum", "Min", "Max", "Average", "Aggregate", "OrderBy", "OrderByDescending", "ThenBy", "GroupBy",
    "SelectMany", "ForEach", "Find", "FindAll", "FindIndex", "Exists", "RemoveAll", "TakeWhile", "SkipWhile",
    "ToDictionary", "ToLookup", "Sort",
];

impl Language for CSharp {
    fn name(&self) -> &'static str {
        "csharp"
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[".cs"]
    }

    fn version(&self) -> u32 {
        2
    }

    fn facts(&self, data: &[u8]) -> Vec<String> {
        facts(&String::from_utf8_lossy(data))
    }

    fn link(&self, world: &World, mine: &[usize]) -> Vec<(usize, usize)> {
        let mut types: HashMap<&str, Vec<(usize, bool)>> = HashMap::new();
        let mut globals = HashSet::new();
        for &number in mine {
            let Some(file) = world.files.get(number) else { continue };
            for fact in file.facts {
                if let Some(name) = fact.strip_prefix("t:").or_else(|| fact.strip_prefix("p:")) {
                    let entries = types.entry(name).or_default();
                    if entries.len() <= PARTS_MAX {
                        entries.push((number, fact.starts_with("p:")));
                    }
                } else if let Some(name) = fact.strip_prefix("g:") {
                    globals.insert(name);
                }
            }
        }
        let valid = |entries: &Vec<(usize, bool)>| {
            entries.len() <= PARTS_MAX && (entries.len() == 1 || entries.iter().all(|(_, partial)| *partial))
        };
        let mut edges = HashSet::new();
        for &number in mine {
            let Some(file) = world.files.get(number) else { continue };
            let mut scopes: HashSet<&str> = globals.iter().copied().take(129).collect();
            scopes.insert("");
            for fact in file.facts {
                if let Some(name) = fact.strip_prefix("u:") {
                    scopes.insert(name);
                } else if let Some(mut name) = fact.strip_prefix("n:") {
                    scopes.insert(name);
                    for _ in 0..64 {
                        let Some((parent, _)) = name.rsplit_once('.') else { break };
                        scopes.insert(parent);
                        name = parent;
                    }
                }
            }
            // A bound avoids an adversarial file multiplying thousands of references
            // by thousands of using directives. Such a file yields direct imports only.
            let bounded_scopes = scopes.len() <= 128;
            for fact in file.facts {
                if let Some(name) = fact.strip_prefix("d:").or_else(|| fact.strip_prefix("q:")) {
                    if let Some(entries) = types.get(name).filter(|entries| valid(entries)) {
                        for &(target, _) in entries {
                            edges.insert((number, target));
                        }
                    }
                } else if let Some(name) = fact.strip_prefix("r:").filter(|_| bounded_scopes) {
                    let mut candidate = None;
                    let mut ambiguous = false;
                    for scope in &scopes {
                        let qualified = qualified(scope, name);
                        if let Some(entries) = types.get(qualified.as_str()) {
                            if candidate.is_some() || !valid(entries) {
                                ambiguous = true;
                                break;
                            }
                            candidate = Some(entries);
                        }
                    }
                    if !ambiguous {
                        if let Some(entries) = candidate {
                            for &(target, _) in entries {
                                edges.insert((number, target));
                            }
                        }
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
        &["**/*Tests.cs", "**/*Test.cs", "**/*.Tests/**/*.cs", "**/*.Test/**/*.cs", "**/Tests/**/*.cs"]
    }

    fn skip(&self) -> &'static [&'static str] {
        &["**/*.Designer.cs", "**/*.g.cs", "**/Migrations/**/*.cs"]
    }
}

fn qualified(namespace: &str, name: &str) -> String {
    if namespace.is_empty() { name.to_string() } else { format!("{namespace}.{name}") }
}

fn identifier(token: &str) -> bool {
    token.chars().next().is_some_and(|ch| ch.is_alphabetic() || ch == '_')
}

enum Literal {
    Text { quote: u8, verbatim: bool, interpolated: bool },
    Expression(usize),
    Raw(usize),
}

/// Nested quotes inside interpolation belong to its expression, not to the
/// outer string. An explicit state stack avoids recursion on nested strings.
fn literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut stack = Vec::new();
    let mut at = start;
    loop {
        if at >= bytes.len() {
            return None;
        }
        let quote = bytes[at];
        let verbatim = quote == b'"'
            && (at.checked_sub(1).and_then(|i| bytes.get(i)) == Some(&b'@')
                || (at >= 2 && bytes.get(at - 2..at) == Some(b"@$")));
        let interpolated = quote == b'"'
            && (at.checked_sub(1).and_then(|i| bytes.get(i)) == Some(&b'$')
                || (at >= 2 && bytes.get(at - 2..at) == Some(b"$@")));
        let mut quotes = 1;
        if quote == b'"' {
            while bytes.get(at + quotes) == Some(&b'"') {
                quotes += 1;
            }
        }
        if quotes >= 3 {
            stack.push(Literal::Raw(quotes));
            at += quotes;
        } else {
            stack.push(Literal::Text { quote, verbatim, interpolated });
            at += 1;
        }
        let mut nested_quote = false;
        while at < bytes.len() && !stack.is_empty() {
            match stack.last_mut() {
                Some(Literal::Raw(count)) => {
                    if bytes[at] == b'"' {
                        let run = at;
                        while bytes.get(at) == Some(&b'"') {
                            at += 1;
                        }
                        if at - run >= *count {
                            stack.pop();
                        }
                    } else {
                        at += 1;
                    }
                }
                Some(Literal::Text { quote, verbatim, interpolated }) => {
                    if !*verbatim && matches!(bytes[at], b'\n' | b'\r') {
                        return None;
                    } else if bytes[at] == *quote {
                        at += 1;
                        if *verbatim && bytes.get(at) == Some(quote) {
                            at += 1;
                        } else {
                            stack.pop();
                        }
                    } else if !*verbatim && bytes[at] == b'\\' {
                        if matches!(bytes.get(at + 1), Some(b'\n' | b'\r')) {
                            return None;
                        }
                        at = (at + 2).min(bytes.len());
                    } else if *interpolated && bytes[at] == b'{' {
                        at += 1;
                        if bytes.get(at) == Some(&b'{') {
                            at += 1;
                        } else {
                            stack.push(Literal::Expression(1));
                        }
                    } else {
                        at += 1;
                    }
                }
                Some(Literal::Expression(depth)) => {
                    if matches!(bytes[at], b'"' | b'\'') {
                        nested_quote = true;
                        break;
                    } else if bytes[at] == b'/' && bytes.get(at + 1) == Some(&b'/') {
                        while at < bytes.len() && bytes[at] != b'\n' {
                            at += 1;
                        }
                    } else if bytes[at] == b'/' && bytes.get(at + 1) == Some(&b'*') {
                        at += 2;
                        while at < bytes.len() && !(bytes[at] == b'*' && bytes.get(at + 1) == Some(&b'/')) {
                            at += 1;
                        }
                        at = (at + 2).min(bytes.len());
                    } else if bytes[at] == b'{' {
                        *depth += 1;
                        at += 1;
                    } else if bytes[at] == b'}' {
                        *depth -= 1;
                        at += 1;
                        if *depth == 0 {
                            stack.pop();
                        }
                    } else {
                        at += 1;
                    }
                }
                None => break,
            }
        }
        if !nested_quote {
            return stack.is_empty().then_some(at);
        }
    }
}

/// Blank literal text (including interpolation contents), preserving byte offsets
/// and newlines. Raw delimiters are counted once, not searched anew per quote.
fn clean(source: &str) -> (String, bool) {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut at = 0;
    let mut complete = true;
    while at < bytes.len() {
        let start = at;
        let next = bytes.get(at + 1).copied();
        if bytes[at] == b'#' || (bytes[at] == b'/' && next == Some(b'/')) {
            while at < bytes.len() && bytes[at] != b'\n' {
                at += 1;
            }
        } else if bytes[at] == b'/' && next == Some(b'*') {
            at += 2;
            while at < bytes.len() && !(bytes[at] == b'*' && bytes.get(at + 1) == Some(&b'/')) {
                at += 1;
            }
            complete &= at < bytes.len();
            at = (at + 2).min(bytes.len());
        } else if matches!(bytes[at], b'"' | b'\'') {
            if let Some(end) = literal_end(bytes, at) {
                at = end;
            } else {
                complete = false;
                at = bytes.len();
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
    // Every non-ASCII byte removed above is replaced with ASCII; retained bytes
    // are unchanged complete UTF-8 sequences.
    (String::from_utf8_lossy(&out).into_owned(), complete)
}

/// Matched bracket positions, using an explicit stack even for hostile nesting.
fn pairs(words: &[&str]) -> Option<Vec<usize>> {
    let mut result = vec![usize::MAX; words.len()];
    let mut stack = Vec::new();
    for (at, &word) in words.iter().enumerate() {
        if matches!(word, "(" | "[" | "{") {
            stack.push(at);
        } else if matches!(word, ")" | "]" | "}") {
            let open = stack.pop()?;
            if !matches!((words[open], word), ("(", ")") | ("[", "]") | ("{", "}")) {
                return None;
            }
            result[at] = open;
            result[open] = at;
        }
    }
    stack.is_empty().then_some(result)
}

/// A dotted name is deliberately bounded: malformed headers cannot cause
/// repeated scans to the end of the file.
fn dotted(words: &[&str], start: usize) -> Option<(String, usize)> {
    let mut at = start;
    if words.get(at) == Some(&"global") && words.get(at + 1) == Some(&":") && words.get(at + 2) == Some(&":") {
        at += 3;
    }
    let mut name = words.get(at).copied().filter(|word| identifier(word))?.to_string();
    at += 1;
    for _ in 0..64 {
        if words.get(at) != Some(&".") {
            return Some((name, at));
        }
        let part = words.get(at + 1).copied().filter(|word| identifier(word))?;
        if name.len() + part.len() > 4096 {
            return None;
        }
        name.push('.');
        name.push_str(part);
        at += 2;
    }
    None
}

fn type_keyword(word: &str) -> bool {
    matches!(word, "class" | "struct" | "interface" | "record" | "enum")
}

fn type_name<'a>(words: &[&'a str], at: usize) -> Option<(usize, &'a str)> {
    let offset = if words.get(at) == Some(&"record") && matches!(words.get(at + 1), Some(&"class" | &"struct")) { 2 } else { 1 };
    let mut index = at + offset;
    if words.get(index) == Some(&"@") {
        index += 1;
    }
    Some((index, words.get(index).copied().filter(|word| word.len() <= 256 && identifier(word))?))
}

/// Generic parameter declarations contain names, optionally with variance,
/// rather than arbitrary type expressions. The token bound also covers broken
/// angle lists, which are not balanced by the ordinary bracket reader.
fn generic_parameters<'a>(words: &[&'a str], open: usize) -> Option<(Vec<&'a str>, usize)> {
    if words.get(open) != Some(&"<") {
        return None;
    }
    let mut names = Vec::new();
    let mut at = open + 1;
    let limit = words.len().min(open + HEADER_MAX);
    while at < limit {
        while words.get(at) == Some(&"[") && at < limit {
            let mut depth = 1usize;
            at += 1;
            while at < limit && depth > 0 {
                match words[at] {
                    "[" => depth += 1,
                    "]" => depth -= 1,
                    _ => {}
                }
                at += 1;
            }
            if depth != 0 {
                return None;
            }
        }
        if matches!(words.get(at), Some(&"in" | &"out")) {
            at += 1;
        }
        if words.get(at) == Some(&"@") {
            at += 1;
        }
        let name = words.get(at).copied().filter(|word| word.len() <= 256 && identifier(word))?;
        names.push(name);
        at += 1;
        match words.get(at) {
            Some(&">") => return Some((names, at + 1)),
            Some(&",") => at += 1,
            _ => return None,
        }
    }
    None
}

/// Suppression is deliberately file-wide: a local declaration may hide an
/// external type even when it appears after a use. This can omit edges outside
/// that declaration's actual scope, but never invents an external dependency.
fn shadowed_names<'a>(words: &[&'a str]) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    let matched = pairs(words);
    for (at, &word) in words.iter().enumerate() {
        if type_keyword(word) && !(at > 0 && matches!(words[at - 1], "record" | "@")) {
            if let Some((name_at, name)) = type_name(words, at) {
                names.insert(name);
                if let Some((parameters, _)) = generic_parameters(words, name_at + 1) {
                    names.extend(parameters);
                }
            }
        } else if word == "<" && at > 0 && identifier(words[at - 1]) {
            let Some((parameters, after)) = generic_parameters(words, at) else { continue };
            let Some(matched) = matched.as_ref() else { continue };
            if words.get(after) != Some(&"(") {
                continue;
            }
            let tail = words.get(matched[after] + 1).copied().unwrap_or("");
            let preceding = at.checked_sub(2).and_then(|index| words.get(index)).copied().unwrap_or("");
            let return_type = (identifier(preceding)
                && !matches!(preceding, "return" | "await" | "throw" | "new" | "yield"))
                || matches!(preceding, ">" | "]" | "?" | "*" | "&" | ")");
            if matches!(tail, "{" | "=>" | "where") || (tail == ";" && return_type) {
                names.extend(parameters);
            }
        }
    }
    names
}

fn facts(source: &str) -> Vec<String> {
    let (text, _) = clean(source);
    let (words, _) = tokens(&text);
    let shadowed = shadowed_names(&words);
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut references = HashSet::new();
    let mut namespaces: Vec<(usize, String)> = Vec::new();
    let mut file_namespace = String::new();
    let mut type_depths = Vec::new();
    let mut depth = 0usize;
    let mut pending_namespace: HashMap<usize, String> = HashMap::new();
    let mut pending_type = HashSet::new();
    let mut ignored = HashSet::new();
    let mut add = |fact: String| {
        if seen.insert(fact.clone()) {
            found.push(fact);
        }
    };
    for (at, &word) in words.iter().enumerate() {
        if word == "{" {
            depth += 1;
            if let Some(name) = pending_namespace.remove(&at) {
                namespaces.push((depth, name));
            }
            if pending_type.remove(&at) {
                type_depths.push(depth);
            }
        } else if word == "}" {
            if namespaces.last().is_some_and(|(level, _)| *level == depth) {
                namespaces.pop();
            }
            if type_depths.last() == Some(&depth) {
                type_depths.pop();
            }
            depth = depth.saturating_sub(1);
        }
        let namespace = namespaces.last().map_or(file_namespace.as_str(), |(_, name)| name.as_str());
        if word == "using" {
            let mut start = at + 1;
            let global = at > 0 && words[at - 1] == "global";
            let direct = words.get(start) == Some(&"static") || words.get(start + 1) == Some(&"=");
            if words.get(start) == Some(&"static") {
                start += 1;
            } else if words.get(start + 1) == Some(&"=") {
                start += 2;
            }
            if let Some((name, end)) = dotted(&words, start) {
                if words.get(end) == Some(&";") {
                    add(format!("{}:{name}", if direct { "d" } else if global { "g" } else { "u" }));
                    ignored.extend(at..=end);
                }
            }
        } else if word == "namespace" && namespaces.len() < 64 {
            if let Some((name, end)) = dotted(&words, at + 1) {
                let name = qualified(namespace, &name);
                if name.len() <= 4096 {
                    if words.get(end) == Some(&"{") {
                        add(format!("n:{name}"));
                        pending_namespace.insert(end, name);
                    } else if words.get(end) == Some(&";") {
                        add(format!("n:{name}"));
                        file_namespace = name;
                    }
                    ignored.extend(at..=end);
                }
            }
        } else if type_keyword(word) && !ignored.contains(&at) && !(at > 0 && words[at - 1] == "@") {
            if let Some((name_at, name)) = type_name(&words, at) {
                // Only namespace-level declarations enter the linker.
                if type_depths.is_empty() {
                    let partial = at > 0 && words[at - 1] == "partial";
                    add(format!("{}:{}", if partial { "p" } else { "t" }, qualified(namespace, name)));
                }
                for (index, &token) in words.iter().enumerate().take(name_at + HEADER_MAX).skip(name_at + 1) {
                    if token == "{" {
                        pending_type.insert(index);
                        break;
                    }
                    if token == ";" {
                        break;
                    }
                }
                // `record class` and `record struct` are one declaration.
                ignored.extend(at..=name_at);
            }
        }
        let qualified_part = at > 0 && matches!(words[at - 1], "." | "?." | ":");
        let qualified_start = identifier(word)
            && (words.get(at + 1) == Some(&".")
                || (word == "global" && words.get(at + 1) == Some(&":") && words.get(at + 2) == Some(&":")));
        if !ignored.contains(&at) && !qualified_part && qualified_start && references.len() < REFERENCES_MAX {
            if let Some((name, _)) = dotted(&words, at) {
                if name.contains('.')
                    && name.rsplit('.').next().is_some_and(|part| part.chars().next().is_some_and(char::is_uppercase))
                    && references.insert(name.clone())
                {
                    add(format!("q:{name}"));
                }
            }
        } else if !ignored.contains(&at)
            && !qualified_part
            && !qualified_start
            && !shadowed.contains(word)
            && word.chars().next().is_some_and(char::is_uppercase)
            && references.len() < REFERENCES_MAX
            && references.insert(word.to_string())
        {
            add(format!("r:{word}"));
        }
    }
    found
}

/// Locate a member's name from its bounded header, skipping attribute lists
/// and generic method arguments. Calls in initializers are never declarations.
fn member_name<'a>(words: &'a [&str], start: usize, end: usize, matched: &[usize]) -> Option<&'a str> {
    if end.saturating_sub(start) > HEADER_MAX {
        return None;
    }
    let mut at = start;
    let mut last = None;
    while at < end {
        match words[at] {
            "[" => at = matched[at].saturating_add(1),
            "=" | "=>" | "return" | "new" | "class" | "struct" | "interface" | "record" | "enum" => return None,
            "(" => {
                let mut name_at = at.checked_sub(1)?;
                if words[name_at] == ">" {
                    let mut depth = 1usize;
                    while name_at > start {
                        name_at -= 1;
                        match words[name_at] {
                            ">" => depth += 1,
                            "<" => {
                                depth -= 1;
                                if depth == 0 {
                                    name_at = name_at.checked_sub(1)?;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let name = words[name_at];
                return (name.len() <= 256 && identifier(name)).then_some(name);
            }
            word if identifier(word) => last = Some(word),
            _ => {}
        }
        at += 1;
    }
    // A body or arrow without parameters is a property, not a field.
    last.filter(|name| name.len() <= 256)
}

/// Function ranges are disjoint. Nested/local functions remain owned by the
/// containing member, and a property's accessor bodies share its name.
fn members(words: &[&str], matched: &[usize]) -> Vec<(usize, usize, String)> {
    let mut ranges = Vec::new();
    let mut types: Vec<(usize, String, usize)> = Vec::new();
    let mut pending: HashMap<usize, String> = HashMap::new();
    let mut at = 0;
    while at < words.len() {
        while types.last().is_some_and(|(end, _, _)| *end < at) {
            types.pop();
            if let Some((_, _, start)) = types.last_mut() {
                *start = at;
            }
        }
        let word = words[at];
        if type_keyword(word) && !(at > 0 && matches!(words[at - 1], "record" | "@")) {
            if let Some((name_at, name)) = type_name(words, at) {
                for (index, &token) in words.iter().enumerate().take(name_at + HEADER_MAX).skip(name_at + 1) {
                    if token == "{" {
                        let full = types.last().map_or_else(|| name.to_string(), |(_, outer, _)| qualified(outer, name));
                        // Avoid quadratic names on hostile nesting.
                        if full.len() <= 256 {
                            pending.insert(index, full);
                        }
                        break;
                    }
                    if token == ";" {
                        break;
                    }
                }
            }
        }
        if let Some(name) = pending.remove(&at) {
            types.push((matched[at], name, at + 1));
        } else if let Some((end, type_name, start)) = types.last_mut() {
            if word == "{" || word == "=>" {
                let name = member_name(words, *start, at, matched);
                let finish = if word == "{" {
                    matched[at]
                } else {
                    let mut cursor = at + 1;
                    while cursor < *end && words[cursor] != ";" {
                        if matches!(words[cursor], "(" | "[" | "{") {
                            cursor = matched[cursor];
                        }
                        cursor += 1;
                    }
                    cursor
                };
                if let Some(name) = name {
                    ranges.push((*start, finish, qualified(type_name, name)));
                }
                *start = finish + 1;
                at = finish;
            } else if word == ";" {
                *start = at + 1;
            } else if matches!(word, "(" | "[") {
                at = matched[at];
            }
        }
        at += 1;
    }
    ranges
}

/// End of a statement, computed backwards without recursive descent.
/// These ends make unbraced and nested statement loops behave like braced ones.
fn statement_ends(words: &[&str], matched: &[usize]) -> Vec<usize> {
    let mut ends = vec![words.len().saturating_sub(1); words.len() + 1];
    for at in (0..words.len()).rev() {
        ends[at] = match words[at] {
            ";" => at,
            "{" => matched[at],
            "for" | "foreach" | "while" | "if" | "using" | "lock" | "fixed" | "switch"
                if words.get(at + 1) == Some(&"(") =>
            {
                let body = matched[at + 1] + 1;
                let mut end = ends[body.min(words.len())];
                if words[at] == "if" && words.get(end + 1) == Some(&"else") {
                    end = ends[(end + 2).min(words.len())];
                }
                end
            }
            "do" => {
                let end = ends[at + 1];
                if words.get(end + 1) == Some(&"while") && words.get(end + 2) == Some(&"(") {
                    (matched[end + 2] + 1).min(words.len().saturating_sub(1))
                } else {
                    end
                }
            }
            "(" | "[" => ends[(matched[at] + 1).min(words.len())],
            _ => ends[at + 1],
        };
    }
    ends
}

fn lambda_start(words: &[&str], matched: &[usize], mut at: usize) -> bool {
    if words.get(at) == Some(&"async") {
        at += 1;
    }
    if words.get(at) == Some(&"delegate") || words.get(at + 1) == Some(&"=>") {
        return true;
    }
    words.get(at) == Some(&"(") && words.get(matched[at] + 1) == Some(&"=>")
}

/// Consider each argument start, not just the first (Aggregate may have a
/// seed before its lambda). Bracket jumps keep nested call chains linear.
fn passes_lambda(words: &[&str], matched: &[usize], start: usize) -> bool {
    let Some(open) = start.checked_sub(1) else { return false };
    let end = matched[open];
    let mut at = start;
    let mut argument_start = true;
    let mut inspected = 0;
    while at < end && inspected < HEADER_MAX {
        if argument_start && lambda_start(words, matched, at) {
            return true;
        }
        argument_start = words[at] == ",";
        if matches!(words[at], "(" | "[" | "{") {
            at = matched[at];
        }
        at += 1;
        inspected += 1;
    }
    false
}

fn measure(source: &str) -> Option<Vec<(String, Shape)>> {
    let (text, complete) = clean(source);
    if !complete {
        return None;
    }
    let (words, lines) = tokens(&text);
    let matched = pairs(&words)?;
    let ranges = members(&words, &matched);
    let ends = statement_ends(&words, &matched);
    let mut starts: HashMap<usize, Vec<(usize, bool)>> = HashMap::new();
    let mut do_tails = HashSet::new();
    for (at, &word) in words.iter().enumerate() {
        if matches!(word, "for" | "foreach" | "while") && words.get(at + 1) == Some(&"(") && !do_tails.contains(&at) {
            let body = matched[at + 1] + 1;
            if body < words.len() {
                starts.entry(body).or_default().push((ends[body], true));
            }
        } else if word == "do" {
            let body = at + 1;
            if body < words.len() {
                let end = ends[body];
                let condition_end = if words.get(end + 1) == Some(&"while") && words.get(end + 2) == Some(&"(") {
                    do_tails.insert(end + 1);
                    matched[end + 2]
                } else {
                    end
                };
                starts.entry(body).or_default().push((condition_end, true));
            }
        } else if word == "("
            && at >= 2
            && words[at - 2] == "."
            && ITERATORS.contains(&words[at - 1])
            && passes_lambda(&words, &matched, at + 1)
        {
            starts.entry(at + 1).or_default().push((matched[at], false));
        }
    }
    let mut recorder = Recorder::new();
    let mut loops: Vec<(usize, bool)> = Vec::new();
    let mut range_at = 0;
    for (at, &word) in words.iter().enumerate() {
        while loops.last().is_some_and(|(end, _)| *end < at) {
            loops.pop();
        }
        if let Some(open) = starts.get(&at) {
            loops.extend(open.iter().copied());
        }
        while ranges.get(range_at).is_some_and(|(_, end, _)| *end < at) {
            range_at += 1;
        }
        let Some((start, end, name)) = ranges.get(range_at) else { continue };
        if at < *start || at > *end {
            continue;
        }
        let before = at.checked_sub(1).and_then(|index| words.get(index)).copied().unwrap_or("");
        let after = words.get(at + 1).copied().unwrap_or("");
        let property = matches!(before, "." | "?.");
        let event = if property && matches!(word, "Contains" | "IndexOf" | "LastIndexOf") && after == "(" && !loops.is_empty() {
            Event::Scan
        } else if !property && word == "await" && after != "foreach" {
            Event::Await
        } else if (word == "?" && ternary(&words, &matched, at))
            || (!property
                && matches!(word, "if" | "for" | "foreach" | "while" | "case" | "catch" | "&&" | "||" | "??"))
        {
            Event::Branch
        } else {
            Event::None
        };
        recorder.record(name, lines[at], loops.len(), event, loops.last().is_some_and(|(_, sequential)| *sequential));
    }
    Some(recorder.finish())
}

/// Only a nearby colon at the same bracket level makes `?` a decision.
/// Nullable types and conditional indexing are not decision points.
fn ternary(words: &[&str], matched: &[usize], at: usize) -> bool {
    if words.get(at + 1) == Some(&"[")
        || (words.get(at + 1).is_some_and(|word| identifier(word))
            && matches!(words.get(at + 2), Some(&"=" | &";" | &"," | &")" | &"=>")))
    {
        return false;
    }
    let mut cursor = at + 1;
    let limit = words.len().min(at + 64);
    while cursor < limit {
        match words[cursor] {
            ":" => return words.get(cursor + 1) != Some(&":") && words.get(cursor.wrapping_sub(1)) != Some(&":"),
            ";" | "}" | ")" | "]" | "{" | "?" => return false,
            "(" | "[" => cursor = matched[cursor],
            _ => {}
        }
        cursor += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::{self, Limits};
    use std::time::Instant;

    fn shape(source: &str, name: &str) -> Shape {
        measure(source).expect("balanced").into_iter().find(|(found, _)| found == name).expect("member").1
    }

    #[test]
    fn import_and_declaration_forms_are_deduplicated() {
        let facts = CSharp.facts(br#"
global using Alpha.Common;
using Alpha.Common;
using static Alpha.Tools.Helper;
using Alias = Alpha.Types.Widget;
using Alpha.Common;
namespace Alpha.Root;
public partial class Box<T> { Widget field; }
public struct Value {}
public interface Contract {}
public record class Entry<T>();
public enum Choice { One }
namespace Child { record Item; }
"#);
        for fact in [
            "g:Alpha.Common", "u:Alpha.Common", "d:Alpha.Tools.Helper", "d:Alpha.Types.Widget",
            "n:Alpha.Root", "p:Alpha.Root.Box", "t:Alpha.Root.Value", "t:Alpha.Root.Contract",
            "t:Alpha.Root.Entry", "t:Alpha.Root.Choice", "n:Alpha.Root.Child", "t:Alpha.Root.Child.Item", "r:Widget",
        ] {
            assert!(facts.iter().any(|found| found == fact), "{fact}: {facts:?}");
        }
        assert_eq!(facts.iter().filter(|fact| *fact == "u:Alpha.Common").count(), 1);
        assert!(!facts.iter().any(|fact| fact == "t:Alpha.Root.class"));
    }

    #[test]
    fn comments_literals_resources_and_similar_words_are_not_imports() {
        let facts = CSharp.facts(br####"
// using Bad.Comment;
/* namespace Bad { class Fake {} } */
class Holder {
 void Run() {
   using (var item = Open()) {}
   using var other = Open();
   var text = "using Bad.String;";
   var verbatim = @"using Bad.Verbatim; ""{""";
   var interpolated = $"using Bad.Template; {name}";
   var raw = """using Bad.Raw; {{{""";
   char c = '}';
   reusing Thing;
 }
}
#region using Bad.Directive;
"####);
        assert!(!facts.iter().any(|fact| fact.starts_with("u:") || fact.contains("Bad")), "{facts:?}");
    }

    #[test]
    fn measures_members_local_functions_loops_scans_and_awaits() {
        let source = r#"
class Depot {
 public Depot() { Prepare(); }
 public async Task Fetch() {
   void Local() { if (ready) Notify(); }
   for (;;) {
     foreach (var item in items) {
       if (items.Contains(item)) await Send(item);
     }
   }
 }
 public int Count => items.Where(x => x.Active).Count();
 public int Value { get { return ready ? first : second; } set { Save(value); } }
 public void Still() => Save();
 class Nested { public void Work<T>(T item) { while (ready) Tick(); } }
}
"#;
        let all = measure(source).unwrap();
        let names: Vec<_> = all.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["Depot.Depot", "Depot.Fetch", "Depot.Count", "Depot.Value", "Depot.Still", "Depot.Nested.Work"]);
        let fetch = shape(source, "Depot.Fetch");
        assert_eq!((fetch.depth, fetch.awaits, fetch.seq_await, fetch.branches), (3, 1, 1, 4));
        assert_eq!(shape(source, "Depot.Count").depth, 1);
        assert_eq!(shape(source, "Depot.Value").branches, 1);
        assert_eq!(shape(source, "Depot.Nested.Work").depth, 1);
    }

    #[test]
    fn callback_iteration_requires_a_lambda_and_is_not_sequential() {
        let source = r#"
class C {
 async Task Run() {
   rows.Select(async x => { await Send(x); return rows.Where(y => rows.Contains(y)); });
   rows.Find(value);
   rows.ForEach(delegate(Item x) { await Send(x); });
   rows.Select((x, y) => { await Send(x); return x; });
   await foreach (var x in stream) { await Send(x); }
 }
}
"#;
        let result = shape(source, "C.Run");
        assert_eq!((result.depth, result.awaits, result.seq_await), (3, 4, 1));
    }

    #[test]
    fn do_while_and_unbraced_loops_are_one_iteration_each() {
        let source = "class C { void M() { do { await Send(); } while (ready); for (;;) while (ready) await Send(); } }";
        let result = shape(source, "C.M");
        assert_eq!((result.depth, result.awaits, result.seq_await, result.branches), (2, 2, 2, 3));
    }

    #[test]
    fn qualified_references_never_become_bare_references() {
        let facts = CSharp.facts(b"using Lib; class Use { Other.Widget value; Missing.Widget other; global::Other.Widget third; }");
        assert!(facts.iter().any(|fact| fact == "q:Other.Widget"), "{facts:?}");
        assert!(facts.iter().any(|fact| fact == "q:Missing.Widget"), "{facts:?}");
        assert!(!facts.iter().any(|fact| fact == "r:Widget" || fact == "r:Other" || fact == "r:Missing"), "{facts:?}");
        assert_eq!(CSharp.version(), 2);
    }

    #[test]
    fn declarations_and_generic_parameters_suppress_bare_references() {
        for source in [
            "using Lib; class Use { class Widget {} Widget value; }",
            "using Lib; class Use { Widget value; } class Widget {}",
            "using Lib; class Use<Widget> { Widget value; }",
            "using Lib; class Use { void M<Widget>(Widget value) {} }",
            "using Lib; interface Use { void M<Widget>(Widget value); }",
            "using Lib; class Use { void M() { void Local<Widget>(Widget value) {} } }",
            "using Lib; interface Use<out Widget> { Widget Get(); }",
            "using Lib; class Use<[Marker] Widget> { Widget value; }",
            "using Lib; class Use { void M<[Marker] Widget>(Widget value) {} }",
            "using Lib; class Use<@Widget> { Widget value; }",
            "using Lib; class Use { class @Widget {} Widget value; }",
        ] {
            let facts = CSharp.facts(source.as_bytes());
            assert!(!facts.iter().any(|fact| fact == "r:Widget"), "{source}: {facts:?}");
        }
        // Explicit qualifications still refer to the external type.
        assert!(CSharp.facts(b"class Use<Widget> { Other.Widget value; }").iter().any(|fact| fact == "q:Other.Widget"));
    }

    #[test]
    fn do_while_condition_retains_loop_depth_and_sequential_awaits() {
        let source = "class C { void F() { do {} while (items.Contains(x)); } }";
        let result = shape(source, "C.F");
        assert_eq!((result.depth, result.branches), (2, 1));
        let source = "class C { async Task F() { do { do {} while (items.Contains(x)); } while (await Next()); await Outside(); } }";
        let result = shape(source, "C.F");
        assert_eq!((result.depth, result.awaits, result.seq_await, result.branches), (3, 1, 1, 2));
        let source = "class C { void F() { do Tick(); while (items.IndexOf(x) >= 0); items.Contains(x); } }";
        assert_eq!(shape(source, "C.F").depth, 2);
    }

    #[test]
    fn incomplete_comments_and_every_literal_kind_are_unread() {
        for tail in [
            "/*", "/* unfinished *", "\"unfinished", "'unfinished", "@\"unfinished", "@\"escaped \"\"",
            "$\"unfinished {value}", "$@\"unfinished {value}", "\"\"\"unfinished", "\"\"\"\"unfinished\"\"\"",
            "$\"expression {Format(\"unfinished", "$\"expression {value /* unfinished",
            "\"not allowed\nacross lines\"", "'\n'", "\"backslash\\\nnewline\"",
        ] {
            let source = format!("class C {{ void F() {{}} }}\n{tail}");
            assert!(measure(&source).is_none(), "{source}");
        }
        for tail in ["// valid EOF comment", "/* closed */", "\"closed\"", "@\"closed \"\" \"", "\"\"\"closed\"\"\""] {
            assert!(measure(&format!("class C {{ void F() {{}} }}\n{tail}")).is_some(), "{tail}");
        }
    }

    #[test]
    fn tricky_literals_balance_and_calls_are_not_members() {
        let source = r####"
#if NOT_EVALUATED
class C {
 Item field = Build();
 string text = """} ] ) await for using Bad;""";
 public void M() {
   // if ( [ {
   var a = @"} "" await for (";
   var b = $@"{{ {name} }}";
   var c = @$"({name})";
   var d = $"{{{name}}}";
   var nested = $"prefix {Format(") } using Hidden;", $"{Call("}")}")} suffix";
   var nestedVerbatim = $@"prefix {Format(@"} "" [")} suffix";
   var e = '\u007d';
   /* } ( */ if (ready && other || fallback ?? false) Send();
   int? value = null;
   var v = item?.Name;
   var x = array?[index];
 }
}
#endif
"####;
        let all = measure(source).unwrap();
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(shape(source, "C.M").branches, 4);
        assert!(measure("class C { void M() { return (value; } }").is_none());
        assert!(measure("class C {} ]").is_none());
        assert!(measure("class C { void M() {}").is_none());
        assert!(shape::compare_with(measure, Some(source), source, Limits::default()).unwrap().is_empty());
    }

    #[test]
    fn every_callback_name_accepts_supported_lambda_forms() {
        for name in ITERATORS {
            for lambda in ["x => await Send(x)", "(x, y) => await Send(x)", "async x => await Send(x)", "delegate(Item x) { await Send(x); }"] {
                let source = format!("class C {{ async Task M() {{ items.{name}({lambda}); }} }}");
                let result = shape(&source, "C.M");
                assert_eq!((result.depth, result.awaits, result.seq_await), (1, 1, 0), "{source}");
            }
            let source = format!("class C {{ void M() {{ items.{name}(predicate); }} }}");
            assert_eq!(shape(&source, "C.M").depth, 0, "{source}");
        }
        let result = shape("class C { async Task M() { items.Aggregate(seed, async (acc, item) => { await Send(item); }); } }", "C.M");
        assert_eq!((result.depth, result.awaits, result.seq_await), (1, 1, 0));
    }

    #[test]
    fn reference_facts_have_a_hard_cap_and_input_need_not_be_utf8() {
        let mut source = String::new();
        for index in 0..3000 {
            source.push_str(&format!("Candidate{index};"));
        }
        let facts = CSharp.facts(source.as_bytes());
        assert_eq!(facts.iter().filter(|fact| fact.starts_with("r:")).count(), REFERENCES_MAX);
        assert!(CSharp.facts(b"\xffusing Lib; \xfe class A {}").iter().any(|fact| fact == "u:Lib"));
    }

    #[test]
    fn hostile_inputs_are_bounded() {
        for (name, unit) in [
            ("brackets", "["), ("unterminated-string", "\"abc\\"), ("comment-openers", "/*"),
            ("using-keyword", "using "), ("deep-loops", "while(x){"),
        ] {
            let measured = unit.repeat(1_000_000 / unit.len());
            let start = Instant::now();
            let _ = CSharp.measure(&measured);
            let elapsed = start.elapsed();
            eprintln!("C# measure {name} {} bytes: {elapsed:?}", measured.len());
            assert!(elapsed.as_secs() < 15);
            let scanned = unit.repeat(8_000_000 / unit.len());
            let start = Instant::now();
            let _ = CSharp.facts(scanned.as_bytes());
            let elapsed = start.elapsed();
            eprintln!("C# facts {name} {} bytes: {elapsed:?}", scanned.len());
            assert!(elapsed.as_secs() < 30);
        }
        let source = format!("class C {{ void M() {{ {} {} }} }}", "while(x){".repeat(99_990), "}".repeat(99_990));
        let start = Instant::now();
        assert_eq!(shape(&source, "C.M").depth, 99_990);
        eprintln!("C# measure balanced nested loops {} bytes: {:?}", source.len(), start.elapsed());
        assert!(start.elapsed().as_secs() < 15);
        let source = format!("class C {{ void {}() {{ {} }} }}", "Long".repeat(125_000), "x;".repeat(249_990));
        let start = Instant::now();
        assert!(measure(&source).expect("balanced").is_empty());
        eprintln!("C# measure oversized member name {} bytes: {:?}", source.len(), start.elapsed());
        assert!(start.elapsed().as_secs() < 15);
    }
}
