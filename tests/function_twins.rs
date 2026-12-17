//! Synthetic function-twin contracts; repositories never leave the lane scratch directory.
use chain_brief::json::{self, Json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const METHODS: [&str; 9] = [
    "discardDraft",
    "collectActive",
    "findPreferred",
    "retryPending",
    "buildIndex",
    "flattenRows",
    "summarize",
    "validateBatch",
    "drainQueue",
];

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp/claude-1000/cb-lanes/twins-scratch").join(format!(
            "function-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let fixture = Self { root };
        fixture.git(&["init", "-q"]);
        fixture
    }

    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn write(&self, path: &str, source: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }

    fn stage(&self) {
        self.git(&["add", "-A"]);
    }

    fn run(&self, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_chain-brief"))
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn twins(&self, args: &[&str]) -> Json {
        let mut command = vec!["twins", "--json"];
        command.extend_from_slice(args);
        json::parse(&self.run(&command)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn array<'a>(value: &'a Json, key: &str) -> &'a [Json] {
    value
        .get(key)
        .unwrap_or_else(|| panic!("missing {key}: {}", value.pretty()))
        .as_arr()
        .unwrap()
}

fn functions(value: &Json) -> &[Json] {
    array(value, "functionGroups")
}

fn empty_or_absent(value: &Json, key: &str) -> bool {
    value
        .get(key)
        .is_none_or(|entry| entry.as_arr().is_some_and(|items| items.is_empty()))
}

fn member_index(group: &Json, path: &str) -> usize {
    array(group, "members")
        .iter()
        .position(|member| member.get("path").unwrap().as_str() == Some(path))
        .unwrap_or_else(|| panic!("missing member {path}: {}", group.pretty()))
}

fn number(value: &Json, key: &str) -> f64 {
    value.get(key).unwrap().as_f64().unwrap()
}

fn method_body(name: &str) -> &'static str {
    match name {
        "discardDraft" => {
            r#"
let selected = await this.store.load(draftId);
if (!selected) { throw new Error("missing"); }
let result = [];
for (const entry of selected.rows) {
    if (entry.active) {
        result.push(await this.store.archive(entry.id, actorId));
    }
}
await this.store.remove(draftId);
return { count: result.length, items: result };
"#
        }
        "collectActive" => {
            r#"
const result = [];
for (const entry of input) {
    if (!entry.active) { continue; }
    const selected = await this.store.load(entry.id);
    if (selected && selected.amount > limit) {
        result.push({ id: entry.id, amount: selected.amount });
    }
}
return result.sort((left, right) => left.amount - right.amount);
"#
        }
        "findPreferred" => {
            r#"
let selected = null;
let result = -1;
for (let cursor = 0; cursor < input.length; cursor += 1) {
    const entry = input[cursor];
    if (entry.score <= result || !entry.active) { continue; }
    selected = entry;
    result = entry.score;
    if (result >= limit) { break; }
}
return selected ? { value: selected, score: result } : null;
"#
        }
        "retryPending" => {
            r#"
let result = 0;
while (result < limit) {
    try {
        const selected = await this.store.send(input);
        if (selected.accepted) { return selected; }
    } catch (entry) {
        if (entry.fatal) { throw entry; }
        await this.clock.pause(result + 1);
    }
    result += 1;
}
throw new Error("exhausted");
"#
        }
        "buildIndex" => {
            r#"
const result = new Map();
for (const entry of input) {
    const selected = entry.category || "uncategorized";
    if (!result.has(selected)) { result.set(selected, []); }
    result.get(selected).push(entry);
}
for (const [selected, entries] of result) {
    result.set(selected, entries.slice(0, limit));
}
return Array.from(result.entries());
"#
        }
        "flattenRows" => {
            r#"
const result = [];
for (const selected of input) {
    for (const entry of selected.children) {
        if (entry.hidden) { continue; }
        for (const value of entry.values) {
            if (value !== null && value !== undefined) {
                result.push({ owner: selected.id, value: value });
            }
        }
    }
}
return result.slice(0, limit);
"#
        }
        "summarize" => {
            r#"
const result = input.reduce((selected, entry) => {
    selected.count += 1;
    selected.total += entry.amount;
    selected.minimum = Math.min(selected.minimum, entry.amount);
    selected.maximum = Math.max(selected.maximum, entry.amount);
    return selected;
}, { count: 0, total: 0, minimum: Infinity, maximum: -Infinity });
return {
    average: result.count ? result.total / result.count : 0,
    exceeded: result.total > limit,
    ...result
};
"#
        }
        "validateBatch" => {
            r#"
const result = [];
switch (input.kind) {
    case "create":
        if (!input.title) { result.push("title"); }
        if (input.amount < limit) { result.push("amount"); }
        break;
    case "remove":
        if (!input.id) { result.push("id"); }
        break;
    default:
        result.push("kind");
}
return { valid: result.length === 0, errors: result };
"#
        }
        "drainQueue" => {
            r#"
let result = [];
do {
    const selected = input.shift();
    if (!selected) { break; }
    const entry = await this.store.process(selected);
    result = result.concat(entry.items);
    await this.store.confirm(selected.id);
} while (input.length > 0 && result.length < limit);
await this.store.flush();
return result;
"#
        }
        _ => unreachable!(),
    }
}

