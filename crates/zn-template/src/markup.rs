//! The markup reader (docs/decisions.md 7.24 part 4, "Markup"): UTF-8, well formed, every element
//! closed or self-closed, attribute values in double quotes, the five named entities and numeric
//! ones, comments dropped; no doctype, processing instruction or CDATA. It knows no element: which
//! elements and attributes a template may hold is the checker's allowlist (`crate::tree`). The
//! reader never recurses, and it stops at [`MAX_TEMPLATE_BYTES`], [`MAX_TEMPLATE_NODES`] and
//! [`MAX_TEMPLATE_DEPTH`].

use crate::limits::{MAX_TEMPLATE_BYTES, MAX_TEMPLATE_DEPTH, MAX_TEMPLATE_NODES};
use crate::problem::{Code, Pos, Problem};

/// One attribute, its value with entities decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub name: String,
    pub value: String,
    /// Where its name starts.
    pub pos: Pos,
    /// Where its value starts (after the opening quote), for expression positions.
    pub value_pos: Pos,
}

/// One element and what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<Attr>,
    pub children: Vec<Node>,
    /// Where its `<` is.
    pub pos: Pos,
}

impl Element {
    /// The attribute `name`, when present.
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

/// A node of a template: an element or a run of text (entities decoded, comments dropped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Element(Element),
    Text { text: String, pos: Pos },
}

impl Node {
    /// Whether this is text of white space only (kept, but never content).
    #[must_use]
    pub fn is_blank(&self) -> bool {
        matches!(self, Self::Text { text, .. } if text.chars().all(char::is_whitespace))
    }
}

/// Read `src` into its top-level nodes.
///
/// # Errors
/// `ZN-E495` at the first place the text is not well formed or passes a contract constant.
pub fn parse(src: &str) -> Result<Vec<Node>, Problem> {
    if src.len() > MAX_TEMPLATE_BYTES {
        return Err(Problem::new(
            Code::Markup,
            None,
            format!(
                "the template is {} bytes, over the {MAX_TEMPLATE_BYTES} one template may hold",
                src.len()
            ),
        )
        .fix("split it into partials (partials/<name>.html) and include them"));
    }
    Reader::new(src).run()
}

/// An open element while its children are read.
struct Open {
    element: Element,
}

struct Reader<'a> {
    src: &'a str,
    at: usize,
    pos: Pos,
    nodes: usize,
    stack: Vec<Open>,
    top: Vec<Node>,
    text: String,
    text_pos: Pos,
}

fn bad(pos: Pos, message: impl Into<String>) -> Problem {
    Problem::new(Code::Markup, pos, message)
}

/// A character no template may hold: C0 and C1 controls other than tab, line feed and carriage
/// return, DEL, the byte order mark, noncharacters and the bidirectional controls (which could make
/// the source read differently from what it does).
fn refused_char(c: char) -> Option<&'static str> {
    match c {
        '\t' | '\n' | '\r' => None,
        '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' => Some("a control character"),
        '\u{feff}' => Some("a byte order mark"),
        '\u{fffe}' | '\u{ffff}' => Some("a noncharacter"),
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => Some("a bidirectional control"),
        _ => None,
    }
}

