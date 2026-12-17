//! Synthetic contracts for sibling-proven, same-name function divergence.
use chain_brief::json::{self, Json};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp/claude-1000/cb-lanes/twins-scratch").join(format!(
            "drift-test-{}-{}",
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
        assert!(output.status.success(), "{:?}", output);
    }

    fn write(&self, path: &str, source: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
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

fn number(value: &Json, key: &str) -> f64 {
    value.get(key).unwrap().as_f64().unwrap()
}

fn text<'a>(value: &'a Json, key: &str) -> &'a str {
    value.get(key).unwrap().as_str().unwrap()
}

fn function(name: &str, body: &str) -> String {
    format!("async {name}(rows, limit) {{\n{body}\n}}\n")
}

const ANCHORS: [(&str, &str); 3] = [
    (
        "collectActive",
        r#"const result = [];
for (const row of rows) {
    if (!row.active) { continue; }
    if (row.amount > limit) { result.push(row.amount); }
    else { result.push(-row.fee); }
}
return result.sort((left, right) => left - right);"#,
    ),
    (
        "buildIndex",
        r#"const index = new Map();
try {
    for (let cursor = 0; cursor < rows.length; cursor += 1) {
        const row = rows[cursor];
        index.set(row.id, { value: row.amount, position: cursor });
    }
    return Array.from(index.entries()).slice(0, limit);
} catch (error) { throw new Error(String(error)); }"#,
    ),
    (
        "summarize",
        r#"switch (rows.kind) {
case "create":
    return { count: rows.length, amount: rows.reduce((sum, row) => sum + row.amount, 0) };
case "remove":
    return { deleted: true, limit: Math.max(0, limit), rows: rows.slice(0, limit) };
default:
    throw new Error("unknown kind");
}"#,
    ),
];

fn discard(copy: usize, guarded: bool) -> String {
    let mut body = String::new();
    if guarded {
        body.push_str("this.assertManualMutationAllowed(rows);\n");
    }
    match copy {
        0 => body.push_str(
            r#"const selected = await this.store.load(rows);
const result = [];
for (const row of selected.rows) {
    if (row.active) { result.push(await this.store.archive(row.id)); }
}
await this.store.remove(rows);
return { count: result.length, items: result };"#,
        ),
        1 => body.push_str(
            r#"try {
    const parsed = JSON.parse(rows);
    switch (parsed.state) {
    case "ready": return await this.queue.publish(parsed, limit);
    case "retry": throw new Error(String(parsed.reason));
    default: return { skipped: true, reason: parsed.state };
    }
} catch (error) {
    await this.logger.report(error);
    return { failed: true, message: String(error) };
}"#,
        ),
        _ => body.push_str(
            r#"let value = rows;
value = value * limit + value / limit - value % limit;
value = value << limit ^ value >> limit | value & limit;
value = value + limit * value - limit / value;
value = value >>> limit ^ value << limit;
return value;"#,
        ),
    }
    function("discardDraft", &body)
}

fn service(copy: usize, anchors: usize, guarded: bool) -> String {
    let mut source = format!("export class Service{copy} {{\n");
    for (name, body) in ANCHORS.iter().take(anchors) {
        source.push_str(&function(name, body));
    }
    source.push_str(&discard(copy, guarded));
    source.push_str("}\n");
    source
}

fn siblings(anchors: usize) -> Fixture {
    let fixture = Fixture::new();
    for copy in 0..3 {
        fixture.write(
            &format!("feature{copy}/service.ts"),
            &service(copy, anchors, copy == 0),
        );
    }
    fixture.git(&["add", "-A"]);
    fixture
}

fn drift(value: &Json) -> &Json {
    array(value, "driftedFunctionGroups")
        .iter()
        .find(|group| text(group, "name") == "discardDraft")
        .unwrap_or_else(|| panic!("missing drifted discardDraft: {}", value.pretty()))
}

fn assert_normal_threshold(value: &Json, minimum: f64) {
    for group in array(value, "functionGroups") {
        for pair in array(group, "pairs") {
            assert!(number(pair, "structure") >= minimum, "{}", group.pretty());
        }
    }
}