fn service(copy: usize) -> String {
    let mut source = format!("export class SyntheticService{copy} {{\npadding = [\n");
    // Substantive, deliberately different token streams dominate each file.
    // Comments or blank lines would inflate line counts without testing file similarity.
    for line in 0..820 {
        match copy {
            0 => source.push_str(&format!("{line},\n")),
            1 => source.push_str(&format!(
                "{{ key: 'entry{line}', state: {{ ready: true, retries: {line} }} }},\n"
            )),
            _ => source.push_str(&format!(
                "((left, right) => left ? right.slice({line}).join(':') : null),\n"
            )),
        }
    }
    source.push_str("];\n");
    for name in METHODS {
        let parameters = if name == "discardDraft" {
            if copy == 2 {
                "actorId, draftId"
            } else {
                "draftId, actorId"
            }
        } else {
            "input, limit"
        };
        source.push_str(&format!("async {name}({parameters}) {{\n"));
        if name == "discardDraft" && copy == 0 {
            source.push_str("this.assertManualMutationAllowed(draftId);\n");
        }
        let mut body = method_body(name).to_owned();
        if copy != 0 {
            for (from, to) in [
                ("selected", if copy == 1 { "chosen" } else { "candidate" }),
                ("result", if copy == 1 { "output" } else { "answer" }),
                ("entry", if copy == 1 { "record" } else { "element" }),
            ] {
                body = body.replace(from, to);
            }
        }
        source.push_str(&body);
        source.push_str("}\n");
    }
    source.push_str("}\n");
    assert!(source.lines().count() >= 800);
    source
}

fn long_services() -> Fixture {
    let fixture = Fixture::new();
    for copy in 0..3 {
        fixture.write(&format!("feature{copy}/service.ts"), &service(copy));
    }
    fixture.stage();
    fixture
}

#[test]
fn nine_shared_methods_survive_different_long_files_with_precise_differences() {
    let fixture = long_services();
    let value = fixture.twins(&[]);
    assert_eq!(number(&value, "schema"), 1.0);
    assert!(array(&value, "groups").is_empty(), "{}", value.pretty());
    for name in METHODS {
        let group = functions(&value)
            .iter()
            .find(|group| {
                group.get("sameName").unwrap().as_bool() == Some(true)
                    && group.get("name").unwrap().as_str() == Some(name)
            })
            .unwrap_or_else(|| panic!("missing {name}: {}", value.pretty()));
        let members = array(group, "members");
        assert_eq!(members.len(), 3, "{}", group.pretty());
        for member in members {
            assert_eq!(member.get("simpleName").unwrap().as_str(), Some(name));
            assert!(!member.get("name").unwrap().as_str().unwrap().is_empty());
            let start = number(member, "startLine") as usize;
            let end = number(member, "endLine") as usize;
            assert!(start > 820 && end > start);
            let path = member.get("path").unwrap().as_str().unwrap();
            let source = fs::read_to_string(fixture.root.join(path)).unwrap();
            assert!(source.lines().nth(start - 1).unwrap().contains(name));
            assert_eq!(source.lines().nth(end - 1).unwrap().trim(), "}");
        }
        assert_eq!(array(group, "pairs").len(), 3);
        let mut seen = std::collections::BTreeSet::new();
        for pair in array(group, "pairs") {
            let a = number(pair, "a") as usize;
            let b = number(pair, "b") as usize;
            assert!(a < members.len() && b < members.len() && a != b);
            assert!(seen.insert((a.min(b), a.max(b))), "duplicate pair");
            for metric in ["structure", "names"] {
                assert!((0.0..=100.0).contains(&number(pair, metric)));
            }
            assert!(number(pair, "structure") >= 80.0);
        }
        if name == "discardDraft" {
            let differences = array(group, "differences");
            let guard = differences
                .iter()
                .find(|difference| {
                    difference.get("kind").unwrap().as_str() == Some("calls")
                        && difference.get("call").unwrap().as_str()
                            == Some("assertManualMutationAllowed")
                })
                .unwrap_or_else(|| panic!("missing guard difference: {}", group.pretty()));
            let guarded = member_index(group, "feature0/service.ts");
            assert_eq!(array(guard, "present").len(), 1);
            assert_eq!(array(guard, "present")[0].as_f64(), Some(guarded as f64));
            let absent: std::collections::BTreeSet<_> = array(guard, "absent")
                .iter()
                .map(|index| index.as_f64().unwrap() as usize)
                .collect();
            assert_eq!(
                absent,
                [
                    member_index(group, "feature1/service.ts"),
                    member_index(group, "feature2/service.ts")
                ]
                .into_iter()
                .collect()
            );
            let order = differences
                .iter()
                .find(|difference| {
                    difference.get("kind").unwrap().as_str() == Some("parameterOrder")
                })
                .unwrap_or_else(|| panic!("missing parameter order: {}", group.pretty()));
            assert_eq!(array(order, "orders").len(), 3);
            let mut order_members = std::collections::BTreeSet::new();
            for entry in array(order, "orders") {
                let member = number(entry, "member") as usize;
                assert!(order_members.insert(member));
                let actual: Vec<_> = array(entry, "parameters")
                    .iter()
                    .map(|parameter| parameter.as_str().unwrap())
                    .collect();
                let expected = if member == member_index(group, "feature2/service.ts") {
                    vec!["actorId", "draftId"]
                } else {
                    vec!["draftId", "actorId"]
                };
                assert_eq!(actual, expected);
            }
        }
    }
    let files = fixture.twins(&["--files"]);
    assert!(array(&files, "groups").is_empty(), "{}", files.pretty());
    assert!(empty_or_absent(&files, "functionGroups"));
}

