//! Configuration, bookmarks and history, all under
//! `$XDG_CONFIG_HOME/renixspect/` (default `~/.config/renixspect/`):
//!
//! - `config.toml`     keybindings (created with defaults on first run,
//!                     never overwritten afterwards)
//! - `bookmarks.toml`  saved attribute paths (auto-managed)
//! - `history.toml`    recently visited paths (auto-managed)
//! - `repl_history`    one repl line per line (auto-managed)

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::style::Color;
use serde::{Deserialize, Serialize};

pub fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("renixspect");
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("renixspect")
}

#[derive(Debug, Clone)]
pub struct KeyBinding {
    pub code: KeyCode,
    pub ctrl: bool,
    pub alt: bool,
}

impl KeyBinding {
    /// Parse specs like `j`, `G`, `/`, `down`, `enter`, `ctrl-d`, `alt-x`.
    pub fn parse(spec: &str) -> Option<KeyBinding> {
        let s = spec.trim();
        let (ctrl, alt, rest) = if let Some(r) = s.strip_prefix("ctrl-") {
            (true, false, r)
        } else if let Some(r) = s.strip_prefix("alt-") {
            (false, true, r)
        } else if let Some(r) = s.strip_prefix("shift-") {
            // Shift is encoded in the character itself for letters;
            // for special keys it does not change the code we match on.
            (false, false, r)
        } else {
            (false, false, s)
        };
        let code = match rest {
            "esc" | "escape" => KeyCode::Esc,
            "enter" | "return" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            "backtab" => KeyCode::BackTab,
            "backspace" => KeyCode::Backspace,
            "space" => KeyCode::Char(' '),
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "page-up" => KeyCode::PageUp,
            "pagedown" | "page-down" => KeyCode::PageDown,
            "delete" => KeyCode::Delete,
            "insert" => KeyCode::Insert,
            _ => {
                let mut chars = rest.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => KeyCode::Char(if ctrl { c.to_ascii_lowercase() } else { c }),
                    _ => return None,
                }
            }
        };
        Some(KeyBinding { code, ctrl, alt })
    }

    pub fn matches(&self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        // Shift is not compared: for characters it is already encoded in
        // the char ('Q' vs 'q'), and crossterm reports it separately.
        self.code == code
            && self.ctrl == modifiers.contains(KeyModifiers::CONTROL)
            && self.alt == modifiers.contains(KeyModifiers::ALT)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Quit,
    Down,
    Up,
    Back,
    EnterItem,
    Top,
    Bottom,
    HalfPageDown,
    HalfPageUp,
    PageDown,
    PageUp,
    Search,
    SearchNext,
    SearchPrev,
    Goto,
    Repl,
    ExternalRepl,
    Refresh,
    BookmarkAdd,
    Bookmarks,
    History,
    DeleteBookmark,
    ToggleReplPreview,
    Yank,
    PreviewScrollDown,
    PreviewScrollUp,
}

