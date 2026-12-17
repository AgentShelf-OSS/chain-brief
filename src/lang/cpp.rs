//! C and C++ includes and brace-based cost shapes, without running a preprocessor.

use std::collections::{HashMap, HashSet};

use crate::lang::{folder, join, normal, Language, World};
use crate::lexer::tokens;
use crate::shape::{Event, Recorder, Shape};

pub struct Cpp;

/// Backslash-newline splicing applies to comments and directives, including CRLF.
fn logical_end(data: &[u8], mut at: usize) -> usize {
    loop {
        while at < data.len() && data[at] != b'\n' {
            at += 1;
        }
        let before = if at > 0 && data.get(at - 1) == Some(&b'\r') {
            at - 1
        } else {
            at
        };
        if before > 0 && data[before - 1] == b'\\' && at < data.len() {
            at += 1;
        } else {
            return at;
        }
    }
}

impl Language for Cpp {
    fn version(&self) -> u32 {
        2
    }

    fn name(&self) -> &'static str {
        "cpp"
    }

    fn suffixes(&self) -> &'static [&'static str] {
        &[
            ".cpp", ".cc", ".cxx", ".c", ".h", ".hpp", ".hh", ".hxx", ".ipp", ".inl",
        ]
    }

    fn facts(&self, data: &[u8]) -> Vec<String> {
        clean(data).1
    }

    fn link(&self, world: &World, mine: &[usize]) -> Vec<(usize, usize)> {
        let mut paths = HashMap::new();
        let mut suffixes: HashMap<&str, Option<usize>> = HashMap::new();
        for &id in mine {
            let Some(file) = world.files.get(id) else {
                continue;
            };
            paths.insert(file.path, id);
            for start in
                std::iter::once(0).chain(file.path.match_indices('/').map(|(at, _)| at + 1))
            {
                suffixes
                    .entry(&file.path[start..])
                    .and_modify(|found| *found = None)
                    .or_insert(Some(id));
            }
        }
        let mut edges = Vec::new();
        for &id in mine {
            let Some(file) = world.files.get(id) else {
                continue;
            };
            for fact in file.facts {
                let Some(spec) = fact.get(2..) else { continue };
                if !(fact.starts_with("q:") || fact.starts_with("a:")) || spec.starts_with('/') {
                    continue;
                }
                let mut ancestors = Vec::new();
                let mut home = folder(file.path);
                loop {
                    ancestors.push(home);
                    if home.is_empty() {
                        break;
                    }
                    home = folder(home);
                }
                let first = usize::from(fact.starts_with("a:") && !folder(file.path).is_empty());
                let direct = ancestors
                    .iter()
                    .skip(first)
                    .find_map(|home| paths.get(normal(&join(home, spec)).as_str()).copied());
                let rooted = || {
                    ancestors.iter().find_map(|home| {
                        let candidates: HashSet<usize> = ["include", "inc", "src"]
                            .iter()
                            .filter_map(|root| {
                                paths
                                    .get(normal(&join(&join(home, root), spec)).as_str())
                                    .copied()
                            })
                            .collect();
                        // Two different include roots at the same priority are ambiguous.
                        if candidates.is_empty() {
                            None
                        } else {
                            Some(if candidates.len() == 1 {
                                candidates.into_iter().next()
                            } else {
                                None
                            })
                        }
                    })
                };
                let target = direct
                    .or_else(|| rooted().unwrap_or_else(|| suffixes.get(spec).copied().flatten()));
                if let Some(target) = target {
                    edges.push((id, target));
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
            "**/*_test.cpp",
            "**/*_test.cc",
            "**/*_tests.cpp",
            "**/*_unittest.cc",
            "**/*_unittest.cpp",
            "**/test_*.cpp",
            "**/test_*.cc",
            "**/*Test.cpp",
            "**/*Tests.cpp",
            "**/tests/**/*.cpp",
            "**/tests/**/*.cc",
            "**/test/**/*.cpp",
            "**/test/**/*.cc",
            "**/*_test.c",
            "**/test_*.c",
        ]
    }
}

/// Blank literals, comments and logical preprocessor lines; retain line numbers.
/// A bounded raw delimiter keeps even unsuccessful raw-string searches linear.
fn clean(data: &[u8]) -> (String, Vec<String>, bool) {
    let mut out = data.to_vec();
    let mut facts = Vec::new();
    let mut seen = HashSet::new();
    let mut at = 0;
    let mut line_start = true;
    let mut complete = true;
    let mut number = false;
    let mut directive_until = 0;
    while at < data.len() {
        let start = at;
        if data[at] == b'#' && line_start && at >= directive_until {
            let end = logical_end(data, at);
            let text = String::from_utf8_lossy(&data[at + 1..end]);
            let text = text.trim_start();
            if let Some(rest) = text
                .strip_prefix("include")
                .filter(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
            {
                let rest = rest.trim_start();
                if let Some((tag, close)) = match rest.as_bytes().first() {
                    Some(b'"') => Some(("q:", '"')),
                    Some(b'<') => Some(("a:", '>')),
                    _ => None,
                } {
                    if let Some(last) = rest[1..].find(close) {
                        let fact = format!("{tag}{}", &rest[1..last + 1]);
                        if last > 0 && seen.insert(fact.clone()) {
                            facts.push(fact);
                        }
                    }
                }
            }
            // Continue lexing the directive's literals and comments so an open
            // block comment can hide later lines, but blank all directive code.
            directive_until = end;
            line_start = false;
            at += 1;
        } else if data[at..].starts_with(b"//") {
            at = logical_end(data, at);
        } else if data[at..].starts_with(b"/*") {
            at += 2;
            while at < data.len() && !data[at..].starts_with(b"*/") {
                at += 1;
            }
            if at == data.len() {
                complete = false;
            }
            at = (at + 2).min(data.len());
        } else if data[at..].starts_with(b"R\"") {
            let delim = at + 2;
            let mut open = delim;
            while open < data.len()
                && open - delim <= 16
                && !matches!(data[open], b'(' | b'\n' | b' ' | b'\\' | b')')
            {
                open += 1;
            }
            if data.get(open) == Some(&b'(') && open - delim <= 16 {
                at = open + 1;
                let mut closed = false;
                while at < data.len() {
                    if data[at] == b')'
                        && data.get(at + 1..at + 1 + open - delim) == Some(&data[delim..open])
                        && data.get(at + 1 + open - delim) == Some(&b'"')
                    {
                        at += 2 + open - delim;
                        closed = true;
                        break;
                    }
                    at += 1;
                }
                complete &= closed;
            } else {
                complete = false;
                at += 1;
                continue;
            }
        } else if data[at] == b'"'
            || (data[at] == b'\''
                && !(number
                    && at > 0
                    && data[at - 1].is_ascii_alphanumeric()
                    && data.get(at + 1).is_some_and(u8::is_ascii_alphanumeric)))
        {
            let quote = data[at];
            at += 1;
            let mut closed = false;
            while at < data.len() {
                if data[at] == quote {
                    at += 1;
                    closed = true;
                    break;
                }
                if data[at] == b'\n' {
                    break;
                }
                let step = if data[at..].starts_with(b"\\\r\n") {
                    3
                } else if data[at] == b'\\' {
                    2
                } else {
                    1
                };
                at = (at + step).min(data.len());
            }
            complete &= closed;
        } else {
            if at < directive_until && data[at] != b'\n' {
                out[at] = b' ';
            }
            if data[at].is_ascii_digit()
                && (at == 0
                    || !(data[at - 1].is_ascii_alphanumeric()
                        || matches!(data[at - 1], b'_' | b'.')))
            {
                number = true;
            } else if !(data[at].is_ascii_alphanumeric() || matches!(data[at], b'_' | b'.' | b'\''))
            {
                number = false;
            }
            if data[at] == b'\n' {
                line_start = true;
            } else if !data[at].is_ascii_whitespace() {
                line_start = false;
            }
            at += 1;
            continue;
        }
        for byte in &mut out[start..at] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        if data[start..at].contains(&b'\n') {
            line_start = true;
        }
        number = false;
    }
    (String::from_utf8_lossy(&out).into_owned(), facts, complete)
}

fn word(token: &str) -> bool {
    token.starts_with(|c: char| c.is_alphabetic() || c == '_')
}

const NAME_MAX: usize = 1024;

/// Only top-level class keywords introduce a scope; template parameters and
/// parameter types do not. Long or unfamiliar declarations remain unnamed.
fn class_name<'a>(ts: &[&'a str], paired: &[usize], start: usize, end: usize) -> Option<&'a str> {
    if end.saturating_sub(start) > 1024 {
        return None;
    }
    let mut at = start;
    let mut angles = 0usize;
    while at < end {
        match ts[at] {
            "(" | "[" | "{" => {
                at = paired[at] + 1;
                continue;
            }
            "<" => angles += 1,
            ">" => angles = angles.saturating_sub(1),
            "class" | "struct" | "union" | "enum" if angles == 0 => {
                let name = if ts.get(at + 1) == Some(&"class") {
                    ts.get(at + 2)
                } else {
                    ts.get(at + 1)
                };
                return name
                    .copied()
                    .filter(|name| name.len() <= NAME_MAX && word(name));
            }
            _ => {}
        }
        at += 1;
    }
    None
}

