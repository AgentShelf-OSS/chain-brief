use chain_brief::lang;

#[test]
fn measures_inline_and_multiline_self_closing_jsx() {
    let sources = [
        "function List() { return <div>{items.map(x => <Row value={x} />)}</div>; }",
        "function List() { return <div>{items.map(x => <Row value={x} />)}\n</div>; }",
        "function List() { return <div>{<Row value={x} />}</div>; }",
        "function List() { return <div>{<Row value={x} />}\n</div>; }",
        "function List() { return <div>{<Row {...props} />}</div>; }",
        "function List() { return <div>{<Row run={() => setValue('}')} />}</div>; }",
        "function List() { return <Outer child={<Inner label={name} />} />; }",
    ];

    for source in sources {
        let measured = lang::measure("List.tsx", source);
        assert!(measured.is_some(), "valid TSX was unread: {source}");
        assert!(measured.unwrap().iter().any(|(name, _)| name == "List"));
    }
}

#[test]
fn jsx_self_closing_detection_preserves_regex_and_division() {
    let source = "function List(flag) { if (flag) {} /[)}]/.test('x'); return 12 / 3; }";
    let measured = lang::measure("List.tsx", source).expect("balanced TSX should be measured");
    assert!(measured.iter().any(|(name, _)| name == "List"));
    let cleaned = chain_brief::lexer::clean(source);
    assert!(
        cleaned.contains("12 / 3"),
        "division was blanked: {cleaned}"
    );
    assert!(
        !cleaned.contains("[)}]"),
        "regex body was not blanked: {cleaned}"
    );

    let regex_after_block = "function Match(flag) { if (flag) {} />x/.test('x'); }";
    assert!(lang::measure("Match.tsx", regex_after_block).is_some());
    let cleaned = chain_brief::lexer::clean(regex_after_block);
    assert!(
        !cleaned.contains(">x") && cleaned.contains(".test"),
        "regex was not preserved: {cleaned:?}"
    );
}

#[test]
fn malformed_tsx_brackets_remain_unread() {
    let source = "function List() { return <div>{<Row value={x} />}</div>;";
    assert!(lang::measure("List.tsx", source).is_none());
}

#[test]
fn import_after_self_closing_tag_remains_visible() {
    let source = br#"const view = <div>{<Row value={x} />}{import("./next")}</div>;"#;
    assert_eq!(lang::script::imports(source), ["./next"]);
}

#[test]
fn display_text_does_not_start_script_literals_or_unbalance_brackets() {
    for text in [
        "workflows/*.md",
        "(see https://api.twenty.com)",
        "organization's",
        "]",
        "`",
        "é [",
    ] {
        let source = format!("export function Display() {{\n  return <div>{{ready && <span>{text}</span>}}</div>;\n}}");
        let measured = lang::measure("Display.tsx", &source).expect(text);
        assert!(measured.iter().any(|(name, _)| name == "Display"));
        let cleaned = chain_brief::lexer::clean(&source);
        assert!(!cleaned.contains(text), "{cleaned}");
        assert_eq!(cleaned.chars().count(), source.chars().count());
        assert_eq!(cleaned.lines().count(), source.lines().count());
    }
}

#[test]
fn nested_jsx_preserves_expression_code_and_ignores_prose() {
    let source = r#"function View() {
  return <><UI.Panel title=">" value={{ x: get() }}>é import("./ghost") fake()
    <Row value={items.map(x => <b>{show(x)}</b>)} />
    {ready && <span>don't ] {import("./real")}</span>}
  </UI.Panel> workflows/*.md</>;
}
import "./later";"#;
    let cleaned = chain_brief::lexer::clean(source);
    assert!(
        cleaned.contains("get()") && cleaned.contains("show(x)"),
        "{cleaned}"
    );
    assert!(
        !cleaned.contains("fake") && !cleaned.contains("ghost"),
        "{cleaned}"
    );
    assert_eq!(
        lang::script::imports(source.as_bytes()),
        ["./real", "./later"]
    );
    assert!(lang::measure("View.tsx", source).is_some());
    for broken in [
        "<p>{call(]}</p>",
        "<p>]</p>; call(]",
        "<p>{/* unfinished</p>",
    ] {
        assert!(lang::measure(
            "View.tsx",
            &format!("function View() {{ return {broken}; }}")
        )
        .is_none());
    }
}

#[test]
fn comparisons_generics_and_regexes_remain_script_in_files_with_jsx() {
    let source = "const id = <T,>(x: T) => x; const ok = a<b && c>d; const r = /[)]/; const view = <b>]</b>;";
    let cleaned = chain_brief::lexer::clean(source);
    assert!(cleaned.contains("<T,>(x: T) => x") && cleaned.contains("a<b && c>d"));
    assert!(!cleaned.contains("[)]"));
    assert!(lang::measure("View.tsx", source).is_some());

    let generic =
        r#"const id = <T extends object>(x: T) => x; import "./real"; const view = <T>]</T>;"#;
    assert_eq!(lang::script::imports(generic.as_bytes()), ["./real"]);
    assert!(chain_brief::lexer::clean(generic).contains("(x: T) => x"));
}

#[test]
fn deeply_nested_fragments_do_not_recurse() {
    let source = format!("{}]{}; after()", "<>".repeat(20_000), "</>".repeat(20_000));
    let cleaned = chain_brief::lexer::clean(&source);
    assert!(!cleaned.contains(']'));
    assert!(cleaned.ends_with("; after()"));
}

#[test]
fn type_arguments_do_not_close_a_jsx_opening_tag() {
    let source = r#"function Panel() {
  return <><FilterGroup<Filter> options={[{ value: get() }]} />
    <Tabs<Array<Tab>> tabs={tabs} />
    {ready && <List<T> label={label()}>] {import("./nested")}</List>}
  </>;
}"#;
    assert!(lang::measure("Panel.tsx", source).is_some());
    let cleaned = chain_brief::lexer::clean(source);
    assert!(
        cleaned.contains("get()") && cleaned.contains("label()"),
        "{cleaned}"
    );
    assert_eq!(lang::script::imports(source.as_bytes()), ["./nested"]);
}

#[test]
fn closing_tag_text_cannot_hide_a_real_typescript_import() {
    for text in [
        r#"const closing = "</T>";"#,
        "const closing = 'before </T> after';",
        "const closing = `before </T> after`;",
        "// </T>",
        "/*\n</T>\n*/",
    ] {
        for expression in ["<T>(x: T) => x", "<T>value"] {
            let source = format!("const id = {expression};\nimport \"./real\";\n{text}");
            assert_eq!(
                lang::script::imports(source.as_bytes()),
                ["./real"],
                "{source}"
            );
            assert!(chain_brief::lexer::clean(&source).contains(expression));
        }
    }
}

#[test]
fn real_jsx_with_literal_looking_prose_keeps_expression_imports() {
    let source = r#"const example = "</T>";
const view = <T>don't click https://example.org {import("./inside")} import("./ghost")</T>;
import "./after";"#;
    assert_eq!(
        lang::script::imports(source.as_bytes()),
        ["./inside", "./after"]
    );
}
