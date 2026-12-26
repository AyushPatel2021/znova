//! A mail's stylesheet, checked by an allowlist over its parsed rules, never a text scan
//! (docs/decisions.md 7.24 part 5, "Mail CSS"). Selectors are element names, classes and ids joined by
//! the descendant and child combinators; properties come from a fixed list; values are colours,
//! lengths, percentages, numbers, keywords, `rgb()`/`rgba()` of numbers and the brand's variables.
//! Refused: `url(...)` and every other function, every at-rule, escapes, `!important`, attribute and
//! pseudo selectors. Comments are blanked by the reader first (their characters turn into spaces, line
//! breaks kept), so a comment can neither hide a token nor join two.

use std::collections::BTreeSet;

use crate::limits::MAX_CSS_BYTES;
use crate::problem::{Code, Pos, Problem};
use crate::tree::HTML_ELEMENTS;

/// The properties a mail's stylesheet may set.
pub const PROPERTIES: [&str; 43] = [
    "background",
    "background-color",
    "border",
    "border-bottom",
    "border-collapse",
    "border-color",
    "border-left",
    "border-radius",
    "border-right",
    "border-spacing",
    "border-style",
    "border-top",
    "border-width",
    "color",
    "display",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "height",
    "letter-spacing",
    "line-height",
    "margin",
    "margin-bottom",
    "margin-left",
    "margin-right",
    "margin-top",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "padding",
    "padding-bottom",
    "padding-left",
    "padding-right",
    "padding-top",
    "text-align",
    "text-decoration",
    "text-indent",
    "text-transform",
    "vertical-align",
    "white-space",
    "width",
];

/// The values of `display`.
pub const DISPLAY: [&str; 13] = [
    "block",
    "inline",
    "inline-block",
    "none",
    "table",
    "table-caption",
    "table-cell",
    "table-column",
    "table-column-group",
    "table-footer-group",
    "table-header-group",
    "table-row",
    "table-row-group",
];

/// The brand's colours a stylesheet may name as `var(--z-brand-...)`; the sender fills them from the
/// brand capability after they parse as six-digit hex colours, else from the theme (7.24 part 6).
pub const BRAND_VARS: [&str; 3] = ["--z-brand-accent", "--z-brand-color", "--z-brand-muted"];

/// Length units a value may carry.
const UNITS: [&str; 5] = ["rem", "px", "em", "pt", "%"];

/// What a checked stylesheet defines, for the template's `class` names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Css {
    pub classes: BTreeSet<String>,
}

/// Check a mail's stylesheet.
///
/// # Errors
/// `ZN-E495` at the first construct outside the allowlist, or past [`MAX_CSS_BYTES`].
pub fn check(src: &str) -> Result<Css, Problem> {
    if src.len() > MAX_CSS_BYTES {
        return Err(Problem::new(
            Code::Markup,
            None,
            format!(
                "the stylesheet is {} bytes, over the {MAX_CSS_BYTES} a mail's may hold",
                src.len()
            ),
        )
        .fix("remove rules the body does not use"));
    }
    let text = blank_comments(src)?;
    let chars: Vec<char> = text.chars().collect();
    let mut r = Rules {
        chars,
        at: 0,
        pos: Pos::START,
        css: Css::default(),
    };
    r.run()?;
    Ok(r.css)
}

fn bad(pos: Pos, message: impl Into<String>, fix: &str) -> Problem {
    Problem::new(Code::Markup, pos, message).fix(fix)
}

/// Comments turned into spaces (line breaks kept, so places stay true).
fn blank_comments(src: &str) -> Result<String, Problem> {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    let mut pos = Pos::START;
    while let Some(open) = rest.find("/*") {
        let (before, after) = rest.split_at(open);
        out.push_str(before);
        for c in before.chars() {
            step(&mut pos, c);
        }
        let Some(close) = after.get(2..).and_then(|a| a.find("*/")) else {
            return Err(bad(pos, "a comment is never closed", "end it with */"));
        };
        let comment = after.get(..close + 4).unwrap_or(after);
        for c in comment.chars() {
            out.push(if c == '\n' { '\n' } else { ' ' });
            step(&mut pos, c);
        }
        rest = after.get(close + 4..).unwrap_or("");
    }
    out.push_str(rest);
    Ok(out)
}

fn step(pos: &mut Pos, c: char) {
    if c == '\n' {
        pos.line += 1;
        pos.column = 1;
    } else {
        pos.column += 1;
    }
}

struct Rules {
    chars: Vec<char>,
    at: usize,
    pos: Pos,
    css: Css,
}