/// Matched brackets allow constant-time jumps rather than repeated suffix scans.
fn pairs(ts: &[&str]) -> Option<Vec<usize>> {
    let mut paired = vec![usize::MAX; ts.len()];
    let mut stack = Vec::new();
    for (at, token) in ts.iter().enumerate() {
        match *token {
            "(" | "[" | "{" => stack.push(at),
            ")" | "]" | "}" => {
                let open = stack.pop()?;
                if !matches!((ts[open], *token), ("(", ")") | ("[", "]") | ("{", "}")) {
                    return None;
                }
                paired[open] = at;
                paired[at] = open;
            }
            _ => {}
        }
    }
    stack.is_empty().then_some(paired)
}

/// Locate a declarator in a bounded scope segment, skipping initializer groups.
fn declaration(
    ts: &[&str],
    paired: &[usize],
    start: usize,
    brace: usize,
    class: &str,
) -> Option<(String, usize)> {
    if brace.saturating_sub(start) > 1024 {
        return None;
    }
    let mut at = start;
    while at < brace {
        if ts[at] == "(" && at > start {
            let close = paired[at];
            let mut name_start = at - 1;
            if ts[name_start].len() > NAME_MAX {
                return None;
            }
            let mut name = ts[name_start].to_string();
            // Operators have punctuation between `operator` and their parameter list.
            if !word(&name) {
                if let Some(op) = (start..at).rev().take(5).find(|&i| ts[i] == "operator") {
                    name_start = op;
                    name = ts[op..at].concat();
                }
            } else if ts.get(close + 1) == Some(&"(") && name == "operator" {
                name = "operator()".into();
            }
            if word(&name)
                && ![
                    "if", "for", "while", "switch", "catch", "sizeof", "alignof", "decltype",
                    "noexcept", "requires",
                ]
                .contains(&name.as_str())
            {
                if name_start > start && ts[name_start - 1] == "~" {
                    name_start -= 1;
                    name.insert(0, '~');
                }
                while name_start >= start + 3
                    && ts[name_start - 1] == ":"
                    && ts[name_start - 2] == ":"
                    && word(ts[name_start - 3])
                {
                    name_start -= 3;
                    if ts[name_start].len() + name.len() + 2 > NAME_MAX {
                        return None;
                    }
                    name = format!("{}::{name}", ts[name_start]);
                }
                if matches!(name.as_str(), "TEST" | "TEST_F" | "TEST_P")
                    && close == at + 4
                    && ts[at + 2] == ","
                {
                    if ts[at + 1].len() + ts[at + 3].len() + 1 > NAME_MAX {
                        return None;
                    }
                    name = format!("{}.{}", ts[at + 1], ts[at + 3]);
                } else if !class.is_empty() && !name.contains("::") {
                    if class.len() + name.len() + 2 > NAME_MAX {
                        return None;
                    }
                    name = format!("{class}::{name}");
                }
                // A brace initializer in a constructor is not the function body.
                if matches!(ts.get(paired[brace] + 1), Some(&",") | Some(&"{")) {
                    return None;
                }
                return Some((name, name_start));
            }
            at = close + 1;
        } else if matches!(ts[at], "[" | "{") {
            at = paired[at] + 1;
        } else {
            at += 1;
        }
    }
    None
}

