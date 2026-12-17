//! Pin receiver evidence with synthetic TypeScript repositories.
use chain_brief::json::{self, Json};
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

fn brief(files: &[(&str, &str)]) -> Json {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "cb-receiver-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("store.ts"), "export class Store { save() {} }").unwrap();
    for &(file, body) in files {
        fs::write(root.join(file), body).unwrap();
    }
    for args in [vec!["init", "-q"], vec!["add", "."], vec!["commit", "-qm", "synthetic"]] {
        assert!(Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false"
            ])
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let output = Command::new(env!("CARGO_BIN_EXE_chain-brief"))
        .current_dir(&root)
        .args(["brief", "store.ts", "--symbol", "Store.save", "--json"])
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    json::parse(&String::from_utf8(output.stdout).unwrap()).unwrap()
}

#[test]
fn reassignment_invalidates_only_the_written_typed_receiver() {
    let report = brief(&[(
        "use.ts",
        r#"import { Store } from './store';
class Other { save() {} }
export function replaced(store: Store) {
  store = new Other();
  return store.save();
}
export function outer(store: Store) {
  function shadowed(store: Store) { return store.save(); }
  store = new Other();
  return shadowed(new Store());
}
export function original(store: Store) { return store.save(); }"#,
    )]);

    let calls = report.get("calls").unwrap().as_arr().unwrap();
    let callers: Vec<_> = calls
        .iter()
        .map(|call| call.get("callerHint").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(callers, ["shadowed", "original"], "{}", report.pretty());
    assert_eq!(report.get("sourceCalls"), Some(&Json::num(2)));

    let nodes = report.get("nodes").unwrap().as_arr().unwrap();
    let names: Vec<_> = nodes
        .iter()
        .map(|node| node.get("name").unwrap().as_str().unwrap())
        .collect();
    assert!(names.contains(&"shadowed"), "{}", report.pretty());
    assert!(names.contains(&"original"), "{}", report.pretty());
    assert!(!names.contains(&"replaced"), "{}", report.pretty());
}

#[test]
fn symbol_resolves_typed_local_factory() {
    let report = brief(&[(
        "use.spec.ts",
        r#"import { Store as Inventory } from './store';
function make(): Inventory {
  function nested() { return {}; }
  const item = new Inventory();
  return item;
}
const subject = make();
subject.save();
subject?.save?.();
function direct(): Inventory { return new Inventory() }
const another = direct(); another.save();
function cast(): Inventory { return {} as Inventory; }
const fake = cast(); fake.save();
function shadow(make: any) { const other = make(); other.save(); }
function conditional(): Inventory { if (cond) return mock; return new Inventory(); }
const mixed = conditional(); mixed.save();
function replaced(): Inventory { const value = new Inventory(); value = mock; return value; }
const questionable = replaced(); questionable.save();
function wrong(): Inventory { return new Other(); }
const bad = wrong(); bad.save();"#,
    )]);
    assert_eq!(report.get("testCalls"), Some(&Json::num(3)));
    assert_eq!(report.get("unresolved"), Some(&Json::num(5)));
    let calls = report.get("calls").unwrap().as_arr().unwrap();
    for (site, line) in calls.iter().zip([8, 9, 11]) {
        assert_eq!(site.get("line"), Some(&Json::num(line)));
        assert!(site.get("evidence").unwrap().as_str().unwrap().contains("factory"));
    }
}

#[test]
fn traces_imported_fixtures_with_ordered_spreads_and_overrides() {
    let report = brief(&[
        ("base.ts", "import {Store} from './store'; export async function start() { const local = new Store(); return { repo: local }; }"),
        ("helper.ts", "import { start as init } from './base'; export async function setup() { const first = await init(); return { repo: mock, ...first }; }"),
        ("wrapper.ts", "import { setup } from './helper'; export async function again() { const context = await setup(); return { ...context, other: false }; }"),
        ("one.spec.ts", r#"import { again as create } from './wrapper';
let f: Awaited<ReturnType<typeof create>>;
beforeAll(async () => { f = await create(); });
it("works", () => { f.repo.save(); f.repo.save(); });"#),
        ("two.spec.ts", "import { setup } from './helper'; it('ok', async () => { const {repo: value} = await setup(); value.save(); });"),
        ("override.ts", "import {setup} from './helper'; export async function hide() { const f = await setup(); return {...f, repo: mock}; }"),
        ("other.spec.ts", "import { hide } from './override'; async function test(){ const item = await hide(); item.repo.save(); }"),
    ]);
    assert_eq!(report.get("testCalls"), Some(&Json::num(3)));
    assert_eq!(report.get("testFiles"), Some(&Json::num(2)));
    assert_eq!(report.get("unresolved"), Some(&Json::num(1)));
}

#[test]
fn local_object_properties_respect_scope_and_mutation() {
    let report = brief(&[(
        "use.ts",
        r#"import {Store} from './store';
function context() { const item = new Store(); return { item }; }
const env = context(); env.item.save();
const { item } = context(); item.save();
function hide(env) { env.item.save() }
const changed = context(); changed.item = mock; changed.item.save();
const lost = context(); lost = mock; lost.item.save();"#,
    )]);
    assert_eq!(report.get("sourceCalls"), Some(&Json::num(2)));
    assert_eq!(report.get("unresolved"), Some(&Json::num(3)));
}

#[test]
fn ambiguous_owners_and_shadowing_cannot_supply_construction_evidence() {
    let report = brief(&[(
        "use.ts",
        r#"import { Store } from './store';
function wrap(Store: any) {
    const x = new Store();
    x.save(); new Store().save();
    function make(): Store { return new Store() }
    const other = make(); other.save();
}
function overloaded(n: number): Store;
function overloaded(n: any): Store { return new Store() }
const z = overloaded(1); z.save();
const mixed = new Store() || mock; mixed.save();
function make(): Store { return new Store() }
function shadow(make: any) { const x = make(); x.save(); }
const explicit = new Store(); explicit.save();"#,
    )]);
    assert_eq!(report.get("sourceCalls"), Some(&Json::num(1)));
    assert_eq!(report.get("unresolved"), Some(&Json::num(6)));
}

#[test]
fn barrel_and_dynamic_calls_are_not_name_matches() {
    let report = brief(&[
        ("barrel.ts", "export { Store as Inventory } from './store';"),
        ("wildcard.ts", "export * from './store'; export * from './copy';"),
        ("copy.ts", "export class Store { save() {} }"),
        (
            "use.ts",
            "import { Inventory as Box } from './barrel'; const item = new Box(); item.save(); item['save']();",
        ),
        (
            "other.ts",
            "import { Store } from './wildcard'; const fake = new Store(); fake.save();",
        ),
    ]);
    assert_eq!(report.get("sourceCalls"), Some(&Json::num(1)));
    assert_eq!(report.get("unresolved"), Some(&Json::num(2)));
}

#[test]
fn cyclic_spreads_stop_without_inventing_calls() {
    let report = brief(&[
        ("a.ts", "import { Store } from './store'; import { two } from './b'; export async function one() { const f = await two(); return { ...f } }"),
        ("b.ts", "import { one } from './a'; export async function two() { const f = await one(); return { ...f } }"),
        ("use.ts", "import { one } from './a'; async function test(){ const f = await one(); f.item.save(); }"),
    ]);
    assert_eq!(report.get("sourceCalls"), Some(&Json::num(0)));
    assert_eq!(report.get("unresolved"), Some(&Json::num(1)));
    assert!(report.pretty().contains("helper traversal limit"));
}

#[test]
fn unsupported_expressions_do_not_borrow_an_adjacent_constructor() {
    let report = brief(&[(
        "real.ts",
        r#"import { Store } from './store';
function make(): Store { return new Store(); }
const changed = make().replace(); changed.save();
const value = make(); value["save"] = fake; value.save();
function cast() { const candidate = fake; return candidate as Store; }
cast().save();
function both(): Store { if (x) return new Store(); return other; }
const mixed = both(); mixed.save();
function wrapped() { const item = new Store(); return { item }; }
const result = wrapped(); result.item.save = fake; result.item.save();"#,
    )]);
    assert_eq!(report.get("sourceCalls"), Some(&Json::num(0)));
    let unknown = report.get("uncertain").unwrap().as_arr().unwrap();
    assert!(unknown.iter().any(|u| u.get("confidence") == Some(&Json::str("inferred"))));
    assert!(unknown.iter().any(|u| u.get("confidence") == Some(&Json::str("ambiguous"))));
}

#[test]
fn shadowed_destructuring_and_overwritten_fields_are_not_outer_instances() {
    let report = brief(&[(
        "consumer.ts",
        r#"import { Store } from './store';
const value = new Store();
function replace() { const {value} = getMock(); value.save(); }
function consume({value}: {value: {save():void}}) { value.save(); }
function renamed({repo: value}: any) { value.save(); }
function child() { class Store { save() {} }; const x: Store = new Store(); x.save(); }
class Controller { value = new Store(); call() { this.value = mock; this.value.save(); } }
class Stable { value = new Store(); call() { this.value.save(); } }
value.save();
function make(): Store { return new Store(); }
const subject = make(); function masked({subject}: any){ subject.save(); }"#,
    )]);
    let calls = report.get("calls").unwrap().as_arr().unwrap();
    assert_eq!(
        calls.iter().map(|site| site.get("line").unwrap().clone()).collect::<Vec<_>>(),
        [Json::num(8), Json::num(9)]
    );
    assert_eq!(report.get("unresolved"), Some(&Json::num(6)));
}

#[test]
fn writes_in_a_for_body_respect_the_header_binding() {
    let report = brief(&[(
        "use.ts",
        r#"import { Store } from './store';
class Other { save() {} }
export function outer(store: Store) {
  for (let store of [new Store()]) { store = new Other(); store.save(); }
  return store.save();
}
export function nested(store: Store) {
  for (let store of [new Store()]) { if (true) { store = new Other(); } }
  return store.save();
}
export async function streamed(store: Store) {
  for await (let store of [new Store()]) { store = new Other(); }
  return store.save();
}
export function replaced(store: Store) {
  for (const item of [new Other()]) { store = item; }
  return store.save();
}
export function single(store: Store) {
  for (let store of [new Store()]) store = new Other();
  return store.save();
}"#,
    )]);
    let calls = report.get("calls").unwrap().as_arr().unwrap();
    let lines: Vec<_> = calls.iter().map(|call| call.get("line").unwrap().clone()).collect();
    assert_eq!(lines, [Json::num(5), Json::num(9), Json::num(13), Json::num(21)]);
    let nodes = report.get("nodes").unwrap().as_arr().unwrap();
    let names: Vec<_> = nodes.iter().map(|node| node.get("name").unwrap().as_str().unwrap()).collect();
    for caller in ["outer", "nested", "streamed", "single"] {
        assert!(names.contains(&caller), "{names:?}");
    }
    assert!(!names.contains(&"replaced"));
}

#[test]
fn typed_setup_checks_the_requested_token_and_binding() {
    let report = brief(&[(
        "use.spec.ts",
        r#"import { Store } from './store';
import { TestingModule } from '@nestjs/testing';
class Other { save() {} }
let shop: Store;
let second: Store;
let wrong: Store;
let ambiguous: Store;
let wrongType: Store;
let replaced: Store;
let module: TestingModule;
beforeEach(() => {
  module = setup();
  shop = module.get(Store);
  second = module.get<Store>(Store);
  wrong = module.get<Store>(Other);
  ambiguous = other.get(Store);
  wrongType = module.get<Other>(Store);
  replaced = module.get(Store);
  replaced = new Other();
});
function first() { shop.save(); }
function next() { second.save(); }
function bad() { wrong.save(); ambiguous.save(); wrongType.save(); replaced.save(); }
function swapped(item: Store) { (item = new Other()); item.save(); }"#,
    )]);
    assert_eq!(report.get("testCalls"), Some(&Json::num(2)), "{}", report.pretty());
    assert_eq!(report.get("unresolved"), Some(&Json::num(5)));
    let calls = report.get("calls").unwrap().as_arr().unwrap();
    for (site, caller) in calls.iter().zip(["first", "next"]) {
        assert_eq!(site.get("callerHint").unwrap().as_str(), Some(caller));
    }
}

#[test]
fn setup_arrow_requires_one_assignment_and_a_visible_constructor() {
    let report = brief(&[(
        "use.spec.ts",
        r#"import { Store } from './store';
class Other { save() {} }
let make: (key?: string) => Store;
let wrong: () => Store;
let shadow: (Store: any) => Store;
let shop: Store;
let other: Store;
let masked: Store;
beforeEach(() => {
  make = (key) => new Store(key);
  wrong = () => new Other();
  shadow = (Store) => new Store();
  shop = make();
  other = wrong();
  masked = shadow(Other);
});
function valid() { shop.save(); }
function invalid() { other.save(); masked.save(); }"#,
    )]);
    assert_eq!(report.get("testCalls"), Some(&Json::num(1)), "{}", report.pretty());
    assert_eq!(report.get("unresolved"), Some(&Json::num(2)));
    let call = &report.get("calls").unwrap().as_arr().unwrap()[0];
    assert_eq!(call.get("callerHint").unwrap().as_str(), Some("valid"));
}

#[test]
fn setup_restore_requires_the_same_instance_binding() {
    let report = brief(&[(
        "use.spec.ts",
        r#"import { Store } from './store';
class Other { save() {} }
let shop: Store;
let changed: Store;
beforeEach(() => { shop = new Store(); changed = new Store(); });
function valid() { shop.save(); }
function invalid() { changed.save(); }
describe('nested', () => {
  let saved: Store;
  let alternate: Store;
  beforeEach(() => {
    saved = shop;
    alternate = new Other();
    shop = new Store();
  });
  afterEach(() => { shop = saved; changed = alternate; });
});"#,
    )]);
    assert_eq!(report.get("testCalls"), Some(&Json::num(1)), "{}", report.pretty());
    assert_eq!(report.get("unresolved"), Some(&Json::num(1)));
    let call = &report.get("calls").unwrap().as_arr().unwrap()[0];
    assert_eq!(call.get("callerHint").unwrap().as_str(), Some("valid"));
}
