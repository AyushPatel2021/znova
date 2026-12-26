//! The expression grammar (docs/decisions.md 7.24 part 4, "Expressions"), closed and small:
//!
//! ```text
//! expr     := or
//! or       := and ("or" and)*
//! and      := not ("and" not)*
//! not      := "not" not | cmp
//! cmp      := fallback (("==" | "!=" | "<" | "<=" | ">" | ">=") fallback)?
//! fallback := primary ("??" primary)*
//! primary  := literal | call | path | "(" expr ")"
//! call     := NAME "(" (expr ("," expr)*)? ")"
//! path     := NAME ("." NAME)*
//! literal  := STRING | INT | DECIMAL | "true" | "false" | "null"
//! ```
//!
//! A call names one of the fixed [`Func`]s. No arithmetic, string building, indexing, method call,
//! user function or assignment exists, and an expression holds at most [`MAX_EXPR_NODES`] nodes. The
//! result is a syntax tree whose every node kind the typed checks (`crate::types`) know.

use crate::limits::MAX_EXPR_NODES;
use crate::problem::{Code, Pos, Problem};

/// One node and where it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expr {
    pub kind: ExprKind,
    pub pos: Pos,
}

/// The node kinds: nothing else parses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprKind {
    /// Two or more operands.
    Or(Vec<Expr>),
    /// Two or more operands.
    And(Vec<Expr>),
    Not(Box<Expr>),
    Cmp(CmpOp, Box<Expr>, Box<Expr>),
    /// `a ?? b ?? c`: two or more operands, the first that is not null.
    Fallback(Vec<Expr>),
    Call(Func, Vec<Expr>),
    /// Dotted names: a root (a field, a loop variable, `data`, `brand`, `recipient`, `doc`, `loop`,
    /// `more`) and the fields after it.
    Path(Vec<String>),
    Lit(Lit),
}

/// A literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lit {
    Str(String),
    Int(i64),
    /// Exact decimal text, digits and one point.
    Decimal(String),
    Bool(bool),
    Null,
}

/// A comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    /// Whether it orders values (`<`, `<=`, `>`, `>=`), not only compares them for equality.
    #[must_use]
    pub const fn orders(self) -> bool {
        matches!(self, Self::Lt | Self::Le | Self::Gt | Self::Ge)
    }
}

/// The fixed function list (7.24 part 4), each with typed arguments (`crate::types`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    Money,
    Number,
    Percent,
    Date,
    Datetime,
    Time,
    Label,
    Name,
    T,
    Count,
    Empty,
    Upper,
    Lower,
    Truncate,
    Link,
}

impl Func {
    /// Every function, in the order the docs list them.
    pub const ALL: [Self; 15] = [
        Self::Money,
        Self::Number,
        Self::Percent,
        Self::Date,
        Self::Datetime,
        Self::Time,
        Self::Label,
        Self::Name,
        Self::T,
        Self::Count,
        Self::Empty,
        Self::Upper,
        Self::Lower,
        Self::Truncate,
        Self::Link,
    ];

    /// The name templates call it by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Money => "money",
            Self::Number => "number",
            Self::Percent => "percent",
            Self::Date => "date",
            Self::Datetime => "datetime",
            Self::Time => "time",
            Self::Label => "label",
            Self::Name => "name",
            Self::T => "t",
            Self::Count => "count",
            Self::Empty => "empty",
            Self::Upper => "upper",
            Self::Lower => "lower",
            Self::Truncate => "truncate",
            Self::Link => "link",
        }
    }

    /// The function called `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }

    /// The names, for a fix.
    #[must_use]
    pub fn names() -> String {
        Self::ALL.map(Self::name).join(", ")
    }
}

/// Most digits of an integer literal (it fits an `i64`).
const MAX_INT_DIGITS: usize = 18;
/// Most digits of a decimal literal, both sides of the point (Postgres `numeric(38, s)`).
const MAX_DECIMAL_DIGITS: usize = 38;
/// Words a name cannot be.
const KEYWORDS: [&str; 6] = ["or", "and", "not", "true", "false", "null"];