impl Action {
    pub fn name(&self) -> &'static str {
        use Action::*;
        match self {
            Quit => "quit",
            Down => "down",
            Up => "up",
            Back => "back",
            EnterItem => "enter",
            Top => "top",
            Bottom => "bottom",
            HalfPageDown => "half_page_down",
            HalfPageUp => "half_page_up",
            PageDown => "page_down",
            PageUp => "page_up",
            Search => "search",
            SearchNext => "search_next",
            SearchPrev => "search_prev",
            Goto => "goto",
            Repl => "repl",
            ExternalRepl => "external_repl",
            Refresh => "refresh",
            BookmarkAdd => "bookmark_add",
            Bookmarks => "bookmarks",
            History => "history",
            DeleteBookmark => "delete_bookmark",
            ToggleReplPreview => "toggle_repl_preview",
            Yank => "yank",
            PreviewScrollDown => "preview_scroll_down",
            PreviewScrollUp => "preview_scroll_up",
        }
    }
    pub fn from_name(name: &str) -> Option<Action> {
        use Action::*;
        Some(match name {
            "quit" => Quit,
            "down" => Down,
            "up" => Up,
            "back" => Back,
            "enter" => EnterItem,
            "top" => Top,
            "bottom" => Bottom,
            "half_page_down" => HalfPageDown,
            "half_page_up" => HalfPageUp,
            "page_down" => PageDown,
            "page_up" => PageUp,
            "search" => Search,
            "search_next" => SearchNext,
            "search_prev" => SearchPrev,
            "goto" => Goto,
            "repl" => Repl,
            "external_repl" => ExternalRepl,
            "refresh" => Refresh,
            "bookmark_add" => BookmarkAdd,
            "bookmarks" => Bookmarks,
            "history" => History,
            "delete_bookmark" => DeleteBookmark,
            "toggle_repl_preview" => ToggleReplPreview,
            "yank" => Yank,
            "preview_scroll_down" => PreviewScrollDown,
            "preview_scroll_up" => PreviewScrollUp,
            _ => return None,
        })
    }
    pub fn all() -> [Action; 26] {
        use Action::*;
        [
            Quit,
            Down,
            Up,
            Back,
            EnterItem,
            Top,
            Bottom,
            HalfPageDown,
            HalfPageUp,
            PageDown,
            PageUp,
            Search,
            SearchNext,
            SearchPrev,
            Goto,
            Repl,
            ExternalRepl,
            Refresh,
            BookmarkAdd,
            Bookmarks,
            History,
            DeleteBookmark,
            ToggleReplPreview,
            Yank,
            PreviewScrollDown,
            PreviewScrollUp,
        ]
    }
}

pub fn default_keybinding_specs() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        ("quit", vec!["q"]),
        ("down", vec!["j", "down"]),
        ("up", vec!["k", "up"]),
        ("back", vec!["h", "left", "esc"]),
        ("enter", vec!["l", "right", "enter"]),
        ("top", vec!["g", "home"]),
        ("bottom", vec!["G", "end"]),
        ("half_page_down", vec!["ctrl-d"]),
        ("half_page_up", vec!["ctrl-u"]),
        ("page_down", vec!["ctrl-f"]),
        ("page_up", vec!["ctrl-b"]),
        ("search", vec!["/"]),
        ("search_next", vec!["n"]),
        ("search_prev", vec!["N"]),
        ("goto", vec!["."]),
        ("repl", vec![":"]),
        ("external_repl", vec!["R"]),
        ("refresh", vec!["r"]),
        ("bookmark_add", vec!["s"]),
        ("bookmarks", vec!["m"]),
        ("history", vec!["H"]),
        ("delete_bookmark", vec!["d"]),
        ("toggle_repl_preview", vec!["ctrl-r"]),
        ("yank", vec!["y"]),
        ("preview_scroll_down", vec!["J", "ctrl-e"]),
        ("preview_scroll_up", vec!["K", "ctrl-y"]),
    ]
}

pub const DEFAULT_CONFIG: &str = r##"# renixspect configuration
# This file is only created once; edit it freely, it is never overwritten.
#
# Keybindings live under [keybindings]: action = [keys].
# A key is a single character ("j", "G", "/", ":") or a name:
#   esc, enter, tab, backtab, backspace, space, up, down, left, right,
#   home, end, pageup, pagedown, delete, insert
# Prefix with ctrl- or alt- for modifiers, e.g. "ctrl-d", "alt-x".
# Actions you omit keep their default binding. An action with an empty
# list ("quit = []") unbinds it.

