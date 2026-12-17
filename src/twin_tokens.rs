//! Bounded, language-profiled tokens for lexical similarity, not a parser.
//!
//! Comments and import declarations contribute nothing. Names and literals are
//! blanked in the structure channel; only literals are blanked in the names
//! channel. Templates are one literal, including their interpolation bodies:
//! this deliberately loses detail rather than comparing string contents.

/// A token's two stable hashes and its one-based starting line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub structure: u64,
    pub names: u64,
    pub line: u32,
}

const TOKEN_MAX: usize = 200_000;
const OFFSET: u64 = 0xcbf29ce484222325;
const PRIME: u64 = 0x100000001b3;

/// Stable 64-bit FNV-1a, independent of Rust's randomized hash tables.
pub fn hash(bytes: &[u8]) -> u64 {
    extend_hash(OFFSET, bytes)
}

fn extend_hash(mut value: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        value = (value ^ u64::from(byte)).wrapping_mul(PRIME);
    }
    value
}

// A domain byte keeps a punctuation spelling distinct from a name or keyword.
fn tagged(tag: u8, bytes: &[u8]) -> u64 {
    extend_hash((OFFSET ^ u64::from(tag)).wrapping_mul(PRIME), bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Profile {
    Script,
    Python,
    Rust,
    CSharp,
    Java,
    Cpp,
    Lua,
}

impl Profile {
    fn new(language: &str) -> Self {
        match language {
            "python" | "py" => Self::Python,
            "rust" | "rs" => Self::Rust,
            "csharp" | "c#" | "cs" => Self::CSharp,
            "java" => Self::Java,
            "cpp" | "c" | "c++" => Self::Cpp,
            "lua" => Self::Lua,
            _ => Self::Script,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Literal,
    Punct,
}

#[derive(Clone, Copy)]
struct Raw<'a> {
    bytes: &'a [u8],
    kind: Kind,
    line: u32,
    end_line: u32,
}

impl Raw<'_> {
    fn is(&self, bytes: &[u8]) -> bool {
        self.bytes == bytes
    }
}

#[derive(Clone)]
struct Lexer<'a> {
    bytes: &'a [u8],
    at: usize,
    line: u32,
    profile: Profile,
    regex_allowed: bool,
    // Script control parentheses distinguish `if (x) /regex/` from division.
    parentheses: Vec<bool>,
    control: bool,
    property: bool,
}

fn word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$' || byte >= 128
}

fn word_part(byte: u8) -> bool {
    word_start(byte) || byte.is_ascii_digit()
}

impl<'a> Lexer<'a> {
    fn new(source: &'a str, profile: Profile) -> Self {
        Self {
            bytes: source.as_bytes(),
            at: 0,
            line: 1,
            profile,
            regex_allowed: true,
            parentheses: Vec::new(),
            control: false,
            property: false,
        }
    }

    fn advance(&mut self, end: usize) {
        for at in self.at..end {
            let byte = self.bytes[at];
            if byte == b'\n' || (byte == b'\r' && self.bytes.get(at + 1) != Some(&b'\n')) {
                self.line = self.line.saturating_add(1);
            }
        }
        self.at = end;
    }

    fn line_end(&self, mut at: usize) -> usize {
        while at < self.bytes.len() && !matches!(self.bytes[at], b'\n' | b'\r') {
            at += 1;
        }
        at
    }

    fn block_end(&self, mut at: usize) -> usize {
        at += 2;
        let mut depth = 1usize;
        while at < self.bytes.len() {
            if self.bytes.get(at..at + 2) == Some(b"*/") {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return at;
                }
            } else if self.profile == Profile::Rust && self.bytes.get(at..at + 2) == Some(b"/*") {
                depth += 1;
                at += 2;
            } else {
                at += 1;
            }
        }
        at
    }

    // Lua delimiters are [=*[ ... ]=*]. Each equals run is visited once.
    fn long_open(&self, at: usize) -> Option<(usize, usize)> {
        if self.bytes.get(at) != Some(&b'[') {
            return None;
        }
        let mut end = at + 1;
        while self.bytes.get(end) == Some(&b'=') {
            end += 1;
        }
        (self.bytes.get(end) == Some(&b'[')).then_some((end + 1, end - at - 1))
    }

    fn long_end(&self, mut at: usize, equals: usize) -> usize {
        while at < self.bytes.len() {
            if self.bytes[at] != b']' {
                at += 1;
                continue;
            }
            let start = at;
            at += 1;
            while self.bytes.get(at) == Some(&b'=') {
                at += 1;
            }
            if at - start - 1 == equals && self.bytes.get(at) == Some(&b']') {
                return at + 1;
            }
        }
        at
    }

    fn quoted_end(&self, start: usize, quote: u8, width: usize, verbatim: bool) -> usize {
        let mut at = start + width;
        while at < self.bytes.len() {
            if self.bytes[at] == quote {
                if width == 1 && !verbatim {
                    return at + 1;
                }
                let run = at;
                while self.bytes.get(at) == Some(&quote) && (width == 1 || at - run < width) {
                    at += 1;
                }
                if width > 1 {
                    if at - run >= width {
                        return at;
                    }
                } else if !verbatim || (at - run) % 2 == 1 {
                    return at;
                }
            } else if self.bytes[at] == b'\\'
                && !verbatim
                && !(self.profile == Profile::CSharp && width >= 3)
            {
                at = (at + 2).min(self.bytes.len());
            } else {
                at += 1;
            }
        }
        at
    }

    fn raw_rust_end(&self, start: usize) -> Option<usize> {
        let mut at = start;
        if self.bytes.get(at) == Some(&b'b') || self.bytes.get(at) == Some(&b'c') {
            at += 1;
        }
        if self.bytes.get(at) != Some(&b'r') {
            return None;
        }
        at += 1;
        let marks = at;
        while self.bytes.get(at) == Some(&b'#') {
            at += 1;
        }
        let hashes = at - marks;
        if self.bytes.get(at) != Some(&b'"') {
            return None;
        }
        at += 1;
        while at < self.bytes.len() {
            if self.bytes[at] != b'"' {
                at += 1;
                continue;
            }
            at += 1;
            let marks = at;
            while self.bytes.get(at) == Some(&b'#') {
                at += 1;
            }
            if at - marks >= hashes {
                return Some(marks + hashes);
            }
        }
        Some(at)
    }

    // A Rust apostrophe starts a character only when exactly one character
    // or one escape is followed by its closing quote. Lifetimes stay names.
    fn rust_char(&self, start: usize) -> bool {
        let mut at = start + 1;
        if self.bytes.get(at) == Some(&b'\\') {
            at += 1;
            match self.bytes.get(at) {
                Some(b'u') if self.bytes.get(at + 1) == Some(&b'{') => {
                    at += 2;
                    while self
                        .bytes
                        .get(at)
                        .is_some_and(|byte| byte.is_ascii_hexdigit() || *byte == b'_')
                    {
                        at += 1;
                    }
                    if self.bytes.get(at) != Some(&b'}') {
                        return false;
                    }
                    at += 1;
                }
                Some(b'x') => at += 3,
                Some(_) => at += 1,
                None => return false,
            }
        } else if self
            .bytes
            .get(at)
            .is_some_and(|byte| !matches!(byte, b'\n' | b'\r' | b'\''))
        {
            at += 1;
            while self.bytes.get(at).is_some_and(|byte| byte & 0xc0 == 0x80) {
                at += 1;
            }
        } else {
            return false;
        }
        self.bytes.get(at) == Some(&b'\'')
    }

    fn regex_end(&self, mut at: usize) -> usize {
        at += 1;
        let mut class = false;
        while at < self.bytes.len() && !matches!(self.bytes[at], b'\n' | b'\r') {
            match self.bytes[at] {
                b'\\' => at = (at + 2).min(self.bytes.len()),
                b'[' => {
                    class = true;
                    at += 1;
                }
                b']' => {
                    class = false;
                    at += 1;
                }
                b'/' if !class => {
                    at += 1;
                    while self.bytes.get(at).is_some_and(u8::is_ascii_alphabetic) {
                        at += 1;
                    }
                    return at;
                }
                _ => at += 1,
            }
        }
        at
    }

    // Explicit frames, not recursive calls, handle nested `${ `...` }`.
    fn template_end(&self, start: usize) -> usize {
        // Zero denotes template text; nonzero is interpolation brace depth.
        let mut frames = vec![0usize];
        let mut at = start + 1;
        while at < self.bytes.len() {
            let depth = frames.last().copied().unwrap_or(0);
            let byte = self.bytes[at];
            if depth == 0 {
                match byte {
                    b'\\' => at = (at + 2).min(self.bytes.len()),
                    b'`' => {
                        at += 1;
                        frames.pop();
                        if frames.is_empty() {
                            return at;
                        }
                    }
                    b'$' if self.bytes.get(at + 1) == Some(&b'{') => {
                        frames.push(1);
                        at += 2;
                    }
                    _ => at += 1,
                }
            } else {
                match byte {
                    b'\'' | b'"' => at = self.quoted_end(at, byte, 1, false),
                    b'`' => {
                        frames.push(0);
                        at += 1;
                    }
                    b'/' if self.bytes.get(at + 1) == Some(&b'*') => at = self.block_end(at),
                    b'/' if self.bytes.get(at + 1) == Some(&b'/') => at = self.line_end(at),
                    b'{' => {
                        if let Some(frame) = frames.last_mut() {
                            *frame += 1;
                        }
                        at += 1;
                    }
                    b'}' => {
                        if depth == 1 {
                            frames.pop();
                        } else if let Some(frame) = frames.last_mut() {
                            *frame -= 1;
                        }
                        at += 1;
                    }
                    _ => at += 1,
                }
            }
        }
        at
    }

    fn csharp_interpolated_end(&self, start: usize, verbatim: bool) -> usize {
        #[derive(Clone, Copy)]
        enum Frame {
            Text(bool),
            Expression(usize),
        }
        let mut frames = vec![Frame::Text(verbatim)];
        let mut at = start + 1;
        while at < self.bytes.len() {
            let Some(frame) = frames.last().copied() else {
                return at;
            };
            let byte = self.bytes[at];
            match frame {
                Frame::Text(verbatim) => match byte {
                    b'\\' if !verbatim => at = (at + 2).min(self.bytes.len()),
                    b'"' if verbatim && self.bytes.get(at + 1) == Some(&b'"') => at += 2,
                    b'"' => {
                        frames.pop();
                        at += 1;
                    }
                    b'{' if self.bytes.get(at + 1) == Some(&b'{') => at += 2,
                    b'{' => {
                        frames.push(Frame::Expression(1));
                        at += 1;
                    }
                    _ => at += 1,
                },
                Frame::Expression(depth) => match byte {
                    b'/' if self.bytes.get(at + 1) == Some(&b'*') => at = self.block_end(at),
                    b'/' if self.bytes.get(at + 1) == Some(&b'/') => at = self.line_end(at),
                    b'$' | b'@' => {
                        let prefix = at;
                        while self.bytes.get(at) == Some(&b'$') {
                            at += 1;
                        }
                        let verbatim = self.bytes.get(at) == Some(&b'@');
                        if verbatim {
                            at += 1;
                            if self.bytes.get(at) == Some(&b'$') {
                                at += 1;
                            }
                        }
                        if self.bytes.get(at) == Some(&b'"') {
                            let interpolated = self.bytes[prefix..at].contains(&b'$');
                            let mut end = at;
                            while self.bytes.get(end) == Some(&b'"') {
                                end += 1;
                            }
                            if end - at >= 3 {
                                at = self.quoted_end(at, b'"', end - at, false);
                            } else if interpolated {
                                frames.push(Frame::Text(verbatim));
                                at += 1;
                            } else {
                                at = self.quoted_end(at, b'"', 1, verbatim);
                            }
                        } else if prefix == at {
                            at += 1;
                        }
                    }
                    b'\'' | b'"' => {
                        let mut end = at;
                        while self.bytes.get(end) == Some(&byte) {
                            end += 1;
                            if byte == b'\'' {
                                break;
                            }
                        }
                        let width = if end - at >= 3 { end - at } else { 1 };
                        at = self.quoted_end(at, byte, width, false);
                    }
                    b'{' => {
                        if let Some(frame) = frames.last_mut() {
                            *frame = Frame::Expression(depth + 1);
                        }
                        at += 1;
                    }
                    b'}' => {
                        if depth == 1 {
                            frames.pop();
                        } else if let Some(frame) = frames.last_mut() {
                            *frame = Frame::Expression(depth - 1);
                        }
                        at += 1;
                    }
                    _ => at += 1,
                },
            }
        }
        at
    }

    fn string_end(&self, start: usize) -> Option<usize> {
        let mut at = start;
        let profile = self.profile;
        if profile == Profile::Lua {
            if let Some((body, equals)) = self.long_open(at) {
                return Some(self.long_end(body, equals));
            }
        }
        if profile == Profile::Rust {
            if let Some(end) = self.raw_rust_end(at) {
                return Some(end);
            }
            if matches!(self.bytes.get(at), Some(b'b' | b'c'))
                && matches!(self.bytes.get(at + 1), Some(b'"' | b'\''))
            {
                at += 1;
            }
        }
        if profile == Profile::Python {
            // String prefixes are short; never rescan a long identifier.
            let mut prefix = at;
            while prefix < (at + 3).min(self.bytes.len())
                && matches!(
                    self.bytes[prefix],
                    b'r' | b'R' | b'b' | b'B' | b'f' | b'F' | b'u' | b'U'
                )
            {
                prefix += 1;
            }
            if matches!(self.bytes.get(prefix), Some(b'"' | b'\'')) {
                at = prefix;
            }
        }
        let mut verbatim = false;
        let mut interpolated = false;
        if profile == Profile::CSharp {
            while self.bytes.get(at) == Some(&b'$') {
                interpolated = true;
                at += 1;
            }
            if self.bytes.get(at) == Some(&b'@') {
                verbatim = true;
                at += 1;
                if self.bytes.get(at) == Some(&b'$') {
                    interpolated = true;
                    at += 1;
                }
            }
        }
        if profile == Profile::Cpp {
            // C++ raw strings have a short delimiter (at most 16 bytes).
            let mut raw = at;
            if self.bytes.get(raw..raw + 2) == Some(b"u8") {
                raw += 2;
            } else if matches!(self.bytes.get(raw), Some(b'u' | b'U' | b'L')) {
                raw += 1;
            }
            if self.bytes.get(raw..raw + 2) == Some(b"R\"") {
                let delimiter = raw + 2;
                let mut body = delimiter;
                while body < (delimiter + 17).min(self.bytes.len()) && self.bytes[body] != b'(' {
                    body += 1;
                }
                if self.bytes.get(body) == Some(&b'(') {
                    let delimiter = &self.bytes[delimiter..body];
                    let mut end = body + 1;
                    while end < self.bytes.len() {
                        if self.bytes[end] == b')'
                            && self.bytes.get(end + 1..end + 1 + delimiter.len()) == Some(delimiter)
                            && self.bytes.get(end + 1 + delimiter.len()) == Some(&b'"')
                        {
                            return Some(end + 2 + delimiter.len());
                        }
                        end += 1;
                    }
                    return Some(end);
                }
            }
            if self.bytes.get(at..at + 2) == Some(b"u8")
                && matches!(self.bytes.get(at + 2), Some(b'"' | b'\''))
            {
                at += 2;
            } else if matches!(self.bytes.get(at), Some(b'u' | b'U' | b'L'))
                && matches!(self.bytes.get(at + 1), Some(b'"' | b'\''))
            {
                at += 1;
            }
        }
        let &quote = self.bytes.get(at)?;
        if quote == b'`' && profile == Profile::Script {
            return Some(self.template_end(at));
        }
        if !matches!(quote, b'\'' | b'"') {
            return None;
        }
        if quote == b'\'' && profile == Profile::Rust && !self.rust_char(at) {
            return None;
        }
        let mut width = 1;
        if profile == Profile::Python
            || (quote == b'"' && matches!(profile, Profile::CSharp | Profile::Java))
        {
            let mut end = at;
            while self.bytes.get(end) == Some(&quote)
                && (profile == Profile::CSharp || end - at < 3)
            {
                end += 1;
            }
            if end - at >= 3 {
                width = if profile == Profile::CSharp {
                    end - at
                } else {
                    3
                };
            }
        }
        if profile == Profile::CSharp && interpolated && quote == b'"' && width == 1 {
            return Some(self.csharp_interpolated_end(at, verbatim));
        }
        Some(self.quoted_end(at, quote, width, verbatim))
    }

    fn next(&mut self) -> Option<Raw<'a>> {
        loop {
            let &byte = self.bytes.get(self.at)?;
            if byte.is_ascii_whitespace() {
                self.advance(self.at + 1);
            } else if self.profile == Profile::Python && byte == b'#' {
                self.advance(self.line_end(self.at));
            } else if self.profile == Profile::Lua
                && self.bytes.get(self.at..self.at + 2) == Some(b"--")
            {
                let end = self.long_open(self.at + 2).map_or_else(
                    || self.line_end(self.at),
                    |(body, equals)| self.long_end(body, equals),
                );
                self.advance(end);
            } else if !matches!(self.profile, Profile::Python | Profile::Lua)
                && self.bytes.get(self.at..self.at + 2) == Some(b"//")
            {
                self.advance(self.line_end(self.at));
            } else if !matches!(self.profile, Profile::Python | Profile::Lua)
                && self.bytes.get(self.at..self.at + 2) == Some(b"/*")
            {
                self.advance(self.block_end(self.at));
            } else {
                break;
            }
        }
        let start = self.at;
        let line = self.line;
        let byte = self.bytes[start];
        let (end, kind) = if let Some(end) = self.string_end(start) {
            (end, Kind::Literal)
        } else if (self.profile == Profile::Rust
            && self.bytes.get(start..start + 2) == Some(b"r#")
            && self
                .bytes
                .get(start + 2)
                .is_some_and(|byte| word_start(*byte)))
            || (self.profile == Profile::CSharp
                && byte == b'@'
                && self
                    .bytes
                    .get(start + 1)
                    .is_some_and(|byte| word_start(*byte)))
        {
            let mut end = start + if self.profile == Profile::Rust { 3 } else { 2 };
            while self.bytes.get(end).is_some_and(|byte| word_part(*byte)) {
                end += 1;
            }
            // Keep the escape prefix in the names channel. In the structure
            // channel this whole spelling is one name, never a keyword.
            (end, Kind::Word)
        } else if self.profile == Profile::Script
            && byte == b'/'
            && self.regex_allowed
            && self.bytes.get(start + 1) != Some(&b'=')
        {
            (self.regex_end(start), Kind::Literal)
        } else if word_start(byte) {
            let mut end = start + 1;
            while self.bytes.get(end).is_some_and(|byte| word_part(*byte)) {
                end += 1;
            }
            (end, Kind::Word)
        } else if byte.is_ascii_digit() {
            let mut end = start + 1;
            while let Some(&next) = self.bytes.get(end) {
                if next.is_ascii_alphanumeric()
                    || next == b'_'
                    || (next == b'.' && self.bytes.get(end + 1).is_some_and(u8::is_ascii_digit))
                    || (matches!(next, b'+' | b'-')
                        && matches!(self.bytes.get(end - 1), Some(b'e' | b'E' | b'p' | b'P')))
                    || (self.profile == Profile::Cpp
                        && next == b'\''
                        && self
                            .bytes
                            .get(end + 1)
                            .is_some_and(u8::is_ascii_alphanumeric))
                {
                    end += 1;
                } else {
                    break;
                }
            }
            (end, Kind::Literal)
        } else {
            const OPERATORS: &[&[u8]] = &[
                b">>>=", b"===", b"!==", b"**=", b"<<=", b">>=", b">>>", b"...", b"??=", b"&&=",
                b"||=", b"..=", b"==", b"!=", b"<=", b">=", b"++", b"--", b"&&", b"||", b"=>",
                b"->", b"::", b"+=", b"-=", b"*=", b"/=", b"%=", b"&=", b"|=", b"^=", b"<<", b">>",
                b"**", b"??", b"?.", b"..", b"//", b":=", b"~=",
            ];
            let width = OPERATORS
                .iter()
                .find(|operator| self.bytes[start..].starts_with(operator))
                .map_or(1, |operator| operator.len());
            (start + width, Kind::Punct)
        };
        self.advance(end);
        let raw = Raw {
            bytes: &self.bytes[start..end],
            kind,
            line,
            end_line: self.line,
        };
        if self.profile == Profile::Script {
            let was_control = self.control;
            self.control = !self.property
                && raw.kind == Kind::Word
                && matches!(
                    raw.bytes,
                    b"if" | b"while" | b"for" | b"with" | b"switch" | b"catch"
                );
            self.property = raw.is(b".") || raw.is(b"?.");
            self.regex_allowed = match raw.bytes {
                b"(" => {
                    self.parentheses.push(was_control);
                    true
                }
                b")" => self.parentheses.pop().unwrap_or(false),
                b"]" | b"++" | b"--" | b"." | b"?." => false,
                b"}" => true,
                b"return" | b"throw" | b"case" | b"delete" | b"void" | b"typeof" | b"yield"
                | b"await" | b"else" | b"do" | b"in" | b"of" => true,
                _ => raw.kind == Kind::Punct,
            };
        }
        Some(raw)
    }
}

