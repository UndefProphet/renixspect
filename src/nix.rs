//! Talking to Nix. There is no C++ worker and no long-lived evaluator:
//! every node is inspected with a fresh, shallow `nix eval` subprocess.
//! That is the whole refresh story — a refresh just runs `nix eval` again
//! and sees the current files. Nix is lazy, so asking only for the type /
//! attribute names of a value never forces its children (a sibling that
//! throws does not break browsing).

use std::process::Command;

use serde_json::Value as Json;

use crate::attrpath::parse_path;

/// What kind of value sits at a path.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// Attribute names of an attribute set.
    Attrs(Vec<String>),
    /// Element names ("0", "1", ...) of a list.
    List(Vec<String>),
    /// A scalar: `kind` is the Nix type name, `value` its JSON form.
    Scalar { kind: String, value: Json },
    /// A function (`lambda`). Shown, but not descended into.
    Function,
}

impl Node {
    pub fn children(&self) -> Option<&[String]> {
        match self {
            Node::Attrs(names) => Some(names),
            Node::List(names) => Some(names),
            _ => None,
        }
    }
}

/// Escape a string for embedding in a Nix double-quoted string.
fn nix_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn nix_path_literal(path: &[String]) -> String {
    let inner: Vec<String> = path.iter().map(|s| nix_str(s)).collect();
    format!("[ {} ]", inner.join(" "))
}

/// Shallow description of one child (kind, plus count for containers or
/// the value for scalars). Used to annotate every row of the list.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildInfo {
    pub name: String,
    pub kind: String,
    pub value: Option<Json>,
    pub count: Option<u64>,
}

/// How many children get full kind info in one batch (rest still listed).
const CHILD_KIND_CAP: u64 = 2000;

/// Shared Nix prologue: bind `root`, define the lazy `walk` helper and
/// bind `value` to the target at `path`. Both expression kinds below
/// start from this and add their own bindings/body.
const WALK_FN: &str = r#"walk = v: p:
    if p == [ ] then v
    else
      let t = builtins.typeOf v;
          h = builtins.head p;
          rest = builtins.tail p;
      in
      if t == "set" then walk v.${h} rest
      else if t == "list" then walk (builtins.elemAt v (builtins.fromJSON h)) rest
      else throw "renixspect: cannot descend into a ${t}";"#;

const SHALLOW_BODY: &str = r#"  t = builtins.typeOf value;
in
if t == "set" then { kind = "attrs"; keys = builtins.attrNames value; }
else if t == "list" then { kind = "list"; length = builtins.length value; }
else if t == "lambda" || t == "function" then { kind = "function"; }
else { kind = t; value = value; }
"#;

const KINDS_BODY: &str = r#"  t = builtins.typeOf value;
  info = name: v:
    let r = builtins.tryEval (builtins.typeOf v);
    in
    if !r.success then { name = name; kind = "error"; }
    else if r.value == "set" then { name = name; kind = "set"; count = builtins.length (builtins.attrNames v); }
    else if r.value == "list" then { name = name; kind = "list"; count = builtins.length v; }
    else if r.value == "lambda" || r.value == "function" then { name = name; kind = "lambda"; }
    else { name = name; kind = r.value; value = if r.value == "string" then builtins.substring 0 120 v else v; };
  cap = n: if n > __CAP__ then __CAP__ else n;
in
if t == "set" then
  let names = builtins.attrNames value;
  in builtins.map (n: info n value.${n})
       (builtins.genList (i: builtins.elemAt names i) (cap (builtins.length names)))
else if t == "list" then
  let len = builtins.length value;
  in builtins.genList (i: info (builtins.toString i) (builtins.elemAt value i)) (cap len)
else [ ]
"#;

