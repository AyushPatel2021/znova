use super::*;
use crate::limits::MAX_EXPR_NODES;

fn ok(src: &str) -> Expr {
    parse(src, Pos::START).unwrap_or_else(|p| panic!("{src:?}: {p}"))
}

fn refused(src: &str) -> Problem {
    match parse(src, Pos::START) {
        Err(p) => p,
        Ok(e) => panic!("{src:?} parsed: {e:?}"),
    }
}

fn path(segments: &[&str]) -> ExprKind {
    ExprKind::Path(segments.iter().map(|s| (*s).to_owned()).collect())
}

#[test]
fn parses_each_node_kind() {
    assert_eq!(ok("customer.name").kind, path(&["customer", "name"]));
    assert_eq!(ok("'a b'").kind, ExprKind::Lit(Lit::Str("a b".to_owned())));
    assert_eq!(ok("\"x\"").kind, ExprKind::Lit(Lit::Str("x".to_owned())));
    assert_eq!(ok("42").kind, ExprKind::Lit(Lit::Int(42)));
    assert_eq!(ok("0").kind, ExprKind::Lit(Lit::Int(0)));
    assert_eq!(
        ok("0.50").kind,
        ExprKind::Lit(Lit::Decimal("0.50".to_owned()))
    );
    assert_eq!(ok("true").kind, ExprKind::Lit(Lit::Bool(true)));
    assert_eq!(ok("false").kind, ExprKind::Lit(Lit::Bool(false)));
    assert_eq!(ok("null").kind, ExprKind::Lit(Lit::Null));
    assert!(matches!(ok("a or b or c").kind, ExprKind::Or(v) if v.len() == 3));
    assert!(matches!(ok("a and b").kind, ExprKind::And(v) if v.len() == 2));
    assert!(
        matches!(ok("not not a").kind, ExprKind::Not(inner) if matches!(inner.kind, ExprKind::Not(_)))
    );
    assert!(matches!(ok("a ?? b ?? 'x'").kind, ExprKind::Fallback(v) if v.len() == 3));
    assert!(matches!(ok("money(total)").kind, ExprKind::Call(Func::Money, v) if v.len() == 1));
    assert!(matches!(ok("date(d, 'long')").kind, ExprKind::Call(Func::Date, v) if v.len() == 2));
    assert!(matches!(
        ok("count ( lines )").kind,
        ExprKind::Call(Func::Count, _)
    ));
    assert!(matches!(ok("empty()").kind, ExprKind::Call(Func::Empty, v) if v.is_empty()));
    assert_eq!(ok("(a)").kind, path(&["a"]));
}

#[test]
fn precedence_follows_the_grammar() {
    // not binds tighter than and, and than or; ?? tighter than a comparison.
    let e = ok("not a == 1 and b or c");
    let ExprKind::Or(items) = e.kind else {
        panic!("not an or")
    };
    let ExprKind::And(inner) = &items[0].kind else {
        panic!("not an and")
    };
    assert!(
        matches!(&inner[0].kind, ExprKind::Not(n) if matches!(n.kind, ExprKind::Cmp(CmpOp::Eq, _, _)))
    );
    let e = ok("a ?? b != c");
    assert!(
        matches!(e.kind, ExprKind::Cmp(CmpOp::Ne, l, _) if matches!(l.kind, ExprKind::Fallback(_)))
    );
    for (src, op) in [
        ("a<b", CmpOp::Lt),
        ("a<=b", CmpOp::Le),
        ("a>b", CmpOp::Gt),
        ("a>=b", CmpOp::Ge),
        ("a==b", CmpOp::Eq),
    ] {
        assert!(
            matches!(ok(src).kind, ExprKind::Cmp(o, _, _) if o == op),
            "{src}"
        );
    }
    assert!(CmpOp::Lt.orders() && !CmpOp::Eq.orders() && !CmpOp::Ne.orders());
}