fn keyword(bytes: &[u8], profile: Profile) -> bool {
    let word = std::str::from_utf8(bytes).unwrap_or("");
    match profile {
        Profile::Script => matches!(
            word,
            "abstract"
                | "as"
                | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "declare"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "get"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "keyof"
                | "let"
                | "namespace"
                | "new"
                | "of"
                | "override"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "satisfies"
                | "set"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "try"
                | "type"
                | "typeof"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
                | "never"
                | "unknown"
                | "any"
                | "number"
                | "string"
                | "boolean"
                | "symbol"
                | "bigint"
        ),
        Profile::Python => matches!(
            word,
            "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "try"
                | "while"
                | "with"
                | "yield"
                | "match"
                | "case"
        ),
        Profile::Rust => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
                | "union"
        ),
        Profile::Lua => matches!(
            word,
            "and"
                | "break"
                | "do"
                | "else"
                | "elseif"
                | "end"
                | "for"
                | "function"
                | "goto"
                | "if"
                | "in"
                | "local"
                | "not"
                | "or"
                | "repeat"
                | "return"
                | "then"
                | "until"
                | "while"
        ),
        Profile::Java => matches!(
            word,
            "abstract"
                | "assert"
                | "boolean"
                | "break"
                | "byte"
                | "case"
                | "catch"
                | "char"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "extends"
                | "final"
                | "finally"
                | "float"
                | "for"
                | "if"
                | "implements"
                | "import"
                | "instanceof"
                | "int"
                | "interface"
                | "long"
                | "native"
                | "new"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "record"
                | "return"
                | "sealed"
                | "short"
                | "static"
                | "strictfp"
                | "super"
                | "switch"
                | "synchronized"
                | "this"
                | "throw"
                | "throws"
                | "transient"
                | "try"
                | "var"
                | "void"
                | "volatile"
                | "while"
                | "yield"
                | "permits"
        ),
        Profile::CSharp => matches!(
            word,
            "abstract"
                | "as"
                | "async"
                | "await"
                | "base"
                | "bool"
                | "break"
                | "byte"
                | "case"
                | "catch"
                | "char"
                | "checked"
                | "class"
                | "const"
                | "continue"
                | "decimal"
                | "default"
                | "delegate"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "event"
                | "explicit"
                | "extern"
                | "finally"
                | "fixed"
                | "float"
                | "for"
                | "foreach"
                | "get"
                | "global"
                | "goto"
                | "if"
                | "implicit"
                | "in"
                | "int"
                | "interface"
                | "internal"
                | "is"
                | "lock"
                | "long"
                | "namespace"
                | "new"
                | "object"
                | "operator"
                | "out"
                | "override"
                | "params"
                | "partial"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "record"
                | "ref"
                | "required"
                | "return"
                | "sbyte"
                | "sealed"
                | "set"
                | "short"
                | "sizeof"
                | "stackalloc"
                | "static"
                | "string"
                | "struct"
                | "switch"
                | "this"
                | "throw"
                | "try"
                | "typeof"
                | "uint"
                | "ulong"
                | "unchecked"
                | "unsafe"
                | "ushort"
                | "using"
                | "var"
                | "virtual"
                | "void"
                | "volatile"
                | "when"
                | "where"
                | "while"
                | "with"
                | "yield"
                | "init"
        ),
        Profile::Cpp => matches!(
            word,
            "alignas"
                | "alignof"
                | "asm"
                | "auto"
                | "bool"
                | "break"
                | "case"
                | "catch"
                | "char"
                | "char8_t"
                | "char16_t"
                | "char32_t"
                | "class"
                | "concept"
                | "const"
                | "consteval"
                | "constexpr"
                | "constinit"
                | "const_cast"
                | "continue"
                | "co_await"
                | "co_return"
                | "co_yield"
                | "decltype"
                | "default"
                | "delete"
                | "do"
                | "double"
                | "dynamic_cast"
                | "else"
                | "enum"
                | "explicit"
                | "export"
                | "extern"
                | "float"
                | "for"
                | "friend"
                | "goto"
                | "if"
                | "inline"
                | "int"
                | "long"
                | "mutable"
                | "namespace"
                | "new"
                | "noexcept"
                | "operator"
                | "private"
                | "protected"
                | "public"
                | "register"
                | "reinterpret_cast"
                | "requires"
                | "return"
                | "short"
                | "signed"
                | "sizeof"
                | "static"
                | "static_assert"
                | "static_cast"
                | "struct"
                | "switch"
                | "template"
                | "this"
                | "thread_local"
                | "throw"
                | "try"
                | "typedef"
                | "typeid"
                | "typename"
                | "union"
                | "unsigned"
                | "using"
                | "virtual"
                | "void"
                | "volatile"
                | "wchar_t"
                | "while"
                | "and"
                | "or"
                | "not"
                | "xor"
                | "bitand"
                | "bitor"
                | "compl"
                | "and_eq"
                | "or_eq"
                | "xor_eq"
                | "not_eq"
        ),
    }
}

fn literal_word(bytes: &[u8], profile: Profile) -> bool {
    match profile {
        Profile::Python => matches!(bytes, b"True" | b"False" | b"None"),
        Profile::Lua => matches!(bytes, b"true" | b"false" | b"nil"),
        Profile::Script => matches!(bytes, b"true" | b"false" | b"null" | b"undefined"),
        Profile::Cpp => matches!(bytes, b"true" | b"false" | b"nullptr" | b"NULL"),
        _ => matches!(bytes, b"true" | b"false" | b"null"),
    }
}

#[derive(Clone, Copy)]
enum Import {
    Semicolon,
    Line,
    Script,
    Lua,
    LuaEnd,
}

// A C# directive is a namespace path, a static type import, or an alias.
// A resource declaration instead has a variable after its type. Reject
// generics/nullable/array suffixes here: without `static` or `Alias =`,
// those are types, not namespace directives. Bound malformed lookahead.
fn csharp_using(first: Option<Raw<'_>>, look: &mut Lexer<'_>) -> bool {
    let Some(first) = first.filter(|token| token.kind == Kind::Word) else {
        return false;
    };
    if first.is(b"var") {
        return false;
    }
    if first.is(b"static") || first.is(b"unsafe") {
        return true;
    }
    let mut next = look.next();
    if next.is_some_and(|token| token.is(b"=")) {
        return true;
    }
    for _ in 0..128 {
        match next {
            Some(token) if token.is(b";") => return true,
            Some(token) if token.is(b".") || token.is(b"::") => {
                if !look.next().is_some_and(|token| token.kind == Kind::Word) {
                    return false;
                }
                next = look.next();
            }
            _ => return false,
        }
    }
    false
}

// Lookahead uses a borrowed source and a fresh cursor. It never copies an
// input-sized parenthesis stack and visits at most a fixed number of tokens.
fn import_kind(raw: Raw<'_>, lexer: &Lexer<'_>, boundary: bool) -> Option<Import> {
    if !boundary {
        return None;
    }
    let mut look = Lexer::new("", lexer.profile);
    look.bytes = lexer.bytes;
    look.at = lexer.at;
    look.line = lexer.line;
    let next = look.next();
    match lexer.profile {
        Profile::Python if raw.is(b"from") || raw.is(b"import") => Some(Import::Line),
        Profile::Java if raw.is(b"import") => Some(Import::Semicolon),
        Profile::Script
            if raw.is(b"import") && !next.is_some_and(|token| token.is(b"(") || token.is(b".")) =>
        {
            Some(Import::Script)
        }
        Profile::Cpp
            if raw.is(b"#")
                && next.is_some_and(|token| {
                    token.is(b"include") || token.is(b"include_next") || token.is(b"import")
                }) =>
        {
            Some(Import::Line)
        }
        Profile::Cpp if raw.is(b"import") => Some(Import::Semicolon),
        Profile::Cpp
            if raw.is(b"using")
                && !next.is_some_and(|token| token.is(b"(") || token.is(b"var")) =>
        {
            Some(Import::Semicolon)
        }
        Profile::CSharp if raw.is(b"using") => {
            csharp_using(next, &mut look).then_some(Import::Semicolon)
        }
        Profile::CSharp if raw.is(b"global") && next.is_some_and(|token| token.is(b"using")) => {
            Some(Import::Semicolon)
        }
        Profile::Rust
            if raw.is(b"use")
                || (raw.is(b"extern") && next.is_some_and(|token| token.is(b"crate"))) =>
        {
            Some(Import::Semicolon)
        }
        Profile::Rust if raw.is(b"pub") => {
            let mut candidate = next;
            if candidate.is_some_and(|token| token.is(b"(")) {
                // Visibility is `pub(crate)` or `pub(in path)`, not an
                // arbitrarily nested expression. Bound malformed lookahead.
                for _ in 0..16 {
                    candidate = look.next();
                    if candidate.is_none_or(|token| token.is(b")")) {
                        candidate = look.next();
                        break;
                    }
                }
            }
            let importing = candidate.is_some_and(|token| {
                token.is(b"use")
                    || (token.is(b"extern") && look.next().is_some_and(|token| token.is(b"crate")))
            });
            importing.then_some(Import::Semicolon)
        }
        Profile::Lua => {
            let is_loader =
                |token: Raw<'_>| matches!(token.bytes, b"require" | b"dofile" | b"loadfile");
            if is_loader(raw)
                && next.is_some_and(|token| token.is(b"(") || token.kind == Kind::Literal)
            {
                return Some(Import::Lua);
            }
            if raw.is(b"local") && next.is_some_and(|token| token.kind == Kind::Word) {
                let assign = look.next();
                let loader = look.next();
                let argument = look.next();
                if assign.is_some_and(|token| token.is(b"="))
                    && loader.is_some_and(is_loader)
                    && argument.is_some_and(|token| token.is(b"(") || token.kind == Kind::Literal)
                {
                    return Some(Import::Lua);
                }
            }
            None
        }
        _ => None,
    }
}

/// Tokenize without executing source. Unknown language names use the script
/// profile. More than 200,000 retained tokens returns `None`, never a misleading
/// prefix; ordinary empty input returns `Some(Vec::new())`. Work and memory are
/// linear in the input, without input depth recursion. Tokens keep line positions
/// from the original source.
pub fn tokenize_checked(source: &str, language: &str) -> Option<Vec<Token>> {
    let profile = Profile::new(language);
    let mut lexer = Lexer::new(source, profile);
    let mut tokens = Vec::new();
    let mut previous: Option<Raw<'_>> = None;
    let mut skipping: Option<Import> = None;
    let mut depth = 0usize;
    let mut module_literal = false;
    while let Some(raw) = lexer.next() {
        let lua_boundary = matches!(skipping, Some(Import::LuaEnd));
        if lua_boundary {
            skipping = None;
            if raw.is(b";") {
                previous = Some(raw);
                continue;
            }
        }
        let new_line = previous.is_some_and(|last| raw.line > last.end_line && !last.is(b"\\"));
        if let Some(mode) = skipping {
            let ends_at_newline = match mode {
                Import::Line => depth == 0,
                Import::Script => depth == 0 && module_literal,
                Import::Semicolon | Import::Lua | Import::LuaEnd => false,
            };
            if new_line && ends_at_newline {
                skipping = None;
            }
        }
        let boundary = lua_boundary
            || previous.is_none_or(|last| new_line || matches!(last.bytes, b";" | b"{" | b"}"));
        if skipping.is_none() {
            if let Some(mode) = import_kind(raw, &lexer, boundary) {
                skipping = Some(mode);
                depth = 0;
                module_literal = false;
            }
        }
        if skipping.is_some() {
            let lua = matches!(skipping, Some(Import::Lua));
            match raw.bytes {
                b"(" | b"[" | b"{" => depth += 1,
                b")" | b"]" | b"}" => {
                    depth = depth.saturating_sub(1);
                    if lua && depth == 0 {
                        skipping = Some(Import::LuaEnd);
                    }
                }
                b";" if depth == 0 => skipping = None,
                _ => {}
            }
            module_literal |= raw.kind == Kind::Literal;
            if lua && raw.kind == Kind::Literal && depth == 0 {
                skipping = Some(Import::LuaEnd);
            }
            previous = Some(raw);
            continue;
        }
        let token = if raw.kind == Kind::Literal
            || (raw.kind == Kind::Word && literal_word(raw.bytes, profile))
        {
            let value = tagged(b'L', b"");
            Token {
                structure: value,
                names: value,
                line: raw.line,
            }
        } else if raw.kind == Kind::Word && !keyword(raw.bytes, profile) {
            Token {
                structure: tagged(b'I', b""),
                names: tagged(b'I', raw.bytes),
                line: raw.line,
            }
        } else {
            let value = tagged(if raw.kind == Kind::Word { b'K' } else { b'P' }, raw.bytes);
            Token {
                structure: value,
                names: value,
                line: raw.line,
            }
        };
        if tokens.len() == TOKEN_MAX {
            return None;
        }
        tokens.push(token);
        previous = Some(raw);
    }
    Some(tokens)
}

/// A bounded function body and metadata. Coordinates refer to the original file;
/// `start` is the declaration line, `end` the inclusive closing/body line.
#[derive(Clone, Debug)]
pub(crate) struct FunctionUnit {
    pub name: String,
    pub simple: String,
    pub start: u32,
    pub end: u32,
    pub tokens: Vec<Token>,
    pub calls: Vec<String>,
    pub calls_complete: bool,
    /// Nonexclusive causes, once per function/cause. Their sum can exceed the
    /// number of incomplete functions. Empty exactly when calls_complete.
    pub call_reasons: Vec<&'static str>,
    pub parameters: Vec<String>,
    pub parameters_complete: bool,
}