/// Parse `src`, whose first character is at `start` in its file.
///
/// # Errors
/// `ZN-E496` at the first place outside the grammar, an unknown function, or more than
/// [`MAX_EXPR_NODES`] nodes.
pub fn parse(src: &str, start: Pos) -> Result<Expr, Problem> {
    let tokens = lex(src, start)?;
    let end = end_of(src, start);
    let mut p = Parser {
        tokens,
        at: 0,
        nodes: 0,
        depth: 0,
        end,
    };
    let expr = p.expr()?;
    if let Some(t) = p.tokens.get(p.at) {
        return Err(expected(
            t.pos,
            "an operator or the end of the expression",
            &t.tok,
        ));
    }
    Ok(expr)
}

/// Parse a bare path (`z-field path`, `z-for`'s source, an include's `of`): dotted names only.
///
/// # Errors
/// `ZN-E496` when `src` is not a dotted `snake_case` path.
pub fn parse_path(src: &str, start: Pos) -> Result<Vec<String>, Problem> {
    let segments: Vec<&str> = src.split('.').collect();
    if segments
        .iter()
        .all(|s| is_snake(s) && !KEYWORDS.contains(s))
    {
        Ok(segments.into_iter().map(str::to_owned).collect())
    } else {
        Err(
            Problem::new(Code::Expr, start, format!("{src:?} is not a field path"))
                .fix("write a path as dotted snake_case names, e.g. customer.name"),
        )
    }
}

