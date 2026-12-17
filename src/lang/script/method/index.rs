//! A declaration names tokens, never a path. The same facts can describe two
//! equal files. Bind the requested path only when returning a declaration.
use super::{ident, Syntax, ROOT};
use crate::json::Json;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Kind {
    Class,
    Function,
    Method,
    Static,
    Accessor,
    Signature,
    Arrow,
}

impl Kind {
    pub(super) const ALL: [Self; 7] = [
        Self::Class,
        Self::Function,
        Self::Method,
        Self::Static,
        Self::Accessor,
        Self::Signature,
        Self::Arrow,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Class => "class",
            Self::Function => "function",
            Self::Method => "method",
            Self::Static => "static",
            Self::Accessor => "accessor",
            Self::Signature => "signature",
            Self::Arrow => "arrow",
        }
    }
}

/// All positions are token indices. Owner is the enclosing declaration's
/// one-based record number, or zero at file scope. Ranges are inclusive.
#[derive(Debug, PartialEq)]
pub(crate) struct Record {
    pub kind: Kind,
    pub name: usize,
    pub body: usize,
    pub end: usize,
    pub owner: usize,
    pub ordinal: usize,
}

impl Syntax<'_> {
    /// Declaration discovery is the only pass persisted by the cache. Token
    /// boundaries and receiver evidence always come from the current source.
    pub(super) fn declarations(&self) -> Vec<Record> {
        let mut records = Vec::<Record>::new();
        let mut classes = HashMap::new();
        let mut counts = HashMap::new();
        let mut stack = Vec::<usize>::new();
        for i in 1..self.t.len() {
            if !ident(self.t[i]) {
                continue;
            }
            let class = classes.get(&self.parent[i]).copied();
            let Some((kind, body, end)) = self.declaration(i, class.is_some()) else {
                continue;
            };
            if kind == Kind::Class {
                classes.insert(body, records.len());
            }
            while stack.last().is_some_and(|&n| records[n].end < i) {
                stack.pop();
            }
            // A direct member belongs to its enclosing class braces. A
            // semicolon-free expression field can never own a sibling, even
            // if its provisional range still reaches the end of the class.
            let owner = if let Some(parent) = class.filter(|_| !matches!(kind, Kind::Class | Kind::Function)) {
                while let Some(&n) = stack.last().filter(|&&n| n > parent) {
                    let prev = &mut records[n];
                    if prev.kind == Kind::Arrow && prev.owner == parent + 1 {
                        let mut start = i;
                        while start > prev.body + 1
                            && matches!(
                                self.t[start - 1],
                                "public" | "private" | "protected" | "async" | "static" | "get" | "set" | "override" | "readonly"
                            )
                        {
                            start -= 1;
                        }
                        prev.end = start - 1;
                    }
                    stack.pop();
                }
                parent + 1
            } else {
                stack.last().map_or(0, |n| n + 1)
            };
            let ordinal = counts.entry((owner, kind, self.t[i])).or_insert(0);
            *ordinal += 1;
            if kind != Kind::Signature {
                stack.push(records.len());
            }
            records.push(Record {
                kind,
                name: i,
                body,
                end,
                owner,
                ordinal: *ordinal,
            });
        }
        // Finish expression ranges only after sibling boundaries are known.
        // Adjacent semicolon-free fields no longer rescan the remaining class.
        for decl in &mut records {
            if decl.kind == Kind::Arrow && self.t[decl.body] != "{" {
                decl.end = self.expression_end(decl.body, decl.end);
            }
        }
        records
    }

    fn declaration(&self, i: usize, member: bool) -> Option<(Kind, usize, usize)> {
        let prev = self.t[i - 1];
        let next = self.at(i + 1);
        if prev == "class" && !matches!(self.at(i.wrapping_sub(2)), "." | "?.") {
            let body = i + 1 + self.t[i + 1..].iter().take(128).position(|w| matches!(*w, "{" | ";" | "}"))?;
            return (self.t[body] == "{").then_some((Kind::Class, body, self.pair[body]));
        }
        if (member || matches!(prev, "const" | "let" | "var")) && next == "=" {
            return self.named_arrow(i + 2, member);
        }
        let function = prev == "function" || (prev == "*" && self.at(i.wrapping_sub(2)) == "function");
        if (!member && !function) || next != "(" || matches!(prev, "." | "?." | "@" | "=" | "#") {
            return None;
        }
        let after = self.pair[i + 1] + 1;
        if let Some(body) = self.body(after) {
            let kind = if function {
                Kind::Function
            } else if matches!(prev, "get" | "set") {
                Kind::Accessor
            } else if self.static_member(i) {
                Kind::Static
            } else {
                Kind::Method
            };
            return Some((kind, body, self.pair[body]));
        }
        // Semicolon-terminated overloads have no executable body.
        if matches!(self.at(after), ":" | ";") {
            let end = after + self.t[after..].iter().take(128).position(|w| matches!(*w, ";" | "{" | "}" | "="))?;
            return (self.t[end] == ";").then_some((Kind::Signature, end, end));
        }
        None
    }

    fn named_arrow(&self, start: usize, member: bool) -> Option<(Kind, usize, usize)> {
        let arg = start + usize::from(self.at(start) == "async" && self.at(start + 1) != "=>");
        let mut arrow = if self.at(arg) == "(" {
            self.pair[arg] + 1
        } else if ident(self.at(arg)) {
            arg + 1
        } else {
            return None;
        };
        if self.at(arrow) == ":" {
            arrow += self.t[arrow..]
                .iter()
                .take(128)
                .position(|w| matches!(*w, "=>" | ";" | "{" | "}"))?;
        }
        if self.at(arrow) != "=>" {
            return None;
        }
        let body = arrow + 1;
        if self.at(body) == "{" {
            return Some((Kind::Arrow, body, self.pair[body]));
        }
        if matches!(self.at(body), "" | ";" | "," | ")" | "}" | "]") {
            return None;
        }
        let end = if member {
            self.pair[self.parent[start - 2]] - 1
        } else {
            self.expression_end(body, self.t.len() - 1)
        };
        Some((Kind::Arrow, body, end))
    }

    fn expression_end(&self, body: usize, limit: usize) -> usize {
        let mut end = body;
        while end <= limit {
            let token = self.t[end];
            if matches!(token, ";" | "," | "}" | "]" | ")" | "@")
                || (end > body
                    && self.lines[end] > self.lines[end - 1]
                    && matches!(token, "export" | "const" | "let" | "function" | "class" | "return"))
            {
                break;
            }
            end = if self.pair[end] == ROOT { end + 1 } else { self.pair[end] + 1 };
        }
        (end - 1).max(body).min(limit)
    }

    /// The current selector accepts one unique instance implementation. Never
    /// choose the first body when there are two plausible declarations.
    pub(crate) fn instance(&self, class: &str, method: &str) -> Result<&Record, &'static str> {
        let mut classes = self.classes.iter().filter(|(_, name)| **name == class);
        let missing = "no unique instance method (missing or unsupported declaration)";
        let (&body, _) = classes.next().ok_or(missing)?;
        if classes.next().is_some() {
            return Err("ambiguous class declaration");
        }
        let mut methods = self
            .records
            .iter()
            .filter(|decl| decl.kind == Kind::Method && self.t[decl.name] == method && self.parent[decl.name] == body);
        let one = methods.next().ok_or(missing)?;
        if methods.next().is_some() {
            return Err("ambiguous instance method");
        }
        Ok(one)
    }

    pub(crate) fn describe(&self, path: &str, raw: &str, clean: &str, decl: &Record) -> Json {
        let mut chain = vec![decl];
        let mut item = decl;
        while item.owner > 0 {
            item = &self.records[item.owner - 1];
            chain.push(item);
        }
        chain.reverse();
        let mut id = format!("{}:{path}", path.len());
        for record in &chain {
            id.push_str(&format!("/{}:{}:{}", record.kind.label(), self.t[record.name], record.ordinal));
        }
        chain.pop();
        let clean_offset = self.t[decl.name].as_ptr() as usize - clean.as_ptr() as usize;
        let offset = if raw.len() == clean.len() {
            clean_offset
        } else {
            // Cleaning preserves scalar positions, including non-ASCII comments.
            raw.char_indices()
                .nth(clean[..clean_offset].chars().count())
                .map_or(raw.len(), |(at, _)| at)
        };
        Json::obj(vec![
            ("id", Json::str(id)),
            ("path", Json::str(path)),
            ("owners", Json::strings(chain.iter().map(|record| self.t[record.name]))),
            ("name", Json::str(self.t[decl.name])),
            ("kind", Json::str(decl.kind.label())),
            ("startLine", Json::num(self.lines[decl.name])),
            ("endLine", Json::num(self.lines[decl.end])),
            ("offset", Json::count(offset)),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::script::method::Cache;

    #[test]
    fn field_ranges_stop_before_decorators_and_siblings() {
        let folder = std::env::temp_dir().join(format!("chain-brief-member-{}", std::process::id()));
        let cache = Cache::new(&folder);
        let raw = "class Store2 {\n label = () => this.count\n    ?? -1.2 /* save() {} */\n @log()\n async save2() {}\n}";
        let clean = crate::lexer::clean_checked(raw).unwrap();
        let s = Syntax::parse(raw, &clean, &cache).unwrap();
        std::fs::remove_dir_all(folder).unwrap();
        let field = s.records.iter().find(|r| r.kind == Kind::Arrow).unwrap();
        assert_eq!(s.lines[field.end], 3);
        let method = s.instance("Store2", "save2").unwrap();
        assert_eq!(method.owner, field.owner);
        assert_eq!(s.lines[method.name], 5);
    }

    #[test]
    fn named_arrows_keep_expression_lines_and_nested_owners() {
        let folder = std::env::temp_dir().join(format!("chain-brief-arrow-{}", std::process::id()));
        let cache = Cache::new(&folder);
        let text = "const zero = () =>\n  0;\nconst make = async () => { class Lookup { getValue() {} } };";
        let s = Syntax::parse(text, text, &cache).unwrap();
        let arrows: Vec<_> = s
            .records
            .iter()
            .filter(|r| r.kind == Kind::Arrow)
            .map(|r| (s.t[r.name], s.lines[r.name], s.lines[r.end]))
            .collect();
        std::fs::remove_dir_all(folder).unwrap();
        assert_eq!(arrows, [("zero", 1, 2), ("make", 3, 3)]);
        let decl = s.instance("Lookup", "getValue").unwrap();
        assert_eq!(
            s.describe("a.js", text, text, decl).get("owners"),
            Some(&Json::strings(["make", "Lookup"]))
        );
    }
}
