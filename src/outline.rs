//! Which function a line belongs to.
//!
//! `outline` reads indentation and the start of each line; it does not parse
//! the language. It is right for code laid out by a formatter such as
//! Prettier and a best guess elsewhere. A line outside every declaration gets
//! the empty name.
//!
//! The matchers below are hand-written equivalents of the reference's regular
//! expressions; each one's doc comment gives the pattern it stands for.

use crate::lexer::is_word;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Class,
    Function,
    Test,
}

struct Cursor<'a> {
    text: &'a [char],
    at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn done(&self) -> bool {
        self.at >= self.text.len()
    }

    fn lit(&mut self, word: &str) -> bool {
        let mut at = self.at;
        for ch in word.chars() {
            if self.text.get(at) != Some(&ch) {
                return false;
            }
            at += 1;
        }
        self.at = at;
        true
    }

    fn one(&mut self, ch: char) -> bool {
        if self.peek() == Some(ch) {
            self.at += 1;
            return true;
        }
        false
    }

    /// `\s*`, returning how many were skipped.
    fn space(&mut self) -> usize {
        let start = self.at;
        while self.peek().is_some_and(char::is_whitespace) {
            self.at += 1;
        }
        self.at - start
    }

    /// `\w+`
    fn word(&mut self) -> Option<String> {
        let start = self.at;
        while self.peek().is_some_and(is_word) {
            self.at += 1;
        }
        (self.at > start).then(|| self.text[start..self.at].iter().collect())
    }

    /// `(?:word\s+)?`
    fn keyword(&mut self, word: &str) -> bool {
        let start = self.at;
        if self.lit(word) && self.space() > 0 {
            return true;
        }
        self.at = start;
        false
    }

    /// `(?::[^=]+)?` when the next thing required is `=`: false means no match is possible.
    fn annotation(&mut self) -> bool {
        if self.peek() != Some(':') {
            return true;
        }
        let start = self.at + 1;
        let mut end = start;
        while end < self.text.len() && self.text[end] != '=' {
            end += 1;
        }
        self.at = end;
        end > start
    }
}

/// `^(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\*?\s*(\w+)`
fn function_name(text: &[char]) -> Option<String> {
    let mut cursor = Cursor { text, at: 0 };
    cursor.keyword("export");
    cursor.keyword("default");
    cursor.keyword("async");
    if !cursor.lit("function") {
        return None;
    }
    cursor.space();
    cursor.one('*');
    cursor.space();
    cursor.word()
}

/// `^(?:export\s+)?(?:default\s+)?(?:abstract\s+)?class\s+(\w+)`
fn class_name(text: &[char]) -> Option<String> {
    let mut cursor = Cursor { text, at: 0 };
    cursor.keyword("export");
    cursor.keyword("default");
    cursor.keyword("abstract");
    if !cursor.lit("class") || cursor.space() == 0 {
        return None;
    }
    cursor.word()
}

/// The value side of an assignment that makes the name a function:
/// `function\b | \([^)]*\)\s*(?::[^=]+)?=> | \w+\s*=> | \($ | (?:React\.)?(?:memo|forwardRef|useCallback|useMemo)\(`
fn assigned_value(text: &[char], at: usize) -> bool {
    let mut cursor = Cursor { text, at };
    if cursor.lit("function") && !cursor.peek().is_some_and(is_word) {
        return true;
    }
    cursor.at = at;
    if cursor.one('(') {
        if cursor.done() {
            return true;
        }
        if let Some(offset) = text[cursor.at..].iter().position(|&ch| ch == ')') {
            cursor.at += offset + 1;
            cursor.space();
            if cursor.annotation() && cursor.lit("=>") {
                return true;
            }
        }
    }
    cursor.at = at;
    if cursor.word().is_some() {
        cursor.space();
        if cursor.lit("=>") {
            return true;
        }
    }
    cursor.at = at;
    cursor.lit("React.");
    ["memo", "forwardRef", "useCallback", "useMemo"].iter().any(|name| {
        let mut wrapped = Cursor { text, at: cursor.at };
        wrapped.lit(name) && wrapped.one('(')
    })
}

