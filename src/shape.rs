//! Cost shape of each function in one file, and the verdict when it moves.
//!
//! This is not big-O analysis. It counts shapes that reliably cost more:
//!
//! - `depth`: how deep iteration is nested. `for`, `while`, `do` and array
//!   callbacks (`map`, `filter`, `find`, `sort` ...) each add one; `includes`
//!   or `indexOf` inside a loop adds one more, because each is a scan of its own
//! - `awaits`: await expressions inside loops. This counts source sites; it
//!   does not mean every site executes on each iteration.
//!   `seq_await` is the subset inside `for`/`while`/`do`, whose iterations
//!   are processed one after another. It does not describe ordering between
//!   await sites within one iteration.
//! - `branches`: decision points, a rough size of the logic
//!
//! It sees shape, not types: it cannot tell an array `find` from a database
//! `find` unless a callback is passed. A file whose brackets do not balance
//! is not measured at all (`None`), never guessed.

use std::collections::{HashMap, HashSet};

use crate::json::Json;
use crate::lexer::{clean_checked, tokens};
use crate::outline::{is_test_block, outline};

const ITERATORS: [&str; 14] = [
    "map", "forEach", "filter", "reduce", "reduceRight", "some", "every", "find", "findIndex", "findLast", "findLastIndex", "flatMap",
    "sort", "toSorted",
];
const SCANS: [&str; 3] = ["includes", "indexOf", "lastIndexOf"];
const BRANCHES: [&str; 6] = ["if", "case", "catch", "&&", "||", "??"];
const NOT_TERNARY: [&str; 7] = [":", ")", ",", "=", ";", ">", "]"];
const LOOKAHEAD_MAX: usize = 4096;

#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub depth: u32,
    pub awaits: u32,
    pub seq_await: u32,
    pub branches: u32,
    pub lines: u32,
    pub line: u32,
}

impl Shape {
    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("depth", Json::num(self.depth)),
            ("await", Json::num(self.awaits)),
            ("seqAwait", Json::num(self.seq_await)),
            ("branches", Json::num(self.branches)),
            ("lines", Json::num(self.lines)),
            ("line", Json::num(self.line)),
        ])
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Bracket {
    Plain,
    Seq,
    Iter,
    Do,
    ForInit, // one-time initializer or iterable
    Repeat,  // while condition or for test/update
    IfCondition,
}

/// What one token of a function means for its cost.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    /// Nothing, but the token still marks the line and the nesting depth as part of the function.
    None,
    /// A linear search (`includes`, `indexOf`, `in list` ...): counts as one more level of nesting where it stands.
    Scan,
    /// A point where the function waits for something outside itself.
    Await,
    /// A decision point.
    Branch,
}

struct Seen {
    depth: usize,
    event: Event,
    sequential: bool,
    line: u32,
}

/// Turns what a language's reader saw, token by token, into the shape of each
/// function. Every language records through this, so the numbers mean the
/// same thing everywhere.
///
/// For each token inside a named function call `record` with: the function's
/// name; the token's line (first line is 1); how many loops are open around
/// the token, counted from the top of the file; what the token is; and
/// whether the innermost open loop runs its body one item after another
/// (`for`, `while`) rather than through a callback (`map`, `filter`).
///
/// `finish` then gives, per function in order of first appearance: `depth`,
/// the deepest nesting relative to the function's own shallowest token, with
/// a `Scan` counting one more; `awaits`, the `Await` sites deeper than that
/// floor, and `seq_await`, those sites inside statement loops processed one
/// iteration after another; `branches`;
/// `lines`, distinct lines seen; `line`, the first.
/// A function name longer than this many bytes is cut there. Real names are
/// far shorter; the cap keeps a hostile name from being hashed whole per token.
pub const NAME_MAX: usize = 1024;

#[derive(Default)]
pub struct Recorder {
    order: Vec<String>,
    events: Vec<Vec<Seen>>,
    number: HashMap<String, usize>,
    /// The function of the previous token: most tokens belong to the same one.
    last: Option<usize>,
}

impl Recorder {
    pub fn new() -> Recorder {
        Recorder::default()
    }