/// `[a-z][a-z0-9]*(_[a-z0-9]+)*`.
#[must_use]
pub fn is_snake(s: &str) -> bool {
    let mut parts = s.split('_');
    parts.next().is_some_and(|p| {
        p.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    }) && parts.all(|p| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Name(String),
    Str(String),
    Int(i64),
    Dec(String),
    Sym(&'static str),
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    pos: Pos,
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Name(n) => format!("{n:?}"),
        Tok::Str(_) => "a string".to_owned(),
        Tok::Int(_) | Tok::Dec(_) => "a number".to_owned(),
        Tok::Sym(s) => format!("{s:?}"),
    }
}

fn expected(pos: Pos, what: &str, got: &Tok) -> Problem {
    Problem::new(
        Code::Expr,
        pos,
        format!("expected {what}, found {}", describe(got)),
    )
    .fix("write a path, a literal, a call of a template function or a comparison")
}

fn advance(pos: &mut Pos, c: char) {
    if c == '\n' {
        pos.line += 1;
        pos.column = 1;
    } else {
        pos.column += 1;
    }
}

fn end_of(src: &str, start: Pos) -> Pos {
    let mut pos = start;
    for c in src.chars() {
        advance(&mut pos, c);
    }
    pos
}

const SYMBOLS: [&str; 11] = ["==", "!=", "<=", ">=", "??", "<", ">", "(", ")", ",", "."];

/// Characters with a meaning elsewhere that this grammar leaves out, and why.
fn refused_symbol(c: char) -> Option<&'static str> {
    match c {
        '+' | '-' | '*' | '/' | '%' => {
            Some("templates do no arithmetic: totals are stored fields or values of the data step")
        }
        '[' | ']' => Some("templates do not index: loop over a relation with z-for"),
        '=' => Some("templates do not assign: compare with =="),
        '!' => Some("negate with not"),
        '&' | '|' => Some("combine conditions with and, or"),
        '{' | '}' | '`' | '$' => {
            Some("templates do not build strings: write each value with its own z-field")
        }
        '\\' => Some("strings take no escapes"),
        _ => None,
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "one tokenizer, one arm per token kind"
)]
fn lex(src: &str, start: Pos) -> Result<Vec<Token>, Problem> {
    let mut out = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut pos = start;
    while let Some(&c) = chars.get(i) {
        let here = pos;
        if c.is_whitespace() {
            advance(&mut pos, c);
            i += 1;
            continue;
        }
        if c.is_ascii_lowercase() || c == '_' || c.is_ascii_uppercase() {
            let mut name = String::new();
            while let Some(&d) = chars.get(i) {
                if !(d.is_ascii_alphanumeric() || d == '_') {
                    break;
                }
                name.push(d);
                advance(&mut pos, d);
                i += 1;
            }
            if !is_snake(&name) {
                return Err(
                    Problem::new(Code::Expr, here, format!("{name:?} is not a name")).fix(
                        "names are snake_case: lower case letters, digits and single underscores",
                    ),
                );
            }
            out.push(Token {
                tok: Tok::Name(name),
                pos: here,
            });
            continue;
        }
        if c.is_ascii_digit() {
            let mut text = String::new();
            while let Some(&d) = chars.get(i) {
                if !(d.is_ascii_digit() || d == '.') {
                    break;
                }
                text.push(d);
                advance(&mut pos, d);
                i += 1;
            }
            out.push(Token {
                tok: number(&text, here)?,
                pos: here,
            });
            continue;
        }
        if c == '\'' || c == '"' {
            let mut text = String::new();
            advance(&mut pos, c);
            i += 1;
            loop {
                match chars.get(i) {
                    None | Some('\n' | '\r') => {
                        return Err(Problem::new(Code::Expr, here, "a string is never closed")
                            .fix(format!("end it with {c} on the same line")));
                    }
                    Some('\\') => {
                        return Err(Problem::new(Code::Expr, pos, "strings take no escapes")
                            .fix("write the text without a backslash, or use the other quote"));
                    }
                    Some(&d) if d == c => {
                        advance(&mut pos, d);
                        i += 1;
                        break;
                    }
                    Some(&d) => {
                        text.push(d);
                        advance(&mut pos, d);
                        i += 1;
                    }
                }
            }
            out.push(Token {
                tok: Tok::Str(text),
                pos: here,
            });
            continue;
        }
        let two: String = chars.iter().skip(i).take(2).collect();
        if let Some(sym) = SYMBOLS.iter().find(|s| s.len() == 2 && **s == two) {
            for d in two.chars() {
                advance(&mut pos, d);
            }
            i += 2;
            out.push(Token {
                tok: Tok::Sym(sym),
                pos: here,
            });
            continue;
        }
        let one = c.to_string();
        if let Some(sym) = SYMBOLS.iter().find(|s| s.len() == 1 && **s == one) {
            advance(&mut pos, c);
            i += 1;
            out.push(Token {
                tok: Tok::Sym(sym),
                pos: here,
            });
            continue;
        }
        let why = refused_symbol(c).unwrap_or("it is outside the template grammar");
        return Err(Problem::new(
            Code::Expr,
            here,
            format!("{c:?} has no place in an expression: {why}"),
        )
        .fix("write a path, a literal, a call of a template function or a comparison"));
    }
    Ok(out)
}

