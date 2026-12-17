//! Conservative evidence for TS/JS instance calls. This module does not
//! execute the project or infer receiver types from method names.
mod cache;
mod factory;
mod index;

use crate::graph::Graph;
use crate::json::Json;
use crate::lang::{folder, join};
use crate::lexer::{clean_checked, tokens};
pub(crate) use cache::Cache;
pub(crate) use index::{Kind, Record};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(crate) struct Hits {
    pub calls: Vec<(u32, &'static str, Option<String>)>,
    pub unresolved: usize,
    pub uncertain: Vec<(u32, &'static str, &'static str, Option<String>)>,
    /// Method token within the cleaned source for each resolved call.
    pub offsets: Vec<usize>,
}

pub(crate) const HELPER_DEPTH: usize = 4;
pub(crate) const ROOT: usize = usize::MAX;
fn ident(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || b == b'$' || i > 0 && b.is_ascii_digit())
}

pub(crate) fn split(name: &str) -> Result<(&str, &str), String> {
    name.split_once('.')
        .filter(|(c, m)| ident(c) && ident(m) && *m != "constructor")
        .ok_or_else(|| "symbol must be Class.method (an instance method)".into())
}

pub(crate) struct Syntax<'a> {
    pub(crate) t: Vec<&'a str>,
    pub(crate) lines: Vec<u32>,
    pub(crate) parent: Vec<usize>,
    pub(crate) pair: Vec<usize>,
    pub(crate) classes: HashMap<usize, &'a str>,
    pub(crate) functions: HashMap<usize, usize>,
    pub(crate) records: Vec<Record>,
}

// The shared lexer deliberately skips numbers. Make decimal runs visible
// to that lexer in method queries, including operands after operators. The
// one-byte substitution preserves byte offsets. Restore the original slices
// so identifiers with digits, imports and binding evidence stay exact.
fn method_tokens(clean: &str) -> (Vec<&str>, Vec<u32>) {
    if !clean.as_bytes().iter().any(u8::is_ascii_digit) {
        return tokens(clean);
    }
    let masked = clean.replace(|c: char| c.is_ascii_digit(), "_");
    let (parts, lines) = tokens(&masked);
    let words = parts
        .into_iter()
        .map(|part| {
            let at = part.as_ptr() as usize - masked.as_ptr() as usize;
            &clean[at..at + part.len()]
        })
        .collect();
    (words, lines)
}

impl<'a> Syntax<'a> {
    pub(crate) fn parse(raw: &str, clean: &'a str, cache: &Cache) -> Option<Self> {
        let (t, lines) = method_tokens(clean);
        let mut parent = Vec::with_capacity(t.len());
        let mut pair = vec![ROOT; t.len()];
        let mut stack = Vec::new();
        for (i, &word) in t.iter().enumerate() {
            parent.push(stack.last().copied().unwrap_or(ROOT));
            match word {
                "(" | "[" | "{" => {
                    if stack.len() >= 256 {
                        return None;
                    }
                    stack.push(i);
                }
                ")" | "]" | "}" => {
                    let open = stack.pop()?;
                    if !matches!((t[open], word), ("(", ")") | ("[", "]") | ("{", "}")) {
                        return None;
                    }
                    pair[i] = open;
                    pair[open] = i;
                }
                _ => {}
            }
        }
        if !stack.is_empty() {
            return None;
        }
        let mut syntax = Self {
            t,
            lines,
            parent,
            pair,
            classes: HashMap::new(),
            functions: HashMap::new(),
            records: Vec::new(),
        };
        syntax.records = cache.records(raw, &syntax);
        for r in &syntax.records {
            match r.kind {
                Kind::Class => {
                    syntax.classes.insert(r.body, syntax.t[r.name]);
                }
                Kind::Signature | Kind::Arrow => {}
                _ => {
                    syntax.functions.insert(r.body, r.name);
                }
            }
        }
        Some(syntax)
    }

    pub(crate) fn caller(&self, mut i: usize) -> Option<String> {
        while i != ROOT {
            if let Some(&name) = self.functions.get(&i) {
                let method = self.t[name];
                let owner = self.classes.get(&self.parent[name]);
                if method.len() > 180 || owner.is_some_and(|c| c.len() > 180) {
                    return None;
                }
                return Some(owner.map_or_else(|| method.to_owned(), |class| format!("{class}.{method}")));
            }
            i = self.parent[i];
        }
        None
    }