/// Rejected function candidates, grouped by the exact extraction bound.
/// Whole-file rejection uses the measured identity count (at least one):
/// discovering exact lexical units beyond the bound would defeat that bound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FunctionOmission {
    pub bound: &'static str,
    pub limit: usize,
    pub dropped: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReasonCount {
    pub reason: &'static str,
    pub count: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct FunctionScan {
    pub units: Vec<FunctionUnit>,
    pub measure_unread: bool,
    /// Cost-reader identities (overloads may merge; nested functions may belong
    /// to an outer lexical unit). Not a count of eligible independent bodies.
    pub measured_functions: usize,
    /// Distinct lexical candidates filtered by the requested token minimum.
    pub below_minimum: usize,
    pub recovered_functions: usize,
    /// `file:` rows count files (at most one); `function:` rows count affected
    /// functions; `identity:` rows count noncallable cost-outline identities.
    /// Call reasons on each unit are nonexclusive, once per cause.
    pub extent_reasons: Vec<ReasonCount>,
    pub omissions: Vec<FunctionOmission>,
}

fn unit_reason(reasons: &mut Vec<&'static str>, reason: &'static str) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

fn extent_reason(reasons: &mut Vec<ReasonCount>, reason: &'static str, count: usize) {
    if let Some(row) = reasons.iter_mut().find(|row| row.reason == reason) {
        if reason.starts_with("file:") {
            row.count = row.count.max(count);
        } else {
            row.count += count;
        }
    } else if count != 0 {
        reasons.push(ReasonCount { reason, count });
    }
}

fn unit_covers(unit: &FunctionUnit, name: &str, line: u32) -> bool {
    unit.name == name
        || (unit.simple == unit_simple(name) && unit.start == line)
        || (unit.start < line && line <= unit.end)
}

// Cost outlines can name a type scope as well as its methods. Such an identity
// is useful for cost ownership, but is never a recoverable function. Match the
// qualified declared type name, not merely its last segment: `A.A` can be a
// genuine constructor/method, while `A` is the type itself.
fn unit_noncallable_identities(
    raw: &[Raw<'_>],
    measured: &[(String, crate::shape::Shape)],
    profile: Profile,
) -> std::collections::HashSet<(String, u32)> {
    let mut excluded = std::collections::HashSet::new();
    if profile != Profile::Script {
        return excluded;
    }
    let mut declarations: std::collections::HashSet<(String, u32)> =
        std::collections::HashSet::new();
    let mut closes = vec![raw.len(); raw.len()];
    let mut stack = Vec::new();
    for (at, token) in raw.iter().enumerate() {
        if token.kind != Kind::Punct {
            continue;
        }
        match token.bytes {
            b"(" | b"[" | b"{" => stack.push(at),
            b")" | b"]" | b"}" => {
                if let Some(open) = stack.pop() {
                    closes[open] = at;
                }
            }
            _ => {}
        }
    }
    let mut owners: Vec<(usize, String)> = Vec::new();
    for at in 0..raw.len() {
        while owners.last().is_some_and(|owner| owner.0 < at) {
            owners.pop();
        }
        if raw[at].kind != Kind::Word
            || !matches!(raw[at].bytes, b"class" | b"interface" | b"enum" | b"namespace" | b"module" | b"type")
        {
            continue;
        }
        let Some(name) = raw.get(at + 1).filter(|name| name.kind == Kind::Word && name.bytes.len() <= 256) else {
            continue;
        };
        let simple = String::from_utf8_lossy(name.bytes);
        let qualified = if let Some((_, owner)) = owners.last() {
            if owner.len() + 1 + simple.len() > 256 {
                continue;
            }
            format!("{owner}.{simple}")
        } else {
            simple.into_owned()
        };
        declarations.insert((qualified.clone(), raw[at].line));
        declarations.insert((qualified.clone(), name.line));
        if raw[at].is(b"type") {
            continue;
        }
        let mut body = at + 2;
        let limit = (body + 4096).min(raw.len());
        while body < limit {
            match raw[body].bytes {
                b";" | b"=" | b"}" => break,
                // Another declaration is not part of this header. In
                // particular, repeated `class Name` JSX prose must not incur
                // a 4,096-token scan for every apparent declaration.
                b"class" | b"interface" | b"enum" | b"namespace" | b"module" | b"type" => break,
                b"{" => {
                    if closes[body] < raw.len() {
                        owners.push((closes[body], qualified));
                    }
                    break;
                }
                b"(" | b"[" if closes[body] < limit => body = closes[body],
                _ => {}
            }
            body += 1;
        }
    }
    for (name, shape) in measured {
        if declarations.contains(&(name.clone(), shape.line)) {
            excluded.insert((name.clone(), shape.line));
        }
    }
    excluded
}

fn unit_script_extent_disagreement(source: &str) -> (bool, bool) {
    let mut lexer = Lexer::new(source, Profile::Script);
    let mut multiline_quote = false;
    let mut jsx_slash = false;
    let mut previous: Option<Raw<'_>> = None;
    while let Some(raw) = lexer.next() {
        if raw.kind == Kind::Literal {
            multiline_quote |= matches!(raw.bytes.first(), Some(b'\'' | b'"'))
                && raw.end_line > raw.line;
            // A generic regex token after `<` can consume a closing JSX tag,
            // following methods and their braces without unbalancing the file.
            // This is an uncertainty detector, not a JSX parser. A regex with
            // the same spelling also gets conservative fallback metadata.
            if previous.is_some_and(|token| token.is(b"<")) && raw.bytes.starts_with(b"/") {
                let mut at = 1;
                let limit = raw.bytes.len().min(256);
                while at < limit && (word_part(raw.bytes[at]) || matches!(raw.bytes[at], b'.' | b':' | b'-')) {
                    at += 1;
                }
                while at < limit && raw.bytes[at].is_ascii_whitespace() {
                    at += 1;
                }
                jsx_slash |= raw.bytes.get(at) == Some(&b'>');
            }
        }
        previous = Some(raw);
    }
    (multiline_quote, jsx_slash)
}

// Expression-position `<Name ...` / `<>` is markup or a TS type assertion.
// Neither can provide trustworthy call metadata without parsing JSX. This is
// per body, never a suffix-wide rule. `send<T>()` and `left < right` are not
// expression-position openings and retain their ordinary lexical call facts.
fn unit_jsx_body(raw: &[Raw<'_>]) -> bool {
    raw.iter().enumerate().any(|(at, token)| {
        token.is(b"<")
            && raw.get(at + 1).is_some_and(|next| next.kind == Kind::Word || next.is(b">"))
            && (at == 0 || matches!(raw[at - 1].bytes,
                b"return" | b"=>" | b"=" | b"(" | b"[" | b"," | b":" | b"?" |
                b"&&" | b"||" | b"??"))
    })
}

fn unit_raw_tokens(source: &str, profile: Profile, cost_tokens: bool) -> Option<Vec<Raw<'_>>> {
    if cost_tokens {
        let (tokens, lines) = crate::lexer::tokens(source);
        if tokens.len() > TOKEN_MAX {
            return None;
        }
        return Some(tokens.into_iter().zip(lines).map(|(text, line)| Raw {
            bytes: text.as_bytes(),
            kind: if text.starts_with(['\'', '"', '`'])
                || text.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                Kind::Literal
            } else if text.chars().next().is_some_and(crate::lexer::is_word) {
                Kind::Word
            } else {
                Kind::Punct
            },
            line,
            end_line: line,
        }).collect());
    }
    let mut lexer = Lexer::new(source, profile);
    let mut raw = Vec::new();
    while let Some(token) = lexer.next() {
        if raw.len() == TOKEN_MAX {
            return None;
        }
        raw.push(token);
    }
    Some(raw)
}

fn unit_omission(
    omissions: &mut Vec<FunctionOmission>,
    bound: &'static str,
    limit: usize,
    dropped: usize,
) {
    if let Some(row) = omissions
        .iter_mut()
        .find(|row| row.bound == bound && row.limit == limit)
    {
        row.dropped += dropped;
    } else {
        omissions.push(FunctionOmission {
            bound,
            limit,
            dropped,
        });
    }
}

fn unit_simple(name: &str) -> &str {
    name.rsplit(['.', ':']).next().unwrap_or(name)
}

fn unit_call_declaration(raw: &[Raw<'_>], mut at: usize, profile: Profile) -> bool {
    if profile == Profile::Lua {
        while at >= 2 && matches!(raw[at - 1].bytes, b"." | b":") && raw[at - 2].kind == Kind::Word
        {
            at -= 2;
        }
    }
    at > 0
        && (matches!(raw[at - 1].bytes, b"function" | b"fn" | b"def")
            || (raw[at - 1].is(b"*") && at > 1 && raw[at - 2].is(b"function")))
}

// Literal bodies remain opaque to fingerprints. Byte hints deliberately do not
// try to locate executable interpolation ranges: if an interpolated literal
// could hide a call, its enclosing call set cannot establish absence.
fn unit_opaque_call(bytes: &[u8], profile: Profile) -> bool {
    if profile == Profile::Script {
        return bytes.first() == Some(&b'`')
            && bytes.windows(2).any(|part| part == b"${")
            && (bytes.contains(&b'(')
                || bytes.iter().filter(|&&b| b == b'`').take(3).count() == 3);
    }
    if !bytes.contains(&b'(') {
        return false;
    }
    match profile {
        Profile::Python => {
            bytes
                .iter()
                .take(3)
                .take_while(|&&b| !matches!(b, b'\'' | b'"'))
                .any(|&b| matches!(b, b'f' | b'F'))
                && bytes.contains(&b'{')
        }
        Profile::CSharp => {
            bytes.iter().take_while(|&&b| b != b'"').any(|&b| b == b'$') && bytes.contains(&b'{')
        }
        _ => false,
    }
}

// Fingerprints still treat the entire template as one literal. Call metadata
// alone reads ordinary interpolation expressions. No recursion, and a shared
// token budget per literal bounds even a deeply nested/very wide expression.
// Braces, nested templates, regex/division and type applications deliberately
// remain uncertain: accepting a subset is safer than proving false absence.
fn unit_template_calls(bytes: &[u8]) -> (Vec<&[u8]>, Option<&'static str>) {
    let mut calls = Vec::new();
    let mut at = 1;
    let mut budget = 4096usize;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at = (at + 2).min(bytes.len()),
            b'`' if at + 1 == bytes.len() => return (calls, None),
            b'$' if bytes.get(at + 1) == Some(&b'{') => {
                let mut lexer = Lexer::new("", Profile::Script);
                lexer.bytes = bytes;
                lexer.at = at + 2;
                let mut frames = Vec::new();
                let mut previous: Option<Raw<'_>> = None;
                loop {
                    if budget == 0 {
                        return (calls, Some("interpolation token cap"));
                    }
                    budget -= 1;
                    let Some(token) = lexer.next() else {
                        return (calls, Some("complex interpolation"));
                    };
                    // Do not consume regexes, templates or blocks as if their
                    // contents had been inspected for executable calls.
                    if token.bytes.starts_with(b"/")
                        || token.bytes.starts_with(b"`")
                        || matches!(token.bytes, b"{" | b";" | b"=>" | b"<" | b">" | b">>" | b">>>")
                        || (token.kind == Kind::Word
                            && keyword(token.bytes, Profile::Script)
                            && !matches!(token.bytes, b"this" | b"new" | b"await" | b"typeof" | b"void"))
                    {
                        return (calls, Some("complex interpolation"));
                    }
                    if token.kind == Kind::Punct
                        && !matches!(token.bytes,
                            b"(" | b")" | b"[" | b"]" | b"}" | b"." | b"?." | b"," |
                            b"+" | b"-" | b"*" | b"%" | b"?" | b":" |
                            b"==" | b"===" | b"!=" | b"!==" | b"&&" | b"||" | b"??" |
                            b"&" | b"|" | b"^" | b"~")
                    {
                        return (calls, Some("complex interpolation"));
                    }
                    match token.bytes {
                        b"}" if frames.is_empty() => {
                            at = lexer.at;
                            break;
                        }
                        b"(" | b"[" => {
                            if frames.len() == 128 {
                                return (calls, Some("interpolation frame cap"));
                            }
                            if token.is(b"(") {
                                if let Some(last) = previous {
                                    if last.kind == Kind::Word
                                        && !keyword(last.bytes, Profile::Script)
                                    {
                                        calls.push(last.bytes);
                                    } else if matches!(last.bytes, b")" | b"]" | b"?.")
                                        || last.kind == Kind::Literal
                                    {
                                        return (calls, Some("complex interpolation"));
                                    }
                                }
                            }
                            frames.push(token.bytes);
                        }
                        b")" | b"]" => {
                            let Some(open) = frames.pop() else {
                                return (calls, Some("complex interpolation"));
                            };
                            if !matches!((open, token.bytes), (b"(", b")") | (b"[", b"]")) {
                                return (calls, Some("complex interpolation"));
                            }
                        }
                        b"}" => return (calls, Some("complex interpolation")),
                        _ => {}
                    }
                    previous = Some(token);
                }
            }
            b'`' => return (calls, Some("complex interpolation")),
            _ => at += 1,
        }
    }
    (calls, Some("complex interpolation"))
}

