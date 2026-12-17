//! TypeScript/JavaScript lexing without a parser.
//!
//! `clean` blanks comments, string contents and regular expression literals so
//! that brackets and keywords inside them cannot be mistaken for code.
//! `tokens` splits the cleaned text into the tokens the cost measure reads.

const WORD: char = '\u{1}';
const NONE: char = '\0';
const REGEX_AFTER_CHAR: &str = "(,=:[!&|?{};+-*%~^";
/// Characters one line may spend on regex scans that find no closing slash.
/// Without a bound, a long line of `/[/[/[...` is read end to end once per slash.
const REGEX_WASTE_MAX: usize = 100_000;
const REGEX_AFTER_WORD: [&str; 10] = ["return", "typeof", "case", "in", "of", "delete", "void", "throw", "yield", "await"];

pub fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn blank(out: &mut String, text: &[char]) {
    for &ch in text {
        out.push(if ch == '\n' { '\n' } else { ' ' });
    }
}

/// After a JSX attribute such as `value={x}` or `{...props}`, the slash
/// in `/>` closes the tag. Treating it as a regex opener can swallow the
/// rest of the expression up to `</div>`. Inspect the already-cleaned text
/// so braces inside strings and comments cannot hide the attribute boundary.
fn ends_with_jsx_attribute(cleaned: &str) -> bool {
    // Bound repeated look-behind on malformed input.
    let mut chars = cleaned.char_indices().rev().take(512);
    let mut depth = 0;
    while let Some((index, ch)) = chars.next() {
        match ch {
            '}' => depth += 1,
            '{' if depth == 1 => {
                return cleaned[index + 1..].trim_start().starts_with("...")
                    || chars.find(|(_, c)| !c.is_whitespace()).is_some_and(|(_, c)| c == '=');
            }
            '{' => depth -= 1,
            _ => {}
        }
    }
    false
}

// Match a possible closing tag before treating an expression-start '<' as
// markup. Index once so repeated comparisons and generic type parameters
// cannot trigger repeated scans of the rest of the file.
fn tag_name(src: &[char]) -> &[char] {
    let len = src.iter().take_while(|&&c| is_word(c) || matches!(c, '$' | '-' | '.' | ':')).count();
    &src[..len]
}

enum JsxMode {
    Tag(usize), // nested TypeScript type arguments in the opening tag
    Closing,
    Text,
    Expression(usize),
}

#[derive(Default)]
struct Jsx<'a> {
    closing: std::collections::HashMap<&'a [char], usize>,
    stack: Vec<JsxMode>,
}

impl<'a> Jsx<'a> {
    fn new(src: &'a [char]) -> Self {
        let mut jsx = Self::default();
        // A literal such as "</T>" in a .ts file must not turn <T> into
        // a JSX opener. Use the same script lexer without JSX transitions
        // for this one preliminary pass. Never rescan per candidate.
        let mut script = vec![false; src.len()];
        clean_inner(src, Some(&mut script), None);
        for (i, pair) in src.windows(2).enumerate() {
            if script[i] && pair == ['<', '/'] {
                let name = tag_name(&src[i + 2..]);
                if src.get(i + 2 + name.len()) == Some(&'>') {
                    jsx.closing.insert(name, i);
                }
            }
        }
        jsx
    }

    fn opens(closing: &std::collections::HashMap<&[char], usize>, src: &[char], i: usize) -> bool {
        let name = tag_name(&src[i + 1..]);
        if closing.get(name).is_none_or(|&close| close <= i) {
            return false;
        }
        let rest = &src[i + 1 + name.len()..];
        if rest.first() == Some(&'>') || (!name.is_empty() && rest.first() == Some(&'<')) {
            return true;
        }
        if name.is_empty() || !rest.first().is_some_and(|c| c.is_whitespace()) {
            return false;
        }
        // A generic arrow can use the same name as a later JSX component.
        let suffix = rest.iter().skip_while(|c| c.is_whitespace()).copied();
        !matches!(suffix.clone().next(), Some('=' | ',')) && !suffix.take(7).eq("extends".chars())
    }

    // Only called for ordinary code tokens. The script lexer handles quoted
    // attributes, comments, templates and regexes without changing this stack.
    fn advance(&mut self, src: &[char], i: usize, expression_start: bool) {
        use JsxMode::*;
        match (self.stack.last_mut(), src[i]) {
            (Some(Text | Tag(0)), '{') => self.stack.push(Expression(1)),
            (Some(mode @ Text), '<') if src.get(i + 1) == Some(&'/') => *mode = Closing,
            (Some(Closing), '>') => {
                self.stack.pop();
            }
            (Some(Text), '<') => self.stack.push(Tag(0)),
            (Some(Tag(depth)), '<') => *depth += 1,
            (Some(Tag(depth)), '>') if *depth > 0 && src[i - 1] != '=' => *depth -= 1,
            (Some(Tag(0)), '>') if src[i - 1] == '/' => {
                self.stack.pop();
            }
            (Some(mode @ Tag(0)), '>') => *mode = Text,
            (Some(Expression(1)), '}') => {
                self.stack.pop();
            }
            (Some(Expression(depth)), '{') => *depth += 1,
            (Some(Expression(depth)), '}') => *depth -= 1,
            (Some(Expression(_)) | None, '<') if expression_start && Self::opens(&self.closing, src, i) => {
                self.stack.push(Tag(0));
            }
            _ => {}
        }
    }
}