    pub(crate) fn at(&self, i: usize) -> &'a str {
        self.t.get(i).copied().unwrap_or("")
    }

    // Skip a simple return type to reach the block of a function or method.
    // Complex object return types and declarations without bodies abstain.
    fn body(&self, after: usize) -> Option<usize> {
        if self.at(after) == "{" {
            return Some(after);
        }
        if self.at(after) != ":" || self.at(after + 1) == "{" {
            return None;
        }
        let stop = after + self.t[after..].iter().take(128).position(|t| matches!(*t, "{" | ";" | "}" | "="))?;
        (self.at(stop) == "{").then_some(stop)
    }

    fn static_member(&self, i: usize) -> bool {
        self.t[..i]
            .iter()
            .rev()
            .take_while(|word| matches!(**word, "public" | "protected" | "private" | "async" | "override" | "static"))
            .any(|word| *word == "static")
    }

    // Keep the source specifier attached to its own named import or
    // re-export, including aliases. A side-effect import proves no binding.
    fn links(
        &self,
        raw: &str,
        clean: &str,
        path: &str,
        graph: &Graph,
        keyword: &str,
        wanted: impl Fn(&str, &str) -> bool,
    ) -> Vec<(&'a str, &'a str, usize)> {
        let mut links = Vec::new();
        let mut offsets = clean.char_indices().zip(raw.char_indices());
        for (i, &word) in self.t.iter().enumerate() {
            if word != keyword || self.parent[i] != ROOT {
                continue;
            }
            let open = i + 1 + usize::from(self.at(i + 1) == "type");
            if self.at(open) != "{" {
                continue;
            }
            let end = self.pair[open];
            if self.at(end + 1) != "from" || self.at(end + 2) != "\"" {
                continue;
            }
            // Resolve a specifier once, and only for a requested binding.
            let mut module = None;
            for j in open + 1..end {
                if !ident(self.t[j]) || self.at(j - 1) == "as" || self.t[j] == "as" || self.t[j] == "type" && ident(self.at(j + 1)) {
                    continue;
                }
                let alias = if self.at(j + 1) == "as" { self.at(j + 2) } else { self.t[j] };
                if !ident(alias) || !wanted(self.t[j], alias) {
                    continue;
                }
                let from = module.get_or_insert_with(|| {
                    let byte = self.t[end + 2].as_ptr() as usize - clean.as_ptr() as usize;
                    let (at, quote) = if raw.len() == clean.len() {
                        (byte, raw.as_bytes()[byte] as char)
                    } else {
                        offsets.find(|((j, _), _)| *j == byte)?.1
                    };
                    if !matches!(quote, '\'' | '"') {
                        return None;
                    }
                    let (spec, _) = raw[at + 1..].split_once(quote)?;
                    if !spec.starts_with('.') {
                        return None;
                    }
                    super::resolve_file(&join(folder(path), spec), |p| graph.number(p))
                });
                if let Some(id) = *from {
                    links.push((self.t[j], alias, id));
                }
            }
        }
        links
    }

    pub(crate) fn imported(&self, raw: &str, clean: &str, path: &str, target: &str, class: &str, graph: &Graph) -> HashSet<&'a str> {
        let id = graph.number(target);
        self.links(raw, clean, path, graph, "import", |name, _| name == class)
            .into_iter()
            .filter_map(|(name, alias, from)| (name == class && Some(from) == id).then_some(alias))
            .collect()
    }

    fn end(&self, token: usize) -> bool {
        matches!(self.at(token + 1), ";" | "}" | "," | "")
            || (self.lines[token] < self.lines[token + 1] && ident(self.at(token + 1)) && !matches!(self.at(token + 1), "as" | "satisfies"))
    }

    // A destructuring pattern introduces a new binding, even when its
    // initializer cannot be proved. A parameter binds in the function body.
    fn destructured(&self, i: usize) -> Option<(usize, &'a str)> {
        let pattern = self.parent[i];
        if !matches!(self.at(pattern), "{" | "[") || !matches!(self.at(i - 1), "{" | "[" | "," | ".") {
            return None;
        }
        let outer = self.parent[pattern];
        let scope = if matches!(self.at(pattern.wrapping_sub(1)), "const" | "let" | "var") {
            outer
        } else if self.at(outer) == "(" && matches!(self.at(pattern.wrapping_sub(1)), "(" | ",") {
            let after = self.pair[outer] + 1;
            self.body(after + usize::from(self.at(after) == "=>"))?
        } else {
            return None;
        };
        let name = if self.at(i + 1) == ":" { self.at(i + 2) } else { self.t[i] };
        ident(name).then_some((scope, name))
    }

    // The loop header scopes let/const over its body, although the header
    // and the body are siblings in the bracket tree. Follow the header
    // before walking into the enclosing function for both reads and writes.
    fn binding_parent(&self, i: usize) -> usize {
        if i > 0 && self.t[i - 1] == ")" {
            let open = self.pair[i - 1];
            if self.at(open.wrapping_sub(1)) == "for"
                || (open >= 2 && self.t[open - 2..open] == ["for", "await"])
            {
                return open;
            }
        }
        self.parent[i]
    }

    // Parentheses, brackets and block braces have links in both directions.
    // Only a surrounding class may supply 'this'. A nested normal function
    // changes its meaning, whereas an arrow retains it.
    pub(crate) fn enclosing_class(&self, mut i: usize) -> Option<usize> {
        while i != ROOT {
            if self.classes.contains_key(&i) {
                return Some(i);
            }
            if let Some(&name) = self.functions.get(&i) {
                if self.static_member(name) || self.t[name - 1] == "function" {
                    return None;
                }
            }
            if self.t[i] == "{" && i > 0 && self.t[i - 1] == ")" && !self.classes.contains_key(&self.parent[i]) {
                let prev = self.at(self.pair[i - 1].wrapping_sub(1));
                if !matches!(prev, "if" | "for" | "while" | "switch" | "catch" | "with") {
                    return None;
                }
            }
            i = self.parent[i];
        }
        None
    }
}

