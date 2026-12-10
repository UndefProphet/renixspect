//! Persistent `nix repl` engine — the nix-inspect methodology:
//! one long-lived evaluator per worker slot, root evaluated once,
//! subsequent queries are in-process lookups on the memoized root.
//!
//! Protocol (pipe mode, validated against Nix 2.35): the repl is
//! started with `--expr '{ __renixspect_root = (<root>); }'` so the
//! root value lives in a repl variable. Each query sends
//! `builtins.toJSON (<describe expr>)` followed by a sentinel
//! expression whose output delimits the response. The repl prints
//! the JSON string as a Nix string literal (ANSI-colored); we strip
//! ANSI, unescape the literal and parse the JSON. If anything goes
//! wrong (process death, parse failure, evaluation error), callers
//! fall back to the subprocess engine in `nix.rs`, so correctness
//! never depends on this protocol.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::Value as Json;

use crate::nix::{self, ChildInfo, Node};

const MARKER: &str = "RENIXSPECT_DONE";
const SENTINEL_EXPR: &str = "builtins.toJSON \"%%RENIXSPECT_DONE%%\"";

pub struct ReplProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    leftover: Vec<u8>,
}

impl ReplProcess {
    pub fn spawn(nix: &str, root_expr: &str) -> Result<ReplProcess, String> {
        let mut child = Command::new(nix)
            .args([
                "repl",
                "--impure",
                "--expr",
                &format!("{{ __renixspect_root = ({root_expr}); }}"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn `{nix} repl`: {e}"))?;
        let stdin = child.stdin.take().expect("repl stdin");
        let stdout = child.stdout.take().expect("repl stdout");
        Ok(ReplProcess {
            child,
            stdin,
            stdout,
            leftover: Vec::new(),
        })
    }

    /// Send one expression, return its JSON result.
    fn query_json(&mut self, expr: &str) -> Result<Json, String> {
        self.stdin
            .write_all(format!("{expr}\n{SENTINEL_EXPR}\n").as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("writing to nix repl: {e}"))?;

        let mut buf = std::mem::take(&mut self.leftover);
        let marker = MARKER.as_bytes();
        let segment_end;
        loop {
            if let Some(idx) = find_subslice(&buf, marker) {
                segment_end = idx;
                // Consume through the end of the sentinel line so the
                // leftover starts clean for the next query.
                let after = idx + marker.len();
                let consume_to = buf[after..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map(|nl| after + nl + 1)
                    .unwrap_or(buf.len());
                self.leftover = buf[consume_to..].to_vec();
                break;
            }
            let mut chunk = [0u8; 8192];
            match self.stdout.read(&mut chunk) {
                Ok(0) => return Err("nix repl exited unexpectedly".to_string()),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) => return Err(format!("reading from nix repl: {e}")),
            }
        }

        let text = strip_ansi(&String::from_utf8_lossy(&buf[..segment_end]));
        let start = text
            .find('"')
            .ok_or_else(|| "no output from nix repl (evaluation failed?)".to_string())?;
        let json_text = parse_nix_string(&text[start..])?;
        if json_text == "%%RENIXSPECT_DONE%%" {
            return Err("nix repl query produced no output (evaluation failed?)".to_string());
        }
        serde_json::from_str(&json_text)
            .map_err(|e| format!("could not parse nix repl output: {e}"))
    }

    pub fn shallow(&mut self, path: &[String]) -> Result<Node, String> {
        let json = self.query_json(&nix::repl_shallow_expr(path))?;
        nix::parse_node(&json)
    }

    pub fn kinds(&mut self, path: &[String]) -> Result<Vec<ChildInfo>, String> {
        let json = self.query_json(&nix::repl_kinds_expr(path))?;
        Ok(nix::parse_children(Some(&json)))
    }

    /// Assignment-scoped shallow fetch (path may start with a repl var).
    pub fn shallow_scoped(
        &mut self,
        assignments: &[(String, String)],
        root_is_attrs: bool,
        path: &[String],
    ) -> Result<Node, String> {
        let json = self.query_json(&nix::repl_shallow_scoped_expr(
            assignments,
            root_is_attrs,
            path,
        ))?;
        nix::parse_node(&json)
    }

    /// Assignment-scoped kinds fetch.
    pub fn kinds_scoped(
        &mut self,
        assignments: &[(String, String)],
        root_is_attrs: bool,
        path: &[String],
    ) -> Result<Vec<ChildInfo>, String> {
        let json = self.query_json(&nix::repl_kinds_scoped_expr(
            assignments,
            root_is_attrs,
            path,
        ))?;
        Ok(nix::parse_children(Some(&json)))
    }
}

impl Drop for ReplProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Strip ANSI escape sequences (CSI and OSC) from text.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c2 in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c2) {
                        break;
                    }
                }
            }
            Some(']') => {
                // OSC: skip until BEL or ESC \
                let mut prev = '\0';
                for c2 in chars.by_ref() {
                    if c2 == '\x07' {
                        break;
                    }
                    if prev == '\x1b' && c2 == '\\' {
                        break;
                    }
                    prev = c2;
                }
            }
            _ => {}
        }
    }
    out
}