#[test]
fn default_and_path_views_are_additive_and_explicit_modes_are_isolated() {
    let fixture = long_services();
    let identical = "export function identical(values) {\nlet total = 0;\nfor (const value of values) {\nif (value.active) { total += value.amount; } else { total -= value.fee; }\n}\nreturn total / Math.max(1, values.length);\n}\n";
    fixture.write("copy-a.ts", identical);
    fixture.write("copy-b.ts", identical);
    fixture.stage();
    let all = fixture.twins(&[]);
    assert!(!array(&all, "groups").is_empty());
    assert!(!functions(&all).is_empty());
    let files = fixture.twins(&["--files"]);
    assert!(!array(&files, "groups").is_empty());
    assert!(empty_or_absent(&files, "functionGroups"));
    let only_functions = fixture.twins(&["--functions"]);
    assert!(!functions(&only_functions).is_empty());
    assert!(empty_or_absent(&only_functions, "groups"));
    let scoped = fixture.twins(&["feature1/service.ts"]);
    assert!(functions(&scoped).len() >= METHODS.len());
    for group in functions(&scoped) {
        assert!(
            array(group, "members").iter().any(|member| {
                member.get("path").unwrap().as_str() == Some("feature1/service.ts")
            }),
            "unrelated group in scoped result: {}",
            group.pretty()
        );
    }
}

fn arithmetic_function(name: &str) -> String {
    format!(
        r#"export function {name}(values, factor) {{
let total = 0;
for (const value of values) {{
    if (!value.active) {{ continue; }}
    const scaled = value.amount * factor;
    if (scaled > 10) {{
        total += scaled;
    }} else {{
        total -= value.fee;
    }}
}}
return Math.round(total / Math.max(1, values.length));
}}
"#
    )
}

#[test]
fn differently_named_logic_follows_same_name_groups_and_same_file_methods_match() {
    let fixture = Fixture::new();
    fixture.write("a.ts", &arithmetic_function("sharedCalculation"));
    fixture.write("b.ts", &arithmetic_function("sharedCalculation"));
    let method = arithmetic_function("firstCalculation").replace("export function ", "");
    let other = method
        .replace("firstCalculation", "secondCalculation")
        .replace("total", "balance")
        .replace("scaled", "weighted");
    fixture.write(
        "local.ts",
        &format!("export class LocalMath {{\n{method}\n{other}\n}}\n"),
    );
    fixture.stage();
    let value = fixture.twins(&["--functions"]);
    let groups = functions(&value);
    assert!(groups
        .iter()
        .any(|group| group.get("sameName").unwrap().as_bool() == Some(true)));
    let mut saw_different = false;
    let mut saw_local_pair = false;
    for group in groups {
        let same = group.get("sameName").unwrap().as_bool().unwrap();
        if !same {
            saw_different = true;
        }
        assert!(
            !same || !saw_different,
            "same-name groups must appear first"
        );
        let members = array(group, "members");
        for pair in array(group, "pairs") {
            let a = &members[number(pair, "a") as usize];
            let b = &members[number(pair, "b") as usize];
            if a.get("path").unwrap().as_str() == Some("local.ts")
                && b.get("path").unwrap().as_str() == Some("local.ts")
                && a.get("simpleName").unwrap().as_str() != b.get("simpleName").unwrap().as_str()
            {
                saw_local_pair = true;
            }
        }
    }
    assert!(saw_different, "{}", value.pretty());
    assert!(saw_local_pair, "{}", value.pretty());
}