type Reason = &'static str;
#[derive(Default)]
struct Bindings<'a> {
    locals: HashMap<(usize, &'a str), Option<Reason>>,
    fields: HashMap<(usize, &'a str), Option<Reason>>,
    uncertain: HashSet<&'a str>,
}

impl<'a> Bindings<'a> {
    fn new(s: &Syntax<'a>, names: &HashSet<&str>) -> Self {
        let mut bindings = Self::default();
        for (i, &word) in s.t.iter().enumerate() {
            if !ident(word) || i == 0 {
                continue;
            }
            let parent = s.parent[i];
            let prev = s.t[i - 1];
            let typed = s.at(i + 1) == ":"
                && names.contains(s.at(i + 2))
                && matches!(s.at(i + 3), ";" | "," | ")" | "=" | "}")
                && !bindings.shadowed(s, i + 2);
            let constructed = s.at(i + 1) == "="
                && s.at(i + 2) == "new"
                && names.contains(s.at(i + 3))
                && s.at(i + 4) == "("
                && s.end(s.pair[i + 4])
                && !bindings.shadowed(s, i + 3);
            let reason = if typed {
                Some("typed binding")
            } else if constructed {
                Some("new instance")
            } else {
                None
            };
            let insert = |map: &mut HashMap<(usize, &'a str), Option<Reason>>, scope| {
                map.entry((scope, word)).and_modify(|v| *v = None).or_insert(reason);
            };
            if matches!(prev, "class" | "function") && parent != ROOT && names.contains(word) {
                bindings.locals.insert((parent, word), None);
            } else if matches!(prev, "const" | "let" | "var") {
                insert(&mut bindings.locals, parent);
            } else if let Some((scope, local)) = s.destructured(i) {
                bindings.locals.insert((scope, local), None);
            } else if prev == "." && i >= 2 && s.t[i - 2] == "this" && s.at(i + 1) == "=" && s.at(i + 2) != "=" {
                if let Some(owner) = s.enclosing_class(parent) {
                    bindings.fields.insert((owner, word), None);
                }
            } else if s.classes.contains_key(&parent) && matches!(s.at(i + 1), ":" | "=") {
                insert(&mut bindings.fields, parent);
            } else if s.at(parent) == "("
                && matches!(prev, "(" | "," | "public" | "private" | "protected" | "readonly")
                && matches!(s.at(i + 1), ":" | "," | ")" | "=")
                && (s.at(i + 1) != "=" || s.at(s.pair[parent] + 1) == "=>" || s.body(s.pair[parent] + 1).is_some())
            {
                let mut next = s.pair[parent] + 1;
                if s.at(next) == "=>" {
                    next += 1;
                }
                if let Some(body) = s.body(next) {
                    insert(&mut bindings.locals, body);
                    if parent > 0 && s.t[parent - 1] == "constructor" && matches!(prev, "public" | "private" | "protected" | "readonly") {
                        insert(&mut bindings.fields, s.parent[parent]);
                    }
                } else if s.at(next - 1) == "=>" || s.at(next) == ":" {
                    bindings.uncertain.insert(word);
                }
            } else if s.at(i + 1) == "=" && !matches!(prev, "." | "?.") && s.at(i + 2) != "=" && !constructed {
                // A structurally compatible replacement can have a different
                // implementation even when the binding has an explicit type.
                // Invalidate only the nearest binding in this scope chain.
                let mut outer = s.binding_parent(i);
                loop {
                    if let Some(value) = bindings.locals.get_mut(&(outer, word)) {
                        *value = None;
                        break;
                    }
                    if outer == ROOT {
                        break;
                    }
                    outer = s.binding_parent(outer);
                }
            } else if s.at(i + 1) == "=>" {
                bindings.uncertain.insert(word);
            }
        }
        bindings
    }

    fn shadowed(&self, s: &Syntax<'a>, i: usize) -> bool {
        let mut p = s.binding_parent(i);
        loop {
            if self.locals.contains_key(&(p, s.t[i])) || self.uncertain.contains(s.t[i]) {
                return true;
            }
            if p == ROOT {
                return false;
            }
            p = s.binding_parent(p);
        }
    }

    fn reason(&self, s: &Syntax<'a>, i: usize, own: Option<usize>, names: &HashSet<&str>) -> Option<Reason> {
        let r = i - 2;
        let receiver = s.t[r];
        if receiver == ")" {
            let open = s.pair[r];
            return (open >= 2 && names.contains(s.t[open - 1]) && s.t[open - 2] == "new" && !self.shadowed(s, open - 1))
                .then_some("inline new");
        }
        if r > 0 && matches!(s.t[r - 1], "." | "?.") {
            if r < 2 || s.t[r - 2] != "this" {
                return None;
            }
            let class = s.enclosing_class(s.parent[r])?;
            return self.fields.get(&(class, receiver)).copied().flatten();
        }
        if receiver == "this" {
            return (own.is_some() && own == s.enclosing_class(s.parent[r])).then_some("same class");
        }
        if self.uncertain.contains(receiver) {
            return None;
        }
        let mut scope = s.binding_parent(r);
        loop {
            if let Some(reason) = self.locals.get(&(scope, receiver)) {
                return *reason;
            }
            if scope == ROOT {
                return None;
            }
            scope = s.binding_parent(scope);
        }
    }
}

pub(crate) struct Request<'a> {
    pub repo: &'a crate::git::Repo,
    pub graph: &'a Graph,
    pub target: &'a str,
    pub class: &'a str,
    pub method: &'a str,
    pub cache: Cache,
}