/// `[a-z][a-z0-9]*(-[a-z0-9]+)*`, optionally led by `:` when `dynamic` is allowed.
fn is_name(name: &str, dynamic: bool) -> bool {
    let body = if dynamic {
        name.strip_prefix(':').unwrap_or(name)
    } else {
        name
    };
    let mut parts = body.split('-');
    let first_ok = parts.next().is_some_and(|p| {
        p.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    });
    first_ok
        && parts.all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

impl<'a> Reader<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            at: 0,
            pos: Pos::START,
            nodes: 0,
            stack: Vec::new(),
            top: Vec::new(),
            text: String::new(),
            text_pos: Pos::START,
        }
    }

    fn rest(&self) -> &'a str {
        self.src.get(self.at..).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// Take one character, checked, keeping the place.
    fn bump(&mut self) -> Result<Option<char>, Problem> {
        let Some(c) = self.peek() else {
            return Ok(None);
        };
        if let Some(what) = refused_char(c) {
            return Err(bad(
                self.pos,
                format!("the template holds {what} (U+{:04X})", u32::from(c)),
            )
            .fix("remove it; use dir=\"rtl\" on an element for right-to-left text"));
        }
        self.at += c.len_utf8();
        if c == '\n' {
            self.pos.line += 1;
            self.pos.column = 1;
        } else {
            self.pos.column += 1;
        }
        Ok(Some(c))
    }

    fn eat(&mut self, s: &str) -> Result<bool, Problem> {
        if self.rest().starts_with(s) {
            for _ in s.chars() {
                self.bump()?;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn skip_space(&mut self) -> Result<bool, Problem> {
        let mut any = false;
        while self
            .peek()
            .is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
        {
            self.bump()?;
            any = true;
        }
        Ok(any)
    }

    fn count(&mut self, pos: Pos) -> Result<(), Problem> {
        self.nodes += 1;
        if self.nodes > MAX_TEMPLATE_NODES {
            return Err(bad(
                pos,
                format!("the template holds more than {MAX_TEMPLATE_NODES} elements and texts"),
            )
            .fix("split it into partials and include them"));
        }
        Ok(())
    }

    fn push(&mut self, node: Node) {
        match self.stack.last_mut() {
            Some(open) => open.element.children.push(node),
            None => self.top.push(node),
        }
    }

    fn flush_text(&mut self) -> Result<(), Problem> {
        if !self.text.is_empty() {
            let text = std::mem::take(&mut self.text);
            let pos = self.text_pos;
            self.count(pos)?;
            self.push(Node::Text { text, pos });
        }
        Ok(())
    }

    fn run(mut self) -> Result<Vec<Node>, Problem> {
        while let Some(c) = self.peek() {
            if c == '<' {
                self.flush_text()?;
                self.markup()?;
            } else {
                if self.text.is_empty() {
                    self.text_pos = self.pos;
                }
                if c == '&' {
                    let decoded = self.entity()?;
                    self.text.push(decoded);
                } else {
                    self.bump()?;
                    self.text.push(c);
                }
            }
        }
        self.flush_text()?;
        if let Some(open) = self.stack.last() {
            return Err(bad(
                open.element.pos,
                format!("<{}> is never closed", open.element.name),
            )
            .fix(format!(
                "close it with </{}>, or self-close it: <{} ... />",
                open.element.name, open.element.name
            )));
        }
        Ok(self.top)
    }

    /// At `<`: a comment, a closing tag or an element.
    fn markup(&mut self) -> Result<(), Problem> {
        let start = self.pos;
        if self.eat("<!--")? {
            return self.comment(start);
        }
        if self.rest().starts_with("<!") || self.rest().starts_with("<?") {
            return Err(bad(
                start,
                "a doctype, CDATA section or processing instruction has no place in a template",
            )
            .fix("remove it: a template is a fragment of elements and text"));
        }
        self.bump()?;
        if self.eat("/")? {
            return self.close(start);
        }
        let name = self.name(false)?;
        if !is_name(&name, false) {
            return Err(bad(start, format!("<{name}> is not an element name"))
                .fix("write element names in lower case letters, digits and single hyphens"));
        }
        let mut element = Element {
            name,
            attrs: Vec::new(),
            children: Vec::new(),
            pos: start,
        };
        loop {
            let spaced = self.skip_space()?;
            if self.eat("/>")? {
                self.count(start)?;
                if self.stack.len() + 1 > MAX_TEMPLATE_DEPTH {
                    return Err(depth(start));
                }
                self.push(Node::Element(element));
                return Ok(());
            }
            if self.eat(">")? {
                self.count(start)?;
                if self.stack.len() + 1 > MAX_TEMPLATE_DEPTH {
                    return Err(depth(start));
                }
                self.stack.push(Open { element });
                return Ok(());
            }
            if self.peek().is_none() {
                return Err(bad(start, format!("<{}> is cut off", element.name))
                    .fix("end the tag with > or />"));
            }
            if !spaced {
                return Err(bad(self.pos, "attributes are separated by white space")
                    .fix("put a space before each attribute"));
            }
            let attr = self.attr()?;
            if element.attr(&attr.name).is_some() {
                return Err(bad(attr.pos, format!("{} is given twice", attr.name))
                    .fix("give each attribute once"));
            }
            element.attrs.push(attr);
        }
    }

    fn comment(&mut self, start: Pos) -> Result<(), Problem> {
        loop {
            if self.eat("-->")? {
                return Ok(());
            }
            if self.rest().starts_with("--") {
                return Err(bad(self.pos, "a comment holds \"--\"")
                    .fix("remove the double hyphen inside the comment"));
            }
            if self.bump()?.is_none() {
                return Err(bad(start, "a comment is never closed").fix("end it with -->"));
            }
        }
    }

    fn close(&mut self, start: Pos) -> Result<(), Problem> {
        let name = self.name(false)?;
        self.skip_space()?;
        if !self.eat(">")? {
            return Err(bad(start, format!("</{name} is cut off")).fix("end it with >"));
        }
        match self.stack.pop() {
            Some(open) if open.element.name == name => {
                self.push(Node::Element(open.element));
                Ok(())
            }
            Some(open) => Err(bad(
                start,
                format!(
                    "</{name}> closes <{}>, opened at {}",
                    open.element.name, open.element.pos
                ),
            )
            .fix(format!("close <{}> first", open.element.name))),
            None => Err(bad(start, format!("</{name}> closes no element"))
                .fix("remove it, or open the element first")),
        }
    }

    /// The characters of a name, unchecked.
    fn name(&mut self, dynamic: bool) -> Result<String, Problem> {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            let ok = c.is_ascii_alphanumeric()
                || c == '-'
                || c == '_'
                || (dynamic && c == ':' && out.is_empty());
            if !ok {
                break;
            }
            self.bump()?;
            out.push(c);
        }
        Ok(out)
    }

    fn attr(&mut self) -> Result<Attr, Problem> {
        let pos = self.pos;
        let name = self.name(true)?;
        if name.is_empty() {
            return Err(bad(pos, "expected an attribute name, > or />")
                .fix("write attributes as name=\"value\""));
        }
        if !is_name(&name, true) {
            return Err(bad(pos, format!("{name} is not an attribute name"))
                .fix("write attribute names in lower case letters, digits and single hyphens"));
        }
        self.skip_space()?;
        if !self.eat("=")? {
            return Err(bad(pos, format!("{name} has no value")).fix(format!(
                "write {name}=\"...\"; a flag is written {name}=\"true\""
            )));
        }
        self.skip_space()?;
        if !self.eat("\"")? {
            return Err(bad(
                self.pos,
                format!("the value of {name} is not in double quotes"),
            )
            .fix(format!("write {name}=\"...\"")));
        }
        let value_pos = self.pos;
        let mut value = String::new();
        loop {
            match self.peek() {
                None => {
                    return Err(
                        bad(value_pos, format!("the value of {name} is never closed"))
                            .fix("end it with \""),
                    );
                }
                Some('"') => {
                    self.bump()?;
                    break;
                }
                Some('<') => {
                    return Err(bad(self.pos, format!("the value of {name} holds <"))
                        .fix("write it as &lt;"));
                }
                Some('&') => {
                    let c = self.entity()?;
                    value.push(c);
                }
                Some(c) => {
                    self.bump()?;
                    value.push(c);
                }
            }
        }
        Ok(Attr {
            name,
            value,
            pos,
            value_pos,
        })
    }

    /// At `&`: one of the five named entities or a numeric one, decoded.
    fn entity(&mut self) -> Result<char, Problem> {
        let start = self.pos;
        self.bump()?;
        let mut body = String::new();
        loop {
            match self.peek() {
                Some(';') => {
                    self.bump()?;
                    break;
                }
                Some(c) if c.is_ascii_alphanumeric() || c == '#' => {
                    if body.len() >= 10 {
                        return Err(unknown_entity(start));
                    }
                    self.bump()?;
                    body.push(c);
                }
                _ => return Err(unknown_entity(start)),
            }
        }
        let decoded = match body.as_str() {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => numeric(&body),
        };
        match decoded {
            Some(c) if refused_char(c).is_none() && c != '\0' => Ok(c),
            Some(_) => Err(bad(
                start,
                format!("&{body}; is a character no template may hold"),
            )
            .fix("remove it")),
            None => Err(unknown_entity(start)),
        }
    }
}

fn numeric(body: &str) -> Option<char> {
    let n = if let Some(hex) = body.strip_prefix("#x") {
        if hex.is_empty() || hex.len() > 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()?
    } else {
        let dec = body.strip_prefix('#')?;
        if dec.is_empty() || dec.len() > 7 || !dec.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        dec.parse::<u32>().ok()?
    };
    char::from_u32(n)
}

fn unknown_entity(pos: Pos) -> Problem {
    bad(pos, "& starts no entity a template knows").fix(
        "write & as &amp;; the named entities are &amp; &lt; &gt; &quot; &apos;, and &#n; or &#xh; for others",
    )
}

fn depth(pos: Pos) -> Problem {
    bad(
        pos,
        format!("elements are nested more than {MAX_TEMPLATE_DEPTH} deep"),
    )
    .fix("flatten the markup, or move a part into a partial")
}

#[cfg(test)]
mod tests;