/// `^(?:export\s+)?(?:const|let|var)\s+(\w+)\s*(?::[^=]+)?=\s*(?:async\s+)?` then `assigned_value`.
fn assigned_name(text: &[char]) -> Option<String> {
    let mut cursor = Cursor { text, at: 0 };
    cursor.keyword("export");
    if !(cursor.lit("const") || cursor.lit("let") || cursor.lit("var")) || cursor.space() == 0 {
        return None;
    }
    let name = cursor.word()?;
    cursor.space();
    if !cursor.annotation() || !cursor.one('=') {
        return None;
    }
    cursor.space();
    let plain = cursor.at;
    if cursor.keyword("async") && assigned_value(text, cursor.at) {
        return Some(name);
    }
    assigned_value(text, plain).then_some(name)
}

const MODIFIERS: [&str; 8] = ["public", "private", "protected", "static", "async", "override", "get", "set"];
const NOT_A_METHOD: [&str; 11] = ["if", "for", "while", "switch", "catch", "return", "function", "else", "constructor_", "super", "await"];

/// `^(?:(?:public|private|...)\s+)*\*?(\w+)\s*(?:<[^>]*>)?\((?:.*\{|[^)]*)$`
///
/// A modifier word can also be the method's own name (`get(key) {`), so every
/// count of leading modifiers is tried, most first, as the pattern would.
fn method_name(text: &[char]) -> Option<String> {
    let mut starts = vec![0];
    let mut cursor = Cursor { text, at: 0 };
    while MODIFIERS.iter().any(|word| cursor.keyword(word)) {
        starts.push(cursor.at);
    }
    for &start in starts.iter().rev() {
        let mut cursor = Cursor { text, at: start };
        cursor.one('*');
        let Some(name) = cursor.word() else { continue };
        cursor.space();
        if cursor.peek() == Some('<') {
            match text[cursor.at..].iter().position(|&ch| ch == '>') {
                Some(offset) => cursor.at += offset + 1,
                None => continue,
            }
        }
        if !cursor.one('(') {
            continue;
        }
        let rest = &text[cursor.at..];
        if rest.last() == Some(&'{') || !rest.contains(&')') {
            return Some(name);
        }
    }
    None
}

/// `^(?:describe|it|test)(?:\.\w+)*\(\s*(['"`])(.+?)\1`, as `"it: title"`.
fn test_block(text: &[char]) -> Option<String> {
    let mut cursor = Cursor { text, at: 0 };
    let keyword = ["describe", "it", "test"].into_iter().find(|word| cursor.lit(word))?;
    loop {
        let before = cursor.at;
        if !(cursor.one('.') && cursor.word().is_some()) {
            cursor.at = before;
            break;
        }
    }
    if !cursor.one('(') {
        return None;
    }
    cursor.space();
    let quote = cursor.peek().filter(|ch| matches!(ch, '\'' | '"' | '`'))?;
    let start = cursor.at + 1;
    let length = text.get(start + 1..)?.iter().position(|&ch| ch == quote)? + 1;
    let title: String = text[start..start + length].iter().take(90).collect();
    Some(format!("{keyword}: {title}"))
}

/// True for the names `outline` gives to `describe`, `it` and `test` blocks.
pub fn is_test_block(name: &str) -> bool {
    name.starts_with("it: ") || name.starts_with("describe: ") || name.starts_with("test: ")
}