    pub fn record(&mut self, function: &str, line: u32, depth: usize, event: Event, sequential: bool) {
        if function.is_empty() {
            return;
        }
        let mut end = function.len().min(NAME_MAX);
        while !function.is_char_boundary(end) {
            end -= 1;
        }
        let function = &function[..end];
        let number = match self.last.filter(|&last| self.order[last] == function) {
            Some(last) => last,
            None => match self.number.get(function) {
                Some(&known) => known,
                None => {
                    self.order.push(function.to_string());
                    self.events.push(Vec::new());
                    self.number.insert(function.to_string(), self.order.len() - 1);
                    self.order.len() - 1
                }
            },
        };
        self.last = Some(number);
        self.events[number].push(Seen { depth, event, sequential, line });
    }

    pub fn finish(self) -> Vec<(String, Shape)> {
        let mut result = Vec::with_capacity(self.order.len());
        for (name, events) in self.order.into_iter().zip(self.events) {
            let floor = events.iter().map(|seen| seen.depth).min().unwrap_or(0);
            let deepest = events.iter().map(|seen| seen.depth - floor + usize::from(seen.event == Event::Scan)).max().unwrap_or(0);
            let awaits = || events.iter().filter(|seen| seen.event == Event::Await && seen.depth > floor);
            let distinct: HashSet<u32> = events.iter().map(|seen| seen.line).collect();
            let shape = Shape {
                depth: deepest as u32,
                awaits: awaits().count() as u32,
                seq_await: awaits().filter(|seen| seen.sequential).count() as u32,
                branches: events.iter().filter(|seen| seen.event == Event::Branch).count() as u32,
                lines: distinct.len() as u32,
                line: events[0].line,
            };
            result.push((name, shape));
        }
        result
    }
}

/// True when the argument list whose first token is `tokens[at]` starts with a function.
fn passes_function(tokens: &[&str], at: usize) -> bool {
    let Some(&first) = tokens.get(at) else { return false };
    if first == "async" || first == "function" {
        return true;
    }
    if tokens.get(at + 1) == Some(&"=>") {
        return true;
    }
    if first != "(" {
        return false;
    }
    // A parameter list is short. The bound keeps a file of nothing but nested calls from
    // being read end to end once for every call in it.
    let mut depth = 0usize;
    for index in at..tokens.len().min(at + LOOKAHEAD_MAX) {
        if tokens[index] == "(" {
            depth += 1;
        } else if tokens[index] == ")" {
            depth -= 1;
            if depth == 0 {
                return matches!(tokens.get(index + 1), Some(&"=>") | Some(&":"));
            }
        }
    }
    false
}

