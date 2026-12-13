use super::*;

fn function(body: &str) -> Parsed<FnDecl> {
    let source = format!("module M; pub fn main()->u64 {{ {body} }}");
    let module = parse("test.ruex", &source)?;
    match module.decls.into_iter().next().unwrap().kind {
        Kind::Fn(f) => Ok(f),
        _ => panic!("expected the wrapper function"),
    }
}

#[test]
fn headers_and_modes() {
    let source = "module A; use B; use C;
        type Digit = u64 where 0 <= self <= 9;
        pub opaque struct Span { x:Digit, y:Digit, invariant x<=y, }
        capability Rate { fn price(ticks:u64)->u64 }
        pub capability Report { fn emit!(n:u64) }
        pub fn quote!(borrow xs:[Span], s:Span, using rate:Rate, using out:Report)->u64 no_panic {
            out.emit!(rate.price(s.y - s.x));
            return quote!(borrow xs, s, using rate, using out);
        }";
    let m = parse("src", source).unwrap();
    assert_eq!(m.name, "A");
    assert_eq!(m.uses, ["B", "C"]);
    assert!(matches!(&m.decls[0].kind, Kind::Range(name, 0, 9) if name == "Digit"));
    assert!(m.decls[1].public);
    let Kind::Struct(span, true) = &m.decls[1].kind else {
        panic!()
    };
    assert_eq!(span.fields[1], ("y".into(), "Digit".into()));
    assert_eq!(span.invariants, [("x".into(), "<=".into(), "y".into())]);
    assert!(matches!(&m.decls[2].kind, Kind::Capability(_, op, false) if op == "price"));
    assert!(matches!(&m.decls[3].kind, Kind::Capability(_, op, true) if op == "emit"));
    let Kind::Fn(f) = &m.decls[4].kind else {
        panic!()
    };
    assert!(f.bang && f.safe);
    assert_eq!(f.params[0], ("borrow".into(), "xs".into(), "[Span]".into()));
    let S::Effect(_, _, args) = &f.body[0].kind else {
        panic!()
    };
    assert!(matches!(&args[0].kind, E::Service(_, method, _) if method == "price"));
    let S::Return(Expr {
        kind: E::Call(_, true, args),
        ..
    }) = &f.body[1].kind
    else {
        panic!()
    };
    for ((mode, arg), (param_mode, name, _)) in args.iter().zip(&f.params) {
        assert_eq!(mode, param_mode);
        assert!(matches!(&arg.kind, E::Name(arg_name) if arg_name==name));
    }
}

#[test]
fn closing_angle_before_assignment_and_comparison() {
    let f = function("let mut x:Buffer<Buffer<u64>>=[]; if x.len()>=3 { return 7; }").unwrap();
    assert!(matches!(&f.body[0].kind,
        S::Let(_, true, Some(ty), Expr { kind: E::Empty, .. }) if ty == "Buffer<Buffer<u64>>"));
    assert!(matches!(&f.body[1].kind,
        S::If(Expr { kind: E::Bin(op, lhs, _), .. }, _, _)
        if op == ">=" && matches!(lhs.kind, E::Len(_))));
}

#[test]
fn loop_braces_are_distinct_from_initializers() {
    let f = function(
        "
        for i in 0..input.len() { xs.push!(Track { events: move buf }); }
        for t in borrow xs { if t.events[0] == 1 && i < 9 && enabled { return 0; } }
        for t in move xs { ys.push!(move t); }
        return ys.remove!(0).events[3];",
    )
    .unwrap();
    let S::For(_, _, _, body) = &f.body[0].kind else {
        panic!()
    };
    let S::Effect(_, _, args) = &body[0].kind else {
        panic!()
    };
    let E::Pack(name, fields) = &args[0].kind else {
        panic!()
    };
    assert_eq!(name, "Track");
    assert!(matches!(&fields[0].1.kind, E::Move(b) if b == "buf"));
    let S::Each(_, mode, _, body) = &f.body[1].kind else {
        panic!()
    };
    assert_eq!(mode, "borrow");
    let mut branch = &body[0].kind;
    for _ in 0..3 {
        let S::If(_, yes, no) = branch else { panic!() };
        assert!(no.is_empty());
        branch = &yes[0].kind;
    }
    assert!(matches!(branch, S::Return(_)));
    assert!(matches!(&f.body[2].kind, S::Each(_, mode, _, _) if mode=="move"));
    let S::Return(Expr {
        kind: E::At(base, _),
        ..
    }) = &f.body[3].kind
    else {
        panic!()
    };
    assert!(matches!(&base.kind, E::Field(t, _) if matches!(t.kind,E::Remove(_, _))));
}