[keybindings]
quit           = ["q"]
down           = ["j", "down"]
up             = ["k", "up"]
back           = ["h", "left", "esc"]
enter          = ["l", "right", "enter"]
top            = ["g", "home"]  # plain "g" needs a double press (gg motion)
bottom         = ["G", "end"]
half_page_down = ["ctrl-d"]
half_page_up   = ["ctrl-u"]
page_down      = ["ctrl-f"]
page_up        = ["ctrl-b"]
search         = ["/"]
search_next    = ["n"]
search_prev    = ["N"]
goto           = ["."]
repl           = [":"]
external_repl  = ["R"]
refresh        = ["r"]
bookmark_add   = ["s"]
bookmarks      = ["m"]
history        = ["H"]
delete_bookmark = ["d"]
toggle_repl_preview = ["ctrl-r"]
yank             = ["y"]
# Scroll the preview pane (long strings wrap, so one step = one
# wrapped row). Selection changes reset the scroll automatically.
preview_scroll_down = ["J", "ctrl-e"]
preview_scroll_up   = ["K", "ctrl-y"]

# Colors for the UI. Every key below is optional: base keys propagate
# to the granular keys that fall back to them, and granular keys
# override. Values are color names ("black", "red", "green", "yellow",
# "blue", "magenta", "cyan", "gray", "darkgray", "lightred",
# "lightgreen", "lightyellow", "lightblue", "lightmagenta",
# "lightcyan", "white", "reset") or hex ("#rrggbb" / "#rgb").
# "background" defaults to the terminal's own background.

[theme]
# Base colors. The defaults are deliberately unopinionated: they use
# your terminal's own foreground/background ("reset") with cyan only as
# the accent/selection color and darkgray for secondary text+borders.
foreground            = "reset"
background            = "reset"
background_opacity    = 1.0   # <1.0 = transparent (terminal shows through)
accent                = "cyan"
highlight_foreground  = "black"
highlight_background  = "cyan"
border                = "darkgray"
dim                   = "darkgray"
error                 = "red"
# Granular overrides (fall back to the base keys above)
header_title          = "cyan"
header_text           = "reset"
status                = "reset"
hint                  = "darkgray"
list_border           = "darkgray"
preview_border        = "darkgray"
repl_border           = "darkgray"
list_text             = "reset"
annotation            = "darkgray"
kind                  = "cyan"
value                 = "reset"
# Per-value-type colors (annotations + preview summary). Each type
# gets its own basic ANSI color by default.
type_set              = "blue"
type_list             = "green"
type_string           = "yellow"
type_int              = "magenta"
type_float            = "cyan"
type_bool             = "lightgreen"
type_path             = "lightblue"
type_null             = "gray"
type_lambda           = "lightmagenta"
type_error            = "lightred"

[settings]
# Maximum height (rows) of the repl output box (Ctrl-R toggles it).
repl_preview_max_height = 20
"##;

/// UI colors, from the `[theme]` section of config.toml. Base keys
/// (`foreground`, `accent`, `border`, `dim`, `error`, …) propagate to
/// the granular keys that fall back to them; granular/per-type keys
/// override afterwards. Every field is fully resolved after `apply`.
#[derive(Debug, Clone)]
pub struct Theme {
    // Base
    pub foreground: Color,
    pub background: Option<Color>,
    /// 1.0 = paint `background` opaquely (default). Below 1.0 the
    /// background is not painted at all (transparent cells), so the
    /// terminal emulator's own background/opacity shows through —
    /// ratatui cells have no per-cell alpha, so partial values defer
    /// alpha entirely to the terminal.
    pub background_opacity: f32,
    pub accent: Color,
    pub highlight_foreground: Color,
    pub highlight_background: Color,
    pub border: Color,
    pub dim: Color,
    pub error: Color,
    // Granular (fall back to base keys above)
    pub header_title: Color,
    pub header_text: Color,
    pub status_text: Color,
    pub hint_text: Color,
    pub list_border: Color,
    pub preview_border: Color,
    pub repl_border: Color,
    pub list_text: Color,
    pub annotation: Color,
    pub kind_text: Color,
    pub value_text: Color,
    // Per-value-type annotation/summary colors (fall back to annotation)
    pub type_set: Color,
    pub type_list: Color,
    pub type_string: Color,
    pub type_int: Color,
    pub type_float: Color,
    pub type_bool: Color,
    pub type_path: Color,
    pub type_null: Color,
    pub type_lambda: Color,
    pub type_error: Color,
}