#[test]
fn divergent_third_copy_is_retained_with_independent_sibling_evidence() {
    let fixture = siblings(2);
    for args in [&[][..], &["feature2/service.ts"][..]] {
        let value = fixture.twins(args);
        assert_normal_threshold(&value, 80.0);
        let group = drift(&value);
        assert_eq!(text(group, "classification"), "siblingSameNameDiverged");
        assert_eq!(group.get("sameName").unwrap().as_bool(), Some(true));
        assert_eq!(number(group, "copies"), 3.0);
        assert_eq!(number(group, "omittedMembers"), 0.0);
        assert!(number(group, "siblingStrength") >= 2.0);
        let members = array(group, "members");
        let paths: BTreeSet<_> = members.iter().map(|member| text(member, "path")).collect();
        assert_eq!(
            paths,
            [
                "feature0/service.ts",
                "feature1/service.ts",
                "feature2/service.ts"
            ]
            .into_iter()
            .collect()
        );
        for member in members {
            assert_eq!(text(member, "simpleName"), "discardDraft");
            assert!(number(member, "endLine") > number(member, "startLine"));
        }
        let mut evidenced_pairs = BTreeSet::new();
        for evidence in array(group, "evidence") {
            let left = text(evidence, "leftPath");
            let right = text(evidence, "rightPath");
            assert_ne!(left, right);
            assert!(paths.contains(left) && paths.contains(right));
            evidenced_pairs.insert((left.min(right), left.max(right)));
            let mut names = BTreeSet::new();
            for shared in array(evidence, "sharedNormalFunctions") {
                let a = shared.get("left").unwrap();
                let b = shared.get("right").unwrap();
                assert_eq!(text(a, "path"), left);
                assert_eq!(text(b, "path"), right);
                assert_ne!(text(a, "simpleName"), "discardDraft", "circular evidence");
                assert_ne!(text(b, "simpleName"), "discardDraft", "circular evidence");
                assert!(number(shared, "structure") >= 80.0);
                names.insert(text(a, "simpleName"));
            }
            assert!(names.len() >= 2, "{}", evidence.pretty());
        }
        if args.is_empty() {
            assert_eq!(evidenced_pairs.len(), 3);
        } else {
            assert!(evidenced_pairs.len() >= 2);
        }
        assert!(array(group, "pairs")
            .iter()
            .all(|pair| number(pair, "structure") < 80.0));
        assert!(array(group, "differences").len() <= 5);
        assert!(!array(value.get("functionStats").unwrap(), "limits")
            .iter()
            .any(|limit| text(limit, "bound").contains("drift")));
    }
}

#[test]
fn first_sibling_path_keeps_all_three_directly_proven_diverged_copies_cold_and_warm() {
    let fixture = siblings(2);
    for _ in 0..2 {
        let value = fixture.twins(&["feature0/service.ts"]);
        let group = drift(&value);
        assert_eq!(number(group, "copies"), 3.0, "{}", group.pretty());
        let paths: BTreeSet<_> = array(group, "members")
            .iter()
            .map(|member| text(member, "path"))
            .collect();
        assert_eq!(
            paths,
            ["feature0/service.ts", "feature1/service.ts", "feature2/service.ts"]
                .into_iter()
                .collect()
        );
        let direct_peers: BTreeSet<_> = array(group, "evidence")
            .iter()
            .filter_map(|evidence| {
                let left = text(evidence, "leftPath");
                let right = text(evidence, "rightPath");
                assert!(array(evidence, "sharedNormalFunctions").len() >= 2);
                if left == "feature0/service.ts" { Some(right) }
                else if right == "feature0/service.ts" { Some(left) }
                else { None }
            })
            .collect();
        assert_eq!(
            direct_peers,
            ["feature1/service.ts", "feature2/service.ts"].into_iter().collect()
        );
    }
}

#[test]
fn normal_target_peer_is_kept_in_selected_drift_family_cold_and_warm() {
    let fixture = siblings(2);
    // A and B have the same target body; C differs. Each pair has two OTHER
    // direct normal matches, so selecting A must not hide B from this family.
    fixture.write("feature1/service.ts", &service(0, 2, true));
    fixture.git(&["add", "-A"]);
    for _ in 0..2 {
        let value = fixture.twins(&["feature0/service.ts"]);
        let group = drift(&value);
        assert_eq!(number(group, "copies"), 3.0, "{}", group.pretty());
        let paths: BTreeSet<_> = array(group, "members")
            .iter()
            .map(|member| text(member, "path"))
            .collect();
        assert_eq!(
            paths,
            ["feature0/service.ts", "feature1/service.ts", "feature2/service.ts"]
                .into_iter()
                .collect()
        );
        assert!(array(group, "evidence").iter().any(|evidence| {
            let pair = [text(evidence, "leftPath"), text(evidence, "rightPath")];
            pair.contains(&"feature1/service.ts") && pair.contains(&"feature2/service.ts")
                && array(evidence, "sharedNormalFunctions").len() >= 2
        }), "B must have direct evidence against C, not inferred transitive membership");
    }
}

