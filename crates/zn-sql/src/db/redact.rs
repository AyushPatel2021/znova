//! Hiding the password of a connection string, so configuration can be logged.

/// The connection string with any password replaced by `***`, in both the `key=value` form
/// (`password=...`, quoted or not) and the URL form (`postgresql://user:secret@host`).
pub(crate) fn redact_password(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let (authority, tail) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let authority = match authority.rsplit_once('@') {
            Some((user_info, host)) => match user_info.split_once(':') {
                Some((user, _)) => format!("{user}:***@{host}"),
                None => authority.to_owned(),
            },
            None => authority.to_owned(),
        };
        return format!("{scheme}://{authority}{}", redact_key_value(tail));
    }
    redact_key_value(url)
}

/// Replaces the value of every `password` key (`password=x`, `password = 'x y'`, `?password=x&`).
fn redact_key_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find("password") {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        out.push_str("password");
        let after = &from["password".len()..];
        let Some(value) = after.trim_start().strip_prefix('=') else {
            rest = after;
            continue;
        };
        out.push_str("=***");
        let value = value.trim_start();
        let end = match value.strip_prefix('\'') {
            Some(quoted) => quoted_end(quoted).map_or(value.len(), |i| i + 2),
            None => value.find([' ', '&']).unwrap_or(value.len()),
        };
        rest = &value[end..];
    }
    out.push_str(rest);
    out
}

/// Byte index of the quote closing a quoted value (backslash escapes the next character).
fn quoted_end(quoted: &str) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in quoted.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '\'' {
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_hidden() {
        let cases = [
            (
                "host=h user=u password=secret dbname=d",
                "host=h user=u password=*** dbname=d",
            ),
            (
                r"host=h password = 'se cr\'et' x=1",
                "host=h password=*** x=1",
            ),
            ("host=h password='unterminated", "host=h password=***"),
            (
                "postgresql://u:secret@h:5/db?sslmode=x",
                "postgresql://u:***@h:5/db?sslmode=x",
            ),
            (
                "postgresql://u@h/db?password=secret&a=b",
                "postgresql://u@h/db?password=***&a=b",
            ),
            ("postgresql://h/db", "postgresql://h/db"),
            ("host=h passwordless=1", "host=h passwordless=1"),
            ("host=h", "host=h"),
        ];
        for (url, want) in cases {
            assert_eq!(redact_password(url), want, "{url}");
        }
    }
}
