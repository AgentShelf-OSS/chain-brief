//! Lua imports and block-based cost shapes. No source is executed.

use std::collections::{HashMap, HashSet};

use crate::lang::{folder, join, normal, Language, World};
use crate::shape::{Event, Recorder, Shape};

pub struct Lua;

impl Language for Lua {
    fn name(&self) -> &'static str {
        "lua"
    }
    fn suffixes(&self) -> &'static [&'static str] {
        &[".lua"]
    }

    fn version(&self) -> u32 {
        2
    }

    fn facts(&self, data: &[u8]) -> Vec<String> {
        let source = String::from_utf8_lossy(data);
        let (tokens, _) = lex(&source);
        let rebound = rebound_imports(&tokens);
        let mut seen = HashSet::new();
        let mut facts = Vec::new();
        for (at, token) in tokens.iter().enumerate() {
            if token.literal
                || at
                    .checked_sub(1)
                    .and_then(|i| tokens.get(i))
                    .is_some_and(|t| matches!(t.text, "." | ":"))
            {
                continue;
            }
            let (tag, argument, parenthesized) = match token.text {
                "require" | "dofile" | "loadfile"
                    if import_number(token.text).is_some_and(|number| !rebound[number]) =>
                {
                    let mut argument = at + 1;
                    if text(&tokens, argument) == "(" {
                        argument += 1;
                    }
                    (
                        if token.text == "require" { "m:" } else { "p:" },
                        argument,
                        text(&tokens, at + 1) == "(",
                    )
                }
                "pcall"
                    if !rebound[0]
                        && !rebound[3]
                        && text(&tokens, at + 1) == "("
                        && text(&tokens, at + 2) == "require"
                        && text(&tokens, at + 3) == "," =>
                {
                    ("m:", at + 4, true)
                }
                _ => continue,
            };
            if let Some(value) = tokens
                .get(argument)
                .filter(|t| t.literal && !t.text.is_empty())
            {
                // Expressions starting with a literal are not literal arguments.
                if parenthesized && !matches!(text(&tokens, argument + 1), ")" | ",") {
                    continue;
                }
                if !parenthesized
                    && matches!(
                        text(&tokens, argument + 1),
                        ".." | "+"
                            | "-"
                            | "*"
                            | "/"
                            | "%"
                            | "^"
                            | "."
                            | ":"
                            | "["
                            | "("
                            | "and"
                            | "or"
                    )
                {
                    continue;
                }
                let fact = format!("{tag}{}", value.text);
                if seen.insert(fact.clone()) {
                    facts.push(fact);
                }
            }
        }
        facts
    }

    fn link(&self, world: &World, mine: &[usize]) -> Vec<(usize, usize)> {
        let mut paths = HashMap::new();
        let mut endings: HashMap<String, Option<usize>> = HashMap::new();
        for &number in mine {
            let Some(file) = world.files.get(number) else {
                continue;
            };
            paths.insert(file.path, number);
            // Index each suffix once, rather than searching every file per import.
            let mut starts = vec![0];
            starts.extend(file.path.match_indices('/').map(|(at, _)| at + 1));
            for start in starts {
                if let Some(suffix) = file.path.get(start..) {
                    endings
                        .entry(suffix.to_string())
                        .and_modify(|value| *value = None)
                        .or_insert(Some(number));
                }
            }
        }
        let mut edges = Vec::new();
        for &number in mine {
            let Some(file) = world.files.get(number) else {
                continue;
            };
            for fact in file.facts {
                let target = if let Some(path) = fact.strip_prefix("p:") {
                    if path.starts_with('/') {
                        None
                    } else {
                        let root = paths.get(normal(path).as_str()).copied();
                        let relative = paths
                            .get(normal(&join(folder(file.path), path)).as_str())
                            .copied();
                        match (root, relative) {
                            (Some(a), Some(b)) if a != b => None,
                            (a, b) => a.or(b),
                        }
                    }
                } else if let Some(module) = fact.strip_prefix("m:") {
                    if module.is_empty()
                        || module.split(['.', '/']).any(|part| {
                            part.is_empty()
                                || !part
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                        })
                    {
                        continue;
                    }
                    let stem = module.replace('.', "/");
                    let candidates = [format!("{stem}.lua"), format!("{stem}/init.lua")];
                    let mut ancestor = folder(file.path);
                    let mut found = None;
                    loop {
                        for root in [
                            ancestor.to_string(),
                            join(ancestor, "lua"),
                            join(ancestor, "src"),
                            join(ancestor, "lib"),
                        ] {
                            found = candidates.iter().find_map(|candidate| {
                                paths.get(join(&root, candidate).as_str()).copied()
                            });
                            if found.is_some() {
                                break;
                            }
                        }
                        if found.is_some() || ancestor.is_empty() {
                            break;
                        }
                        ancestor = folder(ancestor);
                    }
                    found.or_else(|| {
                        let a = endings.get(&candidates[0]);
                        let b = endings.get(&candidates[1]);
                        match (a, b) {
                            (Some(Some(number)), None) | (None, Some(Some(number))) => {
                                Some(*number)
                            }
                            (Some(Some(a)), Some(Some(b))) if a == b => Some(*a),
                            _ => None,
                        }
                    })
                } else {
                    None
                };
                if let Some(target) = target {
                    edges.push((number, target));
                }
            }
        }
        edges
    }

    fn measure(&self, source: &str) -> Option<Vec<(String, Shape)>> {
        measure(source)
    }

    fn tests(&self) -> &'static [&'static str] {
        &[
            "**/*_spec.lua",
            "**/*_test.lua",
            "**/test_*.lua",
            "**/spec/**/*.lua",
            "**/tests/**/*.lua",
            "**/test/**/*.lua",
        ]
    }
}