#[test]
fn framework_wrappers_and_tiny_getters_do_not_create_function_twins() {
    let fixture = Fixture::new();
    let imports = "import { Controller, Injectable, Route, Request, Response } from 'framework';\n"
        .repeat(100);
    fixture.write(
        "left.ts",
        &format!(
            r#"{imports}
@Injectable()
export class LeftController {{
get value() {{ return this.current; }}
@Route("run")
async handle(request, response) {{
    const batches = [];
    for (const account of request.accounts) {{
        for (const invoice of account.invoices) {{
            if (invoice.overdue && invoice.amount > request.limit) {{
                batches.push(await this.store.archive(invoice.id));
            }}
        }}
    }}
    return response.send(batches);
}}
}}
"#
        ),
    );
    fixture.write(
        "right.ts",
        &format!(
            r#"{imports}
@Injectable()
export class RightController {{
get value() {{ return this.current; }}
@Route("run")
async handle(request, response) {{
    try {{
        const source = JSON.parse(request.body);
        const normalized = Object.keys(source).sort().join(":");
        await this.cache.set(normalized, source);
        return response.redirect(normalized);
    }} catch (error) {{
        await this.logger.report(error);
        throw new Error("invalid payload");
    }}
}}
}}
"#
        ),
    );
    fixture.stage();
    let value = fixture.twins(&[]);
    assert!(functions(&value).is_empty(), "{}", value.pretty());
    assert!(array(&value, "groups").is_empty(), "{}", value.pretty());
}

#[test]
fn brief_summary_is_bounded_and_uses_function_locations() {
    let fixture = long_services();
    let output = fixture.run(&["brief", "feature0/service.ts"]);
    let summaries: Vec<_> = output
        .lines()
        .filter(|line| line.contains("Same logic elsewhere:"))
        .collect();
    // One compact summary surfaces at most three shared method names.
    assert_eq!(summaries.len(), 1, "{output}");
    for line in summaries {
        assert!(
            line.contains("`feature1/service.ts:") || line.contains("`feature2/service.ts:"),
            "{line}"
        );
        assert!(line.contains("copies)"), "{line}");
        assert!(line.matches("also in").count() <= 3, "{line}");
    }
}

#[test]
fn oversized_and_malformed_sources_do_not_hide_valid_function_matches() {
    let fixture = Fixture::new();
    fixture.write("valid-a.ts", &arithmetic_function("calculate"));
    fixture.write("valid-b.ts", &arithmetic_function("calculate"));
    fixture.write(
        "huge.ts",
        &format!(
            "export function oversized(input) {{\n{}\nreturn input;\n}}\n",
            "input.push(input.pop());\n".repeat(50_000)
        ),
    );
    fixture.write(
        "broken.ts",
        &format!("export function broken() {{ {}", "(".repeat(300_000)),
    );
    fixture.write("comment.ts", &"/*".repeat(500_000));
    fixture.stage();
    for _ in 0..2 {
        let value = fixture.twins(&["--functions"]);
        assert!(
            functions(&value).iter().any(|group| {
                array(group, "members")
                    .iter()
                    .any(|member| member.get("path").unwrap().as_str() == Some("valid-a.ts"))
                    && array(group, "members")
                        .iter()
                        .any(|member| member.get("path").unwrap().as_str() == Some("valid-b.ts"))
            }),
            "{}",
            value.pretty()
        );
        assert_eq!(
            value
                .get("functionStats")
                .unwrap()
                .get("limited")
                .unwrap()
                .as_bool(),
            Some(true)
        );
        assert!(
            value.compact().len() < 1_000_000,
            "unbounded evidence output"
        );
        for group in functions(&value) {
            for member in array(group, "members") {
                assert_ne!(member.get("path").unwrap().as_str(), Some("broken.ts"));
                assert_ne!(member.get("path").unwrap().as_str(), Some("comment.ts"));
            }
        }
    }
}

fn scores_for_paths(value: &Json, left: &str, right: &str, function_view: bool) -> (f64, f64) {
    let groups = if function_view {
        functions(value)
    } else {
        array(value, "groups")
    };
    for group in groups {
        for pair in array(group, "pairs") {
            let (a, b) = if function_view {
                let members = array(group, "members");
                (
                    members[number(pair, "a") as usize]
                        .get("path")
                        .unwrap()
                        .as_str()
                        .unwrap(),
                    members[number(pair, "b") as usize]
                        .get("path")
                        .unwrap()
                        .as_str()
                        .unwrap(),
                )
            } else {
                (
                    pair.get("a").unwrap().as_str().unwrap(),
                    pair.get("b").unwrap().as_str().unwrap(),
                )
            };
            if (a == left && b == right) || (a == right && b == left) {
                return (number(pair, "structure"), number(pair, "names"));
            }
        }
    }
    panic!(
        "missing {left}/{right} pair, function view {function_view}: {}",
        value.pretty()
    );
}