impl Request<'_> {
    pub fn definition_syntax(&self, raw: &str, clean: &str, s: &Syntax<'_>) -> Result<(u32, Json, Hits), String> {
        let decl = s
            .instance(self.class, self.method)
            .map_err(|why| format!("{why} {}.{} in {:?}", self.class, self.method, self.target))?;
        let metadata = s.describe(self.target, raw, clean, decl);
        let hits = self.calls(s, Some(s.parent[decl.name]), HashSet::from([self.class]), raw, clean, self.target);
        Ok((s.lines[decl.name], metadata, hits))
    }

    pub(crate) fn inspect_syntax(&self, raw: &str, clean: &str, s: &Syntax<'_>, path: &str, direct: bool) -> Hits {
        // The import closure contains many files that mention a common
        // method in a declaration or comment. Do no binding work for these.
        if !s
            .t
            .windows(2)
            .any(|w| (w[1] == self.method && matches!(w[0], "." | "?.")) || w == ["[", "\""])
        {
            return Hits::default();
        }
        let mut names = HashSet::new();
        let Some(target) = self.graph.number(self.target) else {
            return Hits::default();
        };
        let mut barrels = HashMap::new();
        // Alias re-exports can only establish a receiver through a type
        // annotation or a constructor. Ignore all unrelated imports.
        let owners: HashSet<&str> =
            s.t.windows(2)
                .filter_map(|w| (matches!(w[0], "new" | ":" | "as") && ident(w[1])).then_some(w[1]))
                .collect();
        for (origin, alias, id) in s.links(raw, clean, path, self.graph, "import", |_, local| owners.contains(local)) {
            if direct && id == target && origin == self.class {
                names.insert(alias);
            } else if id != target
                && self.graph.imports[id].contains(&target)
                && (barrels.len() < HELPER_DEPTH || barrels.contains_key(&id))
            {
                let exports = barrels.entry(id).or_insert_with(|| self.reexports(id, target));
                if exports.contains(origin) {
                    names.insert(alias);
                }
            }
        }
        self.calls(s, None, names, raw, clean, path)
    }

    // Only explicit named re-exports one level deep. Wildcards can collide.
    fn reexports(&self, id: usize, target: usize) -> HashSet<String> {
        let path = &self.graph.paths[id];
        let Some(raw) = self
            .repo
            .read(path, crate::scan::SCAN_SIZE_MAX)
            .and_then(|data| String::from_utf8(data).ok())
        else {
            return HashSet::new();
        };
        if !raw.contains(self.class) || !raw.contains("export") {
            return HashSet::new();
        }
        let Some(clean) = clean_checked(&raw) else { return HashSet::new() };
        let Some(s) = Syntax::parse(&raw, &clean, &self.cache) else {
            return HashSet::new();
        };
        let mut exports = HashMap::new();
        for (origin, alias, from) in s.links(&raw, &clean, path, self.graph, "export", |_, _| true) {
            exports
                .entry(alias)
                .and_modify(|ok| *ok = false)
                .or_insert(from == target && origin == self.class);
        }
        exports
            .into_iter()
            .filter(|(_, ok)| *ok)
            .map(|(alias, _)| alias.to_owned())
            .collect()
    }

    fn calls(&self, s: &Syntax<'_>, definition: Option<usize>, names: HashSet<&str>, raw: &str, clean: &str, path: &str) -> Hits {
        let bindings = if names.is_empty() {
            Bindings::default()
        } else {
            Bindings::new(s, &names)
        };
        let mut hits = Hits::default();
        let mut scope = None;
        let has_await = raw.contains("await");
        let mut offsets = clean.char_indices().zip(raw.char_indices());
        for i in 2..s.t.len() {
            if s.t[i] == "\""
                && s.t[i - 1] == "["
                && s.at(i + 1) == "\""
                && s.at(i + 2) == "]"
                && s.at(i + 3 + usize::from(s.at(i + 3) == "?.")) == "("
            {
                let byte = s.t[i].as_ptr() as usize - clean.as_ptr() as usize;
                if let Some((_, (at, quote))) = offsets.find(|((j, _), _)| *j == byte) {
                    if matches!(quote, '\'' | '"') && raw[at + 1..].strip_prefix(self.method).is_some_and(|rest| rest.starts_with(quote)) {
                        hits.unresolved += 1;
                        hits.uncertain.push((s.lines[i], "unresolved", "computed member", s.caller(i)));
                    }
                }
            }
            if s.t[i] != self.method || !matches!(s.t[i - 1], "." | "?.") {
                continue;
            }
            let next = i + 1 + usize::from(s.at(i + 1) == "?.");
            if s.at(next) != "(" {
                continue;
            }
            let resolved = bindings.reason(s, i, definition, &names).map_or_else(
                || {
                    // Without an owner in this file, only an awaited fixture
                    // can prove the receiver. A plain this.field cannot be a
                    // local returned object, even when such helpers exist.
                    if s.t[i - 2] == "this"
                        || i >= 4 && s.t[i - 4] == "this" && matches!(s.t[i - 3], "." | "?.")
                        || names.is_empty() && !has_await
                    {
                        return Err(("unresolved", "receiver not established"));
                    }
                    scope
                        .get_or_insert_with(|| factory::Scope::new(s, raw, clean, path, &names))
                        .receiver(self, i)
                },
                Ok,
            );
            match resolved {
                Ok(reason) => {
                    hits.offsets.push(i);
                    hits.calls.push((s.lines[i], reason, s.caller(i)));
                }
                Err((class, reason)) => {
                    hits.unresolved += 1;
                    hits.uncertain.push((s.lines[i], class, reason, s.caller(i)));
                }
            }
        }
        hits
    }
}