fn import_number(name: &str) -> Option<usize> {
    match name {
        "require" => Some(0),
        "dofile" => Some(1),
        "loadfile" => Some(2),
        "pcall" => Some(3),
        _ => None,
    }
}

/// Any binding suppresses that import helper for the whole file. Scopes and
/// execution order cannot be proven here, so missing an edge is safer than
/// attributing an arbitrary local function to a repository file.
fn rebound_imports(tokens: &[Token<'_>]) -> [bool; 4] {
    let mut rebound = [false; 4];
    let mut header = false;
    let mut parameters = false;
    let mut openings = Vec::new();
    let mut closed = HashMap::new();
    for (at, token) in tokens.iter().enumerate() {
        if token.literal {
            continue;
        }
        let current = token.text;
        let before = at.checked_sub(1).map_or("", |i| text(tokens, i));
        match current {
            "(" | "[" => openings.push((current, at)),
            ")" | "]" => {
                if let Some((open, start)) = openings.pop() {
                    if matches!((open, current), ("(", ")") | ("[", "]")) {
                        closed.insert(at, start);
                    }
                }
            }
            _ => {}
        }
        if current == "function" && !matches!(before, "." | ":") {
            header = true;
            parameters = false;
            if text(tokens, at + 2) == "(" {
                if let Some(number) = import_number(text(tokens, at + 1)) {
                    rebound[number] = true;
                }
            }
            continue;
        }
        if header {
            if current == "(" {
                header = false;
                parameters = true;
                continue;
            }
            if !word_name(current) && !matches!(current, "." | ":") {
                header = false;
            }
        } else if parameters {
            if current == ")" {
                parameters = false;
            } else if let Some(number) = import_number(current) {
                rebound[number] = true;
            } else if !word_name(current) && !matches!(current, "," | "...") {
                parameters = false;
            }
        }
        if matches!(current, "local" | "for") {
            let mut next = at + 1;
            while word_name(text(tokens, next)) && text(tokens, next) != "function" {
                if let Some(number) = import_number(text(tokens, next)) {
                    rebound[number] = true;
                }
                if text(tokens, next + 1) != "," {
                    break;
                }
                next += 2;
            }
        }
        if current == "=" && !matches!(before, "=" | "<" | ">" | "~") && text(tokens, at + 1) != "="
        {
            mark_assignment(tokens, at, &closed, &mut rebound);
        }
    }
    rebound
}

/// Skip property/index/call selectors in constant time per selector. The matched
/// brackets avoid rescanning index expressions for each enclosing assignment.
fn mark_assignment(
    tokens: &[Token<'_>],
    mut end: usize,
    closed: &HashMap<usize, usize>,
    rebound: &mut [bool; 4],
) {
    loop {
        let mut direct = true;
        let base = loop {
            let Some(last) = end.checked_sub(1) else {
                return;
            };
            let current = text(tokens, last);
            if matches!(current, "]" | ")") {
                let Some(&start) = closed.get(&last) else {
                    return;
                };
                let preceding = start.checked_sub(1).map_or("", |at| text(tokens, at));
                if current == ")" && !word_name(preceding) && !matches!(preceding, ")" | "]") {
                    break start;
                }
                end = start;
                direct = false;
                continue;
            }
            if !word_name(current) {
                return;
            }
            if last
                .checked_sub(1)
                .is_some_and(|before| matches!(text(tokens, before), "." | ":"))
            {
                end = last - 1;
                direct = false;
                continue;
            }
            if direct {
                if let Some(number) = import_number(current) {
                    rebound[number] = true;
                }
            }
            break last;
        };
        let Some(comma) = base.checked_sub(1).filter(|&at| text(tokens, at) == ",") else {
            return;
        };
        end = comma;
    }
}

struct Token<'a> {
    text: &'a str,
    literal: bool,
    line: u32,
}

fn text<'a>(tokens: &[Token<'a>], at: usize) -> &'a str {
    tokens
        .get(at)
        .map_or("", |token| if token.literal { "" } else { token.text })
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 128
}