#[test]
fn global_and_path_pair_scores_keep_private_tails_in_both_views() {
    let fixture = Fixture::new();
    let shared = "if (input.active) { output.push(input.value * factor + offset); } else { output.pop(); }\n".repeat(24);
    let left = "while (queue.length) { let item = queue.shift(); queue.push(item); }\n".repeat(12);
    let right =
        "try { record.update(field, source); record.flush(); } catch (error) { throw error; }\n"
            .repeat(12);
    fixture.write(
        "left.ts",
        &format!("export function process(input) {{\n{shared}{left}\nreturn output;\n}}\n"),
    );
    fixture.write(
        "right.ts",
        &format!("export function process(input) {{\n{shared}{right}\nreturn output;\n}}\n"),
    );
    fixture.stage();
    let global = fixture.twins(&["--min", "20"]);
    let scoped = fixture.twins(&["--min", "20", "left.ts"]);
    for function_view in [false, true] {
        let all = scores_for_paths(&global, "left.ts", "right.ts", function_view);
        let path = scores_for_paths(&scoped, "left.ts", "right.ts", function_view);
        assert!(
            all.0 >= 20.0 && all.0 < 100.0,
            "private tails must affect structure"
        );
        for (metric, a, b) in [("structure", all.0, path.0), ("names", all.1, path.1)] {
            assert!(
                (a - b).abs() < 1e-9,
                "{metric}, function view {function_view}: global {a}, path {b}"
            );
        }
    }
}

#[test]
fn capped_call_metadata_never_invents_absences_on_cold_or_warm_reads() {
    let fixture = Fixture::new();
    let calls: Vec<_> = (0..257)
        .map(|index| format!("operation{index:03}(input);\n"))
        .collect();
    fixture.write(
        "forward.ts",
        &format!(
            "export function invokeAll(input) {{\n{}return input;\n}}\n",
            calls.concat()
        ),
    );
    fixture.write(
        "reverse.ts",
        &format!(
            "export function invokeAll(input) {{\n{}return input;\n}}\n",
            calls.iter().rev().cloned().collect::<Vec<_>>().concat()
        ),
    );
    fixture.stage();
    for warm in [false, true] {
        let value = fixture.twins(&["--functions"]);
        let stats = value.get("functionStats").unwrap();
        assert_eq!(number(stats, "incompleteCallMetadata"), 2.0);
        if warm {
            assert_eq!(number(stats, "read"), 0.0);
            assert_eq!(number(stats, "fromCache"), 2.0);
        } else {
            assert!(number(stats, "read") > 0.0);
        }
        let scores = scores_for_paths(&value, "forward.ts", "reverse.ts", true);
        assert_eq!(scores.0, 100.0, "identifier normalization should be exact");
        assert!(!functions(&value).is_empty());
        for group in functions(&value) {
            assert!(
                array(group, "differences").iter().all(|difference| {
                    difference.get("kind").unwrap().as_str() != Some("calls")
                }),
                "truncated call sets must not imply absence: {}",
                group.pretty()
            );
        }
    }
}

