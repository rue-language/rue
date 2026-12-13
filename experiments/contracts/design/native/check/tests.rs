//! Native frontend regressions, runnable without Lean or Python.
use super::*;
use crate::parse::parse;

fn compile(text: &str) -> Checked<Program> {
    let module = parse("test", &format!("module Test; {text}"))?;
    lower_with_policy(&[module], &BTreeMap::new(), true).map(|(p, _)| p)
}

fn rejects(text: &str, reason: &str) {
    let error = compile(text).unwrap_err();
    assert!(error.contains(reason), "expected {reason}, got {error}");
}

#[test]
fn guard_paths_follow_immutable_snapshots_only() {
    let source = r#"
        struct Window { start:u64, end:u64, invariant start <= end }
        fn length(w:Window) -> u64 no_panic {
            let lo = w.start;
            let hi = w.end;
            return hi - lo;
        }
        pub fn main(borrow input:[u64]) -> u64 {
            let mut t = input[0];
            let saved = t;
            let hi = input[1];
            if hi < saved { return 0; }
            t = input[2];
            return length(Window { start:saved, end:hi });
        }
    "#;
    let p = compile(source).unwrap();
    assert!(p.functions[0].no_panic);
    assert!(!p.functions[1].no_panic);
    rejects(&source.replace("start:saved", "start:t"), "invariant");
    rejects(&source.replace("hi - lo", "lo - hi"), "may panic");
}

#[test]
fn range_arithmetic_at_word_boundaries() {
    let source = r#"
        type Small = u64 where 0 <= self <= 9223372036854775807;
        fn inc(x:Small)->u64 no_panic { return x * 2; }
        fn ratio(x:u64)->u64 no_panic {
            if 0 == x { return 0; }
            return 18446744073709551615 / x;
        }
        pub fn main()->u64 { return inc(0); }
    "#;
    compile(source).unwrap();
    rejects(&source.replace("x * 2", "x * 3"), "may panic");
    rejects(&source.replace("0 == x", "0 != x"), "may panic");
    rejects(
        &source.replace("inc(0)", "inc(18446744073709551615)"),
        "cannot establish",
    );
}

#[test]
fn a_nested_loan_reserves_the_original_root_for_the_whole_call() {
    let prelude = r#"
        struct Row { cells:Buffer<u64> }
        fn left(borrow cells:[u64], row:Row)->u64 { return cells.len(); }
        fn right(row:Row, borrow cells:[u64])->u64 { return cells.len(); }
        pub fn main()->u64 {
            let mut rows:Buffer<Row> = [];
            let mut cells:Buffer<u64> = [];
            rows.push!(Row { cells:move cells });
    "#;
    for exit in [
        "return left(borrow rows[0].cells,rows.remove!(1));",
        "return right(rows.remove!(1),borrow rows[0].cells);",
        "for _v in borrow rows[0].cells { let x=rows.remove!(1); } return 0;",
    ] {
        rejects(&format!("{prelude}{exit} }}"), "available mutable");
    }
    compile(&format!(
        "{prelude}let x=rows.remove!(0); return x.cells.len(); }}"
    ))
    .unwrap();
}

#[test]
fn only_a_final_branch_can_cleanup_the_iteration_owner() {
    let source = r#"
        pub fn main() -> u64 {
            let mut rows:Buffer<Buffer<u64>> = [];
            let mut kept:Buffer<Buffer<u64>> = [];
            for row in move rows {
                if row.len() > 0 { kept.push!(move row); }
            }
            return kept.len();
        }
    "#;
    let p = compile(source).unwrap();
    let [_, _, Op::Scope(scope), ..] = &p.functions[0].body[..] else {
        panic!("expected scope")
    };
    let [Op::Move(hidden, _), _, _, Op::For(_, _, _, body), Op::Drop(drop)] = &scope[..] else {
        panic!("missing hidden storage cleanup")
    };
    assert_eq!(hidden, drop);
    let Op::Remove(item, _, _) = body[0] else {
        panic!("expected ownership transfer")
    };
    let Some(Op::If(_, yes, no)) = body.last() else {
        panic!("expected terminal branch")
    };
    assert!(matches!(yes.as_slice(), [Op::Push(_,x)] if *x == item));
    assert!(matches!(no.as_slice(), [Op::Drop(x)] if *x == item));
    rejects(
        &source.replace("move row); }", "move row); } let n=row.len();"),
        "after if",
    );
    rejects(&source.replace("kept.len()", "rows.len()"), "moved owner");
}

#[test]
fn storage_rejects_loans_and_partial_moves() {
    rejects(
        "pub fn main()->u64 { let mut x:Buffer<Buffer<[u64]>>=[]; return 0; }",
        "store borrowed slices",
    );
    rejects(
        "struct T { buf:Buffer<u64> } fn bad(t:T)->Buffer<u64>{return t.buf;}
        pub fn main()->u64 { return 0; }",
        "cannot move a loan",
    );
    rejects(
        "pub fn main()->u64 {
        let mut x:Buffer<u64>=[]; for i in 0..1 { let y=move x; } return 0;
    }",
        "loop would consume",
    );
}