/// Recognise a long quote without repeatedly searching the remaining file.
fn long_open(bytes: &[u8], at: usize) -> Option<(usize, usize)> {
    if bytes.get(at) != Some(&b'[') {
        return None;
    }
    let mut end = at + 1;
    while bytes.get(end) == Some(&b'=') {
        end += 1;
    }
    (bytes.get(end) == Some(&b'[')).then_some((end + 1, end - at - 1))
}

fn long_end(bytes: &[u8], mut at: usize, equals: usize) -> Option<(usize, usize)> {
    while at < bytes.len() {
        if bytes.get(at) != Some(&b']') {
            at += 1;
            continue;
        }
        let start = at;
        at += 1;
        while bytes.get(at) == Some(&b'=') {
            at += 1;
        }
        if at - start - 1 == equals && bytes.get(at) == Some(&b']') {
            return Some((start, at + 1));
        }
    }
    None
}

/// Keep literals separate from code, preserving line numbers and invalid-quote state.
fn lex(source: &str) -> (Vec<Token<'_>>, bool) {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut at = 0;
    let mut line = 1u32;
    let mut valid = true;
    while let Some(&byte) = bytes.get(at) {
        if byte.is_ascii_whitespace() {
            if byte == b'\n' {
                line = line.saturating_add(1);
            }
            at += 1;
            continue;
        }
        let start = at;
        let first_line = line;
        let comment = bytes.get(at..at + 2) == Some(b"--");
        if comment {
            at += 2;
        }
        if let Some((content, equals)) = long_open(bytes, at) {
            let ending = long_end(bytes, content, equals);
            let (end, after) = ending.unwrap_or((bytes.len(), bytes.len()));
            valid &= ending.is_some();
            line = line
                .saturating_add(bytes[start..after].iter().filter(|&&b| b == b'\n').count() as u32);
            if !comment {
                let content = source.get(content..end).unwrap_or("");
                let value = content
                    .strip_prefix("\r\n")
                    .or_else(|| content.strip_prefix("\n\r"))
                    .or_else(|| content.strip_prefix('\n'))
                    .or_else(|| content.strip_prefix('\r'))
                    .unwrap_or(content);
                tokens.push(Token {
                    text: value,
                    literal: true,
                    line: first_line,
                });
            }
            at = after;
        } else if comment {
            while at < bytes.len() && bytes.get(at) != Some(&b'\n') {
                at += 1;
            }
        } else if matches!(byte, b'\'' | b'"') {
            at += 1;
            let content = at;
            let mut escaped = false;
            while at < bytes.len() && bytes.get(at) != Some(&byte) {
                if bytes.get(at) == Some(&b'\\') {
                    escaped = true;
                    at += 1;
                    if bytes.get(at) == Some(&b'z') {
                        at += 1;
                        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                            if bytes.get(at) == Some(&b'\n') {
                                line = line.saturating_add(1);
                            }
                            at += 1;
                        }
                        continue;
                    }
                    if bytes.get(at..at + 2) == Some(b"\r\n") {
                        line = line.saturating_add(1);
                        at += 2;
                        continue;
                    }
                    if bytes.get(at) == Some(&b'\n') {
                        line = line.saturating_add(1);
                    }
                    at = (at + 1).min(bytes.len());
                } else {
                    if bytes.get(at) == Some(&b'\n') {
                        valid = false;
                        line = line.saturating_add(1);
                    }
                    at += 1;
                }
            }
            let closed = bytes.get(at) == Some(&byte);
            valid &= closed;
            tokens.push(Token {
                text: if escaped {
                    ""
                } else {
                    source.get(content..at).unwrap_or("")
                },
                literal: true,
                line: first_line,
            });
            if closed {
                at += 1;
            }
        } else {
            at += 1;
            if byte.is_ascii_digit()
                || byte == b'.' && bytes.get(at).is_some_and(u8::is_ascii_digit)
            {
                while let Some(&next) = bytes.get(at) {
                    if next.is_ascii_alphanumeric()
                        || next == b'_'
                        || next == b'.' && bytes.get(at + 1) != Some(&b'.')
                        || matches!(next, b'+' | b'-')
                            && bytes
                                .get(at.wrapping_sub(1))
                                .is_some_and(|b| matches!(b, b'e' | b'E' | b'p' | b'P'))
                    {
                        at += 1;
                    } else {
                        break;
                    }
                }
            } else if word(byte) {
                while bytes.get(at).is_some_and(|&b| word(b)) {
                    at += 1;
                }
            } else if byte == b'.' {
                while at < start + 3 && bytes.get(at) == Some(&b'.') {
                    at += 1;
                }
            } else if byte == b':' && bytes.get(at) == Some(&b':') {
                at += 1;
            }
            tokens.push(Token {
                text: source.get(start..at).unwrap_or(""),
                literal: false,
                line: first_line,
            });
        }
    }
    (tokens, valid)
}