impl Rules {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn bump(&mut self) -> Result<Option<char>, Problem> {
        let Some(c) = self.peek() else {
            return Ok(None);
        };
        match c {
            '\\' => {
                return Err(bad(
                    self.pos,
                    "the stylesheet holds an escape",
                    "write the characters themselves; CSS escapes are refused",
                ));
            }
            '@' => {
                return Err(bad(
                    self.pos,
                    "at-rules (@import, @font-face, @media, ...) are refused in mail",
                    "remove it: mail fetches nothing and its styles are inlined at send",
                ));
            }
            '\t' | '\n' | '\r' => {}
            _ if c.is_control() => {
                return Err(bad(
                    self.pos,
                    "the stylesheet holds a control character",
                    "remove it",
                ));
            }
            _ => {}
        }
        self.at += 1;
        step(&mut self.pos, c);
        Ok(Some(c))
    }

    fn space(&mut self) -> Result<(), Problem> {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump()?;
        }
        Ok(())
    }

    /// Characters up to (not including) the first of `stops`, with the place they start.
    fn until(&mut self, stops: &[char]) -> Result<(String, Pos), Problem> {
        let start = self.pos;
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if stops.contains(&c) {
                break;
            }
            self.bump()?;
            out.push(c);
        }
        Ok((out, start))
    }

    fn run(&mut self) -> Result<(), Problem> {
        loop {
            self.space()?;
            if self.peek().is_none() {
                return Ok(());
            }
            let (selectors, at) = self.until(&['{', '}', ';'])?;
            if self.peek() != Some('{') {
                return Err(bad(
                    at,
                    "a rule has no { ... } block",
                    "write rules as selector { property: value; }",
                ));
            }
            self.bump()?;
            self.selectors(&selectors, at)?;
            let (body, body_at) = self.until(&['}', '{'])?;
            if self.peek() != Some('}') {
                return Err(bad(
                    body_at,
                    "a rule's block is never closed",
                    "end it with }; blocks do not nest",
                ));
            }
            self.bump()?;
            declarations(&body, body_at)?;
        }
    }

    fn selectors(&mut self, text: &str, at: Pos) -> Result<(), Problem> {
        for selector in text.split(',') {
            let selector = selector.trim();
            if selector.is_empty() {
                return Err(bad(
                    at,
                    "a rule has an empty selector",
                    "name an element, a .class or an #id",
                ));
            }
            let spaced = selector.replace('>', " > ");
            let mut want_compound = true;
            for part in spaced.split_whitespace() {
                if part == ">" {
                    if want_compound {
                        return Err(bad(
                            at,
                            format!("{selector:?} has a > with nothing before it"),
                            "write parent > child",
                        ));
                    }
                    want_compound = true;
                    continue;
                }
                compound(part, selector, at, &mut self.css)?;
                want_compound = false;
            }
            if want_compound {
                return Err(bad(
                    at,
                    format!("{selector:?} ends with >"),
                    "write parent > child",
                ));
            }
        }
        Ok(())
    }
}

/// `element`, `.class`, `#id` or `element.class#id...`.
fn compound(part: &str, selector: &str, at: Pos, css: &mut Css) -> Result<(), Problem> {
    let fix = "select elements, .classes and #ids, joined by spaces or >";
    let split: Vec<usize> = part.match_indices(['.', '#']).map(|(i, _)| i).collect();
    let head_end = split.first().copied().unwrap_or(part.len());
    let head = part.get(..head_end).unwrap_or("");
    if !head.is_empty() && !HTML_ELEMENTS.contains(&head) {
        return Err(bad(
            at,
            format!("{selector:?} selects {head:?}, which no mail body holds"),
            fix,
        ));
    }
    let mut starts = split.clone();
    starts.push(part.len());
    for pair in starts.windows(2) {
        let (Some(&from), Some(&to)) = (pair.first(), pair.get(1)) else {
            continue;
        };
        let mark = part.get(from..=from).unwrap_or("");
        let name = part.get(from + 1..to).unwrap_or("");
        if !is_ident(name) {
            return Err(bad(
                at,
                format!("{selector:?} holds {mark}{name:?}, which is not a class or id name"),
                fix,
            ));
        }
        if mark == "." {
            css.classes.insert(name.to_owned());
        }
    }
    if head.is_empty() && split.is_empty() {
        return Err(bad(
            at,
            format!("{selector:?} is not a selector this allowlist knows"),
            fix,
        ));
    }
    Ok(())
}