impl Default for Theme {
    fn default() -> Self {
        let dim = Color::DarkGray;
        Theme {
            foreground: Color::Reset,
            background: None,
            background_opacity: 1.0,
            accent: Color::Cyan,
            highlight_foreground: Color::Black,
            highlight_background: Color::Cyan,
            border: dim,
            dim,
            error: Color::Red,
            header_title: Color::Cyan,
            header_text: Color::Reset,
            status_text: Color::Reset,
            hint_text: dim,
            list_border: dim,
            preview_border: dim,
            repl_border: dim,
            list_text: Color::Reset,
            annotation: dim,
            kind_text: Color::Cyan,
            value_text: Color::Reset,
            type_set: Color::Blue,
            type_list: Color::Green,
            type_string: Color::Yellow,
            type_int: Color::Magenta,
            type_float: Color::Cyan,
            type_bool: Color::LightGreen,
            type_path: Color::LightBlue,
            type_null: Color::Gray,
            type_lambda: Color::LightMagenta,
            type_error: Color::LightRed,
        }
    }
}

impl Theme {
    /// The background to actually paint: `None` (transparent cells,
    /// terminal shows through) when `background_opacity < 1.0`.
    pub fn effective_background(&self) -> Option<Color> {
        if self.background_opacity < 1.0 {
            None
        } else {
            self.background
        }
    }

    /// Color for a value-kind annotation/summary (`"set"`, `"int"`, …).
    pub fn type_color(&self, kind: &str) -> Color {
        match kind {
            "set" => self.type_set,
            "list" => self.type_list,
            "string" => self.type_string,
            "int" => self.type_int,
            "float" => self.type_float,
            "bool" => self.type_bool,
            "path" => self.type_path,
            "null" => self.type_null,
            "lambda" | "function" => self.type_lambda,
            "error" => self.type_error,
            _ => self.annotation,
        }
    }