#[test]
fn dense_long_parameter_metadata_compacts_order_variants_without_losing_members() {
    let fixture = Fixture::new();
    let parameters: Vec<_> = (0..64)
        .map(|index| format!("parameter_{index:02}_{}", "x".repeat(210)))
        .collect();
    assert!(parameters
        .iter()
        .all(|name| (200..=256).contains(&name.len())));
    let body = arithmetic_function("denseCalculation");
    let normal = body.replacen("values, factor", &parameters.join(", "), 1);
    let mut reordered = parameters.clone();
    reordered.swap(0, 1);
    let swapped = body.replacen("values, factor", &reordered.join(", "), 1);
    for index in 0..1001 {
        fixture.write(
            &format!("copies/copy-{index:04}.ts"),
            if index == 1000 { &swapped } else { &normal },
        );
    }
    fixture.stage();
    let output = fixture.run(&["twins", "--functions", "--json"]);
    assert!(
        output.len() < 2_000_000,
        "serialized parameter evidence exceeds 2 MB: {} bytes",
        output.len()
    );
    let value = json::parse(&output).unwrap();
    assert!(
        value.compact().len() < 2_000_000,
        "parameter metadata expanded per copy"
    );
    let group = functions(&value)
        .iter()
        .find(|group| {
            group.get("name").unwrap().as_str() == Some("denseCalculation")
                && group.get("sameName").unwrap().as_bool() == Some(true)
        })
        .unwrap_or_else(|| panic!("missing dense group: {}", value.pretty()));
    assert_eq!(number(group, "copies"), 1001.0);
    assert_eq!(array(group, "members").len(), 1001);
    assert_eq!(number(group, "omittedMembers"), 0.0);
    let order = array(group, "differences")
        .iter()
        .find(|difference| difference.get("kind").unwrap().as_str() == Some("parameterOrder"))
        .unwrap_or_else(|| panic!("missing order variants: {}", group.pretty()));
    let variants = array(order, "orders");
    assert!(
        variants.len() >= 2 && variants.len() <= 16,
        "order variants must be compact"
    );
    let mut covered = std::collections::BTreeSet::new();
    for variant in variants {
        let names: Vec<_> = array(variant, "parameters")
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 64);
        assert!(names.iter().all(|name| name.len() <= 256));
        let expected: Vec<_> = if names[0] == reordered[0] {
            reordered.iter().map(String::as_str).collect()
        } else {
            parameters.iter().map(String::as_str).collect()
        };
        assert_eq!(names, expected);
        assert!(!array(variant, "members").is_empty());
        for index in array(variant, "members") {
            let index = index.as_f64().unwrap() as usize;
            assert!(
                index < 1001 && covered.insert(index),
                "missing or duplicate order member"
            );
            let path = array(group, "members")[index]
                .get("path")
                .unwrap()
                .as_str()
                .unwrap();
            assert_eq!(path.ends_with("copy-1000.ts"), names[0] == reordered[0]);
        }
    }
    assert_eq!(covered.len(), 1001);
    let stats = value.get("functionStats").unwrap();
    assert_eq!(number(stats, "unavailableParameterMetadata"), 0.0);
    let omitted = number(stats, "omittedPairDetails");
    assert!(
        omitted > 0.0,
        "sampled pair evidence must explicitly disclose omissions"
    );
    assert!(array(group, "pairs").len() < 1001 * 1000 / 2);
    for owner in [&value, stats, group] {
        for flag in ["complete", "pairsComplete", "pairDetailsComplete"] {
            if let Some(flag) = owner.get(flag) {
                assert_ne!(
                    flag.as_bool(),
                    Some(true),
                    "sampled pairs cannot claim completeness"
                );
            }
        }
    }
}

#[test]
fn function_cache_tracks_dirty_guards_untracked_files_corruption_and_token_settings() {
    let fixture = Fixture::new();
    let source = arithmetic_function("calculate");
    fixture.write("a.ts", &source);
    fixture.write("b.ts", &source);
    fixture.stage();
    let cold = fixture.twins(&["--functions"]);
    assert!(number(cold.get("functionStats").unwrap(), "read") > 0.0);
    let warm = fixture.twins(&["--functions"]);
    assert_eq!(number(warm.get("functionStats").unwrap(), "read"), 0.0);
    assert_eq!(number(warm.get("functionStats").unwrap(), "fromCache"), 2.0);
    fixture.write(
        "a.ts",
        &source.replacen(
            "let total = 0;",
            "assertManualMutationAllowed(values);\nlet total = 0;",
            1,
        ),
    );
    fixture.write("untracked.ts", &source);
    for corrupt in [false, true] {
        if corrupt {
            fs::write(
                fixture.root.join(".git/chain-brief/function-twins"),
                "corrupt cache",
            )
            .unwrap();
        }
        let value = fixture.twins(&["--functions"]);
        if corrupt {
            assert!(number(value.get("functionStats").unwrap(), "read") >= 2.0);
        }
        let group = functions(&value)
            .iter()
            .find(|group| {
                group.get("name").unwrap().as_str() == Some("calculate")
                    && array(group, "members").len() == 3
            })
            .unwrap_or_else(|| panic!("dirty/untracked copies not refreshed: {}", value.pretty()));
        let guard = array(group, "differences")
            .iter()
            .find(|difference| {
                difference.get("kind").unwrap().as_str() == Some("calls")
                    && difference.get("call").unwrap().as_str()
                        == Some("assertManualMutationAllowed")
            })
            .unwrap_or_else(|| panic!("dirty guard metadata stale: {}", group.pretty()));
        assert_eq!(array(guard, "present").len(), 1);
        assert_eq!(
            array(guard, "present")[0].as_f64(),
            Some(member_index(group, "a.ts") as f64)
        );
        let absent: std::collections::BTreeSet<_> = array(guard, "absent")
            .iter()
            .map(|index| index.as_f64().unwrap() as usize)
            .collect();
        assert_eq!(
            absent,
            [
                member_index(group, "b.ts"),
                member_index(group, "untracked.ts")
            ]
            .into_iter()
            .collect()
        );
    }
    fixture.write("chain-brief.json", "{\"twinsFunctionMinTokens\":200000}");
    let changed = fixture.twins(&["--functions"]);
    assert!(number(changed.get("functionStats").unwrap(), "read") >= 2.0);
    assert!(
        functions(&changed).is_empty(),
        "minimum function tokens must invalidate cached eligibility"
    );
    assert_eq!(
        number(changed.get("functionStats").unwrap(), "functions"),
        0.0
    );
}