/// Blank out comments, string contents, JSX text and regex literals. Newlines stay, so
/// line numbers in the result match the source.
///
/// A template literal `` `a ${b} c` `` becomes `"  (b)  "`: the text is
/// blanked, the expression stays as code inside brackets.
pub fn clean(source: &str) -> String {
    clean_script(source, None).0
}

/// Clean with a narrow completeness check: block comments and templates
/// must close. Quotes remain permissive because JSX prose can contain them.
/// Regex recognition and the cleaned text are identical to `clean`.
/// Unrecognized JSX and regexes can still look like open templates.
pub fn clean_checked(source: &str) -> Option<String> {
    let (text, complete) = clean_script(source, None);
    complete.then_some(text)
}

/// Byte positions that are code, not comments or literal contents. Import
/// scanning uses the original bytes for module strings, but only starts a
/// match at these positions. Reuse the cleaner's template and regex rules.
pub fn code_mask(source: &str) -> Vec<bool> {
    let mut characters = vec![false; source.chars().count()];
    clean_script(source, Some(&mut characters));
    let mut bytes = vec![false; source.len()];
    for ((at, ch), code) in source.char_indices().zip(characters) {
        bytes[at..at + ch.len_utf8()].fill(code);
    }
    bytes
}

fn clean_script(source: &str, code: Option<&mut [bool]>) -> (String, bool) {
    let src: Vec<char> = source.chars().collect();
    let jsx = if source.contains("</") { Jsx::new(&src) } else { Jsx::default() };
    clean_inner(&src, code, Some(jsx))
}