#[test]
fn calling_a_query_capability_checks_the_provider_even_when_the_code_is_dead() {
    let consumer = parse(
        "app",
        r#"
        module App;
        capability Charge { fn price(t:u64)->u64 }
        fn quote!(using q:Charge)->u64 no_panic { return q.price(5); }
        pub fn main()->u64 { return 0; }
    "#,
    )
    .unwrap();
    let providers = BTreeMap::from([("Charge".into(), "price".into())]);
    let try_price = |body: &str| {
        let provider = parse(
            "provider",
            &format!("module P; pub fn price(t:u64)->u64 {body}"),
        )?;
        lower_with_policy(&[provider, consumer.clone()], &providers, true)
    };
    let (program, policy) = try_price("no_panic {return t;}").unwrap();
    let quote = &program.functions[1];
    assert_eq!(quote.module, "App");
    assert!(!quote.public && quote.no_panic);
    assert_eq!(quote.grants, ["Charge"]);
    assert!(policy.contains(r#""no_panic":true,"using":["Charge"]"#));
    assert!(policy.contains(r#""calls":[["price",[]]],"outputs":["Charge"]"#));
    assert!(try_price("{return t;}")
        .unwrap_err()
        .contains("provider may panic"));
}

#[test]
fn match_uses_declaration_tags_and_scopes_the_active_payload() {
    let source = r#"
        enum Reply { Ok(Buffer<u64>), Bad, Retry(u64), }
        fn read(reply:Reply) -> u64 no_panic {
            match move reply {
                Reply::Retry(t) => { return t; }
                Reply::Ok(xs) => { return xs.len(); }
                Reply::Bad => { return 0; }
            }
        }
        pub fn main() -> u64 { return read(Reply::Bad); }
    "#;
    let p = compile(source).unwrap();
    let [Op::Case(0, arms)] = &p.functions[0].body[..] else {
        panic!()
    };
    assert_eq!(
        arms.iter().map(|a| (a.tag, a.binder)).collect::<Vec<_>>(),
        [(2, Some(1)), (0, Some(2)), (1, None)]
    );
    assert!(matches!(
        &arms[1].body[..],
        [Op::Len(3, 2), Op::Drop(2), Op::Ret(3)]
    ));
    assert!(matches!(&arms[2].body[..], [Op::Lit(_, 0), Op::Ret(_)]));
    for (old, new, reason) in [
        ("match move", "match", "requires move"),
        ("read(reply", "read(borrow reply", "cannot move a loan"),
        ("Reply::Bad => { return 0; }", "", "missing Reply::Bad"),
        (
            "Reply::Bad =>",
            "Reply::Bad => {} Reply::Bad =>",
            "duplicate",
        ),
        ("Reply::Bad =>", "Other::Bad =>", "expected a pattern"),
        ("Reply::Bad =>", "Reply::Bad(x) =>", "has no payload"),
        ("Reply::Ok(xs)", "Reply::Ok", "bind the payload"),
        ("read(Reply::Bad)", "read(Reply::Bad(1))", "has no payload"),
        ("read(Reply::Bad)", "read(Reply::Ok)", "requires a Buffer"),
        ("read(Reply::Bad)", "read(Reply::Retry(false))", "unsigned"),
        (
            "read(Reply::Bad)",
            "read(Reply::Unknown)",
            "unknown variant",
        ),
        ("return 0;", "return xs.len();", "unknown binding"),
        ("return t;", "t=9; return t;", "mutable scalar"),
    ] {
        rejects(&source.replace(old, new), reason);
    }
}

#[test]
fn enum_ownership_is_static_even_for_an_empty_variant() {
    let source = r#"
        enum Option { Empty, Some(Buffer<u64>) }
        pub fn main()->u64 {
            let first=Option::Empty;
            let other=move first;
            match move other { Option::Some(xs)=>{} Option::Empty=>{} }
            return 0;
        }
    "#;
    compile(source).unwrap();
    rejects(&source.replace("move other", "move first"), "moved owner");
    let plain = source.replace("Buffer<u64>", "u64");
    rejects(&plain, "only owners");
    compile(&plain.replace("move ", "")).unwrap();
    let implicit = parse(
        "test",
        &format!("module M; {}", source.replace("move ", "")),
    )
    .unwrap();
    lower_with_policy(&[implicit], &BTreeMap::new(), false).unwrap();
    for (decl, reason) in [
        ("enum E {}", "must have a variant"),
        ("enum E { A(u64), A }", "duplicate variant"),
        ("enum E { A([u64]) }", "only be borrowed"),
        ("enum E { A(Buffer<E>) }", "define before use"),
        ("enum E { A } pub enum Q { X(E) }", "private"),
    ] {
        rejects(
            &format!("{decl} pub fn main()->u64 {{ return 0; }}"),
            reason,
        );
    }
}

#[test]
fn match_checks_joins_loop_back_edges_and_payload_refinements() {
    let source = r#"
        type Byte = u64 where 0 <= self <= 255;
        enum Data { Blob(Buffer<u64>), Number(Byte) }
        pub fn main()->u64 no_panic {
            let mut saved:Buffer<Buffer<u64>> = [];
            let mut n=0;
            for i in 0..3 {
                let mut local:Buffer<u64> = [];
                match Data::Number(254) {
                    Data::Blob(xs)=>{ saved.push!(move xs); }
                    Data::Number(k)=>{ n=k+1; saved.push!(move local); }
                }
                // end of iteration
            }
            return n;
        }
    "#;
    compile(source).unwrap();
    rejects(&source.replace("254", "256"), "cannot establish");
    rejects(&source.replace("k+1", "k-1"), "may panic");
    rejects(
        &source.replace("// end of iteration", "let z=0;"),
        "after match",
    );
    // Consuming an outer binding on both paths satisfies the join, but not
    // the stronger requirement to retain loop inputs for the next iteration.
    rejects(
        &source
            .replace("saved.push!(move xs);", "let a=move saved;")
            .replace("saved.push!(move local);", "let b=move saved;"),
        "loop would consume",
    );
}
