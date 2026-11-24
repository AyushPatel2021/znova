//! The line of a JSON pointer's value in a JSON text: a small scanner over the text as written (the
//! parsed `serde_json::Value` has no positions). An object member is found at the line of its key.

/// The line (from 1) where the value at `segments` starts in `text`; `None` when the text is not
/// JSON or has no such value.
#[must_use]
pub fn line_of(text: &str, segments: &[String]) -> Option<u32> {
    let mut s = Scanner {
        bytes: text.as_bytes(),
        at: 0,
        line: 1,
    };
    s.value(Some(segments)).ok().flatten()
}

struct Scanner<'a> {
    bytes: &'a [u8],
    at: usize,
    line: u32,
}

/// The text is not JSON.
struct Malformed;

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.at += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }

    fn space(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.bump();
        }
    }

    fn expect(&mut self, b: u8) -> Result<(), Malformed> {
        self.space();
        if self.bump() == Some(b) {
            Ok(())
        } else {
            Err(Malformed)
        }
    }

    /// Reads one value. With `path`, returns the line of the value it leads to (the value itself
    /// when it is empty); without, skips it.
    fn value(&mut self, path: Option<&[String]>) -> Result<Option<u32>, Malformed> {
        self.space();
        if let Some([]) = path {
            let line = self.line;
            self.value(None)?;
            return Ok(Some(line));
        }
        match self.peek().ok_or(Malformed)? {
            b'{' => self.object(path),
            b'[' => self.array(path),
            b'"' => self.string().map(|_| None),
            _ => {
                while self
                    .peek()
                    .is_some_and(|b| !matches!(b, b',' | b'}' | b']') && !b.is_ascii_whitespace())
                {
                    self.bump();
                }
                Ok(None)
            }
        }
    }

    fn object(&mut self, path: Option<&[String]>) -> Result<Option<u32>, Malformed> {
        self.expect(b'{')?;
        let mut found = None;
        self.space();
        if self.peek() == Some(b'}') {
            self.bump();
            return Ok(None);
        }
        loop {
            self.space();
            let line = self.line;
            let key = self.string()?;
            self.expect(b':')?;
            let inner = match path {
                Some([head, rest @ ..]) if found.is_none() && *head == key => {
                    if rest.is_empty() {
                        self.value(None)?;
                        Some(line)
                    } else {
                        self.value(Some(rest))?
                    }
                }
                _ => self.value(None)?,
            };
            found = found.or(inner);
            self.space();
            match self.bump() {
                Some(b',') => {}
                Some(b'}') => return Ok(found),
                _ => return Err(Malformed),
            }
        }
    }

    fn array(&mut self, path: Option<&[String]>) -> Result<Option<u32>, Malformed> {
        self.expect(b'[')?;
        let mut found = None;
        self.space();
        if self.peek() == Some(b']') {
            self.bump();
            return Ok(None);
        }
        let wanted = match path {
            Some([head, rest @ ..]) => head.parse::<usize>().ok().map(|i| (i, rest)),
            _ => None,
        };
        let mut i = 0usize;
        loop {
            let inner = match wanted {
                Some((w, rest)) if w == i => self.value(Some(rest))?,
                _ => self.value(None)?,
            };
            found = found.or(inner);
            i += 1;
            self.space();
            match self.bump() {
                Some(b',') => {}
                Some(b']') => return Ok(found),
                _ => return Err(Malformed),
            }
        }
    }

    /// A string, unescaped only as far as matching keys needs (`\"` and `\\`; keys are names).
    fn string(&mut self) -> Result<String, Malformed> {
        self.space();
        if self.bump() != Some(b'"') {
            return Err(Malformed);
        }
        let mut out = Vec::new();
        loop {
            match self.bump().ok_or(Malformed)? {
                b'"' => return String::from_utf8(out).map_err(|_| Malformed),
                b'\\' => out.push(self.bump().ok_or(Malformed)?),
                b => out.push(b),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "{\n  \"format\": 1,\n  \"module\": {\"name\": \"m\"},\n  \"models\": [\n    {\n      \"id\": \"m:a\",\n      \"fields\": [\n        {\"name\": \"x\"},\n        {\n          \"name\": \"y\",\n          \"pii\": true\n        }\n      ]\n    }\n  ],\n  \"e\": [], \"o\": {}, \"s\": \"a\\\"b\"\n}\n";

    fn at(pointer: &[&str]) -> Option<u32> {
        let segments: Vec<String> = pointer.iter().map(|&s| s.to_owned()).collect();
        line_of(TEXT, &segments)
    }

    #[test]
    fn members_at_their_key_and_items_at_their_start() {
        assert_eq!(at(&[]), Some(1));
        assert_eq!(at(&["format"]), Some(2));
        assert_eq!(at(&["module", "name"]), Some(3));
        assert_eq!(at(&["models"]), Some(4));
        assert_eq!(at(&["models", "0"]), Some(5));
        assert_eq!(at(&["models", "0", "fields", "0"]), Some(8));
        assert_eq!(at(&["models", "0", "fields", "1"]), Some(9));
        assert_eq!(at(&["models", "0", "fields", "1", "pii"]), Some(11));
        assert_eq!(at(&["s"]), Some(16));
    }

    #[test]
    fn missing_values_and_bad_text_find_nothing() {
        assert_eq!(at(&["models", "1"]), None);
        assert_eq!(at(&["models", "x"]), None);
        assert_eq!(at(&["nothing"]), None);
        assert_eq!(at(&["e", "0"]), None);
        assert_eq!(at(&["o", "k"]), None);
        assert_eq!(at(&["format", "k"]), None);
        for bad in [
            "",
            "{",
            "{\"a\" 1}",
            "{\"a\": 1 2}",
            "[1 2]",
            "{1: 2}",
            "\"open",
        ] {
            assert_eq!(line_of(bad, &["a".to_owned()]), None, "{bad}");
        }
    }
}
