use chain_brief::shape::measure;

fn check(body: &str, expected: u32) {
    let source = format!("async function f() {{\n  {body}\n}}");
    let measured = measure(&source).unwrap();
    let (_, shape) = measured.iter().find(|(name, _)| name == "f").unwrap();
    assert_eq!(
        (shape.awaits, shape.seq_await),
        (expected, expected),
        "{source}"
    );
}

#[test]
fn only_repeated_parts_of_loop_headers_count() {
    check("while (await next()) { work(); }", 1);
    check("while (\n    await check()\n  ) { work(); }", 1);
    check("for (let i = 0; await check(i); i++) { work(); }", 1);
    check(
        "for (let i = 0; i < n; i = await advance(i)) { work(); }",
        1,
    );
    check("for (let i = await load(); i < n; i++) { work(); }", 0);
    check("for (const i of await items()) { work(i); }", 0);
    check("do { work(); } while (await check()); await save();", 1);
}

#[test]
fn await_property_names_are_not_await_expressions() {
    check("for (const i of items) { send({ await: false }); }", 0);
    check("for (const i of items) { send(i.await); }", 0);
    check(
        "for (const i of items) { send({ await: await work() }); }",
        1,
    );
}

#[test]
fn unbraced_bodies_end_after_a_statement_including_its_else() {
    check("for (const i of items) work(i)\n  await save();", 0);
    check("for (const i of items)\n    await work(i);", 1);
    check("for (const i of items) if (i)\n    await work(i);", 1);
    check(
        "for (const i of items) if (i) work(i); else await log(i);",
        1,
    );
    check(
        "for (const i of items) if (i) work(i);\n    else await log(i);",
        1,
    );
    check(
        "if (ok) for (const i of items) work(i); else await log();",
        0,
    );
    check("if (ok) { await work(); }", 0);
}

#[test]
fn property_keys_do_not_start_loop_headers() {
    check("const obj = { while: false }; render(await next());", 0);
    check("const obj = { for: true }; render(await next());", 0);
    check("for await (const item of stream) await handle(item);", 1);
}

#[test]
fn only_an_unmatched_if_inside_the_loop_can_extend_its_body() {
    check(
        "if (ok) for (const i of items) if (i) work(i); else skip(i); else await outside();",
        0,
    );
    check("if (ok) for (const i of items) if (i) { work(i); } else { skip(i); } else await outside();", 0);
    check(
        "for (const i of items) if (i) work(i); else if (ready) skip(i); else await inside();",
        1,
    );
    check(
        "for (const i of items) if (i) if (ready) work(i); else skip(i); else await inside();",
        1,
    );
    check(
        "for (const i of items) if (ok) while (ready) work(i); else await inside();",
        1,
    );
}