#[test]
fn mcp_twins_exposes_boolean_view_flags_and_enforces_them() {
    let fixture = Fixture::new();
    let source = arithmetic_function("calculate");
    fixture.write("a.ts", &source);
    fixture.write("b.ts", &source);
    fixture.stage();
    let mut child = Command::new(env!("CARGO_BIN_EXE_chain-brief"))
        .current_dir(&fixture.root)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"twins\",\"arguments\":{\"paths\":[\"a.ts\"],\"functions\":true}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"twins\",\"arguments\":{\"paths\":[\"a.ts\"],\"files\":true}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"twins\",\"arguments\":{\"paths\":[\"a.ts\"],\"files\":true,\"functions\":true}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"twins\",\"arguments\":{\"paths\":[\"a.ts\"],\"functions\":\"true\"}}}\n",
    ).as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let replies: Vec<_> = text
        .lines()
        .map(|line| json::parse(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 5, "{text}");
    for (index, reply) in replies.iter().enumerate() {
        assert_eq!(number(reply, "id"), (index + 1) as f64);
    }
    let tool = array(replies[0].get("result").unwrap(), "tools")
        .iter()
        .find(|tool| tool.get("name").unwrap().as_str() == Some("twins"))
        .expect("twins tool must be advertised");
    let properties = tool.get("inputSchema").unwrap().get("properties").unwrap();
    for flag in ["files", "functions"] {
        assert_eq!(
            properties.get(flag).unwrap().get("type").unwrap().as_str(),
            Some("boolean")
        );
    }
    for (index, function_view) in [(1, true), (2, false)] {
        let result = replies[index].get("result").unwrap();
        assert_eq!(result.get("isError").unwrap().as_bool(), Some(false));
        let content = array(result, "content");
        let body = content[0].get("text").unwrap().as_str().unwrap();
        assert_eq!(
            body.contains("## Function twins\n"),
            function_view,
            "{body}"
        );
        assert_eq!(body.contains("## Twins\n"), !function_view, "{body}");
        if function_view {
            assert!(body.contains("SAME NAME"), "{body}");
        }
    }
    for reply in &replies[3..] {
        assert_eq!(
            reply
                .get("result")
                .unwrap()
                .get("isError")
                .unwrap()
                .as_bool(),
            Some(true),
            "{}",
            reply.pretty()
        );
    }
}

#[test]
fn omitted_exact_pairs_subtract_unique_same_name_and_mixed_group_evidence() {
    let fixture = Fixture::new();
    for index in 0..18 {
        let name = if index < 9 { "alpha" } else { "beta" };
        fixture.write(&format!("copy-{index:02}.ts"), &arithmetic_function(name));
    }
    fixture.stage();
    let value = fixture.twins(&["--functions"]);
    let mut unique = std::collections::BTreeSet::new();
    let mut same_name_groups = 0;
    let mut mixed_groups = 0;
    for group in functions(&value) {
        if group.get("sameName").unwrap().as_bool() == Some(true) {
            same_name_groups += 1;
        } else {
            mixed_groups += 1;
        }
        let members = array(group, "members");
        for pair in array(group, "pairs") {
            let physical = |key| {
                let member = &members[number(pair, key) as usize];
                (
                    member.get("path").unwrap().as_str().unwrap().to_owned(),
                    number(member, "startLine") as usize,
                )
            };
            let mut endpoints = [physical("a"), physical("b")];
            endpoints.sort();
            assert_ne!(endpoints[0], endpoints[1]);
            unique.insert(endpoints);
        }
    }
    assert_eq!(same_name_groups, 2);
    assert_eq!(mixed_groups, 1);
    assert_eq!(
        unique.len(),
        25,
        "subgroup and mixed stars must preserve all unique evidence"
    );
    let total_pairs = 18 * 17 / 2;
    assert_eq!(total_pairs, 153);
    let omitted = number(value.get("functionStats").unwrap(), "omittedPairDetails");
    assert_eq!(omitted, (total_pairs - unique.len()) as f64);
    assert_eq!(omitted, 128.0);
}

