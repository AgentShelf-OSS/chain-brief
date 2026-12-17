//! Query-local evidence. Follow only the receiver in question, never run a
//! helper, and never persist derived edges across changes to its dependencies.
use super::{clean_checked, ident, HashMap, HashSet, Kind, Reason, Record, Request, Syntax, HELPER_DEPTH, ROOT};
use crate::scan::SCAN_SIZE_MAX;

type Uncertain = (Reason, Reason);
type Proof = Result<Reason, Uncertain>;
const UNKNOWN: Uncertain = ("unresolved", "receiver not established");
const CONFLICT: Uncertain = ("ambiguous", "conflicting declarations, returns or assignments");
const CAST: Uncertain = ("inferred", "asserted return without construction evidence");
const BOUND: Uncertain = ("unresolved", "helper traversal limit or cycle");
const IMPORT_LIMIT: usize = 16;

#[derive(Clone, Copy)]
enum Binding<'a> {
    Function(&'a Record),
    Local { name: usize, property: &'a str },
    Shadow,
}

/// Each nested function has its own environment. A nearer unknown binding
/// prevents falling through to a matching name in a parent scope.
pub(super) struct Scope<'a> {
    s: &'a Syntax<'a>,
    raw: &'a str,
    clean: &'a str,
    path: &'a str,
    owners: &'a HashSet<&'a str>,
    bindings: HashMap<(usize, &'a str), Binding<'a>>,
    writes: HashMap<&'a str, Vec<usize>>,
    proofs: HashMap<(usize, &'a str), Proof>,
    imports_left: usize,
}

impl<'a> Scope<'a> {
    pub(super) fn new(s: &'a Syntax<'a>, raw: &'a str, clean: &'a str, path: &'a str, owners: &'a HashSet<&'a str>) -> Self {
        let mut env = Self {
            s,
            raw,
            clean,
            path,
            owners,
            bindings: HashMap::new(),
            writes: HashMap::new(),
            proofs: HashMap::new(),
            imports_left: IMPORT_LIMIT,
        };
        for decl in &s.records {
            if matches!(decl.kind, Kind::Function | Kind::Signature) {
                let value = if decl.kind == Kind::Function {
                    Binding::Function(decl)
                } else {
                    Binding::Shadow
                };
                env.bind(s.parent[decl.name], s.t[decl.name], value);
            }
        }
        for i in 1..s.t.len() {
            let name = s.t[i];
            if !ident(name) {
                continue;
            }
            let scope = s.parent[i];
            let prev = s.t[i - 1];
            if matches!(prev, "const" | "let" | "var") {
                env.bind(scope, name, Binding::Local { name: i, property: "" });
            } else if s.at(scope) == "{" && scope > 0 && s.at(scope - 1) == "const" && matches!(prev, "{" | ",") {
                let alias = if s.at(i + 1) == ":" { i + 2 } else { i };
                if matches!(s.at(alias + 1), "}" | ",") {
                    env.bind(
                        s.parent[scope],
                        s.t[alias],
                        Binding::Local {
                            name: s.pair[scope],
                            property: name,
                        },
                    );
                }
            } else if let Some((body, local)) = s.destructured(i) {
                env.bind(body, local, Binding::Shadow);
            } else if s.at(scope) == "(" && matches!(prev, "(" | "," | "private" | "public" | "readonly" | "protected") {
                let after = s.pair[scope] + 1;
                if let Some(body) = s.body(after + usize::from(s.at(after) == "=>")) {
                    env.bind(body, name, Binding::Shadow);
                }
            } else if prev == "class" && scope != ROOT {
                env.bind(scope, name, Binding::Shadow);
            }
            if !matches!(prev, "." | "?.") && Self::assigned(s, i) {
                env.writes.entry(name).or_default().push(i);
            }
        }
        env
    }

    // Also account for replacing the selected field or its method.
    fn assigned(s: &Syntax<'_>, i: usize) -> bool {
        let mut at = i + 1;
        for _ in 0..2 {
            match s.at(at) {
                "." | "?." => at += 2,
                "[" => at = s.pair[at] + 1,
                _ => break,
            }
        }
        s.at(at) == "=" && s.at(at + 1) != "="
    }

    fn bind(&mut self, scope: usize, name: &'a str, value: Binding<'a>) {
        self.bindings
            .entry((scope, name))
            .and_modify(|v| *v = Binding::Shadow)
            .or_insert(value);
    }

    fn lookup(&self, mut scope: usize, key: &str) -> Option<Binding<'a>> {
        loop {
            if let Some(value) = self.bindings.get(&(scope, key)) {
                return Some(*value);
            }
            if scope == ROOT {
                return None;
            }
            scope = self.s.parent[scope];
        }
    }

    // A const may be destructured. Also accept a single setup assignment
    // to a declared let, for example in a suite's beforeAll callback.
    fn initializer(&self, i: usize, property: &str) -> Result<(usize, &'a str), Uncertain> {
        let s = self.s;
        let Some(Binding::Local { name, property: key }) = self.lookup(s.parent[i], s.t[i]) else {
            return Err(UNKNOWN);
        };
        if name >= i || !key.is_empty() && !property.is_empty() {
            return Err(UNKNOWN);
        }
        let mut init = (s.at(name + 1) == "=").then_some(name + 2);
        if let Some(writes) = self.writes.get(s.t[i]) {
            for &at in writes {
                if at == name || !matches!(self.lookup(s.parent[at], s.t[i]), Some(Binding::Local { name: other,.. }) if other == name) {
                    continue;
                }
                if s.at(at + 1) == "=" {
                    if s.at(name - 1) != "let" || init.replace(at + 2).is_some() || at >= i {
                        return Err(CONFLICT);
                    }
                } else if property.is_empty() || property == s.at(at + 2) || s.at(at + 1) == "[" {
                    return Err(CONFLICT);
                }
            }
        }
        Ok((init.ok_or(UNKNOWN)?, key))
    }

    // A declared let can be initialized later in a setup callback. Only
    // restore a link if the writes themselves identify the requested owner.
    fn typed_setup(&self, i: usize) -> Option<Reason> {
        let s = self.s;
        let name = self.local(i)?;
        let owner = s.at(name + 2);
        if name >= i || s.at(name - 1) != "let" || s.at(name + 1) != ":" || !self.owners.contains(owner)
            || s.at(name + 3) != ";" || self.lookup(s.parent[name], owner).is_some()
        {
            return None;
        }
        let mut reason = None;
        let mut first_write = usize::MAX;
        for &at in self.writes.get(s.t[i])? {
            if self.local(at) != Some(name) {
                continue;
            }
            first_write = first_write.min(at);
            let rhs = at + 2;
            if s.at(at + 1) != "=" || first_write >= i {
                return None;
            }
            if reason.is_none() && self.module_token(rhs, owner) {
                reason = Some("typed module lookup");
            } else if reason.is_none() && self.setup_factory(rhs, owner) {
                reason = Some("typed factory");
            } else if s.at(rhs) == "new" && s.at(rhs + 1) == owner && self.constructed(rhs, s.parent[at]).is_ok() {
                reason = Some("new instance");
            } else if reason == Some("new instance") && ident(s.at(rhs)) && s.end(rhs) {
                // A saved reference is valid only when its sole assignment
                // copied this very binding, with no other writes to the copy.
                let saved = self.local(rhs)?;
                let (copy, field) = self.initializer(rhs, "").ok()?;
                if !field.is_empty() || copy <= first_write || !s.end(copy) || self.local(copy) != Some(name)
                    || s.at(saved + 1) != ":" || s.at(saved + 2) != owner || s.at(saved + 3) != ";"
                {
                    return None;
                }
            } else {
                return None;
            }
        }
        reason
    }

    fn local(&self, i: usize) -> Option<usize> {
        match self.lookup(*self.s.parent.get(i)?, self.s.at(i))? {
            Binding::Local { name, property: "" } => Some(name),
            _ => None,
        }
    }

    // A typed test module must request the same class token. Arbitrary get()
    // calls and generic arguments alone provide no construction evidence.
    fn module_token(&self, rhs: usize, owner: &str) -> bool {
        let s = self.s;
        let Some(module) = self.local(rhs) else { return false };
        if module >= rhs || s.at(module + 1) != ":" || s.at(module + 2) != "TestingModule"
            || !matches!(s.at(module + 3), ";" | "=") || s.at(rhs + 1) != "." || s.at(rhs + 2) != "get"
            || self.lookup(s.parent[rhs], owner).is_some()
        {
            return false;
        }
        let mut args = rhs + 3;
        if s.at(args) == "<" && s.at(args + 1) == owner && s.at(args + 2) == ">" {
            args += 3;
        }
        s.at(args) == "(" && s.at(args + 1) == owner && s.at(args + 2) == ")" && s.end(args + 2)
    }

    // Match a single local assignment like make = (key) => new Store(key).
    // Expression arrows have no block scope, so check their parameters here.
    fn setup_factory(&self, rhs: usize, owner: &str) -> bool {
        let s = self.s;
        if !ident(s.at(rhs)) || s.at(rhs + 1) != "(" || !s.end(s.pair[rhs + 1]) {
            return false;
        }
        let Some(name) = self.local(rhs) else { return false };
        if s.at(name + 1) != ":" || s.at(name + 2) != "(" {
            return false;
        }
        let result = s.pair[name + 2] + 1;
        let Ok((params, "")) = self.initializer(rhs, "") else { return false };
        if s.at(result) != "=>" || s.at(result + 1) != owner || s.at(result + 2) != ";" || s.at(params) != "(" {
            return false;
        }
        let end = s.pair[params];
        let expr = end + 2;
        s.at(end + 1) == "=>" && !s.t[params + 1..end].contains(&owner)
            && s.at(expr) == "new" && s.at(expr + 1) == owner
            && self.constructed(expr, s.parent[params]).is_ok()
    }

    pub(super) fn receiver(&mut self, req: &Request<'_>, token: usize) -> Proof {
        let s = self.s;
        let mut i = token - 2;
        if s.at(i) == ")" {
            let Some(start) = s.pair[i].checked_sub(1) else {
                return Err(UNKNOWN);
            };
            // An assertion-only factory is useful evidence, but a direct
            // call here is not the required constant binding.
            let Some(Binding::Function(decl)) = self.lookup(s.parent[start], s.t[start]) else {
                return Err(UNKNOWN);
            };
            return match self.returned(req, decl, "", 0, false) {
                Err(why) => Err(why),
                Ok(_) => Err(("inferred", "unbound factory result")),
            };
        }
        let mut property = "";
        if i >= 2 && matches!(s.at(i - 1), "." | "?.") {
            property = s.t[i];
            i -= 2;
        }
        if !ident(s.t[i]) || s.t[i] == "this" || matches!(s.at(i.wrapping_sub(1)), "." | "?.") {
            return Err(UNKNOWN);
        }
        if property.is_empty() {
            if let Some(reason) = self.typed_setup(i) {
                return Ok(reason);
            }
        }
        let (expr, key) = self.initializer(i, property)?;
        let field = if key.is_empty() { property } else { key };
        if let Some(result) = self.proofs.get(&(expr, field)) {
            return *result;
        }
        let result = self.factory(req, expr, field, 0);
        self.proofs.insert((expr, field), result);
        result
    }

    fn factory(&mut self, req: &Request<'_>, expr: usize, field: &str, depth: usize) -> Proof {
        if depth >= HELPER_DEPTH {
            return Err(BOUND);
        }
        let s = self.s;
        let awaited = s.at(expr) == "await";
        let f = expr + usize::from(awaited);
        if !ident(s.at(f)) || s.at(f + 1) != "(" || !s.end(s.pair[f + 1]) {
            return Err(UNKNOWN);
        }
        match self.lookup(s.parent[f], s.t[f]) {
            Some(Binding::Function(decl)) => self.returned(req, decl, field, depth, awaited),
            Some(_) => Err(CONFLICT),
            None if !field.is_empty() && awaited => self.imported(req, s.t[f], field, depth),
            None => Err(UNKNOWN),
        }
    }

    fn imported(&mut self, req: &Request<'_>, alias: &str, field: &str, depth: usize) -> Proof {
        if self.imports_left == 0 {
            return Err(BOUND);
        }
        let (path, function) = self.named_import(req, alias).ok_or(UNKNOWN)?;
        self.imports_left -= 1;
        let raw = req
            .repo
            .read(path, SCAN_SIZE_MAX)
            .and_then(|data| String::from_utf8(data).ok())
            .ok_or(UNKNOWN)?;
        let clean = clean_checked(&raw).ok_or(UNKNOWN)?;
        let s = Syntax::parse(&raw, &clean, &req.cache).ok_or(UNKNOWN)?;
        let names = s.imported(&raw, &clean, path, req.target, req.class, req.graph);
        let mut module = Scope::new(&s, &raw, &clean, path, &names);
        let Some(Binding::Function(decl)) = module.lookup(ROOT, function) else {
            return Err(UNKNOWN);
        };
        if s.at(decl.name.wrapping_sub(3)) != "export" {
            return Err(UNKNOWN);
        }
        module.returned(req, decl, field, depth, true)
    }

    fn named_import<'q>(&self, req: &'q Request<'_>, alias: &str) -> Option<(&'q str, &'a str)> {
        let mut matches = self
            .s
            .links(self.raw, self.clean, self.path, req.graph, "import", |_, local| local == alias)
            .into_iter();
        let (name, _, id) = matches.next()?;
        matches.next().is_none().then(|| (req.graph.paths[id].as_str(), name))
    }

    fn returned(&mut self, req: &Request<'_>, decl: &Record, field: &str, depth: usize, awaited: bool) -> Proof {
        let s = self.s;
        let asynchronous = s.at(decl.name.wrapping_sub(2)) == "async";
        if asynchronous != awaited {
            return Err(UNKNOWN);
        }
        let mut result = None;
        for i in decl.body + 1..decl.end {
            if s.at(i) != "return" || self.nested(i, decl.body) {
                continue;
            }
            if s.parent[i] != decl.body || !matches!(s.at(i - 1), "{" | ";" | "}") || result.replace(i + 1).is_some() {
                return Err(CONFLICT);
            }
        }
        let ret = result.ok_or(UNKNOWN)?;
        if s.lines[ret - 1] != s.lines[ret] {
            return Err(UNKNOWN);
        }
        if field.is_empty() {
            let last = if s.at(ret) == "{" { s.pair[ret] } else { ret };
            if s.at(last + 1) == "as" && self.owners.contains(s.at(last + 2)) {
                return Err(CAST);
            }
            let annotation = s.pair[decl.name + 1] + 1;
            if asynchronous || decl.body != annotation + 2 || s.at(annotation) != ":" || !self.owners.contains(s.at(annotation + 1)) {
                return Err(UNKNOWN);
            }
            self.constructed(ret, decl.body)?;
            return Ok("typed factory");
        }
        if s.at(ret) != "{" || !s.end(s.pair[ret]) {
            return Err(UNKNOWN);
        }
        // Walk backwards. An unknown later spread can overwrite any key.
        let mut last = s.pair[ret];
        while last > ret + 1 {
            let mut i = last - 1;
            if s.t[i] == "," {
                last = i;
                continue;
            }
            while i > ret + 1 && s.at(i - 1) != "," {
                if matches!(s.t[i], ")" | "]" | "}") {
                    i = s.pair[i];
                }
                if i == ret + 1 || s.at(i - 1) == "," {
                    break;
                }
                i -= 1;
            }
            if s.t[i] == field {
                let value = if s.at(i + 1) == ":" { i + 2 } else { i };
                self.constructed(value, decl.body)?;
                return Ok("factory property");
            }
            if s.at(i) == "." {
                if last != i + 4 || s.t[i..i + 3] != [".", ".", "."] {
                    return Err(UNKNOWN);
                }
                let (expr, prop) = self.initializer(i + 3, field)?;
                if !prop.is_empty() {
                    return Err(UNKNOWN);
                }
                self.factory(req, expr, field, depth + 1)?;
                return Ok("factory property via spread");
            }
            if !ident(s.t[i]) {
                return Err(UNKNOWN);
            }
            last = i;
        }
        Err(UNKNOWN)
    }

    fn nested(&self, i: usize, body: usize) -> bool {
        let s = self.s;
        let mut p = s.parent[i];
        while p != ROOT && p != body {
            if s.functions.contains_key(&p) || s.at(p.wrapping_sub(1)) == "=>" {
                return true;
            }
            p = s.parent[p];
        }
        false
    }

    fn constructed(&self, mut i: usize, body: usize) -> Result<(), Uncertain> {
        let s = self.s;
        if s.at(i) != "new" {
            if !ident(s.at(i)) || !s.end(i) {
                return Err(UNKNOWN);
            }
            let (expr, field) = self.initializer(i, "")?;
            if !field.is_empty() || s.parent[expr] != body || expr < 3 || s.at(expr - 3) != "const" {
                return Err(UNKNOWN);
            }
            i = expr;
        }
        if s.at(i) != "new"
            || !self.owners.contains(s.at(i + 1))
            || self.lookup(s.parent[i], s.at(i + 1)).is_some()
            || s.at(i + 2) != "("
            || !s.end(s.pair[i + 2])
        {
            return Err(UNKNOWN);
        }
        Ok(())
    }
}