#[test]
fn keeps_places() {
    let e = parse(
        "a and\n  b",
        Pos {
            line: 5,
            column: 10,
        },
    )
    .unwrap();
    let ExprKind::And(items) = e.kind else {
        panic!("not an and")
    };
    assert_eq!(
        items[0].pos,
        Pos {
            line: 5,
            column: 10
        }
    );
    assert_eq!(items[1].pos, Pos { line: 6, column: 3 });
    let p = parse("a +", Pos { line: 2, column: 4 }).unwrap_err();
    assert_eq!(p.pos, Some(Pos { line: 2, column: 6 }));
    let p = parse("a and", Pos { line: 1, column: 1 }).unwrap_err();
    assert_eq!(p.pos, Some(Pos { line: 1, column: 6 }));
}

#[test]
fn refuses_everything_outside_the_grammar() {
    for (src, says) in [
        ("a + b", "arithmetic"),
        ("total - 1", "arithmetic"),
        ("a * 2", "arithmetic"),
        ("a / 2", "arithmetic"),
        ("a % 2", "arithmetic"),
        ("lines[0]", "index"),
        ("a = 1", "assign"),
        ("!a", "not"),
        ("a && b", "and, or"),
        ("a || b", "and, or"),
        ("`x${a}`", "strings"),
        ("{a}", "strings"),
        ("'a\\'b'", "escapes"),
        ("'open", "never closed"),
        ("'line\nbreak'", "never closed"),
        ("a.upper()", "method"),
        ("eval('x')", "no template function"),
        ("fetch(a)", "no template function"),
        ("money(a", "never closed"),
        ("money(a b)", "never closed"),
        ("(a", "never closed"),
        ("a.", "ends with a point"),
        ("a.1", "field name"),
        ("a.not", "field name"),
        ("a b", "an operator or the end"),
        ("a == b == c", "do not chain"),
        ("", "ends too early"),
        ("and", "a value"),
        ("a or", "ends too early"),
        (")", "a value"),
        ("Total", "not a name"),
        ("a__b", "not a name"),
        ("_a", "not a name"),
        ("01", "leading zero"),
        ("1.2.3", "more than one point"),
        ("1.", "no digit after"),
        ("1234567890123456789", "more than 18"),
        ("1234567890123456789012345678901234567.89", "more than 38"),
        ("a ; b", "outside the template grammar"),
        ("a#b", "outside the template grammar"),
    ] {
        let p = refused(src);
        assert_eq!(p.code, Code::Expr, "{src:?}");
        assert!(p.message.contains(says), "{src:?}: {}", p.message);
        assert!(p.fix.is_some(), "{src:?}");
    }
}

#[test]
fn the_node_limit_is_exact() {
    // n paths joined by or are n + 1 nodes.
    let at = vec!["a"; MAX_EXPR_NODES - 1].join(" or ");
    assert!(parse(&at, Pos::START).is_ok());
    let past = vec!["a"; MAX_EXPR_NODES].join(" or ");
    assert!(refused(&past).message.contains("more than 64 nodes"));
}

#[test]
fn deep_nesting_is_refused_before_it_recurses_far() {
    let deep = "(".repeat(MAX_EXPR_NODES + 1) + "a" + &")".repeat(MAX_EXPR_NODES + 1);
    assert!(refused(&deep).message.contains("nested more than"));
    let nots = "not ".repeat(MAX_EXPR_NODES + 1) + "a";
    let p = refused(&nots);
    assert!(
        p.message.contains("negates") || p.message.contains("more than"),
        "{}",
        p.message
    );
    let at = "(".repeat(MAX_EXPR_NODES - 1) + "a" + &")".repeat(MAX_EXPR_NODES - 1);
    assert!(parse(&at, Pos::START).is_ok());
}

#[test]
fn paths_alone() {
    assert_eq!(
        parse_path("customer.name", Pos::START).unwrap(),
        ["customer", "name"]
    );
    for bad in ["", "a.", ".a", "a b", "A", "a.or", "money(a)"] {
        assert_eq!(
            parse_path(bad, Pos::START).unwrap_err().code,
            Code::Expr,
            "{bad:?}"
        );
    }
}

#[test]
fn functions_by_name() {
    for f in Func::ALL {
        assert_eq!(Func::named(f.name()), Some(f));
    }
    assert_eq!(Func::named("eval"), None);
    assert!(Func::names().starts_with("money, number"));
    assert!(is_snake("a1_b2") && !is_snake("a_") && !is_snake("") && !is_snake("1a"));
}