#[test]
fn identical_js_and_ts_blobs_keep_dialect_specific_call_metadata_in_cache() {
    let fixture = Fixture::new();
    let source = arithmetic_function("compareValues")
        .replace("values, factor", "values, factor, a, b, c")
        .replace(
            "return Math.round(total / Math.max(1, values.length));",
            "return a < b > (c);",
        );
    fixture.write("a.js", &source);
    fixture.write("b.ts", &source);
    fixture.stage();
    for warm in [false, true] {
        let value = fixture.twins(&["--functions"]);
        if warm {
            let stats = value.get("functionStats").unwrap();
            assert_eq!(number(stats, "fromCache"), 2.0);
            assert_eq!(number(stats, "read"), 0.0);
        }
        let group = functions(&value)
            .iter()
            .find(|group| {
                group.get("name").unwrap().as_str() == Some("compareValues")
                    && array(group, "members").len() == 2
            })
            .unwrap_or_else(|| panic!("missing cross-dialect twins: {}", value.pretty()));
        let difference = array(group, "differences")
            .iter()
            .find(|difference| {
                difference.get("kind").unwrap().as_str() == Some("calls")
                    && difference.get("call").unwrap().as_str() == Some("a")
            })
            .unwrap_or_else(|| {
                panic!("shared blob lost dialect call metadata: {}", group.pretty())
            });
        assert_eq!(array(difference, "present").len(), 1);
        assert_eq!(
            array(difference, "present")[0].as_f64(),
            Some(member_index(group, "b.ts") as f64)
        );
        assert_eq!(array(difference, "absent").len(), 1);
        assert_eq!(
            array(difference, "absent")[0].as_f64(),
            Some(member_index(group, "a.js") as f64)
        );
    }
}

#[test]
fn structural_matches_show_when_names_fall_below_the_requested_minimum() {
    let fixture = Fixture::new();
    let source = r#"export function finishReason(reason) {
    switch (reason) {
        case "stop": return status("ended");
        case "length": return "limit";
        case "call": return status("tool");
        case "refusal": return "refused";
        case "pause": return status("paused");
        case "retry": return "again";
        default: return "unknown";
    }
}"#;
    fixture.write("finish.ts", source);
    fixture.write(
        "error.ts",
        &source
            .replace("finishReason", "errorMessage")
            .replace("reason", "error")
            .replace("status", "message")
            .replace("stop", "invalid")
            .replace("ended", "bad request"),
    );
    fixture.write("a.ts", &arithmetic_function("sameCalculation"));
    fixture.write("b.ts", &arithmetic_function("sameCalculation"));
    fixture.stage();
    let text = fixture.run(&["twins", "--functions", "--min", "100"]);
    let (same, different) = text.split_once("(different names)").unwrap();
    assert!(same.contains("structure 100.0%, names 100.0%"), "{text}");
    assert!(!same.contains("only structure meets"), "{text}");
    assert!(different.contains("structure 100.0%"), "{text}");
    assert!(different.contains("only structure meets 100%"), "{text}");
    assert!(!text.contains("2 copies"), "{text}");
    let relaxed = fixture.run(&["twins", "--functions", "--min", "1"]);
    assert!(relaxed.contains("(different names)"), "{relaxed}");
    assert!(!relaxed.contains("only structure meets"), "{relaxed}");
}

#[test]
fn unread_path_examples_are_bounded_escaped_and_stable_across_cache_hits() {
    let fixture = Fixture::new();
    for index in (0..12).rev() {
        fixture.write(&format!("bad{index:02}.ts"), "function broken() { /*");
    }
    fixture.write("selected.ts", &arithmetic_function("valid"));
    fixture.stage();
    let cold = fixture.twins(&["--functions", "selected.ts"]);
    let warm = fixture.twins(&["--functions", "selected.ts"]);
    for result in [&cold, &warm] {
        let stats = result.get("functionStats").unwrap();
        assert_eq!(number(stats, "structureMinimum"), 80.0);
        assert_eq!(number(stats, "unreadFiles"), 12.0);
        let paths = array(stats, "unreadPaths");
        assert_eq!(paths.len(), 10);
        assert_eq!(paths[0].as_str(), Some("bad00.ts"));
        assert_eq!(paths[9].as_str(), Some("bad09.ts"));
        assert_eq!(number(stats, "omittedUnreadPaths"), 2.0);
    }
    assert_eq!(number(warm.get("functionStats").unwrap(), "read"), 0.0);
    let text = fixture.run(&["twins", "--functions", "selected.ts"]);
    assert!(text.contains("Additional unread paths omitted: 2."), "{text}");
    assert!(!text.contains("bad10.ts"), "{text}");
    #[cfg(unix)]
    {
        fixture.write("a\nline.ts", "function broken() { /*");
        let text = fixture.run(&["twins", "--functions"]);
        assert!(text.contains(r#""a\nline.ts""#), "{text}");
        assert!(!text.contains("a\nline.ts"));
    }
}
