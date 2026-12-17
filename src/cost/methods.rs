//! Opt-in script comparison. Build the changed set once and request a single
//! bounded similarity report for the whole head snapshot.
use super::{merge_base, Config, HashSet, Head, Json, Repo, SIZE_MAX};
use crate::function_twins::{self, Member, Revision};
use crate::lang::{
    script::{
        method::{Cache, Kind, Syntax},
        Script,
    },
    Language,
};
use crate::lexer::clean_checked;
use crate::shape::{self, Shape};
use std::collections::{BTreeMap, BTreeSet, HashMap};

mod diff;
use diff::Side;

const MAX_SYMBOLS: usize = 10_000;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct Location {
    path: String,
    line: u32,
    name: String,
}
impl Location {
    fn member(m: &Member) -> Self {
        Self {
            path: m.path.clone(),
            line: m.start,
            name: m.simple.clone(),
        }
    }
}

struct Symbol {
    loc: Location,
    identity: Json,
    shape: Option<Shape>,
}
struct Body<'a> {
    symbol: Symbol,
    bytes: &'a str,
    edited: bool,
}
struct Change {
    before: Option<Symbol>,
    after: Option<Symbol>,
    twins: BTreeMap<Location, f64>,
    verdict: &'static str,
    reasons: Vec<String>,
}

impl Change {
    fn location(&self) -> &Location {
        &self
            .after
            .as_ref()
            .or(self.before.as_ref())
            .expect("one side of a change")
            .loc
    }