    fn apply(
        &mut self,
        values: &HashMap<String, String>,
        opacity: Option<f32>,
        warning: &mut Option<String>,
    ) {
        if let Some(v) = opacity.filter(|v| v.is_finite()) {
            self.background_opacity = v.clamp(0.0, 1.0);
        }
        // Pre-parse everything so order of application is deterministic:
        // base keys (with propagation) first, granular keys after.
        let mut parsed: HashMap<&str, Color> = HashMap::new();
        for (key, raw) in values {
            match parse_color(raw) {
                Some(color) => {
                    parsed.insert(key.as_str(), color);
                }
                None => {
                    if warning.is_none() {
                        *warning = Some(format!("theme: unknown color `{}` for `{}`", raw, key));
                    }
                }
            }
        }
        let get = |key: &str| parsed.get(key).copied();

        // Base keys + propagation to fallbacks.
        if let Some(c) = get("foreground") {
            self.foreground = c;
            self.header_text = c;
            self.status_text = c;
            self.list_text = c;
            self.value_text = c;
        }
        if let Some(c) = get("background") {
            self.background = Some(c);
        }
        if let Some(c) = get("accent") {
            self.accent = c;
            self.header_title = c;
            self.kind_text = c;
        }
        if let Some(c) = get("highlight_foreground") {
            self.highlight_foreground = c;
        }
        if let Some(c) = get("highlight_background") {
            self.highlight_background = c;
        }
        if let Some(c) = get("border") {
            self.border = c;
            self.list_border = c;
            self.preview_border = c;
            self.repl_border = c;
        }
        if let Some(c) = get("dim") {
            self.dim = c;
            self.hint_text = c;
            self.annotation = c;
            self.type_set = c;
            self.type_list = c;
            self.type_string = c;
            self.type_int = c;
            self.type_float = c;
            self.type_bool = c;
            self.type_path = c;
            self.type_null = c;
            self.type_lambda = c;
        }
        if let Some(c) = get("error") {
            self.error = c;
            self.type_error = c;
        }

        // Granular overrides.
        if let Some(c) = get("header_title") {
            self.header_title = c;
        }
        if let Some(c) = get("header_text") {
            self.header_text = c;
        }
        if let Some(c) = get("status") {
            self.status_text = c;
        }
        if let Some(c) = get("hint") {
            self.hint_text = c;
        }
        if let Some(c) = get("list_border") {
            self.list_border = c;
        }
        if let Some(c) = get("preview_border") {
            self.preview_border = c;
        }
        if let Some(c) = get("repl_border") {
            self.repl_border = c;
        }
        if let Some(c) = get("list_text") {
            self.list_text = c;
        }
        if let Some(c) = get("annotation") {
            self.annotation = c;
        }
        if let Some(c) = get("kind") {
            self.kind_text = c;
        }
        if let Some(c) = get("value") {
            self.value_text = c;
        }
        if let Some(c) = get("type_set") {
            self.type_set = c;
        }
        if let Some(c) = get("type_list") {
            self.type_list = c;
        }
        if let Some(c) = get("type_string") {
            self.type_string = c;
        }
        if let Some(c) = get("type_int") {
            self.type_int = c;
        }
        if let Some(c) = get("type_float") {
            self.type_float = c;
        }
        if let Some(c) = get("type_bool") {
            self.type_bool = c;
        }
        if let Some(c) = get("type_path") {
            self.type_path = c;
        }
        if let Some(c) = get("type_null") {
            self.type_null = c;
        }
        if let Some(c) = get("type_lambda") {
            self.type_lambda = c;
        }
        if let Some(c) = get("type_error") {
            self.type_error = c;
        }
    }
}