#[test]
fn names_alone_one_anchor_and_target_self_evidence_do_not_prove_siblings() {
    for anchor_count in [0, 1] {
        let fixture = siblings(anchor_count);
        let value = fixture.twins(&["--functions"]);
        assert!(
            array(&value, "driftedFunctionGroups").is_empty(),
            "{}",
            value.pretty()
        );
    }
    // A normal discard pair may not count as the second anchor for its own
    // drifted family, even when the third copy has diverged completely.
    let fixture = siblings(1);
    fixture.write("feature1/service.ts", &service(0, 1, true));
    let value = fixture.twins(&["--functions"]);
    assert!(
        array(&value, "driftedFunctionGroups").is_empty(),
        "{}",
        value.pretty()
    );
}

#[test]
fn configured_three_anchors_requires_three_distinct_other_functions() {
    let fixture = siblings(2);
    fixture.write("chain-brief.json", r#"{"twinsDriftMinShared":3}"#);
    let value = fixture.twins(&["--functions"]);
    assert!(array(&value, "driftedFunctionGroups").is_empty());
    for copy in 0..3 {
        fixture.write(
            &format!("feature{copy}/service.ts"),
            &service(copy, 3, copy == 0),
        );
    }
    let value = fixture.twins(&["--functions"]);
    assert!(number(drift(&value), "siblingStrength") >= 3.0);
}

#[test]
fn lower_cli_minimum_does_not_lower_configured_sibling_proof() {
    let fixture = Fixture::new();
    fixture.write(
        "chain-brief.json",
        r#"{"twinsK":9,"twinsWindow":5,"twinsMin":80}"#,
    );
    let suffix = r#"
value = value * limit + value / limit - value % limit;
value = value << limit ^ value >> limit | value & limit;
value = value + limit * value - limit / value;
value = value >>> limit ^ value << limit;"#;
    for copy in 0..2 {
        let mut source = format!("export class Service{copy} {{\n");
        for (name, body) in ANCHORS.iter().take(2) {
            let body = if copy == 0 {
                body.to_string()
            } else {
                format!("{body}\n{suffix}")
            };
            source.push_str(&function(name, &body));
        }
        source.push_str(&discard(copy, copy == 0));
        source.push_str("}\n");
        fixture.write(&format!("feature{copy}/service.ts"), &source);
    }
    fixture.git(&["add", "-A"]);
    let value = fixture.twins(&["--functions", "--min", "40"]);
    assert_normal_threshold(&value, 40.0);
    for name in ["collectActive", "buildIndex"] {
        let group = array(&value, "functionGroups")
            .iter()
            .find(|group| text(group, "name") == name)
            .unwrap_or_else(|| panic!("missing weak anchor {name}: {}", value.pretty()));
        assert!(
            array(group, "pairs")
                .iter()
                .all(|pair| number(pair, "structure") < 80.0),
            "fixture must not contain configured-strength anchors: {}",
            group.pretty()
        );
    }
    assert!(
        array(&value, "driftedFunctionGroups").is_empty(),
        "CLI 40 must not turn weak normal pairs into sibling proof: {}",
        value.pretty()
    );
}

#[test]
fn guard_presence_and_absence_rank_before_family_calls_with_five_difference_cap() {
    for missing_in_one in [false, true] {
        let fixture = Fixture::new();
        for copy in 0..3 {
            let guarded = if missing_in_one { copy != 0 } else { copy == 2 };
            let mut source = service(copy, 2, guarded);
            if copy == 0 {
                source = source.replacen(
                    "async discardDraft(rows, limit) {\n",
                    concat!(
                        "async discardDraft(rows, limit) {\n",
                        "this.aFamilyLoad(rows); this.bFamilyFetch(rows);\n",
                        "this.cFamilyPublish(rows); this.dFamilyStore(rows);\n",
                        "this.eFamilyFlush(rows); this.fFamilyNotify(rows);\n"
                    ),
                    1,
                );
            }
            fixture.write(&format!("feature{copy}/service.ts"), &source);
        }
        fixture.git(&["add", "-A"]);
        let value = fixture.twins(&["--functions"]);
        let group = drift(&value);
        let differences = array(group, "differences");
        assert!(differences.len() <= 5, "{}", group.pretty());
        let guard_index = differences
            .iter()
            .position(|difference| {
                difference.get("call").and_then(Json::as_str) == Some("assertManualMutationAllowed")
            })
            .unwrap_or_else(|| panic!("guard omitted: {}", group.pretty()));
        let guard = &differences[guard_index];
        assert_eq!(text(guard, "kind"), "calls");
        assert_eq!(
            array(guard, "present").len(),
            if missing_in_one { 2 } else { 1 }
        );
        assert_eq!(
            array(guard, "absent").len(),
            if missing_in_one { 1 } else { 2 }
        );
        for (index, difference) in differences.iter().enumerate() {
            if difference
                .get("call")
                .and_then(Json::as_str)
                .is_some_and(|call| call.contains("Family"))
            {
                assert!(guard_index < index, "{}", group.pretty());
            }
        }
        let members = array(group, "members");
        for side in ["present", "absent"] {
            let actual: BTreeSet<_> = array(guard, side)
                .iter()
                .map(|index| text(&members[index.as_f64().unwrap() as usize], "path"))
                .collect();
            let expected: BTreeSet<_> = (0..3)
                .filter(|&copy| {
                    let guarded = if missing_in_one { copy != 0 } else { copy == 2 };
                    guarded == (side == "present")
                })
                .map(|copy| format!("feature{copy}/service.ts"))
                .collect();
            assert_eq!(
                actual,
                expected.iter().map(String::as_str).collect(),
                "{}",
                group.pretty()
            );
        }
    }
}

#[test]
fn file_mode_does_not_read_or_rewrite_function_cache() {
    let fixture = siblings(2);
    let cache = fixture.root.join(".git/chain-brief/function-twins");
    let cold_files = fixture.twins(&["--files"]);
    assert!(!cache.exists(), "file mode created a function cache");
    assert!(
        cold_files
            .get("functionStats")
            .is_none_or(|value| matches!(value, Json::Null)),
        "{}",
        cold_files.pretty()
    );
    fixture.twins(&["--functions"]);
    let before = fs::read(&cache).unwrap();
    let files = fixture.twins(&["--files"]);
    for key in ["functionGroups", "driftedFunctionGroups"] {
        assert!(
            files
                .get(key)
                .is_none_or(|value| value.as_arr().is_some_and(|items| items.is_empty())),
            "{}",
            files.pretty()
        );
    }
    assert_eq!(before, fs::read(cache).unwrap());
}

#[test]
fn previous_cache_format_is_ignored_and_rewritten() {
    let fixture = siblings(2);
    fixture.twins(&["--functions"]);
    let cache = fixture.root.join(".git/chain-brief/function-twins");
    fs::write(
        &cache,
        b"chain-brief function twins 4\nsynthetic old payload",
    )
    .unwrap();
    let value = fixture.twins(&["--functions"]);
    assert!(number(value.get("functionStats").unwrap(), "read") >= 3.0);
    assert_eq!(array(drift(&value), "members").len(), 3);
    let rewritten = fs::read(cache).unwrap();
    assert!(!rewritten.starts_with(b"chain-brief function twins 4\n"));
    let warm = fixture.twins(&["--functions"]);
    assert_eq!(number(warm.get("functionStats").unwrap(), "read"), 0.0);
}

#[test]
fn path_text_orders_normal_same_name_then_drift_then_different_names() {
    let fixture = siblings(2);
    let mut source = service(0, 2, true);
    source.push_str(&format!(
        "\nexport function renamedComputation(rows, limit) {{\n{}\n}}\n",
        ANCHORS[1].1
    ));
    fixture.write("feature0/service.ts", &source);
    let output = fixture.run(&["twins", "feature0/service.ts", "--functions"]);
    let normal = output.find("### \"collectActive\"").unwrap();
    let drifted = output.find("### \"discardDraft\"").unwrap();
    let different = output.find("(different names)").unwrap();
    assert!(normal < drifted && drifted < different, "{output}");
    let brief = fixture.run(&["brief", "feature0/service.ts"]);
    assert!(brief.contains("discardDraft"), "{brief}");
}

#[test]
fn brief_keeps_diverged_function_ahead_of_more_than_three_normal_helpers() {
    let fixture = Fixture::new();
    let extras = format!(
        "{}{}",
        function(ANCHORS[2].0, ANCHORS[2].1),
        function(
            "validateBatch",
            r#"const errors = [];
if (!rows.title) { errors.push("title"); }
if (rows.amount < limit) { errors.push("amount"); }
if (!Array.isArray(rows.entries)) { errors.push("entries"); }
return { valid: errors.length === 0, errors: errors, checked: rows.entries.length };"#
        )
    );
    for copy in 0..3 {
        let source = service(copy, 2, copy == 0).replacen(
            "async discardDraft(rows, limit) {\n",
            &format!("{extras}async discardDraft(rows, limit) {{\n"),
            1,
        );
        fixture.write(&format!("feature{copy}/service.ts"), &source);
    }
    fixture.git(&["add", "-A"]);
    let twins = fixture.twins(&["--functions", "feature0/service.ts"]);
    let normal_same_name = array(&twins, "functionGroups")
        .iter()
        .filter(|group| group.get("sameName").and_then(Json::as_bool) == Some(true))
        .count();
    assert!(normal_same_name > 3, "{}", twins.pretty());
    let brief = fixture.run(&["brief", "feature0/service.ts"]);
    assert!(brief.contains("`discardDraft`"), "{brief}");
    assert!(
        brief.contains("(3 copies) [same name, diverged;")
            && brief.contains("other shared sibling functions]"),
        "{brief}"
    );
    let value = json::parse(&fixture.run(&["brief", "--json", "feature0/service.ts"])).unwrap();
    let subject = &array(&value, "subjects")[0];
    let names = array(subject, "sameLogicElsewhere");
    assert!(names.len() <= 3, "{}", subject.pretty());
    let entry = names
        .iter()
        .find(|entry| text(entry, "function") == "discardDraft")
        .unwrap_or_else(|| panic!("drifted name crowded out: {}", subject.pretty()));
    assert_eq!(entry.get("drifted").and_then(Json::as_bool), Some(true));
    assert!(number(entry, "siblingStrength") >= 2.0);
    assert_eq!(number(entry, "copies"), 3.0);
}

#[test]
fn accepted_jsx_extent_diagnostics_are_not_counted_as_reader_unread() {
    let fixture = Fixture::new();
    for (index, label) in ["don't delete this", "the \" open quote remains"]
        .iter()
        .enumerate()
    {
        fixture.write(
            &format!("jsx{index}.tsx"),
            &format!(
                "export function render{index}(rows, limit) {{\n\
                 let total = 0;\n\
                 for (const row of rows) {{\n\
                 if (row.active) {{ total += row.amount * limit; }}\n\
                 else {{ total -= row.fee; }}\n\
                 }}\nreturn <section>{label} {{total}}</section>;\n}}\n"
            ),
        );
    }
    fixture.write("unread.ts", "export function broken(value) { /*");
    fixture.git(&["add", "-A"]);
    let cold = fixture.twins(&["--functions"]);
    let stats = cold.get("functionStats").unwrap();
    assert_eq!(number(stats, "unreadFiles"), 1.0, "{}", stats.pretty());
    assert_eq!(number(stats, "functions"), 2.0, "{}", stats.pretty());
    assert!(
        !array(stats, "extentReasons").is_empty(),
        "{}",
        stats.pretty()
    );
    assert_eq!(
        number(
            array(stats, "unreadReasons")
                .iter()
                .find(|reason| text(reason, "reason") == "language measure returned unread")
                .unwrap(),
            "count"
        ),
        1.0
    );
    let warm = fixture.twins(&["--functions"]);
    let warm_stats = warm.get("functionStats").unwrap();
    for key in [
        "unreadFiles",
        "unreadReasons",
        "extentReasons",
        "incompleteCallReasons",
    ] {
        assert_eq!(
            stats.get(key).unwrap().compact(),
            warm_stats.get(key).unwrap().compact(),
            "cold/warm diagnostic drift for {key}"
        );
    }
}

#[test]
fn ordinary_template_interpolation_preserves_complete_call_metadata() {
    let fixture = Fixture::new();
    let body = r#"let total = 0;
for (const row of rows) {
    if (row.active) { total += row.amount * limit; }
    else { total -= row.fee; }
}
return `${formatName(limit)}:${total}`;"#;
    for copy in 0..2 {
        fixture.write(
            &format!("copy{copy}.ts"),
            &format!("export function formatEligible(rows, limit) {{\n{body}\n}}\n"),
        );
    }
    fixture.git(&["add", "-A"]);
    let value = fixture.twins(&["--functions"]);
    assert!(
        !array(&value, "functionGroups").is_empty(),
        "{}",
        value.pretty()
    );
    let stats = value.get("functionStats").unwrap();
    assert_eq!(
        number(stats, "incompleteCallMetadata"),
        0.0,
        "{}",
        stats.pretty()
    );
    assert!(
        array(stats, "incompleteCallReasons").is_empty(),
        "{}",
        stats.pretty()
    );
}