fn clean_inner<'a>(src: &'a [char], mut code: Option<&mut [bool]>, jsx: Option<Jsx<'a>>) -> (String, bool) {
    let indexing = jsx.is_none();
    let mut jsx = jsx.unwrap_or_default();
    let size = src.len();
    let mut out = String::with_capacity(size);
    let mut templates: Vec<i32> = Vec::new(); // brace depth inside each open `${ }`
    let mut index = 0;
    let mut last_char = NONE;
    let mut last_word = String::new();
    let mut in_word = false;
    let mut arrow = false;
    let mut wasted = 0usize; // characters read by regex scans that reached `wasted_until` without closing
    let mut wasted_until = 0usize;
    let mut control_parens: Vec<bool> = Vec::new();
    let mut after_control = false;
    let mut property_word = false;
    let mut complete = true;

    while index < size {
        let ch = src[index];
        let next = if index + 1 < size { src[index + 1] } else { NONE };
        if matches!(jsx.stack.last(), Some(JsxMode::Text)) && !matches!(ch, '<' | '{') {
            out.push(if ch == '\n' { '\n' } else { ' ' });
            index += 1;
            continue;
        }
        let control_regex = after_control;
        if !(ch.is_whitespace() || ch == '/' && matches!(next, '/' | '*')) {
            after_control = false;
        }
        // Only complete script literals prove that a closing tag is
        // quoted. A stray apostrophe, backtick or glob may be JSX prose.
        let mut possible_prose = |end: usize| {
            if let Some(mask) = code.as_deref_mut().filter(|_| indexing) {
                mask[index..end].fill(true);
            }
        };
        if ch == '/' && next == '/' {
            let end = src[index..].iter().position(|&c| c == '\n').map_or(size, |offset| index + offset);
            // A URL in JSX prose can look like a line comment.
            if src[..index].ends_with(&['h', 't', 't', 'p', ':']) || src[..index].ends_with(&['h', 't', 't', 'p', 's', ':']) {
                possible_prose(end);
            }
            blank(&mut out, &src[index..end]);
            index = end;
        } else if ch == '/' && next == '*' {
            let mut end = index + 2;
            while end < size && !(src[end] == '*' && end + 1 < size && src[end + 1] == '/') {
                end += 1;
            }
            let end = if end < size {
                end + 2
            } else {
                complete = false;
                possible_prose(size);
                size
            };
            blank(&mut out, &src[index..end]);
            index = end;
        } else if ch == '\'' || ch == '"' {
            let mut end = index + 1;
            while end < size && src[end] != ch && src[end] != '\n' {
                end += if src[end] == '\\' {
                    if src.get(end + 1) == Some(&'\r') && src.get(end + 2) == Some(&'\n') { 3 } else { 2 }
                } else {
                    1
                };
            }
            let mut end = end.min(size);
            out.push('"');
            blank(&mut out, &src[index + 1..end]);
            if end < size && src[end] == ch {
                out.push('"');
                end += 1;
            } else {
                possible_prose(end);
            }
            index = end;
            last_char = '"';
            last_word.clear();
        } else if ch == '`' || (ch == '}' && templates.last() == Some(&0)) {
            if ch == '}' {
                templates.pop();
                out.push(')');
            } else {
                out.push('"');
            }
            let opens = |at: usize| at + 1 < size && src[at] == '$' && src[at + 1] == '{';
            let mut end = index + 1;
            while end < size && src[end] != '`' && !opens(end) {
                end += if src[end] == '\\' { 2 } else { 1 };
            }
            let mut end = end.min(size);
            blank(&mut out, &src[index + 1..end]);
            if opens(end) {
                templates.push(0);
                out.push_str(" (");
                end += 2;
                last_char = '(';
            } else {
                if end == size {
                    complete = false;
                    possible_prose(end);
                }
                out.push('"');
                end += 1;
                last_char = '"';
            }
            last_word.clear();
            index = end;
        } else if ch == '/'
            && !(next == '>' && (matches!(jsx.stack.last(), Some(JsxMode::Tag(0)))
                || last_char == '}' && ends_with_jsx_attribute(&out)))
            && (control_regex || if last_char == WORD {
                REGEX_AFTER_WORD.contains(&last_word.as_str())
            } else {
                last_char == NONE || REGEX_AFTER_CHAR.contains(last_char) || (arrow && last_char == '>')
            })
        {
            let mut end = index + 1;
            let mut in_class = false;
            // A line that has already wasted its budget on scans that found no closing
            // slash gets no more: every further slash on it is taken as a division.
            let spent = index < wasted_until && wasted > REGEX_WASTE_MAX;
            while !spent && end < size && src[end] != '\n' && (in_class || src[end] != '/') {
                match src[end] {
                    '\\' => end += 1,
                    '[' => in_class = true,
                    ']' => in_class = false,
                    _ => {}
                }
                end += 1;
            }
            let closed = end < size && src[end] == '/';
            if !spent && !closed {
                // The scan ran to the end of the line for nothing.
                wasted = if end == wasted_until { wasted + (end - index) } else { end - index };
                wasted_until = end;
            }
            if !spent && closed && end > index + 1 {
                end += 1;
                while end < size && src[end].is_alphabetic() {
                    end += 1;
                }
                out.push('"');
                blank(&mut out, &src[index + 1..end]);
                index = end;
                last_char = '"';
            } else {
                out.push(ch);
                index += 1;
                last_char = ch;
            }
            last_word.clear();
        } else {
            if !jsx.closing.is_empty() && matches!(ch, '<' | '>' | '{' | '}') {
                let start = last_char == NONE || REGEX_AFTER_CHAR.contains(last_char)
                    || (arrow && last_char == '>') || (last_char == WORD && REGEX_AFTER_WORD.contains(&last_word.as_str()));
                jsx.advance(src, index, start);
            }
            if let Some(mask) = code.as_deref_mut() {
                mask[index] = true;
            }
            if ch == '(' {
                control_parens.push(!property_word && last_char == WORD && matches!(last_word.as_str(), "if" | "while" | "for" | "with" | "switch" | "catch"));
            } else if ch == ')' {
                after_control = control_parens.pop().unwrap_or(false);
            }
            if let Some(depth) = templates.last_mut() {
                if ch == '{' {
                    *depth += 1;
                } else if ch == '}' {
                    *depth -= 1;
                }
            }
            out.push(ch);
            index += 1;
            if ch.is_alphanumeric() || ch == '_' || ch == '$' {
                if !in_word {
                    property_word = last_char == '.';
                    last_word.clear();
                }
                last_word.push(ch);
                last_char = WORD;
                in_word = true;
                continue;
            }
            if !ch.is_whitespace() {
                arrow = ch == '>' && last_char == '=';
                last_char = ch;
                last_word.clear();
            }
        }
        in_word = false;
    }
    (out, complete && templates.is_empty())
}