/// Name of the enclosing declaration for every line. Index 0 is line 1.
pub fn outline<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut stack: Vec<(usize, String, Kind)> = Vec::new();
    let current = |stack: &[(usize, String, Kind)]| stack.last().map(|entry| entry.1.clone()).unwrap_or_default();
    let mut chars: Vec<char> = Vec::new();
    for raw in lines {
        chars.clear();
        chars.extend(raw.chars());
        let indent = chars.iter().take_while(|&&ch| ch == ' ' || ch == '\t').count();
        let text = &chars[indent..];
        if text.iter().all(|ch| ch.is_whitespace()) {
            names.push(current(&stack));
            continue;
        }
        if stack.last().is_some_and(|top| top.0 == indent) && matches!(text[0], '}' | ')' | ']') {
            names.push(current(&stack)); // the closing line still belongs to the declaration
            // ") {" ends a parameter list that ran over several lines: the body is still to come.
            let trimmed = raw.trim_end();
            if text[0] == '}' || !(trimmed.ends_with('{') || trimmed.ends_with("=>") || trimmed.ends_with('(')) {
                stack.pop();
            }
            continue;
        }
        while stack.last().is_some_and(|top| top.0 >= indent) {
            stack.pop();
        }
        let in_class = stack.last().is_some_and(|top| top.2 == Kind::Class);
        let declared = if let Some(name) = test_block(text) {
            Some((name, Kind::Test))
        } else if let Some(name) = class_name(text) {
            Some((name, Kind::Class))
        } else if let Some(name) = function_name(text).or_else(|| assigned_name(text)) {
            Some((name, Kind::Function))
        } else if in_class {
            method_name(text).filter(|name| !NOT_A_METHOD.contains(&name.as_str())).map(|name| (name, Kind::Function))
        } else {
            None
        };
        if let Some((name, kind)) = declared {
            let name = if in_class { format!("{}.{}", stack.last().unwrap().1, name) } else { name };
            stack.push((indent, name, kind));
        }
        names.push(current(&stack));
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(source: &str) -> Vec<String> {
        outline(source.split('\n'))
    }

    #[test]
    fn methods_take_the_class_name_and_blank_lines_stay_inside() {
        let names = named(
            "export class Shelf {\n  private readonly bins = [];\n\n  async restock(items: Item[]) {\n    return items;\n  }\n\n  get(key: string) {\n    return key;\n  }\n}\nconst after = 1;\n",
        );
        assert_eq!(names[0], "Shelf");
        assert_eq!(names[3], "Shelf.restock");
        assert_eq!(names[4], "Shelf.restock");
        assert_eq!(names[5], "Shelf.restock");
        assert_eq!(names[6], "Shelf");
        assert_eq!(names[7], "Shelf.get"); // `get` is the name here, not a modifier
        assert_eq!(names[10], "Shelf");
        assert_eq!(names[11], "");
    }

    #[test]
    fn functions_arrows_and_wrapped_components_are_named() {
        for (line, name) in [
            ("export default async function* walk(tree) {", "walk"),
            ("function plain() {", "plain"),
            ("export const pick = (a, b): number => {", "pick"),
            ("const one = async item => {", "one"),
            ("const async_ = async => async;", "async_"),
            ("let handler: Handler = function (event) {", "handler"),
            ("export const Card = React.memo(function Card() {", "Card"),
            ("const spread = (", "spread"),
            ("var cached = useMemo(() => 1, []);", "cached"),
        ] {
            assert_eq!(named(&format!("{line}\n  body;\n"))[1], name, "{line}");
        }
        for line in ["const total = 5;", "const list = items.map((item) => item);", "const typed: (a: number) => void = noop;"] {
            assert_eq!(named(&format!("{line}\n  body;\n"))[1], "", "{line}");
        }
    }

    #[test]
    fn a_parameter_list_over_several_lines_keeps_the_body() {
        let names = named("export function long(\n  first: string,\n  second: string,\n) {\n  return first;\n}\nlet x;\n");
        assert_eq!(&names[..6], ["long"; 6]);
        assert_eq!(names[6], "");
    }

    #[test]
    fn test_blocks_are_named_by_their_title() {
        let names = named("describe('shelf', () => {\n  it.each(rows)(\"skipped\", () => {});\n  it(`adds a bin`, () => {\n    run();\n  });\n});\n");
        assert_eq!(names[0], "describe: shelf");
        assert_eq!(names[3], "it: adds a bin");
        assert!(is_test_block(&names[3]));
        assert!(!is_test_block("item"));
    }

    #[test]
    fn control_flow_inside_a_class_is_not_a_method() {
        let names = named("class Bin {\n  fill(items) {\n    if (items.length) {\n      this.push(\n        items,\n      );\n    }\n  }\n}\n");
        assert!(names[1..8].iter().all(|name| name == "Bin.fill"), "{names:?}");
    }
}