fn number(text: &str, pos: Pos) -> Result<Tok, Problem> {
    let bad = |why: &str| {
        Err(Problem::new(
            Code::Expr,
            pos,
            format!("{text:?} is not a number literal: {why}"),
        )
        .fix("write an integer (42) or a decimal with digits on both sides of one point (0.5)"))
    };
    let mut parts = text.split('.');
    let whole = parts.next().unwrap_or("");
    let frac = parts.next();
    if parts.next().is_some() {
        return bad("more than one point");
    }
    if whole.len() > 1 && whole.starts_with('0') {
        return bad("a leading zero");
    }
    match frac {
        None => {
            if whole.len() > MAX_INT_DIGITS {
                return bad("more than 18 digits");
            }
            whole
                .parse::<i64>()
                .map_or_else(|_| bad("not an integer"), |n| Ok(Tok::Int(n)))
        }
        Some("") => bad("no digit after the point"),
        Some(f) if whole.len() + f.len() > MAX_DECIMAL_DIGITS => bad("more than 38 digits"),
        Some(_) => Ok(Tok::Dec(text.to_owned())),
    }
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    nodes: usize,
    depth: usize,
    end: Pos,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn is(&self, sym: &str) -> bool {
        matches!(self.peek(), Some(Token { tok: Tok::Sym(s), .. }) if *s == sym)
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Token { tok: Tok::Name(n), .. }) if n == word)
    }

    fn here(&self) -> Pos {
        self.peek().map_or(self.end, |t| t.pos)
    }

    fn node(&mut self, kind: ExprKind, pos: Pos) -> Result<Expr, Problem> {
        self.nodes += 1;
        if self.nodes > MAX_EXPR_NODES {
            return Err(Problem::new(
                Code::Expr,
                pos,
                format!("the expression holds more than {MAX_EXPR_NODES} nodes"),
            )
            .fix("compute the value in the data step, or store it on the record"));
        }
        Ok(Expr { kind, pos })
    }

    /// A list of operands joined by `word` (`or`, `and`) or a symbol (`??`).
    fn joined(
        &mut self,
        join: &str,
        next: fn(&mut Self) -> Result<Expr, Problem>,
        make: fn(Vec<Expr>) -> ExprKind,
    ) -> Result<Expr, Problem> {
        let first = next(self)?;
        let pos = first.pos;
        let mut items = vec![first];
        while self.is_word(join) || self.is(join) {
            self.at += 1;
            items.push(next(self)?);
        }
        if items.len() == 1 {
            Ok(items.pop().unwrap_or(Expr {
                kind: ExprKind::Lit(Lit::Null),
                pos,
            }))
        } else {
            self.node(make(items), pos)
        }
    }

    fn expr(&mut self) -> Result<Expr, Problem> {
        self.depth += 1;
        if self.depth > MAX_EXPR_NODES {
            return Err(Problem::new(
                Code::Expr,
                self.here(),
                format!("the expression is nested more than {MAX_EXPR_NODES} deep"),
            )
            .fix("remove the extra parentheses"));
        }
        let out = self.joined("or", Self::and, ExprKind::Or);
        self.depth -= 1;
        out
    }

    fn and(&mut self) -> Result<Expr, Problem> {
        self.joined("and", Self::not, ExprKind::And)
    }

    fn not(&mut self) -> Result<Expr, Problem> {
        if self.is_word("not") {
            let pos = self.here();
            self.at += 1;
            self.depth += 1;
            if self.depth > MAX_EXPR_NODES {
                return Err(
                    Problem::new(Code::Expr, pos, "the expression negates too often")
                        .fix("remove the repeated not"),
                );
            }
            let inner = self.not()?;
            self.depth -= 1;
            return self.node(ExprKind::Not(Box::new(inner)), pos);
        }
        self.cmp()
    }

    fn cmp(&mut self) -> Result<Expr, Problem> {
        let left = self.fallback()?;
        let op = match self.peek() {
            Some(Token {
                tok: Tok::Sym(s), ..
            }) => match *s {
                "==" => Some(CmpOp::Eq),
                "!=" => Some(CmpOp::Ne),
                "<" => Some(CmpOp::Lt),
                "<=" => Some(CmpOp::Le),
                ">" => Some(CmpOp::Gt),
                ">=" => Some(CmpOp::Ge),
                _ => None,
            },
            _ => None,
        };
        let Some(op) = op else {
            return Ok(left);
        };
        self.at += 1;
        let right = self.fallback()?;
        if let Some(Token {
            tok: Tok::Sym(s),
            pos,
        }) = self.peek()
            && matches!(*s, "==" | "!=" | "<" | "<=" | ">" | ">=")
        {
            return Err(Problem::new(Code::Expr, *pos, "comparisons do not chain")
                .fix("join two comparisons with and"));
        }
        let pos = left.pos;
        self.node(ExprKind::Cmp(op, Box::new(left), Box::new(right)), pos)
    }

    fn fallback(&mut self) -> Result<Expr, Problem> {
        self.joined("??", Self::primary, ExprKind::Fallback)
    }

    fn primary(&mut self) -> Result<Expr, Problem> {
        let Some(token) = self.peek().cloned() else {
            return Err(
                Problem::new(Code::Expr, self.end, "the expression ends too early")
                    .fix("finish the expression"),
            );
        };
        self.at += 1;
        let pos = token.pos;
        match token.tok {
            Tok::Str(s) => self.node(ExprKind::Lit(Lit::Str(s)), pos),
            Tok::Int(n) => self.node(ExprKind::Lit(Lit::Int(n)), pos),
            Tok::Dec(d) => self.node(ExprKind::Lit(Lit::Decimal(d)), pos),
            Tok::Sym("(") => {
                let inner = self.expr()?;
                if !self.is(")") {
                    return Err(Problem::new(
                        Code::Expr,
                        self.here(),
                        "a parenthesis is never closed",
                    )
                    .fix("add )"));
                }
                self.at += 1;
                Ok(inner)
            }
            Tok::Sym(_) => Err(expected(pos, "a value", &token.tok)),
            Tok::Name(name) => match name.as_str() {
                "true" => self.node(ExprKind::Lit(Lit::Bool(true)), pos),
                "false" => self.node(ExprKind::Lit(Lit::Bool(false)), pos),
                "null" => self.node(ExprKind::Lit(Lit::Null), pos),
                "or" | "and" | "not" => Err(expected(pos, "a value", &Tok::Name(name))),
                _ if self.is("(") => self.call(&name, pos),
                _ => self.path(name, pos),
            },
        }
    }

    fn call(&mut self, name: &str, pos: Pos) -> Result<Expr, Problem> {
        let Some(func) = Func::named(name) else {
            return Err(
                Problem::new(Code::Expr, pos, format!("{name}() is no template function"))
                    .fix(format!("call one of {}", Func::names())),
            );
        };
        self.at += 1;
        let mut args = Vec::new();
        if self.is(")") {
            self.at += 1;
        } else {
            loop {
                args.push(self.expr()?);
                if self.is(",") {
                    self.at += 1;
                } else if self.is(")") {
                    self.at += 1;
                    break;
                } else {
                    return Err(Problem::new(
                        Code::Expr,
                        self.here(),
                        format!("the call of {name}() is never closed"),
                    )
                    .fix("separate arguments with , and end the call with )"));
                }
            }
        }
        self.node(ExprKind::Call(func, args), pos)
    }

    fn path(&mut self, first: String, pos: Pos) -> Result<Expr, Problem> {
        let mut segments = vec![first];
        while self.is(".") {
            self.at += 1;
            match self.peek().cloned() {
                Some(Token {
                    tok: Tok::Name(n),
                    pos: at,
                }) => {
                    if KEYWORDS.contains(&n.as_str()) {
                        return Err(expected(at, "a field name", &Tok::Name(n)));
                    }
                    self.at += 1;
                    segments.push(n);
                }
                Some(t) => return Err(expected(t.pos, "a field name", &t.tok)),
                None => {
                    return Err(
                        Problem::new(Code::Expr, self.end, "a path ends with a point")
                            .fix("name the field after the point"),
                    );
                }
            }
        }
        if self.is("(") {
            return Err(Problem::new(
                Code::Expr,
                pos,
                format!("{} is called like a method", segments.join(".")),
            )
            .fix(format!(
                "templates have no methods: call one of {} with the path as its argument",
                Func::names()
            )));
        }
        self.node(ExprKind::Path(segments), pos)
    }
}

#[cfg(test)]
mod tests;