/// `[a-z][a-z0-9_-]*`: a class or id name.
fn is_ident(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn declarations(body: &str, at: Pos) -> Result<(), Problem> {
    for decl in body.split(';') {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        let Some((prop, value)) = decl.split_once(':') else {
            return Err(bad(
                at,
                format!("{decl:?} is not property: value"),
                "write property: value;",
            ));
        };
        let prop = prop.trim();
        let value = value.trim();
        if !PROPERTIES.contains(&prop) {
            return Err(bad(
                at,
                format!("{prop:?} is not a property mail may set"),
                &format!("use one of {}", PROPERTIES.join(", ")),
            ));
        }
        if value.is_empty() {
            return Err(bad(at, format!("{prop} has no value"), "give it a value"));
        }
        if value.contains('!') {
            return Err(bad(
                at,
                format!("{prop} is marked !important"),
                "remove !important",
            ));
        }
        self::value(prop, value, at)?;
    }
    Ok(())
}

fn value(prop: &str, value: &str, at: Pos) -> Result<(), Problem> {
    let tokens = tokens(value, prop == "font-family").map_err(|why| {
        bad(
            at,
            format!("the value of {prop}: {why}"),
            "use colours, lengths, percentages, numbers and keywords",
        )
    })?;
    if prop == "display" {
        return match tokens.as_slice() {
            [Token::Word(w)] if DISPLAY.contains(&w.as_str()) => Ok(()),
            _ => Err(bad(
                at,
                format!("display: {value} is not a display mail may use"),
                &format!("use one of {}", DISPLAY.join(", ")),
            )),
        };
    }
    if prop == "background" && !matches!(tokens.as_slice(), [Token::Colour | Token::Word(_)]) {
        return Err(bad(
            at,
            "a background is one colour in mail",
            "write background: #f4f4f4, or use background-color",
        ));
    }
    for t in &tokens {
        if matches!(t, Token::Text) && prop != "font-family" {
            return Err(bad(
                at,
                format!("{prop} holds a quoted string"),
                "only font-family names a font in quotes",
            ));
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Number,
    Colour,
    Text,
}

/// The value split into its tokens, each checked.
fn tokens(value: &str, font: bool) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let chars: Vec<char> = value.chars().collect();
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if c.is_whitespace() || c == ',' || c == '/' {
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            let end = chars
                .iter()
                .skip(i + 1)
                .position(|&d| d == c)
                .ok_or("a string is never closed")?;
            let inner: String = chars.iter().skip(i + 1).take(end).collect();
            if inner.is_empty()
                || !inner
                    .chars()
                    .all(|d| d.is_ascii_alphanumeric() || d == ' ' || d == '-')
            {
                return Err(format!("{inner:?} is not a font family name"));
            }
            out.push(Token::Text);
            i += end + 2;
            continue;
        }
        let start = i;
        while chars
            .get(i)
            .is_some_and(|&d| !(d.is_whitespace() || d == ',' || d == '(' || d == '/'))
        {
            i += 1;
        }
        let word: String = chars
            .get(start..i)
            .map_or_else(String::new, |s| s.iter().collect());
        if chars.get(i) == Some(&'(') {
            let close = chars
                .iter()
                .skip(i)
                .position(|&d| d == ')')
                .ok_or("a function is never closed")?;
            let args: String = chars.iter().skip(i + 1).take(close - 1).collect();
            function(&word, &args)?;
            out.push(Token::Colour);
            i += close + 1;
            continue;
        }
        out.push(word_token(&word, font)?);
    }
    if out.is_empty() {
        return Err("it is empty".to_owned());
    }
    Ok(out)
}

/// A colour, a number or a keyword; a font family name may also be capitalised (`Arial`).
fn word_token(word: &str, font: bool) -> Result<Token, String> {
    if let Some(hex) = word.strip_prefix('#') {
        return if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            Ok(Token::Colour)
        } else {
            Err(format!("{word:?} is not a hex colour"))
        };
    }
    if is_number(word) {
        return Ok(Token::Number);
    }
    let keyword = word.split('-').all(|p| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || (font && c.is_ascii_alphanumeric()))
    });
    if keyword {
        Ok(Token::Word(word.to_owned()))
    } else {
        Err(format!(
            "{word:?} is not a colour, length, number or keyword"
        ))
    }
}

/// `-?(\d+|\d*\.\d+)` with an optional unit.
fn is_number(word: &str) -> bool {
    let body = word.strip_prefix('-').unwrap_or(word);
    let digits = UNITS
        .iter()
        .find_map(|u| body.strip_suffix(u))
        .unwrap_or(body);
    let mut parts = digits.split('.');
    let whole = parts.next().unwrap_or("");
    let frac = parts.next();
    parts.next().is_none()
        && whole.chars().all(|c| c.is_ascii_digit())
        && match frac {
            None => !whole.is_empty(),
            Some(f) => !f.is_empty() && f.chars().all(|c| c.is_ascii_digit()),
        }
}

/// `rgb(...)` and `rgba(...)` of numbers, or `var(--z-brand-...)`; every other function is refused.
fn function(name: &str, args: &str) -> Result<(), String> {
    match name {
        "rgb" | "rgba" => {
            let parts: Vec<&str> = args
                .split([',', ' ', '/'])
                .filter(|p| !p.is_empty())
                .collect();
            if (3..=4).contains(&parts.len()) && parts.iter().all(|p| is_number(p)) {
                Ok(())
            } else {
                Err(format!("{name}({args}) is not a colour of numbers"))
            }
        }
        "var" if BRAND_VARS.contains(&args.trim()) => Ok(()),
        "var" => Err(format!(
            "var({args}) is not a brand colour; use one of {}",
            BRAND_VARS.join(", ")
        )),
        _ => Err(format!(
            "{name}() is refused: mail fetches nothing and computes no style"
        )),
    }
}

#[cfg(test)]
mod tests;