// Recognize the lexical `name<Type, Nested<Item>>(...)` shape, not bindings.
// Ordinary comparisons and non-call type uses are not incomplete metadata.
// Only a closed call shape with unsupported type syntax, or a scan that reaches
// its fixed budget before deciding, is incomplete. Do not hide inner tokens:
// a comparison's right side can itself contain genuine calls.
fn unit_generic_call(
    raw: &[Raw<'_>],
    pairs: &[usize],
    start: usize,
    end: usize,
) -> (Option<usize>, bool) {
    let limit = (start + 256).min(end);
    let mut at = start + 1;
    let mut depth = 1usize;
    let mut supported = true;
    while at < limit {
        if raw[at].kind == Kind::Word
            && !raw[at].is(b"new")
            && raw.get(at + 1).is_some_and(|t| t.is(b"("))
        {
            supported = false;
        }
        match raw[at].bytes {
            b"<" => depth += 1,
            b">" | b">>" | b">>>" => {
                let count = raw[at].bytes.len();
                if count > depth {
                    return (None, true);
                }
                depth -= count;
                if depth == 0 {
                    let param = if raw.get(at + 1).is_some_and(|t| t.is(b"(")) {
                        Some(at + 1)
                    } else if raw.get(at + 1).is_some_and(|t| t.is(b"?."))
                        && raw.get(at + 2).is_some_and(|t| t.is(b"("))
                    {
                        Some(at + 2)
                    } else {
                        None
                    };
                    return if param.is_some() && !supported {
                        (None, false)
                    } else {
                        (param, true)
                    };
                }
            }
            b"(" | b"[" | b"{" => {
                if pairs[at] >= limit {
                    return (None, false);
                }
                if (at + 1..pairs[at]).any(|i| {
                    raw[i].kind == Kind::Word
                        && !raw[i].is(b"new")
                        && raw.get(i + 1).is_some_and(|t| t.is(b"("))
                }) {
                    supported = false;
                }
                at = pairs[at] + 1;
                continue;
            }
            b")" | b"]" | b"}" | b";" => return (None, true),
            b"." | b"::" | b"," | b"?" | b":" | b"|" | b"&" | b"*" | b"=" | b"=>" | b"->"
            | b"..." | b"'" | b"+" | b"-" => {}
            _ if raw[at].kind != Kind::Punct => {}
            _ => supported = false,
        }
        at += 1;
    }
    (None, at >= end)
}

fn unit_token(raw: Raw<'_>, profile: Profile) -> Token {
    if raw.kind == Kind::Literal || (raw.kind == Kind::Word && literal_word(raw.bytes, profile)) {
        let value = tagged(b'L', b"");
        Token {
            structure: value,
            names: value,
            line: raw.line,
        }
    } else if raw.kind == Kind::Word && !keyword(raw.bytes, profile) {
        Token {
            structure: tagged(b'I', b""),
            names: tagged(b'I', raw.bytes),
            line: raw.line,
        }
    } else {
        let value = tagged(if raw.kind == Kind::Word { b'K' } else { b'P' }, raw.bytes);
        Token {
            structure: value,
            names: value,
            line: raw.line,
        }
    }
}

// Any unsupported declaration discards the entire parameter list: a complex
// declarator must not yield plausible but wrongly ordered partial metadata.
fn unit_parameters(
    raw: &[Raw<'_>],
    pairs: &[usize],
    start: usize,
    end: usize,
    profile: Profile,
) -> (Vec<String>, bool) {
    let mut result = Vec::new();
    let mut at = start;
    while at < end {
        let first = at;
        let mut stop = at;
        let mut angle = 0usize;
        let mut default = false;
        while stop < end {
            match raw[stop].bytes {
                b"=" if angle == 0 => default = true,
                // A comparison and a generic application in a default can
                // both contain `<`. Do not guess where their commas belong.
                b"<" if default => return (Vec::new(), false),
                b"lambda" if default && profile == Profile::Python => return (Vec::new(), false),
                b"<" => angle += 1,
                b">" => angle = angle.saturating_sub(1),
                b">>" => angle = angle.saturating_sub(2),
                b"," if angle == 0 => break,
                b"(" | b"[" | b"{" if pairs[stop] < end => {
                    stop = pairs[stop] + 1;
                    continue;
                }
                _ => {}
            }
            stop += 1;
        }
        if angle != 0 {
            return (Vec::new(), false);
        }
        let declaration_end = (first..stop).find(|&i| raw[i].is(b"=")).unwrap_or(stop);
        let name = if matches!(
            profile,
            Profile::Script | Profile::Python | Profile::Rust | Profile::Lua
        ) {
            let mut i = first;
            while i < declaration_end
                && matches!(
                    raw[i].bytes,
                    b"..."
                        | b"*"
                        | b"**"
                        | b"&"
                        | b"mut"
                        | b"ref"
                        | b"public"
                        | b"private"
                        | b"readonly"
                )
            {
                i += 1;
            }
            (i < declaration_end
                && raw[i].kind == Kind::Word
                && (i + 1 == declaration_end || matches!(raw[i + 1].bytes, b":" | b"?")))
            .then_some(i)
        } else {
            // C-like typed parameters: the last bare word before the default.
            // Arrays, function declarators and attributes are omitted.
            if (first..declaration_end).any(|i| matches!(raw[i].bytes, b"(" | b"[" | b"{")) {
                None
            } else {
                let name = (first..declaration_end)
                    .rev()
                    .find(|&i| raw[i].kind == Kind::Word && !keyword(raw[i].bytes, profile));
                name.filter(|&i| {
                    // A type alone is not a named parameter. Requiring a
                    // terminal bare name also rejects Java receivers, unnamed
                    // pointer/reference types and qualified type-only entries.
                    i + 1 == declaration_end
                        && (i == first || !matches!(raw[i - 1].bytes, b"." | b"::"))
                        && (first..i).any(|j| {
                            raw[j].kind == Kind::Word
                                && !matches!(
                                    raw[j].bytes,
                                    b"const"
                                        | b"volatile"
                                        | b"readonly"
                                        | b"ref"
                                        | b"out"
                                        | b"in"
                                        | b"params"
                                        | b"final"
                                        | b"struct"
                                        | b"class"
                                        | b"enum"
                                        | b"typename"
                                )
                        })
                })
            }
        };
        if first != stop {
            let Some(name) = name.filter(|&i| raw[i].bytes.len() <= 256) else {
                return (Vec::new(), false);
            };
            if result.len() == 64 {
                return (Vec::new(), false);
            }
            result.push(String::from_utf8_lossy(raw[name].bytes).into_owned());
        }
        at = stop + 1;
    }
    (result, true)
}

// A bounded header walk. Paired argument/default/type brackets are jumped,
// rather than being mistaken for the function body. Object return types are
// transparent when followed by the actual brace or an arrow.
fn unit_body(
    raw: &[Raw<'_>],
    pairs: &[usize],
    mut at: usize,
    script: bool,
    arrow: bool,
) -> Result<usize, bool> {
    let limit = (at + 4096).min(raw.len());
    let mut typed = false;
    let mut angles = 0usize;
    while at < limit {
        match raw[at].bytes {
            b";" | b"=" | b"}" => return Err(false),
            b":" | b"->" => typed = true,
            b"throws" | b"where" | b"requires" => typed = true,
            b"const" | b"noexcept" | b"override" | b"final" | b"volatile" => {}
            b"<" => angles += 1,
            b">" => angles = angles.saturating_sub(1),
            b">>" => angles = angles.saturating_sub(2),
            b"=>" if script && arrow => return Ok(at),
            b"{" => {
                let close = pairs[at];
                if close >= raw.len() {
                    return Err(false);
                }
                if script
                    && typed
                    && (angles > 0
                        || raw
                            .get(close + 1)
                            .is_some_and(|t| matches!(t.bytes, b"{" | b"=>" | b"|" | b"&")))
                {
                    at = close + 1;
                    continue;
                }
                return Ok(at);
            }
            b"(" | b"[" => {
                if pairs[at] >= raw.len() {
                    return Err(false);
                }
                at = pairs[at] + 1;
                continue;
            }
            _ if raw[at].kind == Kind::Word && !typed => return Err(false),
            _ => {}
        }
        at += 1;
    }
    Err(at < raw.len())
}

/// Extract independent, outermost named function bodies without running code.
///
/// `lang::measure` is always the first reader: its `None` returns unread. This
/// adds lexical extents, not a parser. Brace profiles support ordinary named
/// functions/methods and script assigned arrows; Python uses the first dedent
/// outside brackets (including one-line suites); Lua matches function/if/do/
/// repeat blocks. Nested functions/callbacks belong to the enclosing body and
/// are not emitted again. Headers, including parameter names, are excluded.
///
/// Limits: 1,000,000 source bytes, 200,000 raw/body tokens, 512 units; names
/// 256 bytes, calls 256 distinct, parameters 64. The last return value groups
/// rejected candidates by their exact bound (a file-wide bound counts measured
/// identities, at least one; it does not claim an unknown lexical unit count).
/// Below-minimum bodies are not counted as omissions. Only the cost reader
/// decides unread; extent mismatches have separate counted reasons.
///
/// Deliberate gaps: computed/operator methods, C++ constructor initializers,
/// compact record constructors, expression-bodied non-script methods, Python
/// lambdas, Lua assignment-to-anonymous-function names, script wrapper-assigned
/// callbacks and generic arrows without a directly recognizable parameter
/// list. Typed script variable bindings are unsupported; unparenthesized
/// expression arrows end at the first newline outside paired brackets. JSX
/// text is not parsed; extent fallback is explicitly incomplete metadata.
/// Header lookahead is bounded at 4,096 tokens. Destructured/complex
/// parameter lists yield no parameter metadata; calls are lexical names, not
/// resolved targets (fingerprints keep literals opaque). Rust
/// macro trees outside a function are skipped; trees inside a body remain
/// lexical tokens, without attempting expansion.
/// Metadata completeness flags distinguish empty facts from truncated calls or
/// unresolved/over-budget parameters. Never interpret an incomplete call set as
/// evidence that a call is absent.
/// Recovery uses the exact script cost tokens, or approximate measured-line
/// ranges as a last resort. Literal placeholders and header-inclusive line
/// ranges can change token counts/minimum eligibility: recovery, below-minimum
/// and unresolved-identity counts expose that uncertainty instead of unread.
/// Common generic calls are recognized with 256-token type-argument lookahead,
/// including nested types; ordinary comparisons do not imply incomplete calls.
/// Unknown closed call shapes, exhausted lookahead and tagged templates are
/// incomplete. Lua parenthesized/string/table calls retain their simple name.
/// Defaults with ambiguous `<`/bare lambdas and unnamed/receiver parameters
/// yield empty, incomplete parameter metadata rather than invented orders.
/// Ordinary JavaScript/TypeScript interpolation calls alone are inspected with
/// bounded lexical frames. Python/C# call-bearing interpolation stays opaque.
/// Complex interpolation and any fallback remain incomplete and cannot
/// establish call absence. Fallback calls and parameters are always empty:
/// JSX prose can look like executable calls even in accepted cost tokens.
/// Normal raw passes also clear metadata per body for expression-position JSX
/// openings / ambiguous TS type assertions. A `.tsx` suffix alone does not
/// affect metadata; ordinary generic calls/comparisons are not markup openings.
/// Generic call recognition is disabled for JavaScript and plain C paths:
/// their `<...>(...)` spellings are comparisons, not type applications.
/// The existing cost reader may merge overload identities; lexical units keep
/// separate bodies, including declarations on the same line.
pub(crate) fn function_scan(path: &str, source: &str, min_tokens: usize) -> FunctionScan {
    function_scan_inner(path, source, min_tokens, true)
}

fn function_scan_inner(path: &str, source: &str, min_tokens: usize, interpolation: bool) -> FunctionScan {
    let Some(measured) = crate::lang::measure(path, source) else {
        return FunctionScan {
            units: Vec::new(),
            measure_unread: true,
            measured_functions: 0,
            below_minimum: 0,
            recovered_functions: 0,
            extent_reasons: Vec::new(),
            omissions: Vec::new(),
        };
    };
    let mut extent_reasons = Vec::new();
    let mut below = std::collections::HashSet::new();
    let profile = Profile::new(crate::lang::LANGUAGES[crate::lang::of(path).unwrap()].name());
    let (mut units, mut failed, mut omissions) =
        function_extract(path, source, min_tokens, &measured, (&mut extent_reasons, &mut below), interpolation, false);
    // A permissive cost lexer and this profile lexer can disagree without
    // producing unbalanced brackets (for example a JSX quote consuming an
    // entire declaration). New scans must also expose/recover that loss.
    let (suspect_extent, jsx_disagreement) = if !interpolation || failed || !omissions.is_empty() {
        (false, false)
    } else if profile == Profile::Script {
        // The cost outline deliberately has broader identities than independent
        // functions (framework wrappers/type scopes). Their absence alone is
        // NOT an extent failure and must not manufacture whole-class bodies.
        // A generic quote swallowing physical lines is an observable lexer
        // disagreement with the cost cleaner's permissive JSX/line quotes.
        unit_script_extent_disagreement(source)
    } else {
        (true, false)
    };
    if jsx_disagreement {
        failed = true;
        extent_reason(&mut extent_reasons, "file: JSX closing-tag lexer disagreement", 1);
    } else if interpolation && suspect_extent && !failed && omissions.is_empty() && measured.iter().any(|(name, shape)| {
        !units.iter().any(|unit| unit_covers(unit, name, shape.line))
            && !below.contains(&(unit_simple(name).to_string(), shape.line))
    }) {
        failed = true;
        extent_reason(&mut extent_reasons, "file: measured extent gap", 1);
    }
    if failed {
        // The cost reader's exact cleaning policy, not a stricter interpretation
        // of apostrophes/quotes in JSX prose. Quote delimiters carry no extent
        // information. Use the cost reader's tokenization as well: feeding its
        // output through this module's regex/string rules would reinterpret JSX.
        let cleaned = if profile == Profile::Script {
            crate::lexer::clean(source)
        } else {
            source.to_string()
        };
        let fallback_source = if profile == Profile::Script { &cleaned } else { source };
        let raw = match unit_raw_tokens(fallback_source, profile, profile == Profile::Script) {
            Some(raw) => raw,
            None => {
                unit_omission(&mut omissions, "fallback raw tokens per file", TOKEN_MAX, measured.len().max(1));
                Vec::new()
            }
        };
        let excluded = unit_noncallable_identities(&raw, &measured, profile);
        extent_reason(&mut extent_reasons, "identity: excluded noncallable cost scope", excluded.len());
        let callable_measured: Vec<_> = measured.iter()
            .filter(|(name, shape)| !excluded.contains(&(name.clone(), shape.line)))
            .cloned().collect();
        if profile == Profile::Script {
            let (recovered, still_failed, bounds) =
                function_extract(path, &cleaned, min_tokens, &callable_measured, (&mut extent_reasons, &mut below), interpolation, true);
            omissions.extend(bounds);
            if !still_failed {
                units = recovered;
                extent_reason(&mut extent_reasons, "function: cost cleaner extent fallback", units.len());
                for unit in &mut units {
                    unit.calls.clear();
                    unit.call_reasons.clear();
                    unit_reason(&mut unit.call_reasons, "cost cleaner extent fallback");
                    unit.calls_complete = false;
                    unit.parameters.clear();
                    unit.parameters_complete = false;
                }
            }
        }
        // A measured identity must not vanish because an auxiliary lexer
        // disagreed. These are approximate line ranges, NOT parsed bodies.
        // Never infer missing calls or parameter order from them.
        let mut ordered: Vec<_> = callable_measured.iter().collect();
        ordered.sort_by_key(|(_, shape)| shape.line);
        let mut next_lines = vec![None; ordered.len()];
        let mut next_line = None;
        for index in (0..ordered.len()).rev() {
            if index + 1 < ordered.len() && ordered[index + 1].1.line > ordered[index].1.line {
                next_line = Some(ordered[index + 1].1.line);
            }
            next_lines[index] = next_line;
        }
        let mut total: usize = units.iter().map(|unit| unit.tokens.len()).sum();
        for (index, (name, shape)) in ordered.iter().enumerate() {
            if units.iter().any(|unit| unit_covers(unit, name, shape.line)) {
                continue;
            }
            if below.contains(&(unit_simple(name).to_string(), shape.line)) {
                continue;
            }
            let start = raw.partition_point(|token| token.line < shape.line);
            let next_line = next_lines[index];
            let end = next_line.map_or(raw.len(), |line| raw.partition_point(|token| token.line < line));
            let count = end.saturating_sub(start);
            if count < min_tokens {
                extent_reason(&mut extent_reasons, "function: fallback token minimum", 1);
                below.insert((unit_simple(name).to_string(), shape.line));
                continue;
            }
            if name.len() > 256 {
                unit_omission(&mut omissions, "function name bytes", 256, 1);
            } else if units.len() == 512 {
                unit_omission(&mut omissions, "functions per file", 512, 1);
            } else if count > TOKEN_MAX.saturating_sub(total) {
                unit_omission(&mut omissions, "function body tokens per file", TOKEN_MAX, 1);
            } else {
                total += count;
                units.push(FunctionUnit {
                    name: name.to_string(),
                    simple: unit_simple(name).to_string(),
                    start: shape.line,
                    end: next_line.map_or_else(|| raw.last().map_or(shape.line, |t| t.end_line), |line| line - 1),
                    tokens: raw[start..end].iter().map(|&t| unit_token(t, profile)).collect(),
                    calls: Vec::new(),
                    calls_complete: false,
                    call_reasons: vec!["measured line extent fallback"],
                    parameters: Vec::new(),
                    parameters_complete: false,
                });
                extent_reason(&mut extent_reasons, "function: measured line extent fallback", 1);
            }
        }
        units.sort_by_key(|unit| unit.start);
        let unresolved = callable_measured.iter().filter(|(name, shape)| {
            !units.iter().any(|unit| unit_covers(unit, name, shape.line))
                && !below.contains(&(unit_simple(name).to_string(), shape.line))
        }).count();
        extent_reason(&mut extent_reasons, "function: unresolved measured identity", unresolved);
        if unresolved == 0 {
            extent_reason(&mut extent_reasons, "file: recovered extent disagreement", 1);
        }
    }
    let recovered_functions = units.iter().filter(|unit| unit.call_reasons.iter()
        .any(|reason| matches!(*reason, "cost cleaner extent fallback" | "measured line extent fallback"))).count();
    FunctionScan { units, measure_unread: false, measured_functions: measured.len(),
        below_minimum: below.len(), recovered_functions, extent_reasons, omissions }
}

#[allow(dead_code)] // Kept as a compatibility face for existing internal callers.
pub(crate) fn function_units_detailed(
    path: &str,
    source: &str,
    min_tokens: usize,
) -> (Vec<FunctionUnit>, bool, Vec<FunctionOmission>) {
    // Compatibility face keeps its original opaque-interpolation contract.
    // New consumers use function_scan for inspected calls and reason counts.
    let scan = function_scan_inner(path, source, min_tokens, false);
    (scan.units, scan.measure_unread, scan.omissions)
}

fn function_extract(
    path: &str,
    source: &str,
    min_tokens: usize,
    measured: &[(String, crate::shape::Shape)],
    audit: (&mut Vec<ReasonCount>, &mut std::collections::HashSet<(String, u32)>),
    interpolation: bool,
    cost_tokens: bool,
) -> (Vec<FunctionUnit>, bool, Vec<FunctionOmission>) {
    let (extent_reasons, below) = audit;
    if source.len() > 1_000_000 {
        return (
            Vec::new(),
            false,
            vec![FunctionOmission {
                bound: "source bytes per file",
                limit: 1_000_000,
                dropped: measured.len().max(1),
            }],
        );
    }
    let language = crate::lang::LANGUAGES[crate::lang::of(path).unwrap()].name();
    let profile = Profile::new(language);
    let generic_calls = !(profile == Profile::Script
        && [".js", ".jsx", ".mjs", ".cjs"]
            .iter()
            .any(|suffix| path.ends_with(suffix))
        || profile == Profile::Cpp && path.ends_with(".c"));
    let Some(raw) = unit_raw_tokens(source, profile, cost_tokens) else {
        return (
                Vec::new(),
                false,
                vec![FunctionOmission {
                    bound: "raw tokens per file",
                    limit: TOKEN_MAX,
                    dropped: measured.len().max(1),
                }],
            );
    };
    let n = raw.len();
    let mut pairs = vec![n; n];
    let mut brackets: Vec<usize> = Vec::new();
    for (i, token) in raw.iter().enumerate() {
        match token.bytes {
            b"(" | b"[" | b"{" if token.kind == Kind::Punct => brackets.push(i),
            b")" | b"]" | b"}" if token.kind == Kind::Punct => {
                let Some(open) = brackets.pop() else {
                    extent_reason(extent_reasons, "file: lexical bracket mismatch", 1);
                    return (Vec::new(), true, Vec::new());
                };
                if !matches!(
                    (raw[open].bytes, token.bytes),
                    (b"(", b")") | (b"[", b"]") | (b"{", b"}")
                ) {
                    extent_reason(extent_reasons, "file: lexical bracket mismatch", 1);
                    return (Vec::new(), true, Vec::new());
                }
                pairs[open] = i;
                pairs[i] = open;
            }
            _ => {}
        }
    }
    if !brackets.is_empty() {
        extent_reason(extent_reasons, "file: lexical bracket mismatch", 1);
        return (Vec::new(), true, Vec::new());
    }

    // Retain cost-reader names/owner prefixes when the spelling and declaration
    // line match. A per-simple-name index avoids scanning all shapes per token.
    let mut measured_names: std::collections::HashMap<&str, Vec<(&str, u32)>> =
        std::collections::HashMap::new();
    for (name, shape) in measured {
        if unit_simple(name).len() <= 256 {
            measured_names
                .entry(unit_simple(name))
                .or_default()
                .push((name, shape.line));
        }
    }
    for names in measured_names.values_mut() {
        names.sort_unstable_by_key(|(_, line)| *line);
    }

    // Python line indentation and next dedent are computed once with a monotone
    // stack; bracket continuations are excluded from the dedent candidates.
    let mut indents = vec![0usize];
    let mut leading = true;
    for (at, &b) in source.as_bytes().iter().enumerate() {
        if b == b'\n' || (b == b'\r' && source.as_bytes().get(at + 1) != Some(&b'\n')) {
            indents.push(0);
            leading = true;
        } else if leading && b == b' ' {
            *indents.last_mut().unwrap() += 1;
        } else if leading && b == b'\t' {
            let width = indents.last_mut().unwrap();
            *width = (*width / 8 + 1) * 8;
        } else if b != b'\r' {
            leading = false;
        }
    }
    let mut dedent = vec![n; n];
    if profile == Profile::Python {
        let mut starts = Vec::new();
        let mut depth = 0usize;
        for i in 0..n {
            if depth == 0
                && (i == 0 || (raw[i].line > raw[i - 1].end_line && !raw[i - 1].is(b"\\")))
            {
                starts.push(i);
            }
            match raw[i].bytes {
                b"(" | b"[" | b"{" => depth += 1,
                b")" | b"]" | b"}" => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        let mut stack: Vec<usize> = Vec::new();
        for i in starts.into_iter().rev() {
            let width = indents.get(raw[i].line as usize - 1).copied().unwrap_or(0);
            while stack.last().is_some_and(|&j| {
                indents.get(raw[j].line as usize - 1).copied().unwrap_or(0) > width
            }) {
                stack.pop();
            }
            dedent[i] = stack.last().copied().unwrap_or(n);
            stack.push(i);
        }
    }
    let mut lua_end = vec![n; n];
    if profile == Profile::Lua {
        let mut stack = Vec::new();
        for i in 0..n {
            if raw[i].kind != Kind::Word {
                continue;
            }
            match raw[i].bytes {
                b"function" | b"if" | b"do" | b"repeat" => stack.push(i),
                b"end" | b"until" => {
                    let Some(open) = stack.pop() else {
                        extent_reason(extent_reasons, "file: lexical block mismatch", 1);
                        return (Vec::new(), true, Vec::new());
                    };
                    if raw[open].is(b"repeat") != raw[i].is(b"until") {
                        extent_reason(extent_reasons, "file: lexical block mismatch", 1);
                        return (Vec::new(), true, Vec::new());
                    }
                    lua_end[open] = i;
                }
                _ => {}
            }
        }
        if !stack.is_empty() {
            extent_reason(extent_reasons, "file: lexical block mismatch", 1);
            return (Vec::new(), true, Vec::new());
        }
    }

    let mut units = Vec::new();
    let mut omissions = Vec::new();
    let mut total = 0usize;
    let mut i = 0usize;
    let mut owners: Vec<(usize, String)> = Vec::new();
    while i < n {
        while owners.last().is_some_and(|owner| owner.0 < i) {
            owners.pop();
        }
        if profile == Profile::Rust && raw[i].is(b"!") {
            let mut tree = i + 1;
            if i > 0
                && raw[i - 1].is(b"macro_rules")
                && raw.get(tree).is_some_and(|t| t.kind == Kind::Word)
            {
                tree += 1;
            }
            if raw
                .get(tree)
                .is_some_and(|t| matches!(t.bytes, b"(" | b"[" | b"{"))
            {
                i = pairs[tree] + 1;
                continue;
            }
        }
        if !matches!(profile, Profile::Python | Profile::Lua)
            && matches!(raw[i].bytes, b"class" | b"struct" | b"impl")
            && raw
                .get(i + 1)
                .is_some_and(|t| t.kind == Kind::Word && t.bytes.len() <= 256)
        {
            let mut at = i + 2;
            while at < (i + 128).min(n) && !matches!(raw[at].bytes, b"{" | b";") {
                at += 1;
            }
            if at < n && raw[at].is(b"{") {
                owners.push((
                    pairs[at],
                    String::from_utf8_lossy(raw[i + 1].bytes).into_owned(),
                ));
            }
        }
        if raw[i].kind != Kind::Word {
            i += 1;
            continue;
        }
        let word = raw[i];
        // Primary/record type headers are not method declarations, even when
        // a measured constructor on that line happens to share the type name.
        if i > 0 && matches!(raw[i - 1].bytes, b"record" | b"class" | b"struct" | b"interface") {
            i += 1;
            continue;
        }
        let explicit = i > 0 && matches!(raw[i - 1].bytes, b"function" | b"fn" | b"def");
        // Lua `function table:method` / `function table.method`.
        let mut declaration = i;
        let mut name_at = i;
        if profile == Profile::Lua && word.is(b"function") {
            name_at = i + 1;
            while name_at + 2 < n
                && raw[name_at].kind == Kind::Word
                && matches!(raw[name_at + 1].bytes, b"." | b":")
            {
                name_at += 2;
            }
        } else if profile == Profile::Lua {
            i += 1;
            continue;
        }
        if name_at >= n || raw[name_at].kind != Kind::Word {
            i += 1;
            continue;
        }
        let simple_bytes = raw[name_at].bytes;
        let simple = std::str::from_utf8(simple_bytes).unwrap_or("");
        let mut param = name_at + 1;
        // Generic method/function names; no recursive descent or rescans.
        if raw.get(param).is_some_and(|t| t.is(b"<")) {
            let limit = (param + 256).min(n);
            while param < limit && !raw[param].is(b"(") {
                param += 1;
            }
            if param == limit && limit < n && !raw[param].is(b"(") {
                if explicit || !owners.is_empty() {
                    unit_omission(&mut omissions, "function generic header tokens", 256, 1);
                }
                i += 1;
                continue;
            }
        }
        let assigned = profile == Profile::Script
            && raw.get(name_at + 1).is_some_and(|t| t.is(b"="))
            && !(name_at > 0
                && matches!(
                    raw[name_at - 1].bytes,
                    b":" | b"=>" | b"|" | b"&" | b"<" | b"?"
                ));
        let mut assigned_function = false;
        if assigned {
            param = name_at + 2;
            if raw.get(param).is_some_and(|t| t.is(b"async")) {
                param += 1;
            }
            if raw.get(param).is_some_and(|t| t.is(b"function")) {
                assigned_function = true;
                param += 1;
                if raw.get(param).is_some_and(|t| t.is(b"*")) {
                    param += 1;
                }
                if raw.get(param).is_some_and(|t| t.kind == Kind::Word) {
                    param += 1;
                }
            }
        }
        let single = assigned
            && raw.get(param).is_some_and(|t| t.kind == Kind::Word)
            && raw.get(param + 1).is_some_and(|t| t.is(b"=>"));
        let parens = raw.get(param).is_some_and(|t| t.is(b"("));
        if !parens && !single {
            i += 1;
            continue;
        }
        if !assigned
            && !explicit
            && profile != Profile::Lua
            && ((keyword(simple_bytes, profile)
                && !matches!(
                    simple_bytes,
                    b"get" | b"set" | b"async" | b"static" | b"override" | b"readonly"
                ))
                || (i > 0 && matches!(raw[i - 1].bytes, b"." | b"?." | b"new")))
        {
            i += 1;
            continue;
        }
        let close = if single { param } else { pairs[param] };
        if close >= n {
            i += 1;
            continue;
        }
        let (body, end, next) = if profile == Profile::Python {
            if !explicit {
                i += 1;
                continue;
            }
            declaration = i - 1;
            if declaration > 0 && raw[declaration - 1].is(b"async") {
                declaration -= 1;
            }
            let mut colon = close + 1;
            let header_limit = (close + 4096).min(n);
            while colon < header_limit && !raw[colon].is(b":") {
                if matches!(raw[colon].bytes, b"(" | b"[" | b"{") {
                    colon = pairs[colon] + 1;
                } else {
                    colon += 1;
                }
            }
            if colon >= header_limit || !raw[colon].is(b":") {
                if header_limit < n && colon >= header_limit {
                    unit_omission(&mut omissions, "function header tokens", 4096, 1);
                }
                i += 1;
                continue;
            }
            let body = colon + 1;
            let end = if raw.get(body).is_some_and(|t| t.line == raw[colon].line) {
                let mut end = body;
                while end < n {
                    if end > body
                        && raw[end].line > raw[end - 1].end_line
                        && !raw[end - 1].is(b"\\")
                    {
                        break;
                    }
                    if matches!(raw[end].bytes, b"(" | b"[" | b"{") {
                        end = pairs[end] + 1;
                    } else {
                        end += 1;
                    }
                }
                end
            } else {
                dedent[declaration]
            };
            (body, end, end)
        } else if profile == Profile::Lua {
            (close + 1, lua_end[i], lua_end[i].saturating_add(1))
        } else {
            let body = match unit_body(
                &raw,
                &pairs,
                close + 1,
                profile == Profile::Script,
                assigned && !assigned_function,
            ) {
                Ok(body) => body,
                Err(bounded) => {
                    if bounded {
                        unit_omission(&mut omissions, "function header tokens", 4096, 1);
                    }
                    i += 1;
                    continue;
                }
            };
            if profile == Profile::Cpp && raw[close + 1..body].iter().any(|t| t.is(b":")) {
                i += 1;
                continue;
            }
            if assigned && !raw[body].is(b"=>") && !assigned_function {
                i += 1;
                continue;
            }
            if raw[body].is(b"=>") {
                let body = body + 1;
                if body >= n {
                    i += 1;
                    continue;
                }
                if raw[body].is(b"{") {
                    (body + 1, pairs[body], pairs[body] + 1)
                } else {
                    let mut end = body;
                    while end < n {
                        if matches!(raw[end].bytes, b";" | b"," | b"}" | b")" | b"]")
                            || (end > body
                                && raw[end].line > raw[end - 1].end_line
                                && raw[end].line > raw[body].line)
                        {
                            break;
                        }
                        if matches!(raw[end].bytes, b"(" | b"[" | b"{") {
                            end = pairs[end] + 1;
                        } else {
                            end += 1;
                        }
                    }
                    (body, end, end)
                }
            } else {
                (body + 1, pairs[body], pairs[body] + 1)
            }
        };
        if end > n || body > end {
            i += 1;
            continue;
        }
        // Ordinary call expressions followed by a block are not declarations.
        let known = measured_names.get(simple).and_then(|names| {
            let at = names.partition_point(|(_, line)| *line < raw[declaration].line);
            names
                .get(at)
                .filter(|(_, line)| *line <= raw.get(body).map_or(raw[close].line, |t| t.line))
        });
        if !explicit && !assigned && profile != Profile::Lua && owners.is_empty() && known.is_none()
        {
            i += 1;
            continue;
        }
        let count = end - body;
        if count < min_tokens {
            below.insert((simple.to_string(), raw[declaration].line));
        }
        if count >= min_tokens {
            if simple_bytes.len() > 256 || known.is_some_and(|(name, _)| name.len() > 256) {
                unit_omission(&mut omissions, "function name bytes", 256, 1);
            } else if units.len() == 512 {
                unit_omission(&mut omissions, "functions per file", 512, 1);
            } else if count > TOKEN_MAX - total {
                unit_omission(
                    &mut omissions,
                    "function body tokens per file",
                    TOKEN_MAX,
                    1,
                );
            } else {
                let name = if let Some((name, _)) = known {
                    (*name).to_string()
                } else if let Some((_, owner)) = owners.last() {
                    if owner.len() + 1 + simple.len() > 256 {
                        unit_omission(&mut omissions, "function name bytes", 256, 1);
                        i = next.max(i + 1);
                        continue;
                    }
                    format!("{owner}.{simple}")
                } else {
                    simple.to_string()
                };
                let mut calls = Vec::new();
                let mut call_reasons = Vec::new();
                let mut seen = std::collections::HashSet::new();
                for at in body..end {
                    if raw[at].kind == Kind::Literal {
                        if interpolation && profile == Profile::Script && raw[at].bytes.starts_with(b"`") {
                            let (names, reason) = unit_template_calls(raw[at].bytes);
                            if let Some(reason) = reason {
                                unit_reason(&mut call_reasons, reason);
                            }
                            for name in names {
                                if name.len() > 256 {
                                    unit_reason(&mut call_reasons, "call name byte cap");
                                } else if !seen.contains(name) {
                                    if seen.len() == 256 {
                                        unit_reason(&mut call_reasons, "call count cap");
                                    } else {
                                        seen.insert(name);
                                        calls.push(String::from_utf8_lossy(name).into_owned());
                                    }
                                }
                            }
                        } else if unit_opaque_call(raw[at].bytes, profile) {
                            unit_reason(&mut call_reasons, "opaque interpolation");
                        }
                    }
                    if raw[at].kind != Kind::Word {
                        continue;
                    }
                    let property =
                        at > 0 && matches!(raw[at - 1].bytes, b"." | b"?." | b"::" | b"->" | b":");
                    if keyword(raw[at].bytes, profile) && !property {
                        continue;
                    }
                    let mut param = if raw.get(at + 1).is_some_and(|t| t.is(b"(")) {
                        Some(at + 1)
                    } else if profile == Profile::Script
                        && raw.get(at + 1).is_some_and(|t| t.is(b"?."))
                        && raw.get(at + 2).is_some_and(|t| t.is(b"("))
                    {
                        Some(at + 2)
                    } else {
                        None
                    };
                    let lua_short = profile == Profile::Lua
                        && raw
                            .get(at + 1)
                            .is_some_and(|t| t.kind == Kind::Literal || t.is(b"{"));
                    let generic = if generic_calls
                        && !matches!(profile, Profile::Python | Profile::Lua)
                        && raw.get(at + 1).is_some_and(|t| t.is(b"<"))
                    {
                        Some(at + 1)
                    } else if generic_calls
                        && ((profile == Profile::Rust
                            && raw.get(at + 1).is_some_and(|t| t.is(b"::")))
                            || (profile == Profile::Script
                                && raw.get(at + 1).is_some_and(|t| t.is(b"?."))))
                        && raw.get(at + 2).is_some_and(|t| t.is(b"<"))
                    {
                        Some(at + 2)
                    } else {
                        None
                    };
                    let unsupported = profile == Profile::Script
                        && raw
                            .get(at + 1)
                            .is_some_and(|t| t.kind == Kind::Literal && t.bytes.starts_with(b"`"));
                    if param.is_none() && !lua_short && !unsupported && generic.is_none() {
                        continue;
                    }
                    if unit_call_declaration(&raw, at, profile) {
                        continue;
                    }
                    if unsupported {
                        unit_reason(&mut call_reasons, "tagged template");
                        continue;
                    }
                    if let Some(generic) = generic {
                        let (found, complete) = unit_generic_call(&raw, &pairs, generic, end);
                        if !complete {
                            unit_reason(&mut call_reasons, "generic call shape");
                        }
                        param = found;
                    }
                    if param.is_none() && !lua_short {
                        continue;
                    }
                    let after_params = param.map_or(n, |p| pairs[p].saturating_add(1));
                    let declaration_context = at == 0
                        || (at > 0
                            && (matches!(raw[at - 1].bytes, b"{" | b"}" | b";" | b",")
                                || (raw[at - 1].kind == Kind::Word
                                    && !matches!(
                                        raw[at - 1].bytes,
                                        b"return"
                                            | b"await"
                                            | b"throw"
                                            | b"yield"
                                            | b"new"
                                            | b"if"
                                            | b"while"
                                            | b"for"
                                            | b"match"
                                            | b"switch"
                                            | b"case"
                                            | b"assert"
                                            | b"else"
                                            | b"elif"
                                            | b"until"
                                    ))));
                    let method = declaration_context
                        && raw.get(after_params).is_some_and(|t| {
                            matches!(t.bytes, b"{" | b"=>")
                                || (profile == Profile::Script
                                    && t.is(b":")
                                    && unit_body(&raw, &pairs, after_params, true, false).is_ok())
                        });
                    if !method {
                        if raw[at].bytes.len() > 256 {
                            unit_reason(&mut call_reasons, "call name byte cap");
                        } else if !seen.contains(raw[at].bytes) {
                            if seen.len() == 256 {
                                unit_reason(&mut call_reasons, "call count cap");
                            } else {
                                seen.insert(raw[at].bytes);
                                calls.push(String::from_utf8_lossy(raw[at].bytes).into_owned());
                            }
                        }
                    }
                }
                let (mut parameters, mut parameters_complete) = unit_parameters(
                    &raw,
                    &pairs,
                    if single { param } else { param + 1 },
                    if single { param + 1 } else { close },
                    profile,
                );
                if profile == Profile::Script && unit_jsx_body(&raw[body..end]) {
                    calls.clear();
                    call_reasons.clear();
                    unit_reason(&mut call_reasons, "JSX/type-assertion body metadata");
                    parameters.clear();
                    parameters_complete = false;
                }
                units.push(FunctionUnit {
                    name,
                    simple: simple.to_string(),
                    start: raw[declaration].line,
                    end: raw
                        .get(next.saturating_sub(1))
                        .map_or(raw[close].end_line, |t| t.end_line),
                    tokens: raw[body..end]
                        .iter()
                        .map(|&t| unit_token(t, profile))
                        .collect(),
                    calls,
                    calls_complete: call_reasons.is_empty(),
                    call_reasons,
                    parameters,
                    parameters_complete,
                });
                total += count;
            }
        }
        i = next.max(i + 1);
    }
    (units, false, omissions)
}

// Unit tests also check the aggregate number of rejected candidates.
#[cfg(test)]
pub(crate) fn function_units(
    path: &str,
    source: &str,
    min_tokens: usize,
) -> (Vec<FunctionUnit>, bool, usize) {
    let (units, unread, omissions) = function_units_detailed(path, source, min_tokens);
    (units, unread, omissions.iter().map(|row| row.dropped).sum())
}

/// Test convenience: cap exhaustion yields an empty vector, never a prefix.
#[cfg(test)]
pub fn tokenize(source: &str, language: &str) -> Vec<Token> {
    tokenize_checked(source, language).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn scan_separates_true_unread_from_accepted_jsx_extent_disagreement() {
        let source = "function Panel() {\n return (<p>\n don't stop\n a \"lone quote\n </p>);\n}\nfunction Later() { return send(); }\n";
        for source in [source.to_string(), source.replace('\n', "\r\n")] {
            assert_eq!(crate::lang::measure("sample.tsx", &source).unwrap().len(), 2);
            let scan = function_scan("sample.tsx", &source, 1);
            assert!(!scan.measure_unread);
            assert_eq!(scan.units.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(), ["Panel", "Later"]);
            assert!(scan.extent_reasons.iter().any(|r| r.reason == "file: lexical bracket mismatch" && r.count == 1));
            assert_eq!(scan.measured_functions, 2);
            assert_eq!(scan.recovered_functions, 2);
            for unit in scan.units {
                assert!(!unit.calls_complete);
                assert!(!unit.call_reasons.is_empty());
                assert!(!unit.parameters_complete);
            }
        }
        for source in ["function broken() {", "function broken() {} /*", "function broken() { return `open"] {
            let scan = function_scan("sample.ts", source, 1);
            assert!(scan.measure_unread);
            assert!(scan.extent_reasons.is_empty());
        }
    }

    #[test]
    fn ordinary_interpolation_reduces_synthetic_false_incompletes_to_zero() {
        let mut ordinary = 0;
        let mut uncertain = 0;
        for index in 0..100 {
            let source = format!("function item{index}(id) {{ return `label ${{formatName(id)}} ${{obj.trim(id)}}`; }}");
            let scan = function_scan("sample.ts", &source, 1);
            assert_eq!(scan.units.len(), 1);
            assert_eq!(scan.units[0].calls, ["formatName", "trim"]);
            ordinary += usize::from(scan.units[0].calls_complete);
            assert!(scan.units[0].call_reasons.is_empty());
        }
        for expression in [
            "send`text`", "(() => guard())()", "guard<T>(id)", "obj?.(id)",
            "obj[id](id)", "guard!()", r"\u0067uard()", "guard(/}/)",
            "({ run() { guard(); } })", "`nested ${guard()}`",
        ] {
            let source = format!("function item(id) {{ return `${{{expression}}}`; }}");
            let scan = function_scan("sample.ts", &source, 1);
            assert!(!scan.measure_unread, "{expression}");
            assert_eq!(scan.units.len(), 1, "{expression}");
            assert!(!scan.units[0].calls_complete, "{expression}");
            assert!(!scan.units[0].call_reasons.is_empty());
            uncertain += 1;
        }
        assert_eq!((ordinary, uncertain), (100, 10));
    }

    #[test]
    fn scan_reasons_are_distinct_and_explain_each_call_metadata_cap() {
        let calls = (0..258).map(|n| format!("call{n}();")).collect::<String>();
        let long = "x".repeat(257);
        let source = format!("function item(id) {{ {calls} {long}(); {long}(); send`text`; return `${{guard<T>(id)}}`; }}");
        let scan = function_scan("sample.ts", &source, 1);
        assert!(!scan.measure_unread);
        let reasons = &scan.units[0].call_reasons;
        assert_eq!(reasons, &["call count cap", "call name byte cap", "tagged template", "complex interpolation"]);
        assert!(!scan.units[0].calls_complete);
        let scan = function_scan("sample.ts", "function item(id) { return send<T & typeof guard()>(id); }", 1);
        assert_eq!(scan.units[0].call_reasons, ["generic call shape"]);
        for (path, source) in [
            ("sample.py", "def item(id): return f'{guard()}'\n"),
            ("sample.cs", "class Item { string Run() { return $\"{Guard()}\"; } }"),
        ] {
            let scan = function_scan(path, source, 1);
            assert_eq!(scan.units[0].call_reasons, ["opaque interpolation"]);
        }
    }

    #[test]
    fn interpolation_limits_are_bounded_and_do_not_establish_absence() {
        let expression = format!("{}guard(){}", "(".repeat(129), ")".repeat(129));
        let source = format!("function item() {{ return `${{{expression}}}`; }}");
        let scan = function_scan("sample.ts", &source, 1);
        assert_eq!(scan.units[0].call_reasons, ["interpolation frame cap"]);
        let expression = "value + ".repeat(2200) + "guard()";
        let source = format!("function item() {{ return `${{{expression}}}`; }}");
        let scan = function_scan("sample.ts", &source, 1);
        assert_eq!(scan.units[0].call_reasons, ["interpolation token cap"]);
        let source = format!("function item() {{ return `${{{}()}}`; }}", "x".repeat(257));
        let scan = function_scan("sample.ts", &source, 1);
        assert_eq!(scan.units[0].call_reasons, ["call name byte cap"]);
    }

    #[test]
    fn template_text_comments_strings_and_escapes_do_not_invent_calls() {
        for literal in [
            r#"`text guard() \${guard()} ${id}`"#,
            r#"`text ${"guard()"}`"#,
            r#"`text ${/* guard() */ formatName(id)}`"#,
        ] {
            let source = format!("function item(id) {{ return {literal}; }}");
            let scan = function_scan("sample.ts", &source, 1);
            assert!(!scan.measure_unread);
            assert!(scan.units[0].calls_complete, "{literal}: {:?}", scan.units[0].call_reasons);
            assert!(!scan.units[0].calls.iter().any(|name| name == "guard"));
        }
    }

    #[test]
    fn measured_line_fallback_preserves_other_language_named_functions() {
        for (path, source) in [
            ("sample.java", "record Entry(int value) { Entry { guard(value); } }\n"),
            ("sample.cs", "class Entry { int Value() => Guard(); }\n"),
        ] {
            let measured = crate::lang::measure(path, source).unwrap();
            assert!(!measured.is_empty(), "{path}");
            let scan = function_scan(path, source, 1);
            assert!(!scan.measure_unread);
            assert_eq!(scan.measured_functions, measured.len());
            assert!(!scan.units.is_empty(), "{path}");
            assert!(scan.units.iter().all(|u| !u.calls_complete && !u.call_reasons.is_empty()), "{path}: {:?}", scan.units);
            assert!(scan.extent_reasons.iter().any(|r| r.reason == "function: measured line extent fallback"));
            assert_eq!(scan.recovered_functions, scan.units.len());
        }
    }

    #[test]
    fn recovery_filter_counts_are_visible_and_are_not_unread() {
        let source = "function Panel() {\n return (<p>\n don't stop\n a \"lone quote\n </p>);\n}\nfunction Later() { return send(); }\n";
        let scan = function_scan("sample.tsx", source, 10_000);
        assert!(!scan.measure_unread);
        assert_eq!(scan.measured_functions, 2);
        assert_eq!(scan.below_minimum, 2);
        assert_eq!(scan.recovered_functions, 0);
        assert!(scan.units.is_empty());
        assert!(scan.extent_reasons.iter().any(|r| r.reason == "file: recovered extent disagreement" && r.count == 1));
        // New API recognizes interpolation, the compatibility interface keeps
        // the original conservative contract so baseline consumers/tests stand.
        let source = "function item(id) { return `${formatName(id)}`; }";
        assert!(function_scan("sample.ts", source, 1).units[0].calls_complete);
        assert!(!function_units_detailed("sample.ts", source, 1).0[0].calls_complete);
    }

    #[test]
    fn scan_recovery_and_interpolation_megabyte_stress_is_nonrecursive() {
        let cases = [
            ("ordinary interpolation", format!("function item(id) {{ return `{}${{formatName(id)}}`; }}", "x".repeat(980_000))),
            ("JSX recovery", format!("function Panel() {{\n return (<p>\n don't stop\n a \"lone quote\n{}\n </p>);\n}}\nfunction Later() {{ return send(); }}", "message ".repeat(120_000))),
            ("deep interpolation", format!("function item() {{ return `${{{}guard(){}}}`; }}{}", "(".repeat(70_000), ")".repeat(70_000), " ".repeat(840_000))),
            ("class-like JSX prose", format!("class A {{ first() {{ return <div>{}</div>; }} second() {{ return <p>x</p>; }} }}", "class Fake ".repeat(88_000))),
        ];
        for (label, source) in cases {
            assert!((900_000..=1_000_000).contains(&source.len()));
            let start = std::time::Instant::now();
            let scan = function_scan("sample.tsx", &source, 1);
            let elapsed = start.elapsed();
            assert!(!scan.measure_unread, "{label}");
            assert!(!scan.units.is_empty(), "{label}: {:?}", scan.extent_reasons);
            eprintln!("{label}: {} bytes, {elapsed:?}", source.len());
            if !cfg!(debug_assertions) {
                assert!(elapsed < std::time::Duration::from_secs(2), "{label}: {elapsed:?}");
            }
        }
    }

    #[test]
    fn recovery_excludes_class_scopes_and_keeps_two_disjoint_jsx_methods() {
        for source in [
            "class A {\n first() { return <p>{plain} guard() text</p>; }\n second() { return <p>{other} send() text</p>; }\n}\n",
            "class A { first() { return <p>{plain} guard() text</p>; } second() { return <p>{other} send() text</p>; } }\n",
        ] {
            let scan = function_scan("sample.tsx", source, 1);
            assert!(!scan.measure_unread);
            assert_eq!(scan.units.len(), 2, "{source}: {scan:?}");
            assert_eq!(scan.units.iter().map(|unit| unit.name.as_str()).collect::<Vec<_>>(),
                ["A.first", "A.second"]);
            assert_eq!(scan.recovered_functions, 2);
            assert!(scan.extent_reasons.iter().any(|row|
                row.reason == "identity: excluded noncallable cost scope" && row.count == 1),
                "{scan:?}");
            let cleaned = crate::lexer::clean(source);
            assert!(!cleaned.contains("guard") && !cleaned.contains("send"));
            let raw = unit_raw_tokens(&cleaned, Profile::Script, true).unwrap();
            for (unit, marker, other) in [
                (&scan.units[0], b"plain".as_slice(), b"other".as_slice()),
                (&scan.units[1], b"other".as_slice(), b"plain".as_slice()),
            ] {
                // Inclusive line ranges necessarily coincide for same-line
                // methods; their independently paired body token ranges must
                // not include the other method's expression or declaration.
                assert!(unit.tokens.iter().any(|token| token.names == tagged(b'I', marker)));
                assert!(!unit.tokens.iter().any(|token| token.names == tagged(b'I', other)));
                assert!(!unit.tokens.iter().any(|token| token.names == tagged(b'I', b"first")
                    || token.names == tagged(b'I', b"second")));
                assert!(unit.calls.is_empty());
                assert!(unit.parameters.is_empty());
                assert!(!unit.calls_complete && !unit.parameters_complete);
                assert_eq!(unit.call_reasons, ["cost cleaner extent fallback"]);
            }
            assert!(scan.units.iter().map(|unit| unit.tokens.len()).sum::<usize>() < raw.len());
            if scan.units[0].start != scan.units[1].start {
                assert!(scan.units[0].end < scan.units[1].start);
            }
        }
    }

    #[test]
    fn recovered_jsx_prose_never_proves_call_presence() {
        for source in [
            "function Panel(){return <p>plain guard() text</p>;}",
            "function Panel(){return <div>plain guard()<p>x</p></div>;}",
            "function Panel(id){ guard(id); return <p>plain invented() text</p>;}",
        ] {
            let scan = function_scan("sample.tsx", source, 1);
            assert!(!scan.measure_unread);
            assert_eq!(scan.units.len(), 1);
            assert_eq!(scan.recovered_functions, 1);
            let unit = &scan.units[0];
            // Even a real call is discarded: recovery cannot safely separate
            // executable expressions from JSX prose, so it claims neither.
            assert!(unit.calls.is_empty());
            assert!(unit.parameters.is_empty());
            assert!(!unit.calls_complete && !unit.parameters_complete);
            assert_eq!(unit.call_reasons, ["cost cleaner extent fallback"]);
        }
    }

    #[test]
    fn balanced_raw_jsx_metadata_is_unknown_per_body_not_per_suffix() {
        let source = "function Panel(){return <div>plain guard()<p>x</p></div>;}\nfunction helper(id){ return guard<T>(id); }\n";
        let measured = crate::lang::measure("sample.tsx", source).unwrap();
        let mut reasons = Vec::new();
        let mut below = std::collections::HashSet::new();
        let (units, failed, omissions) = function_extract(
            "sample.tsx", source, 1, &measured, (&mut reasons, &mut below), true, false,
        );
        assert!(!failed, "fixture must exercise a balanced, normal raw pass");
        assert!(omissions.is_empty());
        assert_eq!(units.len(), 2);
        assert!(units[0].calls.is_empty());
        assert!(!units[0].calls_complete);
        assert_eq!(units[0].call_reasons, ["JSX/type-assertion body metadata"]);
        assert_eq!(units[1].calls, ["guard"]);
        assert!(units[1].calls_complete);
        for path in ["sample.tsx", "sample.ts"] {
            let scan = function_scan(path, "function helper(id){ return guard<T>(id); }", 1);
            assert_eq!(scan.units[0].calls, ["guard"]);
            assert!(scan.units[0].calls_complete);
            assert!(scan.units[0].call_reasons.is_empty());
            assert_eq!(scan.recovered_functions, 0);
        }
        let scan = function_scan("sample.ts", "function compare(a,b,c){ return a < b > (c) && guard(c); }", 1);
        assert!(scan.units[0].calls_complete);
        assert!(scan.units[0].calls.iter().any(|call| call == "guard"));
    }

    #[test]
    fn production_interpolation_support_is_js_ts_only_python_and_csharp_stay_opaque() {
        for (path, source) in [
            ("sample.py", "def item(id): return f'{format_name(id)}'\n"),
            ("sample.cs", "class Entry { string Item(int id) { return $\"{FormatName(id)}\"; } }"),
        ] {
            let scan = function_scan(path, source, 1);
            assert!(!scan.measure_unread);
            assert_eq!(scan.units.len(), 1);
            assert!(scan.units[0].calls.is_empty());
            assert!(!scan.units[0].calls_complete);
            assert_eq!(scan.units[0].call_reasons, ["opaque interpolation"]);
            assert_eq!(scan.recovered_functions, 0);
        }
        for path in ["sample.js", "sample.ts"] {
            let scan = function_scan(path, "function item(id) { return `${formatName(id)}`; }", 1);
            assert!(scan.units[0].calls_complete);
            assert_eq!(scan.units[0].calls, ["formatName"]);
            assert!(scan.units[0].call_reasons.is_empty());
        }
    }

    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn function_bodies_exclude_headers_and_keep_nested_callbacks() {
        let source = "class Warehouse {\n async fetch(left: Item, right: Item): Promise<{ok: boolean}> {\n  if (guard(left)) return items.map(x => { return send(x, right); });\n  function local(value) { return check(value); }\n  return finish(local(left));\n }\n other(z) { return unrelated(z); }\n}\n";
        let (units, unread, omitted) = function_units("sample.ts", source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(units.len(), 2, "{units:?}");
        let unit = &units[0];
        assert_eq!(unit.name, "Warehouse.fetch");
        assert_eq!(unit.simple, "fetch");
        assert_eq!(unit.parameters, ["left", "right"]);
        assert_eq!(unit.start, 2);
        assert_eq!(unit.end, 6);
        assert_eq!(unit.tokens[0].line, 3);
        assert_eq!(
            unit.calls,
            ["guard", "map", "send", "check", "finish", "local"]
        );
        assert!(unit
            .tokens
            .iter()
            .any(|t| t.names == tagged(b'I', b"local")));
        assert!(!unit
            .tokens
            .iter()
            .any(|t| t.names == tagged(b'I', b"fetch")));
        let swapped = source.replace("left: Item, right: Item", "right: Item, left: Item");
        let (other, _, _) = function_units("sample.ts", &swapped, 1);
        assert_eq!(other[0].parameters, ["right", "left"]);
        assert_eq!(unit.tokens, other[0].tokens);
    }

    #[test]
    fn same_line_methods_and_assigned_arrows_are_independent() {
        let source = "class C { first(a) { return guard(a); } second(b) { return send(b); } }\nconst arrow = async (a: X, b = seed()) : { x: X } => { return wrap(a, b, x => { return x; }); };\nconst expr = x => guard(x);\n";
        let (units, unread, omitted) = function_units("sample.ts", source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(
            units.iter().map(|u| u.simple.as_str()).collect::<Vec<_>>(),
            ["first", "second", "arrow", "expr"]
        );
        assert_eq!(units[0].calls, ["guard"]);
        assert_eq!(units[1].calls, ["send"]);
        assert_eq!(units[2].parameters, ["a", "b"]);
        assert_eq!(units[2].calls, ["wrap"]);
        assert_eq!(units[3].parameters, ["x"]);
        assert_eq!(units[3].calls, ["guard"]);
    }

    #[test]
    fn method_keywords_function_return_types_and_call_metadata() {
        let source = "class C {\n get(key: Key): () => Result {\n  const obj = { local(x) { return check(x); } };\n  function* gen(x) { return send(x); }\n  return cache.get(key);\n }\n}\nconst other = async function named(a) { return cache.delete(a); };\n";
        let (units, unread, omitted) = function_units("sample.ts", source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(units.len(), 2, "{units:?}");
        assert_eq!(units[0].simple, "get");
        assert_eq!(units[0].parameters, ["key"]);
        assert_eq!(units[0].tokens[0].names, tagged(b'K', b"const"));
        assert_eq!(units[0].calls, ["check", "send", "get"]);
        assert_eq!(units[1].simple, "other");
        assert_eq!(units[1].calls, ["delete"]);
    }

    #[test]
    fn class_field_calls_without_semicolons_do_not_steal_the_next_method_body() {
        let source = "class C {\n field = initialize()\n async first(a) {\n  return guard(a)\n }\n second(b) { return send(b); }\n}\n";
        let (units, unread, omitted) = function_units("sample.ts", source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(
            units.iter().map(|u| u.simple.as_str()).collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert_eq!(units[0].calls, ["guard"]);
    }

    #[test]
    fn large_classes_keep_shared_methods_independent() {
        let shared = (0..9).map(|i| format!(
            " shared{i}(left: Item, right: Item) {{ if (guard(left)) return send(left, right); return finish(right); }}\n"
        )).collect::<String>();
        let left = format!("class One {{\n{shared} unrelated(a) {{ return a + 1; }}\n}}\n");
        let right =
            format!("class Two {{\n unrelated(z) {{ while (z) {{ consume(z); }} }}\n{shared}}}\n");
        let (a, _, _) = function_units("one.ts", &left, 1);
        let (b, _, _) = function_units("two.ts", &right, 1);
        assert_eq!(a.len(), 10);
        assert_eq!(b.len(), 10);
        for i in 0..9 {
            assert_eq!(a[i].simple, b[i + 1].simple);
            assert_eq!(
                a[i].tokens.iter().map(|t| t.names).collect::<Vec<_>>(),
                b[i + 1].tokens.iter().map(|t| t.names).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn python_dedent_handles_continuations_and_original_crlf_lines() {
        let source = "class C:\r\n\tdef first(self, a):\r\n\t\tdef local(b):\r\n\t\t\treturn check(b)\r\n\t\treturn wrap(\r\n0,\r\n\t\t\tlocal(a)\r\n\t\t)\r\n\tdef second(self, b): return guard(b)\r\n";
        let (units, unread, omitted) = function_units("sample.py", source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(units.len(), 2, "{units:?}");
        assert_eq!(units[0].start, 2);
        assert_eq!(units[0].end, 8);
        assert_eq!(units[0].parameters, ["self", "a"]);
        assert_eq!(units[0].calls, ["check", "wrap", "local"]);
        assert_eq!(units[1].start, 9);
        assert_eq!(units[1].end, 9);
    }

    #[test]
    fn function_extents_for_all_profiles() {
        for (path, source) in [
            ("sample.rs", "fn first(a: i32) { nested(|| { send(a); }); }\nfn second(b: i32) { guard(b); }\n"),
            ("sample.java", "class C { int first(int a) { return send(a); } int second(int b) { return guard(b); } }"),
            ("sample.cs", "class C { int first(int a) { return send(a); } int second(int b) { return guard(b); } }"),
            ("sample.cpp", "int first(int a) { return send(a); } int second(int b) { return guard(b); }"),
            ("sample.py", "def first(a, b: int = 1):\n    def nested(z):\n        return send(z)\n    return nested(a)\ndef second(c):\n    return guard(c)\n"),
            ("sample.lua", "function first(a, b)\n if guard(a) then\n  local function nested(z) return send(z) end\n  for i=1,2 do send(b) end\n end\n return send(a)\nend\nfunction second(c) return guard(c) end\n"),
        ] {
            let (units, unread, omitted) = function_units(path, source, 1);
            assert!(!unread, "{path}");
            assert_eq!(omitted, 0, "{path}");
            assert_eq!(units.len(), 2, "{path}: {units:?}");
            assert_eq!(units[0].simple, "first", "{path}");
            assert_eq!(units[1].simple, "second", "{path}");
            let expected = if path.ends_with("py") || path.ends_with("lua") { "c" } else { "b" };
            assert_eq!(units[1].parameters, [expected], "{path}");
            assert_eq!(units[1].calls, ["guard"], "{path}");
        }
    }

    #[test]
    fn function_unread_minimum_and_bounds_are_explicit() {
        assert!(function_units("sample.ts", "function broken(a) {", 1).1);
        assert!(function_units("sample.unknown", "x", 1).1);
        assert!(
            function_units("sample.ts", "function small(a) { return a; }", 99)
                .0
                .is_empty()
        );
        let source = (0..520)
            .map(|i| format!("function f{i}(x) {{ return guard(x); }}\n"))
            .collect::<String>();
        let (units, unread, omitted) = function_units("sample.ts", &source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 512);
        assert_eq!(omitted, 8);
        let oversized = format!("function f() {{ {} }}", "x;".repeat(100_001));
        let (units, unread, omitted) = function_units("sample.ts", &oversized, 1);
        assert!(!unread);
        assert!(units.is_empty());
        assert!(omitted > 0);
    }

    #[test]
    fn function_nested_hostile_input_uses_explicit_stacks() {
        let depth = 15_000;
        let source = format!(
            "function outer(x) {{ {}return guard(x);{} }}",
            "function local(x) { ".repeat(depth),
            "}".repeat(depth)
        );
        let before = Instant::now();
        let (units, unread, omitted) = function_units("sample.ts", &source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].calls, ["guard"]);
        assert!(units[0].tokens.len() <= TOKEN_MAX);
        eprintln!(
            "nested function extraction: {} bytes, {} tokens, {:?}",
            source.len(),
            units[0].tokens.len(),
            before.elapsed()
        );
        assert!(
            before.elapsed() < Duration::from_secs(if cfg!(debug_assertions) { 10 } else { 2 })
        );
    }

    #[test]
    fn rust_macro_trees_do_not_create_free_standing_functions() {
        let source = "macro_rules! fake { () => { fn phantom(x: i32) { send(x); } } }\nmake! { fn phantom2(x: i32) { send(x); } }\nfn real(x: i32) { guard(x); }\n";
        let (units, unread, omitted) = function_units("sample.rs", source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].simple, "real");
    }

    #[test]
    fn bounded_metadata_and_destructuring_never_return_partial_parameters() {
        let params = (0..65)
            .map(|i| format!("p{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let calls = (0..300).map(|i| format!("guard{i}();")).collect::<String>();
        let source = format!("function f({params}) {{ {calls} }}\nfunction destructured({{x}}, y) {{ return guard(y); }}");
        let (units, unread, omitted) = function_units("sample.ts", &source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(units.len(), 2);
        assert!(units[0].parameters.is_empty());
        assert!(!units[0].parameters_complete);
        assert_eq!(units[0].calls.len(), 256);
        assert!(!units[0].calls_complete);
        assert!(units[1].parameters.is_empty());
        assert!(!units[1].parameters_complete);
        let long_name = "x".repeat(257);
        let (units, unread, omitted) = function_units(
            "sample.ts",
            &format!("function {long_name}(a) {{ return guard(a); }}"),
            1,
        );
        assert!(!unread);
        assert!(units.is_empty());
        assert_eq!(omitted, 1);
    }

    #[test]
    fn reordered_257_call_sets_report_incomplete_instead_of_proving_absence() {
        let prefix = (0..255).map(|i| format!("guard{i}();")).collect::<String>();
        let left = format!("function f() {{ {prefix} guard255(); guard256(); }}");
        let right = format!("function f() {{ {prefix} guard256(); guard255(); }}");
        let (a, unread, _) = function_units("sample.ts", &left, 1);
        assert!(!unread);
        let (b, unread, _) = function_units("sample.ts", &right, 1);
        assert!(!unread);
        assert_eq!(a[0].calls.len(), 256);
        assert_eq!(b[0].calls.len(), 256);
        assert_eq!(a[0].calls[..255], b[0].calls[..255]);
        assert_ne!(a[0].calls[255], b[0].calls[255]);
        assert!(!a[0].calls_complete);
        assert!(!b[0].calls_complete);
        assert!(a[0].parameters_complete);
        assert!(b[0].parameters_complete);
        // At the exact bound, repeat calls already retained are not omissions.
        let exact = format!("function f() {{ {prefix} guard255(); guard0(); guard255(); }}");
        let (units, _, _) = function_units("sample.ts", &exact, 1);
        assert_eq!(units[0].calls.len(), 256);
        assert!(units[0].calls_complete);
    }

    #[test]
    fn long_call_and_parameter_names_mark_metadata_incomplete_not_ignored_keywords() {
        let long = "x".repeat(257);
        let source = format!("function f() {{ if (guard()) {{ {long}(); }} }}");
        let (units, unread, _) = function_units("sample.ts", &source, 1);
        assert!(!unread);
        assert_eq!(units[0].calls, ["guard"]);
        assert!(!units[0].calls_complete);
        assert!(units[0].parameters_complete);
        let source = format!(
            "function f({long}) {{ function {long}() {{ return 1; }} if (guard()) {{ return {long}; }} }}"
        );
        let (units, unread, _) = function_units("sample.ts", &source, 1);
        assert!(!unread);
        assert_eq!(units[0].calls, ["guard"]);
        assert!(units[0].calls_complete);
        assert!(units[0].parameters.is_empty());
        assert!(!units[0].parameters_complete);
    }

    #[test]
    fn python_inline_suites_follow_logical_lines_not_physical_lines() {
        for (source, end) in [
            ("def first(a): return send(\n a\n); finish(a)\ndef second(b): return guard(b)\n", 3),
            ("def first(a): return send(a) + \\\n a; finish(a)\ndef second(b): return guard(b)\n", 2),
        ] {
            let (units, unread, omitted) = function_units("sample.py", source, 1);
            assert!(!unread);
            assert_eq!(omitted, 0);
            assert_eq!(units.len(), 2, "{units:?}");
            assert_eq!(units[0].end, end);
            assert_eq!(units[0].calls, ["send", "finish"]);
            assert!(units[0].calls_complete);
            assert!(units[0].tokens.iter().any(|t| t.names == tagged(b'I', b"finish")));
            assert_eq!(units[1].simple, "second");
        }
    }

    #[test]
    fn python_annotation_colons_are_not_suite_colons() {
        for annotation in ["{'value': int}", "Annotated[int, {'value': int}]"] {
            let source = format!(
                "def first(a) -> {annotation}:\n return send(a)\ndef second(b): return guard(b)\n"
            );
            let (units, unread, omitted) = function_units("sample.py", &source, 1);
            assert!(!unread);
            assert_eq!(omitted, 0);
            assert_eq!(units.len(), 2, "{units:?}");
            assert_eq!(units[0].tokens[0].line, 2);
            assert_eq!(units[0].tokens[0].names, tagged(b'K', b"return"));
            assert_eq!(units[0].calls, ["send"]);
            assert_eq!(units[0].end, 2);
            assert_eq!(units[1].simple, "second");
        }
    }

    #[test]
    fn default_comparisons_cannot_fabricate_complete_parameter_orders() {
        for (path, source) in [
            (
                "sample.ts",
                "function first(a = x < y, b = seed()) { return send(a, b); }",
            ),
            (
                "sample.py",
                "def first(a = x < y, b = seed()): return send(a, b)\n",
            ),
        ] {
            let (units, unread, _) = function_units(path, source, 1);
            assert!(!unread);
            assert_eq!(units.len(), 1);
            assert!(units[0].parameters.is_empty());
            assert!(!units[0].parameters_complete);
            assert_eq!(units[0].calls, ["send"]);
            assert!(units[0].calls_complete);
        }
        let (units, unread, _) = function_units(
            "sample.py",
            "def first(a = lambda x, y: x + y, b = seed()): return send(a, b)\n",
            1,
        );
        assert!(!unread);
        assert!(!units[0].parameters_complete);
        assert!(units[0].parameters.is_empty());
    }

    #[test]
    fn ternary_calls_are_not_typed_method_declarations() {
        let source = "function first(a: X) { return a ? send(a) : {}; }\nfunction second(a: X) { const obj = { local(x): X { return check(x); } }; return a ? send(a) : {}; }";
        let (units, unread, _) = function_units("sample.ts", source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].calls, ["send"]);
        assert!(units[0].calls_complete);
        assert_eq!(units[1].calls, ["check", "send"]);
        assert!(units[1].calls_complete);
    }

    #[test]
    fn lua_qualified_function_declarations_are_not_calls() {
        let source = "function first(a) function t:inner(x) return send(x) end return a end";
        let (units, unread, _) = function_units("sample.lua", source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].calls, ["send"]);
        assert!(units[0].calls_complete);
        let source = source.replace("return a end", "return t:inner(a) end");
        let (units, unread, _) = function_units("sample.lua", &source, 1);
        assert!(!unread);
        assert_eq!(units[0].calls, ["send", "inner"]);
        assert!(units[0].calls_complete);
    }

    #[test]
    fn unnamed_types_and_java_receivers_do_not_invent_parameter_names() {
        for (path, source) in [
            (
                "sample.cpp",
                "int first(Widget, Widget other) { return send(other); }",
            ),
            (
                "sample.cpp",
                "int first(const Widget, Widget other) { return send(other); }",
            ),
            (
                "sample.cpp",
                "int first(std::Widget, Widget other) { return send(other); }",
            ),
            (
                "sample.java",
                "class C { int first(C this, int other) { return send(other); } }",
            ),
        ] {
            let (units, unread, _) = function_units(path, source, 1);
            assert!(!unread);
            assert_eq!(units.len(), 1, "{path}: {units:?}");
            assert!(units[0].parameters.is_empty(), "{path}: {units:?}");
            assert!(!units[0].parameters_complete, "{path}");
            assert_eq!(units[0].calls, ["send"]);
        }
        let (units, _, _) = function_units(
            "sample.cpp",
            "int first(Widget item, unsigned other) { return send(other); }",
            1,
        );
        assert_eq!(units[0].parameters, ["item", "other"]);
        assert!(units[0].parameters_complete);
    }

    #[test]
    fn common_generic_calls_and_lua_shorthand_are_recognized() {
        let (units, unread, _) = function_units(
            "sample.ts",
            "function first(a: X) { return send<X>(a); }",
            1,
        );
        assert!(!unread);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].calls, ["send"]);
        assert!(units[0].calls_complete);
        let (units, unread, _) =
            function_units("sample.ts", "function first(a: X) { return send?.(a); }", 1);
        assert!(!unread);
        assert_eq!(units[0].calls, ["send"]);
        assert!(units[0].calls_complete);
        let (units, unread, _) = function_units(
            "sample.lua",
            "function first(a) print 'message'; require 'mod'; send {a}; end",
            1,
        );
        assert!(!unread);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].calls, ["print", "require", "send"]);
        assert!(units[0].calls_complete);
    }

    #[test]
    fn ordinary_comparisons_do_not_hide_call_difference_metadata() {
        let source = "function first(value) { if (value < 0) value = Math.abs(value); for (let i = 0; i < 20; i++) { if (i < 3) continue; value += i; } return Math.round(value); }\nfunction second(a, b) { if (a < send(b) && check(a)) return Math.round(a); return a; }";
        let (units, unread, _) = function_units("sample.ts", source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].calls, ["abs", "round"]);
        assert!(units[0].calls_complete);
        assert_eq!(units[1].calls, ["send", "check", "round"]);
        assert!(units[1].calls_complete);
    }

    #[test]
    fn typed_service_generic_calls_preserve_guard_metadata() {
        let source = "class C {\n async first(id: Key) {\n  this.assertAllowed(id);\n  const typed: Map<string, List<Entity>> = new Map();\n  const entity = await this.store.findOne<Entity>(id);\n  const nested = this.store.findMany<Map<string, List<Entity>>>(id);\n  return finish(entity, nested, typed);\n }\n}\n";
        let (units, unread, _) = function_units("sample.ts", source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 1);
        assert_eq!(
            units[0].calls,
            ["assertAllowed", "Map", "findOne", "findMany", "finish"]
        );
        assert!(units[0].calls_complete);
        let generic = format!("{}Entity{}", "Array<".repeat(200), ">".repeat(200));
        let source = format!("function first(a) {{ return send<{generic}>(a); }}");
        let (units, unread, _) = function_units("sample.ts", &source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 1);
        assert!(!units[0].calls_complete);
    }

    #[test]
    fn lua_qualified_declaration_metadata_has_no_depth_recursion_or_prefix_rescans() {
        let source = format!(
            "function first(a) function {}inner(x) return send(x) end return a end",
            "t.".repeat(40_000)
        );
        let before = Instant::now();
        let (units, unread, omitted) = function_units("sample.lua", &source, 1);
        assert!(!unread);
        assert_eq!(omitted, 0);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].calls, ["send"]);
        assert!(units[0].calls_complete);
        eprintln!(
            "qualified Lua declaration metadata: {} bytes, {:?}",
            source.len(),
            before.elapsed()
        );
        assert!(
            before.elapsed() < Duration::from_secs(if cfg!(debug_assertions) { 10 } else { 2 })
        );
    }

    #[test]
    fn detailed_function_omissions_name_the_exact_bound_and_count() {
        let source = (0..520)
            .map(|i| format!("function f{i}(a) {{ return send(a); }}\n"))
            .collect::<String>();
        let (units, unread, omissions) = function_units_detailed("sample.ts", &source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 512);
        assert_eq!(
            omissions,
            [FunctionOmission {
                bound: "functions per file",
                limit: 512,
                dropped: 8,
            }]
        );
        let cases = [
            (
                format!("function {}(a) {{ return send(a); }}", "x".repeat(257)),
                "function name bytes",
                256,
            ),
            (
                format!("function first(a) {{ {} }}", "a;".repeat(100_001)),
                "raw tokens per file",
                TOKEN_MAX,
            ),
            (
                format!(
                    "function first(a) {{ /*{}*/ return send(a); }}",
                    "x".repeat(1_000_000)
                ),
                "source bytes per file",
                1_000_000,
            ),
            (
                format!(
                    "function first(a): {} X {{ return send(a); }}",
                    "X | ".repeat(2_200)
                ),
                "function header tokens",
                4096,
            ),
            (
                format!(
                    "function first<{}>(a) {{ return send(a); }}",
                    (0..300)
                        .map(|i| format!("T{i}"))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                "function generic header tokens",
                256,
            ),
        ];
        for (source, bound, limit) in cases {
            let (units, unread, omissions) = function_units_detailed("sample.ts", &source, 1);
            assert!(!unread, "{bound}");
            assert!(units.is_empty(), "{bound}: {units:?}");
            assert_eq!(
                omissions,
                [FunctionOmission {
                    bound,
                    limit,
                    dropped: 1
                }],
                "{bound}"
            );
        }
        let mut omissions = Vec::new();
        unit_omission(
            &mut omissions,
            "function body tokens per file",
            TOKEN_MAX,
            1,
        );
        unit_omission(
            &mut omissions,
            "function body tokens per file",
            TOKEN_MAX,
            2,
        );
        assert_eq!(
            omissions,
            [FunctionOmission {
                bound: "function body tokens per file",
                limit: TOKEN_MAX,
                dropped: 3,
            }]
        );
        let (_, unread, omissions) =
            function_units_detailed("sample.ts", "function broken(a) {", 1);
        assert!(unread);
        assert!(omissions.is_empty());
        let (_, unread, omissions) =
            function_units_detailed("sample.ts", "function tiny(a) { return a; }", 999);
        assert!(!unread);
        assert!(omissions.is_empty());
    }

    #[test]
    fn call_bearing_opaque_interpolation_cannot_establish_call_absence() {
        for (path, source, direct, call) in [
            (
                "sample.ts",
                "function first(id) { return `${guard()}`; }",
                "function first(id) { return guard(); }",
                "guard",
            ),
            (
                "sample.py",
                "def first(id): return f'{guard()}'\n",
                "def first(id): return guard()\n",
                "guard",
            ),
            (
                "sample.py",
                "def first(id): return Fr'{guard()}'\n",
                "def first(id): return guard()\n",
                "guard",
            ),
            (
                "sample.cs",
                "class C { string First(int id) { return $\"{Guard()}\"; } }",
                "class C { string First(int id) { return Guard(); } }",
                "Guard",
            ),
            (
                "sample.cs",
                "class C { string First(int id) { return @$\"{Guard()}\"; } }",
                "class C { string First(int id) { return Guard(); } }",
                "Guard",
            ),
            (
                "sample.cs",
                "class C { string First(int id) { return $$\"\"\"{{Guard()}}\"\"\"; } }",
                "class C { string First(int id) { return Guard(); } }",
                "Guard",
            ),
        ] {
            let (units, unread, _) = function_units(path, source, 1);
            assert!(!unread, "{path}");
            assert_eq!(units.len(), 1);
            assert!(units[0].calls.is_empty());
            assert!(!units[0].calls_complete, "{path}: {source}");
            let (direct, unread, _) = function_units(path, direct, 1);
            assert!(!unread);
            assert_eq!(direct[0].calls, [call]);
            assert!(direct[0].calls_complete);
        }
    }

    #[test]
    fn simple_interpolation_and_plain_parentheses_keep_complete_call_metadata() {
        for (path, source) in [
            ("sample.ts", "function first(id) { return `item ${id}`; }"),
            (
                "sample.ts",
                "function first(id) { return `plain (message)`; }",
            ),
            (
                "sample.ts",
                "function first(id) { return 'plain (${guard()})'; }",
            ),
            ("sample.py", "def first(id): return f'item {id}'\n"),
            ("sample.py", "def first(id): return f'plain (message)'\n"),
            (
                "sample.cs",
                "class C { string First(int id) { return $\"item {id}\"; } }",
            ),
            (
                "sample.cs",
                "class C { string First(int id) { return $\"plain (message)\"; } }",
            ),
        ] {
            let (units, unread, _) = function_units(path, source, 1);
            assert!(!unread);
            assert_eq!(units.len(), 1);
            assert!(units[0].calls.is_empty());
            assert!(units[0].calls_complete, "{path}: {source}");
        }
    }

    #[test]
    fn python_explicit_continuation_dedent_keeps_the_logical_statement() {
        let source = "def first(a):\n    return a + \\\nsend(a)\ndef second(b): return guard(b)\n";
        let (units, unread, omissions) = function_units_detailed("sample.py", source, 1);
        assert!(!unread);
        assert!(omissions.is_empty());
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].end, 3);
        assert_eq!(units[0].calls, ["send"]);
        assert!(units[0].calls_complete);
        assert!(units[0]
            .tokens
            .iter()
            .any(|t| t.line == 3 && t.names == tagged(b'I', b"send")));
        assert_eq!(units[1].start, 4);
        assert_eq!(units[1].calls, ["guard"]);
    }

    #[test]
    fn python_annotation_bracket_jumps_cannot_bypass_the_header_bound() {
        let source = format!(
            "def first(a) -> Annotated[int, ({})]:\n return send(a)\n",
            "'metadata',".repeat(3000)
        );
        let (units, unread, omissions) = function_units_detailed("sample.py", &source, 1);
        assert!(!unread);
        assert!(units.is_empty());
        assert_eq!(
            omissions,
            [FunctionOmission {
                bound: "function header tokens",
                limit: 4096,
                dropped: 1,
            }]
        );
    }

    #[test]
    fn tagged_templates_hidden_inside_interpolation_make_calls_incomplete() {
        let source = "function first(id) { return `${send`text`}`; }";
        let (units, unread, _) = function_units("sample.ts", source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 1);
        assert!(units[0].calls.is_empty());
        assert!(!units[0].calls_complete);
        let (units, unread, _) =
            function_units("sample.ts", "function first(id) { return `${id}`; }", 1);
        assert!(!unread);
        assert!(units[0].calls_complete);
    }

    #[test]
    fn javascript_and_c_comparisons_are_not_generic_calls() {
        let source = "function first(a,b,c) { return a < b > (c); }";
        for path in ["sample.js", "sample.jsx", "sample.mjs", "sample.cjs"] {
            let (units, unread, omissions) = function_units_detailed(path, source, 1);
            assert!(!unread);
            assert!(omissions.is_empty());
            assert_eq!(units.len(), 1);
            assert!(units[0].calls.is_empty(), "{path}: {units:?}");
            assert!(units[0].calls_complete);
        }
        for path in ["sample.ts", "sample.tsx"] {
            let (units, unread, _) = function_units(path, source, 1);
            assert!(!unread);
            assert_eq!(units[0].calls, ["a"], "{path}");
            assert!(units[0].calls_complete);
        }
        let source = "int first(int a,int b,int c) { return a < b > (c); }";
        let (units, unread, _) = function_units("sample.c", source, 1);
        assert!(!unread);
        assert_eq!(units.len(), 1);
        assert!(units[0].calls.is_empty());
        assert!(units[0].calls_complete);
        let (units, unread, _) = function_units("sample.cpp", source, 1);
        assert!(!unread);
        assert_eq!(units[0].calls, ["a"]);
        assert!(units[0].calls_complete);
        let (units, unread, _) = function_units(
            "sample.js",
            "function first(a,b,c) { return a < guard(b) > (c); }",
            1,
        );
        assert!(!unread);
        assert_eq!(units[0].calls, ["guard"]);
        assert!(units[0].calls_complete);
    }

    fn structures(source: &str, language: &str) -> Vec<u64> {
        tokenize(source, language)
            .iter()
            .map(|token| token.structure)
            .collect()
    }

    fn names(source: &str, language: &str) -> Vec<u64> {
        tokenize(source, language)
            .iter()
            .map(|token| token.names)
            .collect()
    }

    #[test]
    fn fnv_has_fixed_vectors() {
        assert_eq!(hash(b""), 0xcbf29ce484222325);
        assert_eq!(hash(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(hash(b"hello"), 0xa430d84680aabd0b);
    }

    #[test]
    fn structure_blanks_names_and_both_channels_blank_literals() {
        let a = "const apples = 41; function fetch(x) { return x + 'red'; }";
        let b = "const oranges = 98; function store(y) { return y + 'blue'; }";
        assert_eq!(structures(a, "script"), structures(b, "script"));
        assert_ne!(names(a, "script"), names(b, "script"));
        assert_eq!(
            names("let x = 1;", "script"),
            names("let x = 'anything';", "script")
        );
        assert_ne!(
            structures("if (a) return a", "python"),
            structures("while (a) return a", "python")
        );
        assert_eq!(
            structures("αβ = 1", "python"),
            structures("世界 = 2", "python")
        );
    }

    #[test]
    fn comments_and_import_statements_leave_original_lines() {
        let source = "// heading\nimport {\n A, B\n} from\n 'one';\nimport C from 'two'\n\nconst value = \"/* fake */\"; // trailing\n";
        assert_eq!(
            names(source, "script"),
            names("const value = '';", "script")
        );
        assert_eq!(tokenize(source, "script")[0].line, 8);
        assert_eq!(
            names("import('x'); import.meta.url", "script"),
            names("import('y'); import.meta.url", "script")
        );
        assert!(!tokenize("import('x');", "script").is_empty());
        assert_eq!(
            names("/* x */ const n=1;", "script"),
            names("const n=2;", "script")
        );
    }

    #[test]
    fn import_forms_across_profiles() {
        let cases = [
            (
                "python",
                "from ..pkg import (\n A,\n B,\n)\nimport first, \\\n second\nx = 1",
                "x = 2",
            ),
            (
                "rust",
                "pub(crate) use crate::{one, two}; extern crate external; fn f() {}",
                "fn f() {}",
            ),
            (
                "csharp",
                "global using A = Example.Long;\nusing static Example.Other;\nclass C {}",
                "class C {}",
            ),
            (
                "java",
                "import static example.Type.member;\nimport example.*;\nclass C {}",
                "class C {}",
            ),
            (
                "cpp",
                "# include <vector>\n#include \\\n \"other.h\"\nusing namespace example;\nint n;",
                "int n;",
            ),
            (
                "lua",
                "local dep = require(\n 'module'\n)\nrequire 'other'\nlocal x = 1",
                "local x = 2",
            ),
        ];
        for (language, source, expected) in cases {
            assert_eq!(
                names(source, language),
                names(expected, language),
                "{language}"
            );
        }
        assert!(!tokenize("using (resource) { work(); }", "csharp").is_empty());
        assert!(!tokenize("using var resource = Open();", "csharp").is_empty());
        assert!(!tokenize("using Disposable resource = Open();", "csharp").is_empty());
        assert!(!tokenize("pub extern \"C\" fn f() {}", "rust").is_empty());
    }

    #[test]
    fn language_specific_strings_comments_and_lifetimes() {
        let cases = [
            (
                "python",
                "x = fr'''a\n' \" # {x}'''; # comment\n",
                "x = '';",
            ),
            (
                "rust",
                "/* a /* nested */ b */ let x = br###\"a \"## b\"###;",
                "let x = \"\";",
            ),
            (
                "csharp",
                "var x = @\"one \"\" two\n three\";",
                "var x = \"\";",
            ),
            (
                "csharp",
                "var x = $$\"\"\"\"one \"\"\" two\n three\"\"\"\";",
                "var x = \"\";",
            ),
            (
                "csharp",
                "var x = $\"text {F(\"nested\", $\"other {G(\"string\")}\")} end\";",
                "var x = \"\";",
            ),
            (
                "csharp",
                "var x = $@\"text {F(@\"nested \"\" quote\")} end\";",
                "var x = \"\";",
            ),
            (
                "java",
                "String x = \"\"\"one\n two\"\"\";",
                "String x = \"\";",
            ),
            (
                "cpp",
                "auto x = u8R\"tag(one \") two)tag\";",
                "auto x = \"\";",
            ),
            (
                "lua",
                "--[==[ignored\n]==]\nlocal x = [=[a ]==] b]=];",
                "local x = '';",
            ),
            (
                "script",
                "const x = `text ${ f(`inner ${ '}' }`) } end`;",
                "const x = '';",
            ),
            ("script", "const x = /[/'\"{}]+\\//gi;", "const x = '';"),
        ];
        for (language, source, expected) in cases {
            assert_eq!(
                names(source, language),
                names(expected, language),
                "{language}: {source}"
            );
        }
        assert_eq!(
            names("let x = 'é';", "rust"),
            names("let x = '\\u{1234}';", "rust")
        );
        assert!(!tokenize("fn f<'a>(x: &'a str) -> &'a str { x }", "rust").is_empty());
        assert_eq!(
            tokenize("x = '''a\nb'''\ny = 2", "python")
                .last()
                .unwrap()
                .line,
            3
        );
        assert_eq!(
            tokenize("x = 1\ry = 2\r\nz = 3", "python")
                .last()
                .unwrap()
                .line,
            3
        );
        for language in ["script", "java", "cpp", "csharp", "rust"] {
            assert_eq!(
                names(
                    "/* hidden */ x = \"// not a comment\"; // hidden\rx = 2;",
                    language
                ),
                names("x = \"\"; x = 1;", language),
                "{language}"
            );
        }
        assert_eq!(names("# hidden\rx = 2", "python"), names("x = 1", "python"));
    }

    #[test]
    fn regex_context_and_division() {
        assert_eq!(
            names("if (x) /a/.test(x)", "script"),
            names("if (x) /different/.test(x)", "script")
        );
        assert_eq!(tokenize("f(x) / divisor / other;", "script").len(), 9);
        assert_eq!(tokenize("obj.if(x) / divisor / other;", "script").len(), 11);
        assert_eq!(names("auto x = 1'000;", "cpp"), names("auto x = 2;", "cpp"));
        assert_ne!(names("a + b", "script"), names("a ++ b", "script"));
        assert_eq!(names("x = true", "script"), names("x = null", "script"));
    }

    #[test]
    fn csharp_raw_backslashes_do_not_escape_the_closing_delimiter() {
        let raw = r####"var x = """abc\"""; Work();"####;
        assert_eq!(
            names(raw, "csharp"),
            names("var x = \"\"; Work();", "csharp")
        );
        assert_eq!(tokenize(raw, "csharp").len(), 9);
        // Java text blocks still use escapes, unlike C# raw literals.
        let java = r####"String x = """abc\"""more"""; Work();"####;
        assert_eq!(
            names(java, "java"),
            names("String x = \"\"; Work();", "java")
        );
        let nested = r####"var x = $"{F("""abc\""")}"; Work();"####;
        assert_eq!(
            names(nested, "csharp"),
            names("var x = \"\"; Work();", "csharp")
        );
    }

    #[test]
    fn csharp_resource_declarations_are_not_namespace_imports() {
        for declaration in [
            "Stream s = Open();",
            "System.IO.Stream s = Open();",
            "global::System.IO.Stream s = Open();",
            "Resource<T> s = Open();",
            "System.Resource<T> s = Open();",
            "Resource<Other<T>> s = Open();",
            "Stream? s = Open();",
            "Stream[] s = Open();",
            "Resource<T>?[] s = Open();",
            "@Resource @value = Open();",
        ] {
            let mut expected = names("using", "csharp");
            expected.extend(names(declaration, "csharp"));
            expected.extend(names("Work();", "csharp"));
            assert_eq!(
                names(&format!("using {declaration} Work();"), "csharp"),
                expected,
                "{declaration}"
            );
        }
        for directive in [
            "using System.IO;",
            "using global::System.IO;",
            "using Alias = System.IO.Stream;",
            "using Alias = Resource<T>?[];",
            "using static Resource<T>;",
            "using unsafe Pointer = int*;",
        ] {
            assert_eq!(
                names(&format!("{directive} Work();"), "csharp"),
                names("Work();", "csharp"),
                "{directive}"
            );
        }
    }

    #[test]
    fn lua_loader_omission_stops_before_the_next_statement() {
        for import in [
            "local m = require 'm'",
            "local m = require('m')",
            "local m = require(\n'm'\n)",
            "require 'm'",
            "require('m')",
            "dofile 'm'",
            "loadfile('m')",
            "require(other('m'))",
            "local m = require [=[m]=]",
            "local m = require 'm';",
            "require 'm' require('n')",
        ] {
            assert_eq!(
                names(&format!("{import} work()"), "lua"),
                names("work()", "lua"),
                "{import}"
            );
        }
        assert_eq!(tokenize("local m = require 'm' work()", "lua").len(), 3);
    }

    #[test]
    fn escaped_keywords_are_single_identifier_tokens() {
        for (language, a, b) in [
            ("rust", "let r#type=1;", "let r#value=1;"),
            ("csharp", "int @class=1;", "int @value=1;"),
        ] {
            assert_eq!(
                structures(a, language),
                structures(b, language),
                "{language}"
            );
            assert_ne!(names(a, language), names(b, language), "{language}");
            assert_eq!(tokenize(a, language).len(), 5, "{language}");
        }
    }

    #[test]
    fn cap_rejects_whole_file_not_prefix() {
        assert_eq!(tokenize_checked("", "script"), Some(Vec::new()));
        assert_eq!(
            tokenize_checked("// comment only", "script"),
            Some(Vec::new())
        );
        assert!(tokenize_checked(&";".repeat(TOKEN_MAX), "script").is_some());
        assert!(tokenize_checked(&";".repeat(TOKEN_MAX + 1), "script").is_none());
        assert_eq!(tokenize(&";".repeat(TOKEN_MAX), "script").len(), TOKEN_MAX);
        assert!(tokenize(&";".repeat(TOKEN_MAX + 1), "script").is_empty());
        assert!(!tokenize(
            &format!("{}let x=1;", "import 'x';".repeat(50_000)),
            "script"
        )
        .is_empty());
    }

    #[test]
    fn hostile_inputs_are_linear_and_nonrecursive() {
        let cases = [
            ("script", "(".repeat(1_000_000)),
            ("script", "\"".repeat(1_000_000)),
            ("rust", "'x'".repeat(333_333)),
            ("lua", "\"".repeat(1_000_000)),
            ("script", format!("`{}", "${`".repeat(333_333))),
            ("script", "import ".repeat(142_857)),
            ("script", format!("let {} = 1;", "x".repeat(999_980))),
            ("rust", "/*".repeat(500_000)),
            ("rust", format!("r{}\"", "#".repeat(999_990))),
            ("lua", format!("[{}[", "=".repeat(999_990))),
            ("csharp", "\"".repeat(1_000_000)),
            ("csharp", format!("$\"{}", "{$\"".repeat(249_999))),
            ("python", "'".repeat(1_000_000)),
        ];
        for (language, source) in cases {
            let started = Instant::now();
            let tokens = tokenize(&source, language);
            let elapsed = started.elapsed();
            eprintln!(
                "{language}: {} bytes, {} tokens, {elapsed:?}",
                source.len(),
                tokens.len()
            );
            if !cfg!(debug_assertions) {
                assert!(elapsed < Duration::from_secs(2), "{language}: {elapsed:?}");
            }
        }
    }
}