/// Scoped prefix for assignment-aware fetches: binds `__root`, the
/// session assignments (let-bound, root-scoped like repl lines), and
/// `value` by walking from `start` (a variable or `__root`) over `rest`.
fn walk_prefix_scoped(
    root_expr: &str,
    assignments: &[(String, String)],
    root_is_attrs: bool,
    start: &str,
    rest: &[String],
) -> String {
    let scoped = |s: &str| {
        if root_is_attrs {
            format!("(with __root; ({s}))")
        } else {
            format!("({s})")
        }
    };
    let bindings: Vec<String> = assignments
        .iter()
        .map(|(name, rhs)| format!("{name} = {};", scoped(rhs)))
        .collect();
    format!(
        "\nlet\n  __root = {root_expr};\n  {walk}\n  {bindings}\n  value = walk {start} {rest_lit};\n",
        walk = WALK_FN,
        bindings = bindings.join("\n  "),
        rest_lit = nix_path_literal(rest),
    )
}

/// Split `path` into (walk start expression, remaining segments) for
/// scoped fetches: assignment names start the walk, everything else
/// starts at the root.
fn scoped_start<'a>(
    assignments: &[(String, String)],
    path: &'a [String],
) -> (String, &'a [String]) {
    if let Some(first) = path.first() {
        if assignments.iter().any(|(n, _)| n == first) {
            return (first.clone(), &path[1..]);
        }
    }
    ("__root".to_string(), path)
}

fn walk_prefix(root_expr: &str, path: &[String]) -> String {
    format!(
        r#"
let
  root = {root_expr};
  walk = v: p:
    if p == [ ] then v
    else
      let t = builtins.typeOf v;
          h = builtins.head p;
          rest = builtins.tail p;
      in
      if t == "set" then walk v.${{h}} rest
      else if t == "list" then walk (builtins.elemAt v (builtins.fromJSON h)) rest
      else throw "renixspect: cannot descend into a ${{t}}";
  value = walk root {path_lit};
"#,
        path_lit = nix_path_literal(path),
    )
}

/// Cheap node-only description: kind + keys/length/scalar value. Forces
/// nothing below the target — this is what prefetching uses, so warming
/// the cache never pays for grandchildren.
fn describe_shallow_expr(root_expr: &str, path: &[String]) -> String {
    format!("{}{SHALLOW_BODY}", walk_prefix(root_expr, path))
}

/// Assignment-scoped shallow describe (see `walk_prefix_scoped`).
fn describe_shallow_scoped_expr(
    root_expr: &str,
    assignments: &[(String, String)],
    root_is_attrs: bool,
    path: &[String],
) -> String {
    let (start, rest) = scoped_start(assignments, path);
    let prefix = walk_prefix_scoped(root_expr, assignments, root_is_attrs, &start, rest);
    format!("{prefix}{SHALLOW_BODY}")
}

/// Batched kind annotations for the children of `path` (one entry per
/// child: kind + scalar value / container count). Only fetched for the
/// list currently on screen, where the annotations are actually shown.
fn describe_kinds_expr(root_expr: &str, path: &[String]) -> String {
    let prefix = walk_prefix(root_expr, path);
    format!(
        "{prefix}{}",
        KINDS_BODY.replace("__CAP__", &CHILD_KIND_CAP.to_string())
    )
}

/// Assignment-scoped kinds describe (see `walk_prefix_scoped`).
fn describe_kinds_scoped_expr(
    root_expr: &str,
    assignments: &[(String, String)],
    root_is_attrs: bool,
    path: &[String],
) -> String {
    let (start, rest) = scoped_start(assignments, path);
    let prefix = walk_prefix_scoped(root_expr, assignments, root_is_attrs, &start, rest);
    format!(
        "{prefix}{}",
        KINDS_BODY.replace("__CAP__", &CHILD_KIND_CAP.to_string())
    )
}