/// Parse a Nix double-quoted string literal at the start of `s`
/// (s[0] must be '"') and return its unescaped contents.
pub fn parse_nix_string(s: &str) -> Result<String, String> {
    let mut chars = s.chars();
    if chars.next() != Some('"') {
        return Err("expected opening quote".to_string());
    }
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('$') => out.push('$'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    let code = u32::from_str_radix(&hex, 16)
                        .map_err(|_| "bad \\u escape in nix string".to_string())?;
                    out.push(
                        char::from_u32(code)
                            .ok_or_else(|| "bad \\u escape in nix string".to_string())?,
                    );
                }
                Some(other) => out.push(other),
                None => return Err("unterminated escape in nix string".to_string()),
            },
            other => out.push(other),
        }
    }
    Err("unterminated nix string".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi() {
        let colored = "\x1b[35;1m\"hello\"\x1b[0m\n\x1b[36;1m80\x1b[0m";
        assert_eq!(strip_ansi(colored), "\"hello\"\n80");
        assert_eq!(strip_ansi("plain"), "plain");
        assert_eq!(strip_ansi("\x1b]52;c;abc\x07x"), "x");
    }

    #[test]
    fn parses_nix_string_literals() {
        assert_eq!(parse_nix_string("\"abc\" rest").unwrap(), "abc");
        assert_eq!(
            parse_nix_string(r#""{\"k\":\"v\"}""#).unwrap(),
            "{\"k\":\"v\"}"
        );
        // \${ is an escaped interpolation start, \" and \\ and \uXXXX
        assert_eq!(
            parse_nix_string(r#""a\${b} \"q\" \\ A""#).unwrap(),
            "a${b} \"q\" \\ A"
        );
        assert_eq!(
            parse_nix_string("\"line1\\nline2\"").unwrap(),
            "line1\nline2"
        );
        assert!(parse_nix_string("\"unterminated").is_err());
        assert!(parse_nix_string("noquote").is_err());
    }

    /// Live comparison: persistent-repl engine vs subprocess engine on a
    /// temporary flake must agree exactly, and the repl queries should
    /// be much faster after warmup. Ignored by default (needs `nix`).
    #[test]
    #[ignore = "spawns nix eval/repl subprocesses"]
    fn repl_engine_matches_subprocess_engine() {
        use std::time::Instant;
        let base =
            std::env::temp_dir().join(format!("renixspect-repl-test-{}", std::process::id()));
        let flake = base.join("flake");
        std::fs::create_dir_all(&flake).unwrap();
        std::fs::write(
            flake.join("flake.nix"),
            "{ outputs = { self }: { cfg = { services = { nginx = { enable = true; port = 80; }; }; name = \"x\"; lst = [ 1 \"two\" ]; broken = throw \"boom\"; }; }; }\n",
        )
        .unwrap();
        let root_expr = format!("builtins.getFlake \"{}\"", flake.display());
        let paths: Vec<Vec<String>> = vec![
            vec![],
            vec!["cfg".into()],
            vec!["cfg".into(), "services".into(), "nginx".into()],
            vec![
                "cfg".into(),
                "services".into(),
                "nginx".into(),
                "port".into(),
            ],
            vec!["cfg".into(), "lst".into()],
            vec!["cfg".into(), "broken".into()],
        ];

        let mut repl = ReplProcess::spawn("nix", &root_expr).unwrap();
        for path in &paths {
            let t = Instant::now();
            let via_repl = repl.shallow(path);
            let repl_dur = t.elapsed();
            let t = Instant::now();
            let via_sub = nix::fetch_shallow("nix", &root_expr, path);
            let sub_dur = t.elapsed();
            // Ok/Oks must agree exactly; Err/Err is the expected
            // contract for evaluation failures (the repl swallows the
            // error to stderr; callers fall back to the subprocess,
            // which surfaces the real message).
            match (&via_repl, &via_sub) {
                (Ok(a), Ok(b)) => assert_eq!(a, b, "shallow mismatch at {path:?}"),
                (Err(_), Err(_)) => {}
                _ => panic!(
                    "engine disagreement at {path:?}: repl={via_repl:?} subprocess={via_sub:?}"
                ),
            }
            eprintln!("shallow {path:?}: repl {repl_dur:?} vs subprocess {sub_dur:?}");
            if via_repl.is_ok() {
                let kr = repl.kinds(path);
                let ks = nix::fetch_kinds("nix", &root_expr, path);
                assert_eq!(
                    format!("{kr:?}"),
                    format!("{ks:?}"),
                    "kinds mismatch at {path:?}"
                );
            }
        }
        // Warm repl queries should be far cheaper than fresh subprocesses.
        let t = Instant::now();
        for _ in 0..10 {
            repl.shallow(&paths[2]).unwrap();
        }
        let repl_total = t.elapsed();
        let t = Instant::now();
        for _ in 0..10 {
            nix::fetch_shallow("nix", &root_expr, &paths[2]).unwrap();
        }
        let sub_total = t.elapsed();
        eprintln!("10x shallow: repl {repl_total:?} vs subprocess {sub_total:?}");
        assert!(
            repl_total < sub_total,
            "repl engine not faster: {repl_total:?} vs {sub_total:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