const ITERATORS: &[&str] = &[
    "for_each",
    "transform",
    "find_if",
    "find_if_not",
    "any_of",
    "all_of",
    "none_of",
    "count_if",
    "remove_if",
    "copy_if",
    "sort",
    "stable_sort",
    "accumulate",
    "partition",
];

fn measure(source: &str) -> Option<Vec<(String, Shape)>> {
    let (text, _, complete) = clean(source.as_bytes());
    if !complete {
        return None;
    }
    let (ts, lines) = tokens(&text);
    let paired = pairs(&ts)?;
    // Statement ends, computed backwards, handle unbraced nested control flow without recursion.
    let mut ends = vec![ts.len(); ts.len() + 1];
    for i in (0..ts.len()).rev() {
        ends[i] = match ts[i] {
            ";" => i,
            "{" => paired[i],
            "(" | "[" => ends[paired[i] + 1],
            "do" => {
                let end = ends[i + 1];
                if ts.get(end + 1) == Some(&"while") && ts.get(end + 2) == Some(&"(") {
                    let close = paired[end + 2];
                    close + usize::from(ts.get(close + 1) == Some(&";"))
                } else {
                    end
                }
            }
            "for" | "while" | "if" | "switch" if ts.get(i + 1) == Some(&"(") => {
                let end = ends[paired[i + 1] + 1];
                if ts[i] == "if" && ts.get(end + 1) == Some(&"else") {
                    ends[end + 2]
                } else {
                    end
                }
            }
            _ => ends[i + 1],
        };
    }
    let mut starts: HashMap<usize, Vec<(usize, bool)>> = HashMap::new();
    let mut do_whiles = HashSet::new();
    for i in 0..ts.len() {
        if ts[i] == "do" {
            let end = ends[i + 1];
            if end < ts.len() {
                let loop_end = if ts.get(end + 1) == Some(&"while") && ts.get(end + 2) == Some(&"(")
                {
                    do_whiles.insert(end + 1);
                    paired[end + 2]
                } else {
                    end
                };
                starts.entry(i + 1).or_default().push((loop_end, true));
            }
        } else if matches!(ts[i], "for" | "while")
            && !do_whiles.contains(&i)
            && ts.get(i + 1) == Some(&"(")
        {
            let body = paired[i + 1] + 1;
            if body < ts.len() {
                starts.entry(body).or_default().push((ends[body], true));
            }
        } else if ITERATORS.contains(&ts[i])
            && ts.get(i + 1) == Some(&"(")
            && (i == 0 || !matches!(ts[i - 1], "." | ">"))
        {
            let close = paired[i + 1];
            let mut arg = i + 2;
            let bound = close.min(arg + 512);
            while arg < bound {
                if ts[arg] == "[" && matches!(ts.get(arg.wrapping_sub(1)), Some(&"(") | Some(&","))
                {
                    let capture_end = paired[arg];
                    let mut body = capture_end + 1;
                    while body < bound && !matches!(ts[body], "{" | "," | ";") {
                        body = if ts[body] == "(" {
                            paired[body] + 1
                        } else {
                            body + 1
                        };
                    }
                    if ts.get(body) == Some(&"{") {
                        starts.entry(body).or_default().push((paired[body], false));
                    }
                    break;
                }
                arg = if matches!(ts[arg], "(" | "{" | "[") {
                    paired[arg] + 1
                } else {
                    arg + 1
                };
            }
        }
    }
    let mut recorder = Recorder::new();
    let mut function: Option<(String, usize)> = None;
    let mut classes: Vec<(String, usize)> = Vec::new();
    let mut segment = 0;
    let mut loops: Vec<(usize, bool)> = Vec::new();
    for i in 0..ts.len() {
        while loops.last().is_some_and(|(end, _)| *end < i) {
            loops.pop();
        }
        if ts[i] != "{" {
            if let Some(entries) = starts.get(&i) {
                loops.extend(entries.iter().copied());
            }
        }
        while classes.last().is_some_and(|(_, end)| *end < i) {
            classes.pop();
        }
        if function.as_ref().is_some_and(|(_, end)| *end < i) {
            function = None;
            segment = i;
        }
        if ts[i] == "{" && function.is_none() {
            let class = classes.last().map_or("", |(name, _)| name.as_str());
            if let Some(name) = class_name(&ts, &paired, segment, i) {
                classes.push((name.to_string(), paired[i]));
            } else if let Some((name, start)) = declaration(&ts, &paired, segment, i, class) {
                for &line in &lines[start..i] {
                    recorder.record(&name, line, 0, Event::None, false);
                }
                function = Some((name, paired[i]));
            }
            // Keep constructor declarators across brace initializers.
            if !matches!(ts.get(paired[i] + 1), Some(&",") | Some(&"{")) {
                segment = i + 1;
            }
        } else if function.is_none()
            && matches!(ts[i], ";" | "}")
            && !matches!(ts.get(i + 1), Some(&",") | Some(&"{"))
        {
            segment = i + 1;
        }
        let depth = loops.len();
        let sequential = loops.last().is_some_and(|(_, seq)| *seq);
        let event = if ts[i] == "co_await" {
            Event::Await
        } else if depth > 0
            && ts.get(i + 1) == Some(&"(")
            && (matches!(ts[i], "strstr" | "strchr")
                || (matches!(ts[i], "find" | "count")
                    && i >= 3
                    && ts[i - 3..i] == ["std", ":", ":"]))
        {
            Event::Scan
        } else if matches!(
            ts[i],
            "if" | "for" | "while" | "case" | "catch" | "&&" | "||" | "?"
        ) {
            Event::Branch
        } else {
            Event::None
        };
        if let Some((name, _)) = &function {
            recorder.record(name, lines[i], depth, event, sequential);
        }
        if ts[i] == "{" {
            if let Some(entries) = starts.get(&i) {
                loops.extend(entries.iter().copied());
            }
        }
    }
    Some(recorder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shape::{compare_with, Limits};

    fn named(source: &str, name: &str) -> Shape {
        measure(source)
            .expect("balanced")
            .into_iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .1
    }

    #[test]
    fn includes_are_ordered_deduplicated_and_literals_are_not_directives() {
        let source = br####"
# include "local.h"
#include <lib/api.hpp>
#include "local.h"
// #include "comment.h"
/* #include <comment2.h> */
const char *s = "#include \"string.h\"";
const char *r = u8R"tag(
#include "raw.h"
)tag";
#include_next "not.h"
#define INCLUDE \
  #include "macro.h"
#if 0
#include "conditional.h"
#endif
"####;
        assert_eq!(
            Cpp.facts(source),
            ["q:local.h", "a:lib/api.hpp", "q:conditional.h"]
        );
        assert!(Cpp
            .facts(b"include \"a.h\"\nimportant \"b.h\"\n")
            .is_empty());
        assert!(Cpp
            .facts(b"// continued \\\r\n#include \"hidden.h\"\n")
            .is_empty());
    }

    #[test]
    fn loops_callbacks_scans_awaits_and_decisions() {
        let source = r#"
void work() {
  for (auto x : xs) {
    while (ready) { if (a && b || c) co_await next(); }
    std::find(xs.begin(), xs.end(), x);
    map.find(x); set.contains(x);
  }
}
void callback() {
  std::ranges::for_each(xs, [](auto x) { co_await send(x); });
}
void single() { for (;;) co_await send(); }
void twice() { do { work(); } while (ready); }
void nested() { for (;;) for (;;) work(); }
"#;
        let shape = named(source, "work");
        assert_eq!(
            (shape.depth, shape.awaits, shape.seq_await, shape.branches),
            (2, 1, 1, 5)
        );
        let callback = named(source, "callback");
        assert_eq!(
            (callback.depth, callback.awaits, callback.seq_await),
            (1, 1, 0)
        );
        assert_eq!(named(source, "single").awaits, 1);
        assert_eq!(named(source, "twice").depth, 1);
        assert_eq!(named(source, "nested").depth, 2);
        assert_eq!(
            named("void f() { for (;;) std::find(a,b,c); }", "f").depth,
            2
        );
        assert_eq!(named("void f() { for (;;) map.find(x); }", "f").depth, 1);
    }

    #[test]
    fn callback_forms_need_a_lambda_and_not_an_index_expression() {
        for iterator in ITERATORS {
            for prefix in ["", "std::", "std::ranges::"] {
                let source = format!("void f() {{ {prefix}{iterator}(first, last, [](auto x) {{ co_await tick(x); }}); }}");
                let shape = named(&source, "f");
                assert_eq!(
                    (shape.depth, shape.awaits, shape.seq_await),
                    (1, 1, 0),
                    "{source}"
                );
            }
        }
        assert_eq!(
            named("void f() { for_each(xs[i], last, callback); }", "f").depth,
            0
        );
        assert_eq!(
            named("void f() { object.sort([](auto x) { tick(); }); }", "f").depth,
            0
        );
        assert_eq!(
            named(
                "void f() { for (;;) { std::for_each(xs, [](auto x) { co_await tick(); }); } }",
                "f"
            )
            .seq_await,
            0
        );
        assert_eq!(
            named(
                "void f() { std::for_each(xs, [](auto x) { for (;;) co_await tick(); }); }",
                "f"
            )
            .seq_await,
            1
        );
    }

    #[test]
    fn names_follow_scopes_not_indentation() {
        let source = r#"
namespace ns {
struct Box {
  Box() : a(0), b{1} { for (;;) tick(); }
  ~Box() {}
  void run() const noexcept { [] { if (ok) tick(); }(); }
  bool operator==(const Box& x) const { return true; }
};
void Box::outside() { tick(); }
}
void ns::Box::other() -> void { tick(); }
extern "C" { int c_api() { return 0; } }
TEST(Synthetic, Works) { tick(); }
CUSTOM_CASE(body) { tick(); }
template <class T> void generic(T x) { tick(); }
void typed(struct Argument x) { tick(); }
"#;
        let names: Vec<String> = measure(source)
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(
            names,
            [
                "Box::Box",
                "Box::~Box",
                "Box::run",
                "Box::operator==",
                "Box::outside",
                "ns::Box::other",
                "c_api",
                "Synthetic.Works",
                "CUSTOM_CASE",
                "generic",
                "typed"
            ]
        );
        assert_eq!(named(source, "Box::Box").depth, 1);
        assert_eq!(named(source, "Box::run").branches, 1);
    }

    #[test]
    fn tricky_literals_preprocessor_and_unbalanced_input() {
        let source = r####"
#define BAD(x) { for (;;) \
  x("}");
void tricky() {
  auto raw = LR"end({ [ ) for co_await })end";
  auto wide = L"}"; auto c = U'['; auto escaped = '\'';
  auto count = 1'000'000;
  /* { while ( */ // ]
  if (count) { tick(); }
}
"####;
        assert_eq!(named(source, "tricky").branches, 1);
        assert_eq!(named(source, "tricky").depth, 0);
        for source in ["void f() {", "void f() { [); }", "}", "([)]"] {
            assert!(measure(source).is_none());
        }
        assert!(
            compare_with(measure, Some(source), source, Limits::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn do_conditions_keep_their_loop_depth_and_end_before_following_code() {
        let source = "void f() { do {} while (std::find(a,b,c) != b); co_await after(); }";
        let shape = named(source, "f");
        assert_eq!((shape.depth, shape.awaits), (2, 0));
        let shape = named("void f() { do {} while (co_await next()); }", "f");
        assert_eq!((shape.depth, shape.awaits, shape.seq_await), (1, 1, 1));
        assert_eq!(
            named(
                "void f() { do do {} while (ok); while (std::find(a,b,c) != b); }",
                "f"
            )
            .depth,
            2
        );
        assert_eq!(
            named(
                "void f() { for (;;) do {} while (std::find(a,b,c) != b); }",
                "f"
            )
            .depth,
            3
        );
        assert_eq!(
            named(
                "void f() { do {} while (ready); while (ready) tick(); }",
                "f"
            )
            .depth,
            1
        );
    }

    #[test]
    fn incomplete_comments_and_every_literal_form_are_unread() {
        assert!(Cpp.facts(b"#define X /*\n#include \"hidden.h\"\n*/\n").is_empty());
        for tail in [
            "/*",
            "/* unmatched *",
            "\"open",
            "\"trailing\\",
            "'x",
            "'\\",
            "L'x",
            "u8\"open",
            "R\"tag(open",
            "u8R\"tag(open)other\"",
            "R\"invalid delimiter(open)invalid delimiter\"",
            "\"open\nclosed\"",
            "'x\n'",
            "#define X /*",
            "#define X \"open",
            "#define X R\"tag(open",
            "#define X 'x",
        ] {
            let source = format!("void f() {{}}\n{tail}");
            assert!(measure(&source).is_none(), "{source:?}");
        }
        for tail in [
            "/* closed */",
            "\"closed\"",
            "'x'",
            "L'x'",
            "u8'x'",
            "U'字'",
            "1'000'000",
            "0xAB'CD",
            "R\"tag(closed)tag\"",
            "\"line\\\ncontinued\"",
            "\"line\\\r\ncontinued\"",
            "#define X /*\nclosed */\n",
            "#define X \"closed\"",
        ] {
            let source = format!("void f() {{}}\n{tail}");
            assert!(measure(&source).is_some(), "{source:?}");
        }
    }

    #[test]
    fn oversized_names_do_not_amplify_body_or_member_work() {
        let huge = "X".repeat(500_000);
        for source in [
            format!("void {huge}() {{ {} }}", "x;".repeat(160_000)),
            format!("struct {huge} {{ {} }};", "void f() { x; }".repeat(20_000)),
        ] {
            let started = std::time::Instant::now();
            let shapes = measure(&source).expect("balanced");
            assert!(shapes.iter().all(|(name, _)| name.len() <= NAME_MAX));
            assert!(started.elapsed().as_secs() < 20);
            eprintln!("oversized name: {:?}", started.elapsed());
        }
    }

    #[test]
    fn hostile_inputs_have_bounded_work() {
        for (label, source) in [
            ("brackets", "{".repeat(1_000_000)),
            ("string", format!("\"{}", "x".repeat(1_000_000))),
            ("comments", "/*".repeat(500_000)),
            ("includes", "include ".repeat(125_000)),
            (
                "nested",
                format!(
                    "void f() {{{}x();{}}}",
                    "for (;;) {".repeat(90_000),
                    "}".repeat(90_000)
                ),
            ),
        ] {
            let started = std::time::Instant::now();
            let _ = measure(&source);
            let measured = started.elapsed();
            let large = source.repeat(8_000_000 / source.len().max(1) + 1);
            let started = std::time::Instant::now();
            let _ = Cpp.facts(large.as_bytes());
            eprintln!(
                "{label}: measure {measured:?}, facts {:?}",
                started.elapsed()
            );
            assert!(measured.as_secs() < 20);
            assert!(started.elapsed().as_secs() < 20);
        }
    }
}