/// Tokens of cleaned text with the line each starts on (first line is 1).
///
/// A token is an identifier, one of `=>` `?.` `&&` `||` `??`, or a single
/// punctuation character. Numbers and whitespace are not tokens.
pub fn tokens(text: &str) -> (Vec<&str>, Vec<u32>) {
    let mut found = Vec::new();
    let mut lines = Vec::new();
    let mut line = 1u32;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch == '\n' {
            line += 1;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let mut end = at + ch.len_utf8();
            while let Some(&(position, following)) = chars.peek() {
                if !(is_word(following) || following == '$') {
                    break;
                }
                end = position + following.len_utf8();
                chars.next();
            }
            found.push(&text[at..end]);
            lines.push(line);
            continue;
        }
        let following = chars.peek().map(|&(_, following)| following);
        if matches!((ch, following), ('=', Some('>')) | ('?', Some('.')) | ('&', Some('&')) | ('|', Some('|')) | ('?', Some('?'))) {
            chars.next();
            found.push(&text[at..at + 2]);
            lines.push(line);
            continue;
        }
        if !ch.is_whitespace() && !is_word(ch) {
            found.push(&text[at..at + ch.len_utf8()]);
            lines.push(line);
        }
    }
    (found, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_strings_are_blanked_and_lines_kept() {
        let source = "const a = 'x { y'; // tail (\n/* open [\n still */ const b = \"q\\\"}\";\n";
        let cleaned = clean(source);
        assert_eq!(cleaned.matches('\n').count(), source.matches('\n').count());
        for bracket in ['{', '}', '(', '[', ']'] {
            assert!(!cleaned.contains(bracket), "{bracket} survived in {cleaned:?}");
        }
        assert!(cleaned.contains("const b ="));
    }

    #[test]
    fn template_text_is_blanked_but_its_expressions_stay() {
        let cleaned = clean("const t = `a { ${ items.map((i) => `${i}}`) } b )`;");
        assert!(cleaned.contains("items.map((i) =>"));
        let opens = cleaned.matches(['(', '{', '[']).count();
        let closes = cleaned.matches([')', '}', ']']).count();
        assert_eq!(opens, closes, "{cleaned:?}");
    }

    #[test]
    fn a_regex_is_blanked_and_a_division_is_not() {
        let cleaned = clean("const r = /[/({]\\/\"/gi; const d = total / 2 / count; if (/\\d{2}/.test(v)) {}");
        assert!(cleaned.contains("total / 2 / count"));
        assert!(!cleaned.contains("\\d"));
        assert_eq!(cleaned.matches('{').count(), 1);
        assert_eq!(cleaned.matches('}').count(), 1);
    }

    #[test]
    fn control_header_parentheses_allow_regex_but_call_parentheses_do_not() {
        for header in ["if ((ready))", "while (ready)", "for (;;)", "with (scope)"] {
            let cleaned = clean(&format!("{header} /* comment */ /[{{]/.test(text);"));
            assert!(!cleaned.contains('{'), "{cleaned}");
        }
        for call in ["call()", "object.if()", "object?.while()"] {
            let source = format!("{call} / divisor / denominator;");
            assert_eq!(clean(&source), source);
        }
        let source = "const text = \"prefix\\\r\nimport 'ghost';\"; import 'real';";
        let cleaned = clean(source);
        assert!(!cleaned.contains("ghost"));
        assert!(cleaned.contains("import"));
    }

    #[test]
    fn checked_cleaner_only_rejects_open_block_comments_and_templates() {
        for ending in ["/*", "/* unfinished", "`", "`unfinished", "`closed ${x} unfinished", "`open ${x", "`escaped\\`"] {
            for newline in ["\n", "\r\n"] {
                let source = format!("function f() {{}}{newline}{ending}");
                assert!(clean_checked(&source).is_none(), "{source:?}");
            }
        }
        for source in [
            "function f() {}\n\"oops",
            "function f() {}\r\n'oops",
            "const pattern = /[`]/;",
            "const pattern = /[/*`]/;",
            "const pattern = /unterminated",
            "const text = `closed ${`nested ${value}`} text`;",
            "/* closed */ const text = `closed`;",
            "const text = \"` /*\";",
            "// ` /*",
        ] {
            assert_eq!(clean_checked(source), Some(clean(source)), "{source:?}");
        }
    }

    #[test]
    fn a_long_line_of_unclosed_regex_starts_is_read_in_bounded_time() {
        let hostile = "/[".repeat(400_000);
        let started = std::time::Instant::now();
        let cleaned = clean(&hostile);
        assert_eq!(cleaned.chars().count(), hostile.len());
        assert!(started.elapsed().as_secs() < 20, "took {:?}", started.elapsed());
        // A real regex after such a line is still blanked.
        assert!(!clean(&format!("{hostile}\nconst r = /[{{]/;")).ends_with("/[{]/;"));
    }

    #[test]
    fn tokens_carry_their_lines() {
        let (found, lines) = tokens("a?.b ?? c\n  && (x) => 12 || $y_1;");
        assert_eq!(found, ["a", "?.", "b", "??", "c", "&&", "(", "x", ")", "=>", "||", "$y_1", ";"]);
        assert_eq!(lines, [1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2]);
    }
}