/// Run `nix eval --impure --json --expr <expr>`, return stdout or stderr.
fn nix_eval_json(nix: &str, expr: &str) -> Result<Json, String> {
    let output = Command::new(nix)
        .args(["eval", "--impure", "--quiet", "--json", "--expr"])
        .arg(expr)
        .output()
        .map_err(|e| format!("failed to run `{nix}`: {e}\nIs Nix installed and on PATH?"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        return Err(clean_error(&stderr));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    serde_json::from_str(&stdout).map_err(|e| format!("could not parse nix output: {e}"))
}

/// Trim Nix's multi-line error decoration down to the last meaningful part.
fn clean_error(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return "nix eval failed (no output)".to_string();
    }
    // Prefer the final "error: ..." line and what follows it.
    if let Some(pos) = lines.iter().rposition(|l| l.starts_with("error:")) {
        let mut msg: Vec<&str> = lines[pos..].to_vec();
        msg[0] = msg[0].strip_prefix("error:").unwrap_or(msg[0]).trim();
        let joined = msg.join("\n");
        return truncate(&joined, 2000);
    }
    truncate(&lines.join("\n"), 2000)
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("\n… (truncated)");
        out
    }
}

/// Parse a shallow-describe JSON object into a Node (shared by the
/// subprocess and persistent-repl engines).
pub(crate) fn parse_node(json: &Json) -> Result<Node, String> {
    let obj = json
        .as_object()
        .ok_or_else(|| "unexpected nix output (not an object)".to_string())?;
    let kind = obj
        .get("kind")
        .and_then(Json::as_str)
        .ok_or_else(|| "unexpected nix output (no kind)".to_string())?;
    let node = match kind {
        "attrs" => {
            let keys = obj
                .get("keys")
                .and_then(Json::as_array)
                .ok_or("unexpected nix output (no keys)")?
                .iter()
                .filter_map(Json::as_str)
                .map(str::to_string)
                .collect();
            Node::Attrs(keys)
        }
        "list" => {
            let len = obj
                .get("length")
                .and_then(Json::as_u64)
                .ok_or("unexpected nix output (no length)")?;
            Node::List((0..len).map(|i| i.to_string()).collect())
        }
        "function" => Node::Function,
        other => Node::Scalar {
            kind: other.to_string(),
            value: obj.get("value").cloned().unwrap_or(Json::Null),
        },
    };
    Ok(node)
}

/// Fetch the shallow node at `path` under `root_expr` (no child kinds),
/// via a fresh `nix eval` subprocess.
pub fn fetch_shallow(nix: &str, root_expr: &str, path: &[String]) -> Result<Node, String> {
    let json = nix_eval_json(nix, &describe_shallow_expr(root_expr, path))?;
    parse_node(&json)
}

/// Collapse all whitespace runs to single spaces (for one-line repl
/// queries; only affects string literals' internal spacing).
pub(crate) fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out.trim().to_string()
}

/// Persistent-repl query for a shallow node: the root is the already
/// loaded `__renixspect_root` repl variable, result as a JSON string.
pub(crate) fn repl_shallow_expr(path: &[String]) -> String {
    one_line(&format!(
        "builtins.toJSON ({})",
        describe_shallow_expr("__renixspect_root", path)
    ))
}

/// Persistent-repl query for batched child kinds (see `repl_shallow_expr`).
pub(crate) fn repl_kinds_expr(path: &[String]) -> String {
    one_line(&format!(
        "builtins.toJSON ({})",
        describe_kinds_expr("__renixspect_root", path)
    ))
}

/// Fetch batched kind annotations for the children of `path`.
pub fn fetch_kinds(nix: &str, root_expr: &str, path: &[String]) -> Result<Vec<ChildInfo>, String> {
    let json = nix_eval_json(nix, &describe_kinds_expr(root_expr, path))?;
    Ok(parse_children(Some(&json)))
}

/// Assignment-scoped shallow fetch (subprocess engine): `path` may
/// start with a repl assignment variable.
pub fn fetch_shallow_scoped(
    nix: &str,
    root_expr: &str,
    assignments: &[(String, String)],
    root_is_attrs: bool,
    path: &[String],
) -> Result<Node, String> {
    let expr = describe_shallow_scoped_expr(root_expr, assignments, root_is_attrs, path);
    let json = nix_eval_json(nix, &expr)?;
    parse_node(&json)
}