#[test]
fn infix_precedence_and_associativity() {
    fn shape(e: &Expr) -> String {
        match &e.kind {
            E::Bin(op, x, y) => format!("({}{}{})", shape(x), op, shape(y)),
            E::Name(n) => n.clone(),
            _ => panic!(),
        }
    }
    let f = function("return a-b-c*d/e+f%g>=q;").unwrap();
    let S::Return(e) = &f.body[0].kind else {
        panic!()
    };
    assert_eq!(shape(e), "((((a-b)-((c*d)/e))+(f%g))>=q)");
}

#[test]
fn checked_literals_and_invalid_sequences() {
    let f = function("return 00018446744073709551615;").unwrap();
    assert!(matches!(
        &f.body[0].kind,
        S::Return(Expr {
            kind: E::Lit(u64::MAX, _),
            ..
        })
    ));
    for invalid in [
        "return 18446744073709551616;",
        "return -1;",
        "let move=1;",
        "f(1,);",
        "return f(1,);",
        "return f(using x.y);",
        "return true && false;",
        "if x && y {} else {}",
        "if x || y {}",
        "let n=xs.remove!(1, 2);",
        "let x:Buffer<u64=[];",
        "let x=3 \u{0};",
        "let x=3",
    ] {
        assert!(function(invalid).is_err(), "accepted {invalid}");
    }
    for invalid in [
        "module X; pub opaque fn f() -> u64 {}",
        "module X; type T = u64 where 1 <= self <= ;",
        "module _;",
        "module M; use X; use",
        "module X; struct T { invariant x + y }",
    ] {
        assert!(parse("f", invalid).is_err(), "accepted {invalid}");
    }
}

#[test]
fn source_locations_with_comments_and_non_ascii_tokens() {
    let source = "// café\r\nmodule M;\n  pub fn f()->u64 {\n  return β; }";
    let err = parse("δ.ruex", source).unwrap_err();
    assert!(err.starts_with("δ.ruex:4:10:"), "{err}");
    let source = source.replace('β', "7");
    assert_eq!(parse("f", &source).unwrap().decls[0].at, "f:3:3");
    let m = parse("f", "module M; // λ").unwrap();
    assert_eq!(m.name, "M");
}

#[test]
fn recursion_and_iterative_tree_growth_are_bounded() {
    let many = 10_000;
    for prefix in [
        format!("return {}x;", "(".repeat(many)),
        format!("return x{};", ".field".repeat(many)),
        format!("return x{};", "+1".repeat(many)),
        format!("return {}x;", "f(".repeat(many)),
        format!("if x{} {{}}", " && x".repeat(many)),
        "if x { ".repeat(many),
        "match x { E::Tag => { ".repeat(many),
        format!("return {}x;", "E::Tag(".repeat(many)),
        format!("let x:{}u64=0;", "Buffer<".repeat(many)),
    ] {
        let err = function(&prefix).unwrap_err();
        assert!(err.contains("nesting exceeds"), "{err}");
    }
}

#[test]
fn full_kernel_decision_depth_allows_guarded_subtraction() {
    let spine = |n| {
        format!(
            "{}return c - a;{}",
            "if a > c { return a; } else { ".repeat(n),
            " }".repeat(n),
        )
    };
    function(&spine(64)).unwrap();
    assert!(function(&spine(65))
        .unwrap_err()
        .contains("nesting exceeds"));
}

#[test]
fn enum_payloads_are_single_and_patterns_are_qualified() {
    let f = function(
        "
        let x = Packet :: Data(Chunk { n: 3 });
        match x { Packet::Quiet => {} Packet::Data(y) => { return y.n; }, }
    ",
    )
    .unwrap();
    let S::Let(
        _,
        _,
        _,
        Expr {
            kind: E::Variant(ty, tag, Some(payload)),
            ..
        },
    ) = &f.body[0].kind
    else {
        panic!()
    };
    assert_eq!((ty.as_str(), tag.as_str()), ("Packet", "Data"));
    assert!(matches!(&payload.kind,E::Pack(name,_) if name=="Chunk"));
    let S::Match(
        Expr {
            kind: E::Name(x), ..
        },
        arms,
    ) = &f.body[1].kind
    else {
        panic!()
    };
    assert_eq!(x, "x");
    assert_eq!(arms[0].binder, None);
    assert_eq!(arms[1].binder.as_deref(), Some("y"));
    for bad in [
        "match x { Quiet => {} }",
        "match x { Packet::Quiet() => {} }",
        "match x { Packet::Data(_) => {} }",
        "match x { Packet::Data(a,b) => {} }",
        "match x { Packet::Quiet => return 0; }",
        "return Packet::Quiet();",
        "return Packet : : Quiet;",
        "return Packet::Data(3,4);",
    ] {
        assert!(function(bad).is_err(), "accepted {bad}");
    }
    for bad in ["enum A {B()}", "enum A {B(u64,u64)}", "opaque enum A {B}"] {
        assert!(
            parse("test", &format!("module M; {bad}")).is_err(),
            "accepted {bad}"
        );
    }
}