/// Cost shape of each named function, in order of first appearance. `None`: brackets do not balance.
pub fn measure(source: &str) -> Option<Vec<(String, Shape)>> {
    let names = outline(source.split('\n'));
    let text = clean_checked(source)?;
    let (tokens, lines) = tokens(&text);

    let mut stack: Vec<(&str, Bracket)> = Vec::new();
    // Stack depth and unmatched ifs in each unbraced loop body.
    let mut singles: Vec<(usize, usize)> = Vec::new();
    let mut next_paren = Bracket::Plain;
    let mut next_brace = Bracket::Plain;
    let mut after_do = false;
    let mut recorder = Recorder::new();
    let is_loop = |kind: Bracket| matches!(kind, Bracket::Seq | Bracket::Iter | Bracket::Do | Bracket::Repeat);
    let mut loops: Vec<Bracket> = Vec::new(); // the open brackets that are loops, innermost last

    for (index, &token) in tokens.iter().enumerate() {
        let before = if index > 0 { tokens[index - 1] } else { "" };
        let after = tokens.get(index + 1).copied().unwrap_or("");
        let depth = loops.len() + singles.len();
        let sequential = !singles.is_empty() || loops.last().is_some_and(|kind| *kind != Bracket::Iter);
        let mut event = Event::None;
        let mut statement_end = false;
        let property = before == "." || before == "?.";

        if matches!(token, "(" | "[" | "{") {
            let mut kind = Bracket::Plain;
            if token == "(" && next_paren != Bracket::Plain {
                kind = next_paren;
                next_paren = Bracket::Plain;
            } else if token == "("
                && ITERATORS.contains(&before)
                && index > 1
                && matches!(tokens[index - 2], "." | "?.")
                && passes_function(&tokens, index + 1)
            {
                kind = Bracket::Iter;
            } else if token == "{" && next_brace != Bracket::Plain {
                kind = next_brace;
                next_brace = Bracket::Plain;
            }
            stack.push((token, kind));
            if is_loop(kind) {
                loops.push(kind);
            }
        } else if matches!(token, ")" | "]" | "}") {
            let (opener, kind) = stack.pop()?;
            if !matches!((opener, token), ("(", ")") | ("[", "]") | ("{", "}")) {
                return None;
            }
            if is_loop(kind) {
                loops.pop();
            }
            if matches!(kind, Bracket::ForInit | Bracket::Repeat) {
                if after == "{" {
                    next_brace = Bracket::Seq;
                } else {
                    singles.push((stack.len(), 0));
                }
            } else if kind == Bracket::IfCondition {
                if let Some((_, pending)) = singles.last_mut().filter(|(level, _)| *level == stack.len()) {
                    *pending += 1;
                }
            } else if kind == Bracket::Do {
                after_do = token == "}" && after == "while";
            }
            // An await on a new line after a completed call starts another
            // statement. A control header can instead introduce its body.
            statement_end = (token == "}" && !after_do)
                || (token == ")" && kind == Bracket::Plain && after == "await" && lines[index + 1] > lines[index]);
        } else if token == ";" {
            if let Some((_, kind @ Bracket::ForInit)) = stack.last_mut() {
                // Only a top-level semicolon separates the one-time initializer
                // from the repeating test and update. For-of has no separator.
                *kind = Bracket::Repeat;
                loops.push(Bracket::Repeat);
            } else {
                statement_end = true;
            }
        } else if property {
            if SCANS.contains(&token) && after == "(" && depth > 0 {
                event = Event::Scan;
            }
        } else if (matches!(token, "for" | "while") && after == "(")
            || (token == "for" && after == "await" && tokens.get(index + 2) == Some(&"("))
        {
            // A key such as { while: false } cannot introduce a loop.
            if token == "while" && after_do {
                after_do = false;
                // The body has closed, but the condition still runs once
                // per iteration. Its parentheses carry the loop until `)`.
                next_paren = Bracket::Seq;
            } else {
                next_paren = if token == "for" { Bracket::ForInit } else { Bracket::Repeat };
            }
            event = Event::Branch;
        } else if token == "do" && after == "{" {
            next_brace = Bracket::Do;
        } else if token == "await" && before != "for" && after != ":" {
            event = Event::Await;
        } else if BRANCHES.contains(&token) || (token == "?" && !NOT_TERNARY.contains(&after)) {
            if token == "if" && after == "(" {
                next_paren = Bracket::IfCondition;
            }
            event = Event::Branch;
        }

        if statement_end {
            while let Some((level, pending)) = singles.last_mut() {
                if *level != stack.len() {
                    break;
                }
                // Consume each else once. A later else may belong to an
                // enclosing if outside this loop, even at the same depth.
                if after == "else" && *pending > 0 {
                    *pending -= 1;
                    break;
                }
                singles.pop();
            }
        }

        let line = lines[index];
        let name = names.get(line as usize - 1).map(String::as_str).unwrap_or("");
        recorder.record(name, line, depth, event, sequential);
    }

    if !stack.is_empty() {
        return None;
    }
    Some(recorder.finish())
}

/// When a growth in decision points counts as costlier.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub complexity_step: u32,
    pub complexity_ratio: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { complexity_step: 10, complexity_ratio: 1.5 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    Degraded,
    Improved,
    Same,
}

impl Verdict {
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Degraded => "degraded",
            Verdict::Improved => "improved",
            Verdict::Same => "same",
        }
    }
}