/// Assignment-scoped kinds fetch (subprocess engine).
pub fn fetch_kinds_scoped(
    nix: &str,
    root_expr: &str,
    assignments: &[(String, String)],
    root_is_attrs: bool,
    path: &[String],
) -> Result<Vec<ChildInfo>, String> {
    let expr = describe_kinds_scoped_expr(root_expr, assignments, root_is_attrs, path);
    let json = nix_eval_json(nix, &expr)?;
    Ok(parse_children(Some(&json)))
}

/// Persistent-repl scoped shallow query.
pub(crate) fn repl_shallow_scoped_expr(
    assignments: &[(String, String)],
    root_is_attrs: bool,
    path: &[String],
) -> String {
    one_line(&format!(
        "builtins.toJSON ({})",
        describe_shallow_scoped_expr("__renixspect_root", assignments, root_is_attrs, path)
    ))
}

/// Persistent-repl scoped kinds query.
pub(crate) fn repl_kinds_scoped_expr(
    assignments: &[(String, String)],
    root_is_attrs: bool,
    path: &[String],
) -> String {
    one_line(&format!(
        "builtins.toJSON ({})",
        describe_kinds_scoped_expr("__renixspect_root", assignments, root_is_attrs, path)
    ))
}

pub(crate) fn parse_children(value: Option<&Json>) -> Vec<ChildInfo> {
    let Some(array) = value.and_then(Json::as_array) else {
        return Vec::new();
    };
    array
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            Some(ChildInfo {
                name: obj.get("name")?.as_str()?.to_string(),
                kind: obj
                    .get("kind")
                    .and_then(Json::as_str)
                    .unwrap_or("?")
                    .to_string(),
                value: obj.get("value").cloned(),
                count: obj.get("count").and_then(Json::as_u64),
            })
        })
        .collect()
}

/// Outcome of evaluating one repl line.
#[derive(Debug)]
pub enum ReplOutcome {
    /// The line was an attribute path; navigate the inspector there.
    Navigate(Vec<String>),
    /// Pretty-printed result text to show in the preview pane.
    Output(String),
}

/// Evaluate a repl line against the root, mimicking `nix repl` scoping:
/// top-level attributes of the root are in scope (`with root; ...`).
/// If the line is a plain attribute path that resolves (relative to the
/// root, or relative to the current inspector path), report navigation
/// instead of text.
/// Keywords/constants that cannot be assigned to in the repl.
const NON_ASSIGNABLE: &[&str] = &[
    "if", "then", "else", "let", "in", "with", "rec", "inherit", "assert", "or", "true", "false",
    "null",
];