/// Parse a color name ("darkgray", "lightred", ...) or hex ("#rrggbb",
/// "#rgb") into a ratatui color.
pub fn parse_color(s: &str) -> Option<Color> {
    let t = s.trim().to_lowercase().replace(['-', '_', ' '], "");
    let named = match t.as_str() {
        "black" => Some(Color::Black),
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" => Some(Color::Magenta),
        "cyan" => Some(Color::Cyan),
        "gray" | "grey" => Some(Color::Gray),
        "darkgray" | "darkgrey" => Some(Color::DarkGray),
        "lightred" => Some(Color::LightRed),
        "lightgreen" => Some(Color::LightGreen),
        "lightyellow" => Some(Color::LightYellow),
        "lightblue" => Some(Color::LightBlue),
        "lightmagenta" => Some(Color::LightMagenta),
        "lightcyan" => Some(Color::LightCyan),
        "white" => Some(Color::White),
        "reset" => Some(Color::Reset),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let hex = t.strip_prefix('#')?;
    let rgb = |h: &str| -> Option<(u8, u8, u8)> {
        Some((
            u8::from_str_radix(&h[0..2], 16).ok()?,
            u8::from_str_radix(&h[2..4], 16).ok()?,
            u8::from_str_radix(&h[4..6], 16).ok()?,
        ))
    };
    if hex.len() == 6 {
        let (r, g, b) = rgb(hex)?;
        Some(Color::Rgb(r, g, b))
    } else if hex.len() == 3 {
        let expanded: String = hex.chars().flat_map(|c| [c, c]).collect();
        let (r, g, b) = rgb(&expanded)?;
        Some(Color::Rgb(r, g, b))
    } else {
        None
    }
}

/// Non-keybinding, non-theme settings from `[settings]`.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Maximum height (in terminal rows) of the repl output box.
    pub repl_preview_max_height: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            repl_preview_max_height: 20,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
struct RawSettings {
    repl_preview_max_height: Option<u16>,
}

#[derive(Debug, Deserialize, Default)]
struct RawConfig {
    #[serde(default)]
    keybindings: HashMap<String, Vec<String>>,
    #[serde(default)]
    theme: HashMap<String, toml::Value>,
    #[serde(default)]
    settings: RawSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    pub name: String,
    pub path: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BookmarkFile {
    #[serde(default)]
    bookmarks: Vec<Bookmark>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HistoryFile {
    #[serde(default)]
    recent: Vec<Vec<String>>,
}

/// All persisted state.
#[derive(Debug)]
pub struct Store {
    pub dir: PathBuf,
    pub bindings: HashMap<Action, Vec<KeyBinding>>,
    pub bookmarks: Vec<Bookmark>,
    pub history: Vec<Vec<String>>,
    pub repl_history: Vec<String>,
    pub theme: Theme,
    pub settings: Settings,
    pub warning: Option<String>,
}

impl Store {
    /// Load everything from `dir`, creating the directory (and a default
    /// `config.toml`) if needed. Never fails hard: problems become a
    /// warning shown in the UI and defaults are used.
    pub fn load(dir: PathBuf) -> Store {
        let _ = fs::create_dir_all(&dir);
        let mut warning: Option<String> = None;

        // --- config.toml ---
        let config_path = dir.join("config.toml");
        if !config_path.exists() {
            let _ = fs::write(&config_path, DEFAULT_CONFIG);
        }
        let mut specs: HashMap<String, Vec<String>> = default_keybinding_specs()
            .into_iter()
            .map(|(name, keys)| {
                (
                    name.to_string(),
                    keys.iter().map(|s| s.to_string()).collect(),
                )
            })
            .collect();
        let mut theme = Theme::default();
        let mut settings = Settings::default();
        match fs::read_to_string(&config_path) {
            Ok(text) => match toml::from_str::<RawConfig>(&text) {
                Ok(raw) => {
                    for (name, keys) in &raw.keybindings {
                        if Action::from_name(name).is_some() {
                            specs.insert(name.clone(), keys.clone());
                        }
                    }
                    // Theme values are TOML values: colors are strings,
                    // background_opacity is a float (int/string also
                    // accepted). Extract each appropriately.
                    let mut color_values: HashMap<String, String> = HashMap::new();
                    let mut opacity: Option<f32> = None;
                    for (key, value) in &raw.theme {
                        if key == "background_opacity" {
                            let parsed = match value {
                                toml::Value::Float(f) => Some(*f as f32),
                                toml::Value::Integer(i) => Some(*i as f32),
                                toml::Value::String(s) => s.trim().parse::<f32>().ok(),
                                _ => None,
                            };
                            match parsed.filter(|v| v.is_finite()) {
                                Some(v) => opacity = Some(v),
                                None => {
                                    if warning.is_none() {
                                        warning = Some(format!(
                                            "theme: invalid opacity `{value}` for `background_opacity`"
                                        ));
                                    }
                                }
                            }
                        } else if let toml::Value::String(s) = value {
                            color_values.insert(key.clone(), s.clone());
                        }
                    }
                    theme.apply(&color_values, opacity, &mut warning);
                    if let Some(h) = raw.settings.repl_preview_max_height {
                        settings.repl_preview_max_height = h;
                    }
                }
                Err(e) => warning = Some(format!("config.toml: {e} (using defaults)")),
            },
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                warning = Some(format!("could not read config.toml: {e}"))
            }
            _ => {}
        }
        // Special case: the default file lists "top" as ["g", "g", "home"].
        // A single "g" binding means "press g twice" (gg motion); the
        // double-press requirement is implemented in the key handler, so
        // here a duplicated single-char binding collapses to one binding.
        let mut bindings: HashMap<Action, Vec<KeyBinding>> = HashMap::new();
        for action in Action::all() {
            let mut parsed = Vec::new();
            if let Some(list) = specs.get(action.name()) {
                for spec in list {
                    if let Some(b) = KeyBinding::parse(spec) {
                        if !parsed.iter().any(|p: &KeyBinding| {
                            p.code == b.code && p.ctrl == b.ctrl && p.alt == b.alt
                        }) {
                            parsed.push(b);
                        }
                    }
                }
            }
            bindings.insert(action, parsed);
        }

        // --- bookmarks.toml ---
        let bookmarks = match fs::read_to_string(dir.join("bookmarks.toml")) {
            Ok(text) => match toml::from_str::<BookmarkFile>(&text) {
                Ok(f) => f.bookmarks,
                Err(e) => {
                    if warning.is_none() {
                        warning = Some(format!("bookmarks.toml: {e}"));
                    }
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        let bookmarks = bookmarks
            .into_iter()
            .map(|b| Bookmark {
                name: b.name,
                path: b.path,
            })
            .collect();

        // --- history.toml ---
        let history = fs::read_to_string(dir.join("history.toml"))
            .ok()
            .and_then(|text| toml::from_str::<HistoryFile>(&text).ok())
            .map(|f| f.recent)
            .unwrap_or_default();

        // --- repl_history ---
        let repl_history = fs::read_to_string(dir.join("repl_history"))
            .map(|text| {
                text.lines()
                    .map(str::to_string)
                    .filter(|l| !l.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();

        Store {
            dir,
            bindings,
            bookmarks,
            history,
            repl_history,
            theme,
            settings,
            warning,
        }
    }

    pub fn action_keys(&self, code: KeyCode, modifiers: KeyModifiers) -> Option<Action> {
        for action in Action::all() {
            if let Some(list) = self.bindings.get(&action) {
                if list.iter().any(|b| b.matches(code, modifiers)) {
                    return Some(action);
                }
            }
        }
        None
    }

    pub fn save_bookmarks(&self) {
        let file = BookmarkFile {
            bookmarks: self
                .bookmarks
                .iter()
                .map(|b| Bookmark {
                    name: b.name.clone(),
                    path: b.path.clone(),
                })
                .collect(),
        };
        if let Ok(text) = toml::to_string(&file) {
            let _ = fs::write(self.dir.join("bookmarks.toml"), text);
        }
    }

    pub fn save_history(&self) {
        let file = HistoryFile {
            recent: self.history.clone(),
        };
        if let Ok(text) = toml::to_string(&file) {
            let _ = fs::write(self.dir.join("history.toml"), text);
        }
    }

    pub fn save_repl_history(&self) {
        let mut text = String::new();
        for line in &self.repl_history {
            text.push_str(line);
            text.push('\n');
        }
        let _ = fs::write(self.dir.join("repl_history"), text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_key_specs() {
        let j = KeyBinding::parse("j").unwrap();
        assert!(j.matches(KeyCode::Char('j'), KeyModifiers::NONE));
        assert!(!j.matches(KeyCode::Char('J'), KeyModifiers::NONE));
        let cd = KeyBinding::parse("ctrl-d").unwrap();
        assert!(cd.matches(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(!cd.matches(KeyCode::Char('d'), KeyModifiers::NONE));
        assert_eq!(KeyBinding::parse("esc").unwrap().code, KeyCode::Esc);
        assert_eq!(KeyBinding::parse("enter").unwrap().code, KeyCode::Enter);
        assert_eq!(KeyBinding::parse("down").unwrap().code, KeyCode::Down);
        assert_eq!(
            KeyBinding::parse("shift-G").unwrap().code,
            KeyCode::Char('G')
        );
        assert!(KeyBinding::parse("notakey").is_none());
        assert!(KeyBinding::parse("ctrl-").is_none());
    }

    #[test]
    fn parse_colors() {
        assert_eq!(parse_color("cyan"), Some(Color::Cyan));
        assert_eq!(parse_color("dark-gray"), Some(Color::DarkGray));
        assert_eq!(parse_color("#89b4fa"), Some(Color::Rgb(0x89, 0xb4, 0xfa)));
        assert_eq!(parse_color("#abc"), Some(Color::Rgb(0xaa, 0xbb, 0xcc)));
        assert_eq!(parse_color("255,0,0"), None);
        assert_eq!(parse_color("#xyz"), None);
        assert_eq!(parse_color("nope"), None);
    }

    #[test]
    fn settings_parse() {
        let raw: RawConfig = toml::from_str(DEFAULT_CONFIG).unwrap();
        assert_eq!(raw.settings.repl_preview_max_height, Some(20));
        let bare: RawConfig = toml::from_str("").unwrap();
        assert_eq!(bare.settings.repl_preview_max_height, None);
        assert_eq!(Settings::default().repl_preview_max_height, 20);
    }

    #[test]
    fn theme_is_exhaustive_and_fallbacks_propagate() {
        let raw: RawConfig = toml::from_str(DEFAULT_CONFIG).unwrap();
        let expected = [
            "foreground",
            "background",
            "background_opacity",
            "accent",
            "highlight_foreground",
            "highlight_background",
            "border",
            "dim",
            "error",
            "header_title",
            "header_text",
            "status",
            "hint",
            "list_border",
            "preview_border",
            "repl_border",
            "list_text",
            "annotation",
            "kind",
            "value",
            "type_set",
            "type_list",
            "type_string",
            "type_int",
            "type_float",
            "type_bool",
            "type_path",
            "type_null",
            "type_lambda",
            "type_error",
        ];
        assert_eq!(raw.theme.len(), expected.len(), "theme key count");
        for key in expected {
            assert!(raw.theme.contains_key(key), "missing theme key {key}");
            if key == "background_opacity" {
                assert!(
                    matches!(
                        raw.theme[key],
                        toml::Value::Float(_) | toml::Value::Integer(_) | toml::Value::String(_)
                    ),
                    "bad opacity value"
                );
            } else {
                assert!(
                    raw.theme[key].as_str().and_then(parse_color).is_some(),
                    "bad color for {key}"
                );
            }
        }

        // Opacity: <1.0 means transparent (no painted background).
        let mut themed = Theme::default();
        let mut warning = None;
        themed.apply(
            &HashMap::from([("background".to_string(), "#282828".to_string())]),
            Some(0.85),
            &mut warning,
        );
        assert_eq!(themed.background_opacity, 0.85);
        assert_eq!(themed.effective_background(), None);
        let mut themed = Theme::default();
        themed.apply(&HashMap::new(), Some(2.5), &mut warning);
        assert_eq!(themed.background_opacity, 1.0); // clamped

        // Base propagation + granular override wins.
        let mut theme = Theme::default();
        let mut warning = None;
        theme.apply(
            &HashMap::from([
                ("accent".to_string(), "#ff0000".to_string()),
                ("dim".to_string(), "#00ff00".to_string()),
                ("type_int".to_string(), "#0000ff".to_string()),
            ]),
            None,
            &mut warning,
        );
        assert_eq!(theme.accent, Color::Rgb(255, 0, 0));
        assert_eq!(theme.header_title, Color::Rgb(255, 0, 0));
        assert_eq!(theme.kind_text, Color::Rgb(255, 0, 0));
        assert_eq!(theme.type_string, Color::Rgb(0, 255, 0)); // via dim
        assert_eq!(theme.type_int, Color::Rgb(0, 0, 255)); // explicit wins
        assert_eq!(theme.type_color("string"), Color::Rgb(0, 255, 0));
        assert_eq!(theme.type_color("error"), theme.type_error);
        assert!(warning.is_none());
    }

    #[test]
    fn default_config_parses() {
        let raw: RawConfig = toml::from_str(DEFAULT_CONFIG).unwrap();
        assert!(raw.keybindings.contains_key("quit"));
        assert!(raw.keybindings.contains_key("preview_scroll_down"));
        assert!(Action::from_name("external_repl").is_some());
        assert!(Action::from_name("preview_scroll_up").is_some());
    }
}