/// Verdict for one function, with reasons and a severity. `before` is `None` for a new function.
pub fn judge(before: Option<&Shape>, after: &Shape, limits: Limits) -> (Verdict, Vec<String>, i64) {
    let mut worse: Vec<String> = Vec::new();
    let mut better: Vec<String> = Vec::new();
    let mut severity = 0i64;
    let Some(before) = before else {
        if after.depth >= 2 {
            worse.push(format!("new function with iteration nested {} deep", after.depth));
            severity += 2 * (i64::from(after.depth) - 1);
        }
        if after.seq_await > 0 {
            let sites = if after.seq_await == 1 { "site" } else { "sites" };
            worse.push(format!("new function has {} await {sites} in loops", after.seq_await));
            severity += 2 * i64::from(after.seq_await);
        }
        return (if worse.is_empty() { Verdict::Same } else { Verdict::Degraded }, worse, severity);
    };
    if after.depth > before.depth && after.depth >= 2 {
        worse.push(format!("iteration nesting {} -> {}", before.depth, after.depth));
        severity += 2 * i64::from(after.depth - before.depth);
    } else if after.depth < before.depth && before.depth >= 2 {
        better.push(format!("iteration nesting {} -> {}", before.depth, after.depth));
    }
    if after.awaits > before.awaits {
        worse.push(format!("awaits inside a loop {} -> {}", before.awaits, after.awaits));
        severity += i64::from(after.awaits - before.awaits).max(2 * (i64::from(after.seq_await) - i64::from(before.seq_await)));
    } else if after.awaits < before.awaits {
        better.push(format!("awaits inside a loop {} -> {}", before.awaits, after.awaits));
    }
    if i64::from(after.branches) - i64::from(before.branches) >= i64::from(limits.complexity_step)
        && f64::from(after.branches) >= f64::from(before.branches) * limits.complexity_ratio
    {
        worse.push(format!("decision points {} -> {}", before.branches, after.branches));
        severity += 1;
    }
    if !worse.is_empty() {
        return (Verdict::Degraded, worse, severity);
    }
    (if better.is_empty() { Verdict::Same } else { Verdict::Improved }, better, 0)
}

/// One function whose cost moved between two versions of a file.
#[derive(Clone, Debug)]
pub struct Moved {
    pub function: String,
    pub line: u32,
    pub verdict: Verdict,
    pub reasons: Vec<String>,
    pub severity: i64,
    pub before: Option<Shape>,
    pub after: Shape,
}

/// The functions of one file whose cost moved. `None`: a version could not be read.
/// `before_source` is `None` for a new file.
pub fn compare(before_source: Option<&str>, after_source: &str, limits: Limits) -> Option<Vec<Moved>> {
    compare_with(measure, before_source, after_source, limits)
}

