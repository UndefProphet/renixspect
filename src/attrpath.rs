//! Nix attribute paths: a path is a list of segments (attribute names, or
//! decimal list indices as strings). Parsing/formatting for goto mode,
//! the repl, bookmarks and the breadcrumb display.

/// Parse `a.b."c.d"[0].e` (an optional leading `.` is allowed) into segments.
/// Returns `None` if the whole string is not a plain attribute path.
pub fn parse_path(input: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    let mut segments = Vec::new();
    let mut first = true;
    while i < chars.len() {
        match chars[i] {
            '.' => {
                if first && segments.is_empty() {
                    // leading dot: ".a.b"
                    i += 1;
                    first = false;
                    continue;
                }
                if segments.is_empty() || i + 1 >= chars.len() {
                    return None;
                }
                i += 1;
                first = false;
                continue;
            }
            '[' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if start == i || i >= chars.len() || chars[i] != ']' {
                    return None;
                }
                segments.push(chars[start..i].iter().collect());
                i += 1; // ']'
                first = false;
                if i < chars.len() && chars[i] != '.' && chars[i] != '[' {
                    return None;
                }
                continue;
            }
            '"' => {
                i += 1;
                let mut seg = String::new();
                let mut closed = false;
                while i < chars.len() {
                    match chars[i] {
                        '"' => {
                            closed = true;
                            i += 1;
                            break;
                        }
                        '\\' if i + 1 < chars.len() => {
                            seg.push(chars[i + 1]);
                            i += 2;
                        }
                        c => {
                            seg.push(c);
                            i += 1;
                        }
                    }
                }
                if !closed {
                    return None;
                }
                segments.push(seg);
                first = false;
                continue;
            }
            c if is_ident_start(c) || c.is_ascii_digit() => {
                let start = i;
                while i < chars.len() && is_ident_char(chars[i]) {
                    i += 1;
                }
                let seg: String = chars[start..i].iter().collect();
                // A bare number segment is only valid as a whole segment
                // (list index). Identifiers starting with a digit mixed with
                // letters are not valid Nix identifiers either; treat any
                // segment that starts with a digit but is not all digits as
                // not-a-path so repl expressions like `1 + 2` fall through.
                if seg.chars().next().is_some_and(|c| c.is_ascii_digit())
                    && !seg.chars().all(|c| c.is_ascii_digit())
                {
                    return None;
                }
                segments.push(seg);
                first = false;
            }
            _ => return None,
        }
        // After an identifier/quoted segment we must be at '.', '[' or end.
        if i < chars.len() && chars[i] != '.' && chars[i] != '[' {
            return None;
        }
    }
    if segments.is_empty() {
        return None;
    }
    Some(segments)
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}
fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '\''
}

/// Does a segment need quoting when displayed (and can be a bare identifier)?
pub fn needs_quotes(seg: &str) -> bool {
    if seg.is_empty() {
        return true;
    }
    if seg.chars().all(|c| c.is_ascii_digit()) {
        return false; // list index, displayed as-is after '.'
    }
    !(is_ident_start(seg.chars().next().unwrap()) && seg.chars().all(is_ident_char))
}

/// Format segments as a Nix attribute path, e.g. `a.b."c.d".0`.
/// An empty path formats as `.` (the root).
pub fn format_path(path: &[String]) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    path.iter()
        .map(|s| {
            if needs_quotes(s) {
                format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                s.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Split `a.b."c.d".par` into (`a.b."c.d"`, `par`) at the last `.` that is
/// not inside quotes or brackets. Used for repl/goto Tab completion.
pub fn split_last_dot(s: &str) -> (String, String) {
    let chars: Vec<char> = s.chars().collect();
    let mut in_quote = false;
    let mut escaped = false;
    let mut depth: i32 = 0;
    let mut last_dot: Option<usize> = None;
    for (i, &c) in chars.iter().enumerate() {
        if in_quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_quote = false;
            }
            continue;
        }
        match c {
            '"' => in_quote = true,
            '[' => depth += 1,
            ']' => depth -= 1,
            '.' if depth == 0 => last_dot = Some(i),
            _ => {}
        }
    }
    match last_dot {
        Some(i) => (chars[..i].iter().collect(), chars[i + 1..].iter().collect()),
        None => (String::new(), s.to_string()),
    }
}

/// Format one segment for display/input, quoting when needed.
pub fn format_segment(seg: &str) -> String {
    if needs_quotes(seg) {
        format!("\"{}\"", seg.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        seg.to_string()
    }
}

/// Every prefix of `path`, including the root: `[]`, `[a]`, `[a b]`, ...
pub fn prefixes(path: &[String]) -> Vec<Vec<String>> {
    let mut out = vec![Vec::new()];
    let mut cur = Vec::new();
    for seg in path {
        cur.push(seg.clone());
        out.push(cur.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain() {
        assert_eq!(
            parse_path("nixosConfigurations.host.config"),
            Some(vec![
                "nixosConfigurations".to_string(),
                "host".to_string(),
                "config".to_string()
            ])
        );
        assert_eq!(parse_path(".a.b"), Some(vec!["a".into(), "b".into()]));
        assert_eq!(parse_path("a"), Some(vec!["a".into()]));
    }

    #[test]
    fn parse_quoted_and_index() {
        assert_eq!(
            parse_path(r#"a."example.com".b"#),
            Some(vec!["a".into(), "example.com".into(), "b".into()])
        );
        assert_eq!(
            parse_path("a.list[2].x"),
            Some(vec!["a".into(), "list".into(), "2".into(), "x".into()])
        );
        assert_eq!(
            parse_path("a.0.b"),
            Some(vec!["a".into(), "0".into(), "b".into()])
        );
    }

    #[test]
    fn parse_rejects_expressions() {
        assert_eq!(parse_path("1 + 2"), None);
        assert_eq!(parse_path("a b"), None);
        assert_eq!(parse_path(""), None);
        assert_eq!(parse_path("."), None);
        assert_eq!(parse_path("a."), None);
        assert_eq!(parse_path("foo bar"), None);
        assert_eq!(parse_path("builtins.map (x: x) l"), None);
        assert_eq!(parse_path("{ a = 1; }"), None);
        assert_eq!(parse_path("a == b"), None);
    }

    #[test]
    fn split_dot_cases() {
        assert_eq!(split_last_dot("a.b.c"), ("a.b".into(), "c".into()));
        assert_eq!(split_last_dot("abc"), ("".into(), "abc".into()));
        assert_eq!(
            split_last_dot(r#"a."x.y".par"#),
            (r#"a."x.y""#.into(), "par".into())
        );
        assert_eq!(split_last_dot("a."), ("a".into(), "".into()));
        assert_eq!(split_last_dot("a[0].b"), ("a[0]".into(), "b".into()));
    }

    #[test]
    fn format_roundtrip() {
        let p = vec!["a".to_string(), "example.com".to_string(), "0".to_string()];
        assert_eq!(format_path(&p), r#"a."example.com".0"#);
        assert_eq!(parse_path(&format_path(&p)), Some(p));
        assert_eq!(format_path(&[]), ".");
    }
}