/// Parse a repl line consisting solely of assignments
/// (`name = expr`, possibly several separated by `;`), like native
/// `nix repl` allows. Returns (name, rhs) pairs, or None if the line
/// is not purely assignments. `;` inside strings/brackets and `#`
/// comments (outside strings) are handled.
pub(crate) fn parse_assignments(line: &str) -> Option<Vec<(String, String)>> {
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escaped = false;
    let mut depth: i32 = 0;
    for c in line.chars() {
        if in_string {
            current.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                current.push(c);
            }
            '#' => break, // comment to end of line
            '{' | '[' | '(' => {
                depth += 1;
                current.push(c);
            }
            '}' | ']' | ')' => {
                depth -= 1;
                current.push(c);
            }
            ';' if depth == 0 => {
                segments.push(std::mem::take(&mut current));
            }
            _ => current.push(c),
        }
    }
    segments.push(current);

    let mut out = Vec::new();
    for seg in &segments {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let mut name_end = 0;
        for (i, c) in seg.char_indices() {
            let valid = if i == 0 {
                c.is_ascii_alphabetic() || c == '_'
            } else {
                c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '\''
            };
            if !valid {
                break;
            }
            name_end = i + c.len_utf8();
        }
        if name_end == 0 {
            return None;
        }
        let name = &seg[..name_end];
        if NON_ASSIGNABLE.contains(&name) {
            return None;
        }
        let rest = seg[name_end..].trim_start();
        let rhs = rest.strip_prefix('=')?;
        if rhs.starts_with('=') {
            return None; // == comparison, not assignment
        }
        let rhs = rhs.trim();
        if rhs.is_empty() {
            return None;
        }
        out.push((name.to_string(), rhs.to_string()));
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Evaluate `expr_str` in a scope with the root attributes (when the
/// root is a set) plus `assignments` let-bound, and pretty-print a
/// depth-limited conversion of the result.
fn eval_scoped(
    nix: &str,
    root_expr: &str,
    assignments: &[(String, String)],
    root_is_attrs: bool,
    expr_str: &str,
) -> Result<String, String> {
    // `with __root;` only scopes when the root is an attribute set, and
    // Nix checks variable scope statically — so generate only the
    // applicable form instead of an if/else mentioning the expression
    // in both branches.
    let scoped = |s: &str| {
        if root_is_attrs {
            format!("(with __root; ({s}))")
        } else {
            format!("({s})")
        }
    };
    let bindings: Vec<String> = assignments
        .iter()
        .map(|(name, rhs)| format!("{name} = {};", scoped(rhs)))
        .collect();
    let expr = format!(
        r#"
let
  __root = {root_expr};
  __conv = d: v:
    let t = builtins.typeOf v;
    in
    if d <= 0 then
      if t == "set" then {{ type = "set"; attrs = builtins.attrNames v; }}
      else if t == "list" then {{ type = "list"; length = builtins.length v; }}
      else if t == "lambda" || t == "function" then "«lambda»"
      else v
    else if t == "set" then builtins.mapAttrs (_: __conv (d - 1)) v
    else if t == "list" then builtins.map (__conv (d - 1)) v
    else if t == "lambda" || t == "function" then "«lambda»"
    else v;
  {bindings}
in
__conv 3 {scoped_expr}
"#,
        bindings = bindings.join("\n  "),
        scoped_expr = scoped(expr_str),
    );
    let json = nix_eval_json(nix, &expr)?;
    let text = serde_json::to_string_pretty(&json).unwrap_or_else(|_| json.to_string());
    Ok(truncate(&text, 8000))
}

pub fn eval_repl(
    nix: &str,
    root_expr: &str,
    current_path: &[String],
    line: &str,
    assignments: &[(String, String)],
) -> Result<ReplOutcome, String> {
    let line = line.trim();
    let root_is_attrs = matches!(fetch_shallow(nix, root_expr, &[]), Ok(Node::Attrs(_)));

    // Pure assignment line(s): evaluate each RHS in scope (root +
    // earlier assignments), like native nix repl variables. The caller
    // stores them for later lines only on success.
    if let Some(pairs) = parse_assignments(line) {
        let mut local: Vec<(String, String)> = assignments.to_vec();
        let mut last_text = String::new();
        for (name, rhs) in &pairs {
            last_text = eval_scoped(nix, root_expr, &local, root_is_attrs, rhs)?;
            match local.iter_mut().find(|(n, _)| n == name) {
                Some(slot) => slot.1 = rhs.clone(),
                None => local.push((name.clone(), rhs.clone())),
            }
        }
        return Ok(ReplOutcome::Output(last_text));
    }

    if let Some(segments) = parse_path(line) {
        for candidate in
            std::iter::once(segments.clone())
                .chain([[current_path.to_vec(), segments.clone()].concat()])
        {
            if candidate == current_path {
                continue;
            }
            // Assignment-scoped fetch so paths into repl variables
            // (a.x) navigate just like root-relative paths.
            let fetched = if assignments.is_empty() {
                fetch_shallow(nix, root_expr, &candidate)
            } else {
                fetch_shallow_scoped(nix, root_expr, assignments, root_is_attrs, &candidate)
            };
            if fetched.is_ok() {
                return Ok(ReplOutcome::Navigate(candidate));
            }
        }
    }

    let text = eval_scoped(nix, root_expr, assignments, root_is_attrs, line)?;
    Ok(ReplOutcome::Output(text))
}

#[cfg(test)]
mod assignment_tests {
    use super::*;

    #[test]
    fn parse_assignment_cases() {
        assert_eq!(
            parse_assignments("a = {}"),
            Some(vec![("a".into(), "{}".into())])
        );
        assert_eq!(
            parse_assignments("a = { x = 1; }; b = a.x"),
            Some(vec![
                ("a".into(), "{ x = 1; }".into()),
                ("b".into(), "a.x".into())
            ])
        );
        assert_eq!(parse_assignments("a == {}"), None);
        assert_eq!(parse_assignments("a == 1"), None);
        assert_eq!(parse_assignments("let a = 1; in a"), None);
        assert_eq!(parse_assignments("if = 1"), None);
        assert_eq!(parse_assignments("a.b = 1"), None);
        assert_eq!(parse_assignments("a + 1"), None);
        assert_eq!(
            parse_assignments("x = \"a;b\" # comment"),
            Some(vec![("x".into(), "\"a;b\"".into())])
        );
        assert_eq!(
            parse_assignments("my-var_1 = 41;"),
            Some(vec![("my-var_1".into(), "41".into())])
        );
    }

    #[test]
    #[ignore = "spawns nix eval subprocesses"]
    fn scoped_fetch_matches() {
        let assigns = vec![("a".to_string(), "{ x = 41; }".to_string())];
        let root = "{ cfg = { v = 41; }; }";
        let node = fetch_shallow_scoped("nix", root, &assigns, true, &["a".to_string()]).unwrap();
        assert_eq!(node, Node::Attrs(vec!["x".to_string()]));
        let node = fetch_shallow_scoped(
            "nix",
            root,
            &assigns,
            true,
            &["a".to_string(), "x".to_string()],
        )
        .unwrap();
        assert!(
            matches!(node, Node::Scalar { ref kind, .. } if kind == "int"),
            "{node:?}"
        );
        // Root-relative paths still work with assignments present.
        let node = fetch_shallow_scoped(
            "nix",
            root,
            &assigns,
            true,
            &["cfg".to_string(), "v".to_string()],
        )
        .unwrap();
        assert!(
            matches!(node, Node::Scalar { ref kind, .. } if kind == "int"),
            "{node:?}"
        );
        // Kinds of an assigned set.
        let kinds = fetch_kinds_scoped("nix", root, &assigns, true, &["a".to_string()]).unwrap();
        assert_eq!(kinds.len(), 1);
        assert_eq!(kinds[0].kind, "int");
    }

    #[test]
    #[ignore = "spawns nix eval subprocesses"]
    fn eval_repl_assignments_persist() {
        let root = "{ cfg = { v = 41; }; }";
        let out = eval_repl("nix", root, &[], "a = { x = 41; }", &[]).unwrap();
        assert!(
            matches!(out, ReplOutcome::Output(ref t) if t.contains("41")),
            "{out:?}"
        );
        let stored = vec![("a".to_string(), "{ x = 41; }".to_string())];
        let out = eval_repl("nix", root, &[], "a.x + 1", &stored).unwrap();
        assert!(
            matches!(out, ReplOutcome::Output(ref t) if t.trim() == "42"),
            "{out:?}"
        );
        // Assignment RHS sees root attributes in scope.
        let out = eval_repl("nix", root, &[], "b = cfg.v", &[]).unwrap();
        assert!(
            matches!(out, ReplOutcome::Output(ref t) if t.trim() == "41"),
            "{out:?}"
        );
        let stored = vec![("b".to_string(), "cfg.v".to_string())];
        let out = eval_repl("nix", root, &[], "b + 1", &stored).unwrap();
        assert!(
            matches!(out, ReplOutcome::Output(ref t) if t.trim() == "42"),
            "{out:?}"
        );
    }
}