#[derive(Clone, Copy, PartialEq)]
enum Block {
    Function(bool),
    If(bool),
    Loop(bool),
    Repeat,
    Do,
}

struct Bracket {
    close: &'static str,
    iterator: bool,
    table: String,
}

/// An until condition keeps its repeat loop open until its expression ends.
struct Until {
    brackets: usize,
    blocks: usize,
    operand: bool,
}

fn condition_token(token: &Token<'_>, condition: &mut Until) -> bool {
    let value = token.text;
    // A literal after an expression is Lua's shorthand string-argument call.
    if token.literal && !condition.operand {
        return true;
    }
    if !token.literal
        && matches!(
            value,
            "and"
                | "or"
                | "+"
                | "-"
                | "*"
                | "/"
                | "%"
                | "^"
                | ".."
                | "<"
                | ">"
                | "="
                | "~"
                | "&"
                | "|"
                | "."
                | ":"
        )
    {
        condition.operand = true;
        return true;
    }
    if !token.literal && matches!(value, "not" | "#") && condition.operand {
        return true;
    }
    if !token.literal && matches!(value, "(" | "[" | "{") {
        condition.operand = false;
        return true;
    }
    let atom = token.literal
        || value.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || value == "..."
        || value.starts_with('.') && value.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
        || word_name(value)
            && !matches!(
                value,
                "end"
                    | "until"
                    | "else"
                    | "elseif"
                    | "then"
                    | "do"
                    | "local"
                    | "return"
                    | "break"
                    | "goto"
                    | "if"
                    | "for"
                    | "while"
                    | "repeat"
            );
    if condition.operand && atom {
        condition.operand = false;
        return true;
    }
    false
}

