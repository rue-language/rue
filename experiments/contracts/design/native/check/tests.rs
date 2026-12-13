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
    compile(source).unwrap();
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
    let (_, policy) = try_price("no_panic {return t;}").unwrap();
    assert!(policy.contains(r#""calls":[["price",[]]],"outputs":["Charge"]"#));
    assert!(try_price("{return t;}")
        .unwrap_err()
        .contains("provider may panic"));
}