/// `compare` for any language: `measure` is that language's reader.
pub fn compare_with(
    measure: impl Fn(&str) -> Option<Vec<(String, Shape)>>,
    before_source: Option<&str>,
    after_source: &str,
    limits: Limits,
) -> Option<Vec<Moved>> {
    let after = measure(after_source)?;
    let before = match before_source {
        Some(source) => measure(source)?,
        None => Vec::new(),
    };
    let earlier: HashMap<&str, &Shape> = before.iter().map(|(name, shape)| (name.as_str(), shape)).collect();
    let mut rows = Vec::new();
    for (name, shape) in &after {
        if is_test_block(name) {
            continue;
        }
        let old = earlier.get(name.as_str()).copied();
        let (verdict, reasons, severity) = judge(old, shape, limits);
        if verdict != Verdict::Same {
            rows.push(Moved { function: name.clone(), line: shape.line, verdict, reasons, severity, before: old.cloned(), after: shape.clone() });
        }
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "export class Warehouse {
  async fetch(codes: string[]) {
    const bins = await this.store.find({ where: { code: In(codes) } });
    return bins.map((bin) => bin.code);
  }

  weigh(pallets: Pallet[]) {
    let total = 0;
    for (const pallet of pallets) {
      for (const crate of pallet.crates) {
        total += crate.weight;
      }
    }
    return total;
  }

  tag(pallet: Pallet) {
    return `#${pallet.code} ${pallet.crates.map((crate) => crate.label).join(', ')}`;
  }
}
";

    const AFTER: &str = "export class Warehouse {
  async fetch(codes: string[]) {
    const bins = [];
    for (const code of codes) {
      // one query for each code: await this.store.find() in a comment is not counted
      const bin = await this.store.findOne({ where: { code } });
      if (!bins.includes(bin)) bins.push(bin);
    }
    return bins.map((bin) => bin.code);
  }

  weigh(pallets: Pallet[]) {
    return pallets.flatMap((pallet) => pallet.crates).reduce((total, crate) => total + crate.weight, 0);
  }

  tag(pallet: Pallet) {
    return `#${pallet.code} ${pallet.crates.map((crate) => crate.label).join(', ')}`;
  }

  async ship(pallets: Pallet[]) {
    for (const pallet of pallets) await this.carrier.send(pallet);
  }
}
";

    const TRICKY: &str = "export function knotty(text: string, words: string[]) {
  const pattern = /[{(]\\/\"/g; // brackets and a quote inside a regular expression
  const share = words.length / 2 / text.length;
  const check = (value: string) => /\\d{2}/.test(value);
  do {
    text = text.replace(pattern, '}');
  } while (text.includes('{'));
  const found = catalogue.find({ where: { text } });
  return `${words.filter((word) => check(word)).length} of ${share} { ${found}`;
}
";

    fn shape(shapes: &[(String, Shape)], name: &str) -> Shape {
        shapes.iter().find(|(other, _)| other == name).unwrap_or_else(|| panic!("no function {name}")).1.clone()
    }

    #[test]
    fn measures_nesting_awaits_and_branches() {
        let after = measure(AFTER).unwrap();
        assert_eq!(shape(&after, "Warehouse.fetch").depth, 2); // the loop, and includes() inside it
        assert_eq!(shape(&after, "Warehouse.fetch").awaits, 1);
        assert_eq!(shape(&after, "Warehouse.fetch").seq_await, 1);
        assert_eq!(shape(&after, "Warehouse.weigh").depth, 1);
        assert_eq!(shape(&after, "Warehouse.ship").awaits, 1); // loop body without braces
        let before = measure(BEFORE).unwrap();
        assert_eq!(shape(&before, "Warehouse.weigh").depth, 2);
        assert_eq!(shape(&before, "Warehouse.fetch").depth, 1);
        assert_eq!(shape(&before, "Warehouse.fetch").awaits, 0);
        assert_eq!(shape(&before, "Warehouse.fetch").line, 2);
    }

    #[test]
    fn strings_comments_regex_and_templates_do_not_confuse_it() {
        let shapes = measure(TRICKY).expect("balances");
        // do-while is one loop, with an includes scan in its condition.
        assert_eq!(shape(&shapes, "knotty").depth, 2);
        assert_eq!(shape(&shapes, "knotty").awaits, 0);
    }

    #[test]
    fn a_file_it_cannot_balance_is_unread_not_guessed() {
        assert!(measure("export function broken() {\n  return (1;\n}\n").is_none());
        assert!(measure("function extra() { return 1; } }\n").is_none());
        assert!(compare(None, "function broken() { return [1; }\n", Limits::default()).is_none());
        for source in [
            "function f() { return [); }",
            "function f() { return (]; }",
            "function f() { return {]; }",
            "function f() { return ([)]; }",
        ] {
            assert!(measure(source).is_none(), "{source}");
        }
    }

    #[test]
    fn do_while_conditions_keep_the_loop_depth_until_their_closing_paren() {
        let source = "async function f() {
  do {} while (items.includes(x) && (await check()));
  items.includes(x);
  await check();
}";
        let measured = shape(&measure(source).unwrap(), "f");
        assert_eq!(measured.depth, 2);
        assert_eq!(measured.awaits, 1);
        assert_eq!(measured.seq_await, 1);
        assert_eq!(measured.branches, 2);
        let nested = "function f() {
  do {
    do {} while (items.includes(x));
  } while (items.includes(x));
}";
        assert_eq!(shape(&measure(nested).unwrap(), "f").depth, 3);
        let no_scan = "function f() {\n  do {} while (ok);\n  items.includes(x);\n}";
        assert_eq!(shape(&measure(no_scan).unwrap(), "f").depth, 1);
    }

    #[test]
    fn jsx_text_does_not_open_do_loops_or_leak_them_to_the_next_function() {
        let source = "function Card() {
  return (
    <p>
      limits never do, and some do not apply to do-nothing decisions.
    </p>
  );
}
function After() {
  return <b>x</b>;
}";
        let measured = measure(source).unwrap();
        assert_eq!(shape(&measured, "Card").depth, 0);
        assert_eq!(shape(&measured, "After").depth, 0);
    }

    #[test]
    fn a_braced_do_without_while_does_not_leave_a_loop_open() {
        let source = "function f() {
  do {}
  items.includes(x);
}
function after() {
  items.includes(x);
}";
        let measured = measure(source).unwrap();
        assert_eq!(shape(&measured, "f").depth, 1);
        assert_eq!(shape(&measured, "after").depth, 0);
    }

    #[test]
    fn open_block_comments_and_templates_are_unread_but_line_quotes_are_permissive() {
        for newline in ["\n", "\r\n"] {
            for ending in ["/* unfinished", "`unfinished", "`closed ${x} unfinished"] {
                assert!(measure(&format!("function f() {{}}{newline}{ending}")).is_none());
            }
            for ending in ["\"oops", "'oops", "/oops"] {
                assert!(measure(&format!("function f() {{}}{newline}{ending}")).is_some());
            }
        }
    }

    #[test]
    fn jsx_apostrophes_and_unpaired_quotes_keep_the_existing_shapes() {
        let source = "function Card() {
  return (
    <p>
      don't stop
      a \"lone quote
    </p>
  );
}
function After() {
  return <b>x</b>;
}";
        let plain = source.replace("don't stop", "keep going").replace("a \"lone quote", "some plain text");
        assert_eq!(measure(source), measure(&plain));
        let measured = measure(source).unwrap();
        assert_eq!(shape(&measured, "Card").depth, 0);
        assert_eq!(shape(&measured, "After").depth, 0);
        assert_eq!(measure(&source.replace('\n', "\r\n")), Some(measured));
    }

    #[test]
    fn reports_only_functions_whose_cost_moved() {
        let rows = compare(Some(BEFORE), AFTER, Limits::default()).expect("read");
        let names: Vec<&str> = rows.iter().map(|row| row.function.as_str()).collect();
        assert_eq!(names, ["Warehouse.fetch", "Warehouse.weigh", "Warehouse.ship"]);
        let row = |name: &str| rows.iter().find(|row| row.function == name).unwrap();
        assert_eq!(row("Warehouse.fetch").verdict, Verdict::Degraded);
        assert!(row("Warehouse.fetch").reasons.contains(&"awaits inside a loop 0 -> 1".to_string()));
        assert!(row("Warehouse.fetch").reasons.contains(&"iteration nesting 1 -> 2".to_string()));
        assert!(row("Warehouse.fetch").severity > 0);
        assert_eq!(row("Warehouse.weigh").verdict, Verdict::Improved);
        assert_eq!(row("Warehouse.ship").verdict, Verdict::Degraded); // new, awaits in a loop
        assert!(row("Warehouse.ship").before.is_none());
    }

    #[test]
    fn loop_await_counts_are_sites_not_claims_about_execution_paths() {
        let exclusive = "async function encode(images) {
  for (const image of images) {
    const bytes = image.lossy ? await jpeg(image) : await png(image);
    save(bytes);
  }
}";
        let consecutive = "async function sendAll(items) {
  for (const item of items) {
    await prepare(item);
    await send(item);
  }
}";

        for (source, name) in [(exclusive, "encode"), (consecutive, "sendAll")] {
            let measured = shape(&measure(source).unwrap(), name);
            assert_eq!(measured.awaits, 2);
            assert_eq!(measured.seq_await, 2);
            let (_, reasons, _) = judge(None, &measured, Limits::default());
            assert_eq!(
                reasons,
                ["new function has 2 await sites in loops"]
            );
        }
    }

    #[test]
    fn await_cost_changes_keep_the_machine_readable_shape_counts() {
        let before = "async function encode(images) {
  for (const image of images) save(image);
}";
        let after = "async function encode(images) {
  for (const image of images) {
    const bytes = image.lossy ? await jpeg(image) : await png(image);
    save(bytes);
  }
}";
        let rows = compare(Some(before), after, Limits::default()).unwrap();
        let row = rows.iter().find(|row| row.function == "encode").unwrap();
        let json = row.after.json();
        assert_eq!(json.get("await").unwrap().as_f64(), Some(2.0));
        assert_eq!(json.get("seqAwait").unwrap().as_f64(), Some(2.0));
        assert!(row
            .reasons
            .contains(&"awaits inside a loop 0 -> 2".to_string()));
    }

    #[test]
    fn an_unchanged_file_reports_nothing() {
        assert!(compare(Some(AFTER), AFTER, Limits::default()).expect("read").is_empty());
    }

    #[test]
    fn decision_points_need_both_the_step_and_the_ratio() {
        let base = Shape { depth: 0, awaits: 0, seq_await: 0, branches: 10, lines: 5, line: 1 };
        let grown = |branches| Shape { branches, ..base.clone() };
        assert_eq!(judge(Some(&base), &grown(19), Limits::default()).0, Verdict::Same); // step 9
        assert_eq!(judge(Some(&base), &grown(20), Limits::default()).0, Verdict::Degraded);
        let big = Shape { branches: 40, ..base.clone() };
        assert_eq!(judge(Some(&big), &Shape { branches: 55, ..base.clone() }, Limits::default()).0, Verdict::Same); // ratio 1.375
        let loose = Limits { complexity_step: 5, complexity_ratio: 1.2 };
        assert_eq!(judge(Some(&base), &grown(15), loose).0, Verdict::Degraded);
    }
}
