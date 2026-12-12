//! renixspect — an interactive TUI for inspecting Nix flakes and
//! arbitrary Nix expressions (a nix-inspect variant).
//!
//! Usage:
//!   renixspect [--path <PATH>] [--expr <EXPR>] [--config <DIR>]
//!
//! With no arguments it opens /etc/nixos if that is a flake, else a
//! flake.nix in the current directory, else /etc/nixos as a plain
//! imported Nix file.

mod app;
mod attrpath;
mod config;
mod nix;
mod repl;
mod ui;

use std::io::{stdout, Stdout};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};

use app::App;
use config::Store;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where the value being inspected comes from. This is remembered so the
/// external (native) `nix repl` can be launched against the same thing.
#[derive(Clone, Debug)]
enum Root {
    /// A flake at this absolute path.
    Flake(String),
    /// An arbitrary expression (also used for plain imported files).
    Expr(String),
}

impl Root {
    fn expr(&self) -> String {
        match self {
            Root::Flake(path) => format!("builtins.getFlake \"{}\"", escape(path)),
            Root::Expr(expr) => format!("({})", expr),
        }
    }
    fn label(&self) -> String {
        match self {
            Root::Flake(path) => path.clone(),
            Root::Expr(expr) => {
                let one_line: String = expr.chars().take(60).collect();
                if expr.chars().count() > 60 {
                    format!("{}…", one_line)
                } else {
                    one_line
                }
            }
        }
    }
    /// Arguments for the native `nix repl` child process.
    fn repl_args(&self) -> Vec<String> {
        match self {
            Root::Flake(path) => vec![path.clone()],
            Root::Expr(expr) => vec!["--expr".to_string(), expr.clone()],
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn is_flake_dir(path: &Path) -> bool {
    path.join("flake.nix").exists()
}

fn root_from_path(path: &Path) -> Result<Root, String> {
    let abs = path
        .canonicalize()
        .map_err(|e| format!("cannot access {}: {}", path.display(), e))?;
    if abs.is_file() && abs.file_name().is_some_and(|n| n == "flake.nix") {
        let dir = abs.parent().unwrap().to_path_buf();
        return Ok(Root::Flake(dir.to_string_lossy().into_owned()));
    }
    if abs.is_dir() && is_flake_dir(&abs) {
        return Ok(Root::Flake(abs.to_string_lossy().into_owned()));
    }
    // Plain Nix file (or directory imported as default.nix).
    Ok(Root::Expr(format!(
        "import \"{}\"",
        escape(&abs.to_string_lossy())
    )))
}

fn default_root() -> Result<Root, String> {
    let etc = Path::new("/etc/nixos");
    if is_flake_dir(etc) {
        return root_from_path(etc);
    }
    let cwd = std::env::current_dir().map_err(|e| format!("current dir: {e}"))?;
    if is_flake_dir(&cwd) {
        return root_from_path(&cwd);
    }
    if etc.exists() {
        return root_from_path(etc);
    }
    Err(format!(
        "no Nix configuration found: {} is not a flake and there is no flake.nix \
         in the current directory.\n\nUsage: renixspect [--path <flake-or-file>] [--expr '<nix expr>']",
        etc.display()
    ))
}

struct Args {
    root: Root,
    config_dir: PathBuf,
}

fn parse_args() -> Result<Args, String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut path: Option<String> = None;
    let mut expr: Option<String> = None;
    let mut config_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < raw.len() {
        let arg = &raw[i];
        let value = |i: &mut usize, arg: &str, inline: Option<&str>| -> Result<String, String> {
            if let Some(v) = inline {
                return Ok(v.to_string());
            }
            *i += 1;
            raw.get(*i)
                .cloned()
                .ok_or_else(|| format!("missing value for {}", arg))
        };
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v)),
            _ => (arg.clone(), None),
        };
        match name.as_str() {
            "-h" | "--help" => {
                println!(
                    "renixspect {VERSION} — inspect Nix flakes interactively\n\n\
                     Usage: renixspect [OPTIONS] [PATH]\n\n\
                     Arguments:\n  \
                     [PATH]            Flake directory, flake.nix, or Nix file to inspect\n\n\
                     Options:\n  \
                     -p, --path <PATH>   Same as the positional PATH\n  \
                     -e, --expr <EXPR>   Inspect an arbitrary Nix expression\n  \
                     --config <DIR>      Config directory (default: $XDG_CONFIG_HOME/renixspect\n                        or ~/.config/renixspect)\n  \
                     -h, --help          Show this help\n  \
                     -V, --version       Show version\n\n\
                     Examples:\n  \
                     renixspect\n  \
                     renixspect --path ~/dev/nixos\n  \
                     renixspect --expr '{{ a = {{ b = 1; }}; }}'"
                );
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("renixspect {VERSION}");
                std::process::exit(0);
            }
            "-p" | "--path" => path = Some(value(&mut i, arg, inline)?),
            "-e" | "--expr" => expr = Some(value(&mut i, arg, inline)?),
            "--config" => config_dir = Some(PathBuf::from(value(&mut i, arg, inline)?)),
            s if s.starts_with('-') && s.len() > 1 => {
                return Err(format!(
                    "unknown option: {}\nRun `renixspect --help` for usage.",
                    arg
                ));
            }
            positional => {
                if path.is_some() {
                    return Err(format!("unexpected argument: {}", positional));
                }
                path = Some(arg.clone());
            }
        }
        i += 1;
    }

    if expr.is_some() && path.is_some() {
        return Err("give either --path or --expr, not both".to_string());
    }

    let root = if let Some(expr) = expr {
        Root::Expr(format!("({})", expr.trim()))
    } else if let Some(path) = path {
        root_from_path(Path::new(&path))?
    } else {
        default_root()?
    };

    Ok(Args {
        root,
        config_dir: config_dir.unwrap_or_else(config::config_dir),
    })
}