fn iterator(tokens: &[Token<'_>], at: usize) -> bool {
    let name = at.checked_sub(1).map_or("", |i| text(tokens, i));
    let separator = at.checked_sub(2).map_or("", |i| text(tokens, i));
    let receiver = at.checked_sub(3).map_or("", |i| text(tokens, i));
    matches!(
        name,
        "map"
            | "filter"
            | "each"
            | "forEach"
            | "reduce"
            | "find"
            | "any"
            | "all"
            | "tbl_map"
            | "tbl_filter"
    ) || matches!(name, "sort" | "foreach" | "foreachi") && separator == "." && receiver == "table"
        || name == "gsub" && (separator == ":" || separator == "." && receiver == "string")
}

/// Read dotted names in a bounded local window; oversized declarations stay unnamed.
fn name_before(tokens: &[Token<'_>], end: usize) -> String {
    let mut start = end;
    let floor = end.saturating_sub(4096);
    while start > floor && word_name(text(tokens, start - 1)) {
        start -= 1;
        if start >= 2 && matches!(text(tokens, start - 1), "." | ":") {
            start -= 1;
        } else {
            break;
        }
    }
    if start == floor && floor != 0 {
        return String::new();
    }
    (start..end)
        .map(|i| {
            if text(tokens, i) == ":" {
                "."
            } else {
                text(tokens, i)
            }
        })
        .collect()
}

fn word_name(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && value.bytes().all(word)
}

fn measure(source: &str) -> Option<Vec<(String, Shape)>> {
    let (tokens, valid) = lex(source);
    if !valid {
        return None;
    }
    let mut recorder = Recorder::new();
    let mut blocks = Vec::new();
    let mut brackets: Vec<Bracket> = Vec::new();
    let mut loops = Vec::new();
    let mut owner = String::new();
    let mut functions = 0usize;
    let mut conditions: Vec<Until> = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        let current = if token.literal { "" } else { token.text };
        let before = at.checked_sub(1).map_or("", |i| text(&tokens, i));
        let after = text(&tokens, at + 1);
        let property = matches!(before, "." | ":");
        while conditions.last().is_some_and(|condition| {
            condition.brackets == brackets.len() && condition.blocks == blocks.len()
        }) {
            let condition = conditions.last_mut()?;
            if condition_token(token, condition) {
                break;
            }
            if condition.operand {
                return None;
            }
            conditions.pop();
            loops.pop();
        }
        let mut callback = false;
        if current == "function" && !property {
            if functions == 0 {
                let mut end = at + 1;
                while end < tokens.len().min(at + 4096)
                    && (word_name(text(&tokens, end)) || matches!(text(&tokens, end), "." | ":"))
                {
                    end += 1;
                }
                owner = if text(&tokens, end) == "(" && end > at + 1 {
                    (at + 1..end)
                        .map(|i| {
                            if text(&tokens, i) == ":" {
                                "."
                            } else {
                                text(&tokens, i)
                            }
                        })
                        .collect()
                } else if before == "=" {
                    let name = name_before(&tokens, at.saturating_sub(1));
                    if !name.contains('.') {
                        brackets
                            .last()
                            .filter(|b| b.close == "}" && !b.table.is_empty())
                            .map_or(name.clone(), |b| format!("{}.{}", b.table, name))
                    } else {
                        name
                    }
                } else {
                    String::new()
                };
            }
            callback = after == "(" && before != "=" && brackets.last().is_some_and(|b| b.iterator);
        }
        let event = if !property
            && matches!(
                current,
                "if" | "elseif" | "for" | "while" | "repeat" | "and" | "or"
            ) {
            Event::Branch
        } else if !loops.is_empty()
            && after == "("
            && (matches!(current, "find" | "match")
                && (before == ":" || before == "." && at >= 2 && text(&tokens, at - 2) == "string")
                || current == "contains"
                    && at >= 2
                    && text(&tokens, at - 2) == "table"
                    && before == "."
                || current == "tbl_contains")
        {
            Event::Scan
        } else {
            Event::None
        };
        recorder.record(
            &owner,
            token.line,
            loops.len(),
            event,
            loops.last() == Some(&true),
        );
        if token.literal || property {
            continue;
        }
        match current {
            "function" => {
                functions += 1;
                blocks.push(Block::Function(callback));
                if callback {
                    loops.push(false);
                }
            }
            "if" => blocks.push(Block::If(true)),
            "elseif" => match blocks.last_mut()? {
                Block::If(pending) if !*pending => *pending = true,
                _ => return None,
            },
            "else" => {
                if !matches!(blocks.last(), Some(Block::If(false))) {
                    return None;
                }
            }
            "then" => match blocks.last_mut()? {
                Block::If(pending) if *pending => *pending = false,
                _ => return None,
            },
            "for" | "while" => {
                blocks.push(Block::Loop(true));
                loops.push(true);
            }
            "repeat" => {
                blocks.push(Block::Repeat);
                loops.push(true);
            }
            "do" => {
                if let Some(Block::Loop(pending)) =
                    blocks.last_mut().filter(|b| matches!(b, Block::Loop(true)))
                {
                    *pending = false;
                } else {
                    blocks.push(Block::Do);
                }
            }
            "end" => match blocks.pop()? {
                Block::Function(iteration) => {
                    if iteration {
                        loops.pop();
                    }
                    functions = functions.checked_sub(1)?;
                    if functions == 0 {
                        owner.clear();
                    }
                }
                Block::Loop(false) => {
                    loops.pop();
                }
                Block::If(false) | Block::Do => {}
                _ => return None,
            },
            "until" => {
                if blocks.pop()? != Block::Repeat {
                    return None;
                }
                conditions.push(Until {
                    brackets: brackets.len(),
                    blocks: blocks.len(),
                    operand: true,
                });
            }
            "(" | "[" | "{" => {
                let table = if current == "{" && before == "=" {
                    name_before(&tokens, at.saturating_sub(1))
                } else {
                    String::new()
                };
                brackets.push(Bracket {
                    close: match current {
                        "(" => ")",
                        "[" => "]",
                        _ => "}",
                    },
                    iterator: current == "("
                        && (iterator(&tokens, at)
                            || matches!(before, "(" | ",")
                                && brackets.last().is_some_and(|bracket| bracket.iterator)),
                    table,
                });
            }
            ")" | "]" | "}" => {
                if brackets.pop()?.close != current {
                    return None;
                }
            }
            _ => {}
        }
    }
    if !blocks.is_empty()
        || !brackets.is_empty()
        || conditions.iter().any(|condition| condition.operand)
    {
        return None;
    }
    Some(recorder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::{compare_with, Limits};
    use std::time::{Duration, Instant};

    fn shape(source: &str, name: &str) -> Shape {
        measure(source)
            .expect("balanced")
            .into_iter()
            .find(|(found, _)| found == name)
            .expect("named function")
            .1
    }

    #[test]
    fn imports_have_literal_arguments_and_first_seen_order() {
        assert_eq!(
            Lua.facts(
                br#"
require("a.b"); require "c.d"; require 'e.f'; require [[g.h]]
require("i/j"); pcall(require, "k.l"); dofile("path.lua"); loadfile("more.lua")
require [==[long.name]==]; require("a.b")
"#
            ),
            [
                "m:a.b",
                "m:c.d",
                "m:e.f",
                "m:g.h",
                "m:i/j",
                "m:k.l",
                "p:path.lua",
                "p:more.lua",
                "m:long.name"
            ]
        );
    }

    #[test]
    fn lookalikes_comments_strings_and_dynamic_arguments_do_not_import() {
        assert!(Lua
            .facts(
                br#"
-- require("bad")
--[[ require "bad" ]]
--[==[ dofile("bad.lua") ]==]
local x = "require 'bad'"; local y = [=[require("bad")]=]
prerequire("bad"); object.require("bad"); object:require("bad")
require(name); pcall(other, "bad"); require("a" .. suffix)
require "b" .. suffix; require("escaped\046name")
"#
            )
            .is_empty());
    }

    #[test]
    fn rebound_import_helpers_are_suppressed_for_the_whole_file() {
        for name in ["require", "dofile", "loadfile"] {
            for binding in [
                format!("local {name} = proxy"),
                format!("{name} = proxy"),
                format!("local function {name}(x) return x end"),
                format!("function {name}(x) return x end"),
                format!("local function use(first, {name}, last) return first end"),
                format!("local unrelated, {name}"),
                format!("{name}, unrelated = proxy, proxy"),
                format!("unrelated, {name} = proxy, proxy"),
                format!("{name}, object.field = proxy, proxy"),
                format!("{name}, object[key] = proxy, proxy"),
                format!("{name}, factory()[key].field = proxy, proxy"),
                format!("{name}, (object).field = proxy, proxy"),
                format!("for unrelated, {name} in pairs(values) do end"),
            ] {
                let source = format!(
                    "{name}('hidden'); {binding}; {name}('hidden'); pcall({name}, 'hidden')"
                );
                assert!(Lua.facts(source.as_bytes()).is_empty(), "{source}");
            }
        }
        assert!(Lua
            .facts(b"pcall = proxy; pcall(require, 'hidden')")
            .is_empty());
        assert_eq!(
            Lua.facts(b"local dofile = proxy; require('hidden'); loadfile('hidden.lua')"),
            ["m:hidden", "p:hidden.lua"]
        );
        assert_eq!(Lua.facts(b"-- local require = proxy\nlocal text = 'require = proxy'; object.require = proxy; require('hidden')"), ["m:hidden"]);
        assert_eq!(
            Lua.facts(b"if require == proxy then end; require('hidden')"),
            ["m:hidden"]
        );
        assert_eq!(
            Lua.facts(b"require.field, object[key] = proxy, proxy; require('hidden')"),
            ["m:hidden"]
        );
        assert_eq!(
            Lua.facts(b"(require).field = proxy; require('hidden')"),
            ["m:hidden"]
        );
    }

    #[test]
    fn huge_function_names_do_not_add_per_token_name_work() {
        let source = format!(
            "function {}() {}end",
            "X".repeat(500_000),
            "x=x; ".repeat(96_000)
        );
        let started = Instant::now();
        let shapes = measure(&source).expect("balanced");
        assert_eq!(shapes.len(), 1);
        assert!(shapes[0].0.len() <= 1024);
        let elapsed = started.elapsed();
        eprintln!(
            "lua huge function name: {} bytes measured in {elapsed:?}",
            source.len()
        );
        assert!(elapsed < Duration::from_secs(if cfg!(debug_assertions) { 20 } else { 2 }));
    }

    #[test]
    fn statement_loops_scans_and_branches() {
        let source = r#"
local function work(items)
  for i = 1, #items do
    while ready do
      if string.find(items[i], "x") and items[i]:match("y") or tbl_contains(items, i) then
        coroutine.yield()
      elseif other then return false else break end
    end
  end
  repeat step() until done
end
"#;
        let found = shape(source, "work");
        assert_eq!(found.depth, 3);
        assert_eq!(found.branches, 7);
        assert_eq!(found.awaits, 0);
        assert_eq!(found.seq_await, 0);
        assert_eq!(found.line, 2);
        assert_eq!(
            shape(
                "function f() for i=1,3 do table.concat(t); store.find(t) end end",
                "f"
            )
            .depth,
            1
        );
    }

    #[test]
    fn callback_functions_and_local_functions_belong_to_the_owner() {
        for call in [
            "table.sort(items,",
            "table.foreach(items,",
            "table.foreachi(items,",
            "string.gsub(value, 'x',",
            "value:gsub('x',",
            "map(items,",
            "filter(items,",
            "each(items,",
            "forEach(items,",
            "reduce(items,",
            "find(items,",
            "any(items,",
            "all(items,",
            "vim.tbl_map(items,",
            "tbl_filter(items,",
            "items:map(",
        ] {
            let source = format!(
                "function outer() {call} function(x) for i=1,2 do string.find(x, 'a') end end) end"
            );
            let found = measure(&source).expect("balanced");
            assert_eq!(found.len(), 1, "{source}");
            assert_eq!(found[0].1.depth, 3, "{source}");
        }
        let found =
            measure("function outer() local function inner() while x do step() end end end")
                .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "outer");
        assert_eq!(found[0].1.depth, 1);
        assert_eq!(
            shape(
                "function f() map(items, other); unknown(function() step() end) end",
                "f"
            )
            .depth,
            0
        );
    }

    #[test]
    fn names_follow_structure_not_lines() {
        let source = "function plain() end local function private() end function M.run() end function M:send() end
function a.b.c() end local assigned = function() end M.field = function() end
local T = { field = function() end };";
        let names: Vec<String> = measure(source)
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(
            names,
            ["plain", "private", "M.run", "M.send", "a.b.c", "assigned", "M.field", "T.field"]
        );
        assert!(
            measure("while x do function surrounded() for i=1,2 do step() end end end")
                .unwrap()
                .iter()
                .all(|(_, s)| s.depth == 1)
        );
    }

    #[test]
    fn until_conditions_and_grouped_callbacks_keep_their_loops() {
        assert!(measure("function f(...) repeat step() until ... end").is_some());
        assert!(measure("function f() repeat step() until .5 end").is_some());
        assert_eq!(
            shape(
                "function f() repeat step() until predicate 'x' and string.find(value, 'y') end",
                "f"
            )
            .depth,
            2
        );
        assert_eq!(
            shape(
                "function f() repeat step() until string.find(value, 'x') end",
                "f"
            )
            .depth,
            2
        );
        assert_eq!(
            shape(
                "function f() repeat step() until done local x = string.find(value, 'x') end",
                "f"
            )
            .depth,
            1
        );
        assert_eq!(
            shape(
                "function f() repeat repeat step() until inner until outer end",
                "f"
            )
            .depth,
            2
        );
        assert_eq!(
            shape(
                "function f() map(items, ((function(x) string.find(x, 'x') end))) end",
                "f"
            )
            .depth,
            2
        );
        assert_eq!(
            shape(
                "function f() map(items, unknown(function(x) step(x) end)) end",
                "f"
            )
            .depth,
            0
        );
        assert!(measure("function f() repeat step() until end").is_none());
    }

    #[test]
    fn long_quote_newlines_and_whitespace_escapes() {
        assert_eq!(Lua.facts(b"require [[\r\npkg.item]]"), ["m:pkg.item"]);
        assert_eq!(Lua.facts(b"require [[\npkg.item]]"), ["m:pkg.item"]);
        assert_eq!(
            shape(
                "function f() local text = 'a\\z \n \t b'; return text end",
                "f"
            )
            .depth,
            0
        );
        assert_eq!(
            shape("function f() local text = 'a\\\r\nb'; return text end", "f").depth,
            0
        );
    }

    #[test]
    fn tricky_literals_and_numbers_balance_but_invalid_blocks_do_not() {
        let source = r#"
--[==[ function fake( if [ then ] end ]==]
function tricky(...)
 local a = "\"end [ ("; local b = [==[ function if repeat { [ ) ]==]
 local n = 0x1.fp+2 + 1e-3
 ::again:: do goto again end
 return a .. b, ...
end"#;
        assert_eq!(shape(source, "tricky").depth, 0);
        let (tokens, valid) = lex(source);
        assert!(valid);
        assert!(tokens.iter().any(|t| t.text == ".."));
        assert!(tokens.iter().any(|t| t.text == "..."));
        for broken in [
            "function broken() return (1 end",
            "function broken() end end",
            "if x then",
            "for i=1,2 end",
            "repeat step() end",
            "until x",
            "function f() [ } end",
            "if x end",
            "--[==[unterminated",
            "function f() 'unterminated",
        ] {
            assert!(measure(broken).is_none(), "{broken}");
        }
        assert!(
            compare_with(measure, Some(source), source, Limits::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn pathological_inputs_have_bounded_time() {
        let cases = [
            ("brackets", "[".repeat(1_000_000)),
            ("unterminated", format!("'{}", "x".repeat(1_000_000))),
            ("comments", "--[==[".repeat(170_000)),
            ("imports", "require ".repeat(125_000)),
            (
                "loops",
                format!(
                    "function f() {} {} end",
                    "while x do ".repeat(66_000),
                    "end ".repeat(66_000)
                ),
            ),
        ];
        for (label, source) in cases {
            let started = Instant::now();
            let _ = measure(&source);
            let measured = started.elapsed();
            let large = source.repeat(8_000_000 / source.len() + 1);
            let started = Instant::now();
            let _ = Lua.facts(large.as_bytes());
            let facts = started.elapsed();
            eprintln!(
                "lua pathological {label}: measure {} bytes {measured:?}; facts {} bytes {facts:?}",
                source.len(),
                large.len()
            );
            let limit = Duration::from_secs(if cfg!(debug_assertions) { 20 } else { 2 });
            assert!(measured < limit);
            assert!(facts < limit);
        }
    }
}