    fn json(&self) -> Json {
        let loc = self.location();
        let identity = |s: &Option<Symbol>| s.as_ref().map_or(Json::Null, |s| s.identity.clone());
        let shape = |s: &Option<Symbol>| {
            s.as_ref()
                .and_then(|s| s.shape.as_ref())
                .map_or(Json::Null, Shape::json)
        };
        Json::obj(vec![
            ("path", Json::str(&loc.path)),
            ("line", Json::num(loc.line)),
            ("name", Json::str(&loc.name)),
            ("beforeSymbol", identity(&self.before)),
            ("afterSymbol", identity(&self.after)),
            ("before", shape(&self.before)),
            ("after", shape(&self.after)),
            ("verdict", Json::str(self.verdict)),
            ("reasons", Json::strings(&self.reasons)),
            (
                "untouchedTwins",
                Json::Arr(
                    self.twins
                        .iter()
                        .map(|(peer, score)| {
                            Json::obj(vec![
                                ("path", Json::str(&peer.path)),
                                ("line", Json::num(peer.line)),
                                ("name", Json::str(&peer.name)),
                                ("similarity", Json::num(*score)),
                                ("relation", Json::str("similarity")),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }

    fn new(before: Option<Symbol>, after: Option<Symbol>, config: &Config) -> Self {
        let a = before.as_ref().and_then(|s| s.shape.as_ref());
        let b = after.as_ref().and_then(|s| s.shape.as_ref());
        let (verdict, mut reasons) = match b {
            None if after.is_none() => ("deleted", vec!["removed implementation".into()]),
            Some(b) if before.is_none() || a.is_some() => {
                let (verdict, reasons, _) = shape::judge(a, b, config.limits);
                (verdict.word(), reasons)
            }
            _ => ("unknown", vec!["structural measure unavailable".into()]),
        };
        if let (Some(a), Some(b)) = (a, b) {
            for (metric, x, y) in [
                ("nesting", a.depth, b.depth),
                ("loop awaits", a.awaits, b.awaits),
                ("sequential loop awaits", a.seq_await, b.seq_await),
                ("branches", a.branches, b.branches),
            ] {
                if x != y && !reasons.iter().any(|s| s.contains(metric)) {
                    reasons.push(format!("{metric} {x} -> {y}"));
                }
            }
        }
        if reasons.is_empty() {
            reasons.push(
                if a.is_none() {
                    "new implementation"
                } else {
                    "structural indicators unchanged"
                }
                .into(),
            );
        }
        Self {
            before,
            after,
            twins: BTreeMap::new(),
            verdict,
            reasons,
        }
    }
}

pub struct MethodReport {
    base: String,
    head: String,
    rows: Vec<Change>,
    comparison_passes: usize,
    incomplete: bool,
    unread: BTreeSet<String>,
}

impl MethodReport {
    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("schema", Json::num(1)),
            ("base", Json::str(&self.base)),
            ("head", Json::str(&self.head)),
            ("comparisonPasses", Json::count(self.comparison_passes)),
            ("incomplete", Json::Bool(self.incomplete)),
            ("unread", Json::strings(&self.unread)),
            (
                "changedSymbols",
                Json::Arr(self.rows.iter().map(Change::json).collect()),
            ),
        ])
    }

    pub fn text(&self) -> String {
        let mut out = format!(
            "{} changed symbol(s){}. Similarity suggests review only.\n",
            self.rows.len(),
            if self.incomplete {
                " (partial results)"
            } else {
                ""
            }
        );
        for change in &self.rows {
            let loc = change.location();
            out.push_str(&format!(
                "{}:{} {} — {} ({})\n",
                Json::str(&loc.path).compact(),
                loc.line,
                loc.name,
                change.verdict,
                change.reasons.join(", ")
            ));
            for (peer, score) in &change.twins {
                out.push_str(&format!(
                    "  Review {}:{} {} ({score:.1}% structural similarity)\n",
                    Json::str(&peer.path).compact(),
                    peer.line,
                    peer.name
                ));
            }
        }
        out
    }
}

// The symbol index uses token offsets into cleaned text. Map them back to
// raw bytes so a literal-only edit survives and unchanged siblings on the same
// line are excluded. The cleaner preserves Unicode scalar positions.
fn declarations<'a>(
    side: &Side,
    bytes: Option<&'a [u8]>,
    cache: &Cache,
) -> Option<BTreeMap<String, Body<'a>>> {
    let mut found = BTreeMap::new();
    if side.path.is_empty() {
        return Some(found);
    }
    let raw = std::str::from_utf8(bytes?).ok()?;
    if raw.contains('\0') {
        return None;
    }
    let clean = clean_checked(raw)?;
    let syntax = Syntax::parse(raw, &clean, cache)?;
    let mut offsets = Vec::new();
    if clean.len() != raw.len() {
        offsets.resize(clean.len() + 1, 0);
        for ((i, _), (j, _)) in clean.char_indices().zip(raw.char_indices()) {
            offsets[i] = j;
        }
        offsets[clean.len()] = raw.len();
    }
    let raw_offset = |i: usize| if offsets.is_empty() { i } else { offsets[i] };
    let mut shapes: HashMap<_, _> = shape::measure(raw)?.into_iter().collect();
    for d in &syntax.records {
        if matches!(d.kind, Kind::Class | Kind::Signature) {
            continue;
        }
        if found.len() >= MAX_SYMBOLS {
            return None;
        }
        let token = |i: usize| syntax.t[i].as_ptr() as usize - clean.as_ptr() as usize;
        let start = raw_offset(token(d.body));
        let end = raw_offset(token(d.end) + syntax.t[d.end].len());
        let body = raw.get(start..end)?;
        let name = syntax.t[d.name];
        let line = syntax.lines[d.name];
        let qualified = if d.owner > 0 {
            format!("{}.{name}", syntax.t[syntax.records[d.owner - 1].name])
        } else {
            name.to_owned()
        };
        let identity = syntax.describe(&side.path, raw, &clean, d);
        let path_prefix = format!("{}:{}", side.path.len(), side.path);
        let key = identity
            .get("id")?
            .as_str()?
            .strip_prefix(&path_prefix)?
            .to_owned();
        let shape = shapes
            .remove(&qualified)
            .filter(|s| s.line == line)
            .or_else(|| {
                // The line-based outline may omit compact methods and expression
                // arrows. Isolate the indexed body and use the same cost meter.
                let sample = if syntax.t[d.body] == "{" {
                    format!("function measured() {body}")
                } else {
                    format!("function measured() {{ return {body}; }}")
                };
                let mut value = shape::measure(&sample)?
                    .into_iter()
                    .find(|(n, _)| n == "measured")?
                    .1;
                value.line = line;
                Some(value)
            });
        let symbol = Symbol {
            loc: Location {
                path: side.path.clone(),
                line,
                name: name.into(),
            },
            identity,
            shape,
        };
        found.insert(
            key,
            Body {
                symbol,
                bytes: body,
                edited: side.touches(syntax.lines[d.body], syntax.lines[d.end]),
            },
        );
    }
    Some(found)
}

impl MethodReport {
    fn compare(
        &mut self,
        mut old: BTreeMap<String, Body<'_>>,
        new: BTreeMap<String, Body<'_>>,
        config: &Config,
    ) {
        for (id, b) in new {
            let a = old.remove(&id);
            if !b.edited && !a.as_ref().is_some_and(|a| a.edited)
                || a.as_ref().is_some_and(|a| a.bytes == b.bytes)
            {
                continue;
            }
            self.rows
                .push(Change::new(a.map(|a| a.symbol), Some(b.symbol), config));
        }
        for a in old.into_values().filter(|a| a.edited) {
            self.rows.push(Change::new(Some(a.symbol), None, config));
        }
    }

    fn link(
        &mut self,
        repo: &Repo,
        config: &Config,
        revision: Option<&Revision<'_>>,
        only: Option<&HashSet<String>>,
    ) -> Result<(), String> {
        let selected = |row: &Change| {
            only.is_none_or(|paths| {
                [row.before.as_ref(), row.after.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|s| paths.contains(&s.loc.path))
            })
        };
        // Preserve the complete touched set even when --only filters displayed rows.
        let mut touched = HashMap::new();
        let mut paths = BTreeSet::new();
        for (i, row) in self.rows.iter().enumerate() {
            if let Some(s) = &row.after {
                let mut index = selected(row).then_some(i);
                if index.is_some() {
                    paths.insert(s.loc.path.clone());
                }
                if touched.contains_key(&s.loc) {
                    index = None;
                    self.incomplete = true;
                }
                touched.insert(s.loc.clone(), index);
            }
        }
        if !paths.is_empty() {
            self.comparison_passes = 1;
            let matches = function_twins::report_at(
                repo,
                config,
                &paths.into_iter().collect::<Vec<_>>(),
                None,
                revision,
            )?;
            let stats = &matches.stats;
            self.incomplete |= stats.unread > 0
                || !stats.source_reasons.is_empty()
                || !stats.limits.is_empty()
                || stats.omitted_details > 0
                || stats.omitted_members > 0
                || stats.omitted_groups > 0;
            // Only scored pairs, never a transitive group or a shared name.
            for group in matches.groups {
                for p in group.pairs {
                    for (a, b) in [(p.a, p.b), (p.b, p.a)] {
                        let source = Location::member(&group.members[a]);
                        let Some(Some(i)) = touched.get(&source) else {
                            continue;
                        };
                        let peer = Location::member(&group.members[b]);
                        if !touched.contains_key(&peer) && !self.unread.contains(&peer.path) {
                            self.rows[*i].twins.insert(peer, p.structure);
                        }
                    }
                }
            }
        }
        self.rows.retain(selected);
        self.rows.sort_by(|a, b| a.location().cmp(b.location()));
        Ok(())
    }
}

/// Compare script method bodies and rank structural changes independently of similarity.
pub fn method_impact(
    repo: &Repo,
    config: &Config,
    base: &str,
    head: Head<'_>,
    only: Option<&HashSet<String>>,
) -> Result<MethodReport, String> {
    let (fork, id) = merge_base(repo, base, &head)?;
    let committed = matches!(head, Head::Ref(_)).then_some(id.as_str());
    let edits = diff::changes(repo, config, &fork, committed)?;
    let mut report = MethodReport {
        base: fork.clone(),
        head: committed.unwrap_or("working tree").into(),
        rows: Vec::new(),
        comparison_passes: 0,
        incomplete: false,
        unread: BTreeSet::new(),
    };
    if edits.is_empty() {
        return Ok(report);
    }
    let old = Revision::open(repo, config, &fork)?;
    let new = committed
        .map(|c| Revision::open(repo, config, c))
        .transpose()?;
    let cache = Cache::new(&repo.git_dir);
    for batch in edits.chunks(8) {
        let before = old.read(
            repo,
            &batch
                .iter()
                .map(|e| e.old.path.as_str())
                .collect::<Vec<_>>(),
        );
        let paths: Vec<_> = batch.iter().map(|e| e.new.path.as_str()).collect();
        let after = match new.as_ref() {
            Some(rev) => rev.read(repo, &paths),
            None => paths
                .iter()
                .map(|path| {
                    if path.is_empty() {
                        None
                    } else {
                        repo.read(path, SIZE_MAX)
                    }
                })
                .collect(),
        };
        for ((edit, a), b) in batch.iter().zip(before).zip(after) {
            let changes = (
                declarations(&edit.old, a.as_deref(), &cache),
                declarations(&edit.new, b.as_deref(), &cache),
            );
            if let (Some(a), Some(b)) = changes {
                report.compare(a, b, config);
                if report.rows.len() > MAX_SYMBOLS {
                    return Err(format!("more than {MAX_SYMBOLS} changed symbols"));
                }
            } else {
                report.unread.extend(
                    [&edit.old.path, &edit.new.path]
                        .into_iter()
                        .filter(|p| !p.is_empty())
                        .cloned(),
                );
            }
        }
    }
    report.incomplete =
        !report.unread.is_empty() || report.rows.iter().any(|r| r.verdict == "unknown");
    report.link(repo, config, new.as_ref(), only)?;
    Ok(report)
}