fn nix_binary() -> String {
    match std::env::var("RENIXSPECT_NIX") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => "nix".to_string(),
    }
}

fn install_panic_hook() {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, DisableMouseCapture);
        hook(info);
    }));
}

fn enter_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) {
    let _ = enable_raw_mode();
    let _ = execute!(stdout(), EnterAlternateScreen, EnableMouseCapture);
    let _ = terminal.clear();
}

fn leave_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), LeaveAlternateScreen, DisableMouseCapture);
}

/// Drop out of the TUI and run the native `nix repl`, then resume.
/// The caller refreshes afterwards, so edits made while in the repl
/// (or before launching it) are picked up.
fn run_external_repl(terminal: &mut Terminal<CrosstermBackend<Stdout>>, nix: &str, root: &Root) {
    leave_terminal();
    let _ = terminal.show_cursor();
    eprintln!("Opening native `nix repl` — exit it with :q to return to renixspect.");
    let status = Command::new(nix)
        .arg("repl")
        .arg("--impure")
        .args(root.repl_args())
        .status();
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => eprintln!("nix repl exited with {}", s),
        Err(e) => eprintln!("could not run native nix repl: {}", e),
    }
    // Return immediately: exiting the repl (`:q`) lands straight back
    // in the interface, no extra prompt.
    enter_terminal(terminal);
}

/// Copy `text` to the clipboard. Tries, in order:
/// `$RENIXSPECT_CLIPBOARD_CMD` (a command line, text fed on stdin),
/// `wl-copy`, `xsel`, `xclip`, `pbcopy`, and finally the OSC 52
/// terminal escape (works over SSH and in most modern terminals).
/// Returns a status line for the UI.
fn clipboard_yank(text: &str) -> String {
    let snippet = nix::truncate(text, 40);
    if let Ok(cmdline) = std::env::var("RENIXSPECT_CLIPBOARD_CMD") {
        let parts: Vec<&str> = cmdline.split_whitespace().collect();
        if !parts.is_empty() && run_clipboard_cmd(parts[0], &parts[1..], text) {
            return format!("Yanked `{snippet}`");
        }
    }
    for (prog, args) in [
        ("wl-copy", &[][..]),
        ("xsel", &["--clipboard", "--input"][..]),
        ("xclip", &["-selection", "clipboard"][..]),
        ("pbcopy", &[][..]),
    ] {
        if run_clipboard_cmd(prog, args, text) {
            return format!("Yanked `{snippet}`");
        }
    }
    let escape = format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()));
    use std::io::Write;
    let mut out = stdout();
    match out.write_all(escape.as_bytes()).and_then(|_| out.flush()) {
        Ok(()) => format!("Yanked (OSC 52) `{snippet}`"),
        Err(e) => format!("Yank failed: {e}"),
    }
}

fn run_clipboard_cmd(prog: &str, args: &[&str], text: &str) -> bool {
    use std::io::Write;
    let mut child = match Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(text.as_bytes()).is_err() {
            return false;
        }
        // Dropping stdin signals EOF; tools like wl-copy/xsel fork or
        // read-to-EOF without us needing to wait on the UI thread.
    }
    true
}

pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 0x3) << 4) | (b[1] >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b[1] & 0xf) << 2) | (b[2] >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b[2] & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("renixspect: {}", e);
            std::process::exit(2);
        }
    };

    let store = Store::load(args.config_dir);
    let nix_bin = nix_binary();
    let root_expr = args.root.expr();
    let root_label = args.root.label();

    enable_raw_mode().expect("enable raw mode");
    execute!(stdout(), EnterAlternateScreen, EnableMouseCapture).expect("enter alternate screen");
    install_panic_hook();
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout())).expect("terminal");

    let mut app = App::new(store, root_label, nix_bin.clone(), root_expr);

    let result = run_loop(&mut terminal, &mut app, &nix_bin, &args.root);

    leave_terminal();
    let _ = terminal.show_cursor();
    if let Err(e) = result {
        eprintln!("renixspect: {}", e);
        std::process::exit(1);
    }
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    nix_bin: &str,
    root: &Root,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut dirty = true;
    while !app.should_quit {
        if dirty {
            terminal.draw(|f| ui::draw(f, app))?;
            dirty = false;
        }

        if app.poll_replies() {
            dirty = true;
        }
        if app.is_busy() {
            // Keep the header loading animation animating.
            dirty = true;
        }

        if app.external_repl_requested {
            app.external_repl_requested = false;
            run_external_repl(terminal, nix_bin, root);
            app.refresh();
            dirty = true;
            continue;
        }

        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key) => {
                    app.handle_key(key.code, key.modifiers, key.kind);
                    if let Some(text) = app.take_yank() {
                        app.status = clipboard_yank(&text);
                    }
                    dirty = true;
                }
                Event::Mouse(mouse) => {
                    app.handle_mouse(mouse);
                    if let Some(text) = app.take_yank() {
                        app.status = clipboard_yank(&text);
                    }
                    dirty = true;
                }
                Event::Resize(_, _) => dirty = true,
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_cases() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"80"), "ODA=");
        assert_eq!(base64_encode(b"host1"), "aG9zdDE=");
        assert_eq!(base64_encode(b"hello world"), "aGVsbG8gd29ybGQ=");
        assert_eq!(base64_encode(&[0xff, 0xff]), "//8=");
        assert_eq!(base64_encode(&[0xff]), "/w==");
    }
}
