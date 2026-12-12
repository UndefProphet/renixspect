//! Rendering with ratatui: header, item list with per-item kind
//! annotations and loading indicators, preview pane, the collapsible
//! repl output box along the bottom, and a two-row status area (message
//! or input on top, always-visible keybinding hints below). All colors
//! come from the `[theme]` section of config.toml.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, List, ListItem, Paragraph, Wrap},
    Frame,
};

use crate::app::{App, Mode, Screen};
use crate::attrpath::format_path;
use crate::config::Theme;
use crate::nix::{truncate, ChildInfo, Node};

fn fg_style(theme: &Theme, color: Color) -> Style {
    let mut style = Style::default().fg(color);
    if let Some(bg) = theme.effective_background() {
        style = style.bg(bg);
    }
    style
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    app.sync_list_states();
    let area = frame.area();
    let theme = &app.store.theme;
    if let Some(bg) = theme.effective_background() {
        frame.render_widget(Block::default().style(Style::default().bg(bg)), area);
    }

    let repl_height = repl_box_height(app);
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(repl_height),
        Constraint::Length(2),
    ])
    .split(area);
    let body = Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(chunks[1]);
    // Inner height of the list (for half-page motions).
    app.list_height = body[0].height.saturating_sub(2).max(1);
    // Pane rectangles for mouse hit-testing.
    app.layout_list = body[0];
    app.layout_preview = body[1];
    app.layout_repl = if repl_height > 0 {
        Some(chunks[2])
    } else {
        None
    };

    draw_header(frame, app, chunks[0]);
    draw_list(frame, app, body[0]);
    draw_preview(frame, app, body[1]);
    if repl_height > 0 {
        draw_repl_box(frame, app, chunks[2]);
    }
    draw_status(frame, app, chunks[3]);
}

/// Height of the repl output box at the bottom (0 = collapsed/hidden).
/// Grows with the output up to `repl_preview_max_height` from the config
/// (default 20 rows), with a minimum of 6 rows when there is output.
fn repl_box_height(app: &App) -> u16 {
    if !app.repl_preview_open {
        return 0;
    }
    let max_h = app.store.settings.repl_preview_max_height.max(3);
    let in_repl = matches!(app.mode, Mode::Repl(_));
    match &app.repl_output {
        Some(output) => {
            let lines = output.lines().count() as u16;
            (lines + 2).clamp(6.min(max_h), max_h)
        }
        None if in_repl => 4.clamp(3, max_h),
        None => 0,
    }
}

/// Oscillating-boxes loading animation: a filled box sweeps back and
/// forth across `cells` empty boxes, in place (constant width).
/// `elapsed_ms` drives the sweep (one step every 120ms).
fn oscillating_boxes(elapsed_ms: u128, cells: usize) -> String {
    if cells <= 1 {
        return "■".to_string();
    }
    let cycle = (2 * cells - 2) as u128;
    let step = ((elapsed_ms / 120) % cycle) as usize;
    let pos = if step < cells {
        step
    } else {
        cycle as usize - step
    };
    let mut out = String::with_capacity(cells * 3);
    for i in 0..cells {
        out.push(if i == pos { '■' } else { '□' });
    }
    out
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let theme = &app.store.theme;
    let mut spans = vec![
        Span::styled(
            "renixspect",
            fg_style(theme, theme.header_title).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  {}   [{}]",
                format_path(app.current_path()),
                app.root_label
            ),
            fg_style(theme, theme.header_text),
        ),
    ];
    if app.is_busy() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            oscillating_boxes(app.busy_elapsed().as_millis(), 5),
            fg_style(theme, theme.accent),
        ));
        spans.push(Span::styled(
            " evaluating…",
            fg_style(theme, theme.header_text),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn themed_block(theme: &Theme, title: String, border: Color) -> Block<'static> {
    let mut block = Block::default().title(title).borders(Borders::ALL);
    block = block.border_style(fg_style(theme, border));
    if let Some(bg) = theme.effective_background() {
        block = block.style(Style::default().bg(bg));
    }
    block
}

fn styled_list<'a>(theme: &Theme, items: Vec<ListItem<'a>>) -> List<'a> {
    List::new(items)
        .style(fg_style(theme, theme.list_text))
        .highlight_style(
            Style::default()
                .fg(theme.highlight_foreground)
                .bg(theme.highlight_background)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ")
}

/// One-line annotation for a child, e.g. `<set> {5}`, `<int> 80`, `<error>`.
fn annotation(info: &ChildInfo) -> String {
    match info.kind.as_str() {
        "set" => format!("<set> {{{}}}", info.count.unwrap_or(0)),
        "list" => format!("<list> [{}]", info.count.unwrap_or(0)),
        "lambda" => "<lambda>".to_string(),
        "error" => "<error>".to_string(),
        "null" => "<null>".to_string(),
        scalar => format!("<{}> {}", scalar, scalar_preview(info.value.as_ref())),
    }
}

/// Short one-line rendering of a JSON scalar value.
fn scalar_preview(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(s)) => truncate(&format!("{:?}", s), 32),
        Some(other) => truncate(&other.to_string(), 32),
        None => String::new(),
    }
}

/// Width (cells) of the per-item loading indicator.
const ITEM_BAR_WIDTH: usize = 5;

/// Oscillating boxes for one list item, right-aligned, in place.
/// The filled box sweeps based on how long this item has been loading
/// (offset per item so neighbours don't move in lockstep).
fn item_loading_bar(
    theme: &Theme,
    app: &App,
    parent: &[String],
    name: &str,
) -> Option<Vec<Span<'static>>> {
    if !app.item_pending(parent, name) {
        return None;
    }
    let elapsed_ms = app
        .item_fetch_elapsed(parent, name)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut hash: u64 = 5381;
    for seg in parent.iter().chain(std::iter::once(&name.to_string())) {
        for b in seg.bytes() {
            hash = hash.wrapping_mul(33).wrapping_add(b as u64);
        }
    }
    let offset = (hash % 900) as u128;
    let boxes = oscillating_boxes(elapsed_ms + offset, ITEM_BAR_WIDTH);
    // Split into filled/dim runs for coloring: exactly one '■'.
    let pos = boxes.chars().position(|c| c == '■').unwrap_or(0);
    let mut spans = Vec::new();
    if pos > 0 {
        spans.push(Span::styled("□".repeat(pos), fg_style(theme, theme.dim)));
    }
    spans.push(Span::styled("■", fg_style(theme, theme.accent)));
    if pos + 1 < ITEM_BAR_WIDTH {
        spans.push(Span::styled(
            "□".repeat(ITEM_BAR_WIDTH - pos - 1),
            fg_style(theme, theme.dim),
        ));
    }
    Some(spans)
}

fn item_label<'a>(
    theme: &Theme,
    app: &App,
    parent: &[String],
    name: &str,
    avail_width: u16,
) -> Line<'a> {
    let mut spans: Vec<Span> = Vec::new();
    let mut left_len = name.chars().count();
    spans.push(Span::raw(name.to_string()));
    if let Some(info) = app.child_info_of(parent, name) {
        let ann = format!("  {}", annotation(info));
        left_len += ann.chars().count();
        spans.push(Span::styled(
            ann,
            fg_style(theme, theme.type_color(&info.kind)),
        ));
    } else if let Some(node) = {
        let mut child = parent.to_vec();
        child.push(name.to_string());
        app.node_at(&child)
    } {
        // No kinds info (e.g. a repl assignment row at the root): fall
        // back to annotating from the fetched node itself.
        let (ann_text, kind_key) = match node {
            Node::Attrs(keys) => (format!("<set> {{{}}}", keys.len()), "set".to_string()),
            Node::List(items) => (format!("<list> [{}]", items.len()), "list".to_string()),
            Node::Scalar { kind, value } => (
                format!("<{}> {}", kind, scalar_preview(Some(value))),
                kind.clone(),
            ),
            Node::Function => ("<lambda>".to_string(), "lambda".to_string()),
        };
        let ann = format!("  {}", ann_text);
        left_len += ann.chars().count();
        spans.push(Span::styled(
            ann,
            fg_style(theme, theme.type_color(&kind_key)),
        ));
    }
    if let Some(bar) = item_loading_bar(theme, app, parent, name) {
        let avail = avail_width as usize;
        if avail > left_len + ITEM_BAR_WIDTH + 1 {
            let pad = avail - left_len - ITEM_BAR_WIDTH;
            spans.push(Span::raw(" ".repeat(pad)));
            spans.extend(bar);
        }
    }
    Line::from(spans)
}

fn draw_list(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.store.theme.clone();
    match app.screen {
        Screen::Browser => {
            let current = app.current_path().to_vec();
            let title = format!(" {} ", format_path(&current));
            // Inner width minus borders and the highlight symbol, so
            // right-aligned loading bars land on the last column.
            let avail = area.width.saturating_sub(4);
            let items: Vec<ListItem> = match app.children_of_display(&current) {
                Some(children) => children
                    .iter()
                    .map(|c| ListItem::new(item_label(&theme, app, &current, c, avail)))
                    .collect(),
                None => {
                    if app.error_at(&current).is_some() {
                        vec![ListItem::new("(error — see preview)")]
                    } else if app.node_at(&current).is_some() {
                        // Scalar/function node: no children to list.
                        vec![ListItem::new("(leaf value — see preview)")]
                    } else {
                        vec![ListItem::new("(loading…)")]
                    }
                }
            };
            let list =
                styled_list(&theme, items).block(themed_block(&theme, title, theme.list_border));
            frame.render_stateful_widget(list, area, &mut app.browser_state);
        }
        Screen::Bookmarks => {
            let items: Vec<ListItem> = app
                .store
                .bookmarks
                .iter()
                .map(|b| ListItem::new(format!("{}  →  {}", b.name, format_path(&b.path))))
                .collect();
            let items = if items.is_empty() {
                vec![ListItem::new("(no bookmarks — press s in the browser)")]
            } else {
                items
            };
            let list = styled_list(&theme, items).block(themed_block(
                &theme,
                " Bookmarks ".to_string(),
                theme.list_border,
            ));
            frame.render_stateful_widget(list, area, &mut app.bookmarks_state);
        }
        Screen::History => {
            let items: Vec<ListItem> = app
                .store
                .history
                .iter()
                .map(|p| ListItem::new(format_path(p)))
                .collect();
            let items = if items.is_empty() {
                vec![ListItem::new("(no history yet)")]
            } else {
                items
            };
            let list = styled_list(&theme, items).block(themed_block(
                &theme,
                " History ".to_string(),
                theme.list_border,
            ));
            frame.render_stateful_widget(list, area, &mut app.history_state);
        }
    }
}

/// Single-line summary of a node's kind, e.g. `set {5}`, `int = 80`.
/// (kind label, optional `= value` label, type key for coloring) for
/// the preview summary line.
fn summary_parts(app: &App, path: &[String]) -> (String, Option<String>, String) {
    if let Some(node) = app.node_at(path) {
        return match node {
            Node::Attrs(keys) => (format!("set {{{}}}", keys.len()), None, "set".into()),
            Node::List(items) => (format!("list [{}]", items.len()), None, "list".into()),
            Node::Scalar { kind, value } => (
                kind.clone(),
                Some(scalar_preview(Some(value))),
                kind.clone(),
            ),
            Node::Function => ("lambda".to_string(), None, "lambda".into()),
        };
    }
    // Fall back to the parent's batched info before the node is fetched.
    if let Some((last, parent)) = path.split_last() {
        if let Some(info) = app.child_info_of(parent, last) {
            return match info.kind.as_str() {
                "set" => (
                    format!("set {{{}}}", info.count.unwrap_or(0)),
                    None,
                    "set".into(),
                ),
                "list" => (
                    format!("list [{}]", info.count.unwrap_or(0)),
                    None,
                    "list".into(),
                ),
                "lambda" => ("lambda".to_string(), None, "lambda".into()),
                "error" => ("error".to_string(), None, "error".into()),
                "null" => ("null".to_string(), None, "null".into()),
                scalar => (
                    scalar.to_string(),
                    Some(scalar_preview(info.value.as_ref())),
                    scalar.to_string(),
                ),
            };
        }
    }
    if app.error_at(path).is_some() {
        ("error".to_string(), None, "error".into())
    } else {
        ("loading…".to_string(), None, String::new())
    }
}

/// One preview-body line for a child key, annotated with its type/size
/// when kind info for the previewed container has arrived.
fn annotated_key_line<'a>(app: &App, parent: &[String], key: &str) -> Line<'a> {
    let theme = &app.store.theme;
    let mut spans = vec![Span::raw(format!("  {}", key))];
    if let Some(info) = app.child_info_of(parent, key) {
        spans.push(Span::styled(
            format!("  {}", annotation(info)),
            fg_style(theme, theme.type_color(&info.kind)),
        ));
    }
    Line::from(spans)
}

fn node_details(app: &App, path: &[String], lines: &mut Vec<Line>) {
    if let Some(err) = app.error_at(path) {
        lines.push(Line::from("error:"));
        for l in err.lines() {
            lines.push(Line::from(l.to_string()));
        }
        return;
    }
    let Some(node) = app.node_at(path) else {
        lines.push(Line::from("(loading…)"));
        return;
    };
    match node {
        Node::Attrs(keys) => {
            for k in keys.iter().take(80) {
                lines.push(annotated_key_line(app, path, k));
            }
            if keys.len() > 80 {
                lines.push(Line::from(format!("  … and {} more", keys.len() - 80)));
            }
        }
        Node::List(items) => {
            for k in items.iter().take(80) {
                lines.push(annotated_key_line(app, path, k));
            }
            if items.len() > 80 {
                lines.push(Line::from(format!("  … and {} more", items.len() - 80)));
            }
        }
        Node::Scalar { value, .. } => {
            let text = match value {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let style = fg_style(&app.store.theme, app.store.theme.value_text);
            for l in truncate(&text, 6000).lines() {
                lines.push(Line::from(Span::styled(l.to_string(), style)));
            }
        }
        Node::Function => {
            lines.push(Line::from(
                "Functions cannot be inspected; select a value instead.",
            ));
        }
    }
}

fn draw_preview(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.store.theme.clone();
    let mut lines: Vec<Line> = Vec::new();

    let (title_path, describe_path): (String, Option<Vec<String>>) = match app.screen {
        Screen::Browser => {
            let shown = app
                .selected_child_path()
                .unwrap_or_else(|| app.current_path().to_vec());
            (format_path(&shown), Some(shown))
        }
        Screen::Bookmarks => match app.store.bookmarks.get(app.bookmark_sel) {
            Some(b) => (
                format!("{} → {}", b.name, format_path(&b.path)),
                Some(b.path.clone()),
            ),
            None => ("(no bookmark selected)".to_string(), None),
        },
        Screen::History => match app.store.history.get(app.history_sel) {
            Some(p) => (format_path(p), Some(p.clone())),
            None => ("(no history yet)".to_string(), None),
        },
    };

    if let Some(path) = &describe_path {
        let (kind_label, value_label, type_key) = summary_parts(app, path);
        let mut spans = vec![Span::styled(
            format!("{} : ", title_path),
            fg_style(&theme, theme.foreground).add_modifier(Modifier::BOLD),
        )];
        if let Some(value) = value_label {
            spans.push(Span::styled(
                format!("{} = ", kind_label),
                fg_style(&theme, theme.type_color(&type_key)).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                value,
                fg_style(&theme, theme.value_text).add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                kind_label,
                fg_style(&theme, theme.kind_text).add_modifier(Modifier::BOLD),
            ));
        }
        lines.push(Line::from(spans));
        lines.push(Line::from(""));
        node_details(app, path, &mut lines);
    } else {
        lines.push(Line::from(title_path));
    }

    // Show a different value → start reading from the top again.
    let target = describe_path.clone().unwrap_or_default();
    if app.preview_target.as_ref() != Some(&target) {
        app.preview_scroll = 0;
        app.preview_target = Some(target);
    }

    let paragraph = Paragraph::new(Text::from(lines))
        .style(fg_style(&theme, theme.foreground))
        .block(themed_block(
            &theme,
            " Preview ".to_string(),
            theme.preview_border,
        ))
        .wrap(Wrap { trim: false });
    // Clamp the scroll offset to the wrapped content, so scrolling to
    // the end and then moving back up responds immediately.
    let max_scroll = paragraph
        .line_count(area.width)
        .saturating_sub(area.height as usize);
    let scroll = (app.preview_scroll as usize).min(max_scroll) as u16;
    app.preview_scroll = scroll;
    frame.render_widget(paragraph.scroll((scroll, 0)), area);
}

/// The repl's own output, in a horizontal box along the bottom.
/// Collapsible with the `toggle_repl_preview` action (default Ctrl-R).
fn draw_repl_box(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.store.theme.clone();
    let text: Vec<String> = match &app.repl_output {
        Some(output) => output.lines().map(str::to_string).collect(),
        None => vec![
            "(no repl output yet — Tab completes, Enter evaluates)".to_string(),
            "Ctrl-R toggles this box".to_string(),
        ],
    };
    let inner = area.height.saturating_sub(2).max(1) as usize;
    // `repl_scroll` counts rows back from the tail; 0 follows new output.
    let max_scroll = text.len().saturating_sub(inner);
    let scroll = (app.repl_scroll as usize).min(max_scroll);
    app.repl_scroll = scroll as u16;
    let start = text.len().saturating_sub(inner + scroll);
    let lines: Vec<Line> = text[start..]
        .iter()
        .map(|l| Line::from(l.as_str()))
        .collect();
    let paragraph = Paragraph::new(Text::from(lines))
        .style(fg_style(&theme, theme.foreground))
        .block(themed_block(
            &theme,
            " REPL ".to_string(),
            theme.repl_border,
        ))
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, area);
}

/// Keybinding hints for the current mode/screen, always shown on the
/// bottom row regardless of any status message.
fn hints_for(app: &App) -> &'static str {
    match &app.mode {
        Mode::Search(_) => "enter done (keeps query for n/N) · esc cancel · ↑↓ next/prev match",
        Mode::Goto(_) => "tab complete · enter go · esc cancel (starts at current path)",
        Mode::Repl(_) => "tab complete · ↑↓ history · enter evaluate · esc cancel · ctrl-r box",
        Mode::BookmarkName(_) => "enter save bookmark · esc cancel",
        Mode::Normal => match app.screen {
            Screen::Browser => {
                "j/k move · h back · l enter · gg/G top/bottom · / search · . goto · : repl \
                 · R native repl · r refresh · y yank · s bookmark · m marks · H history \
                 · J/K scroll preview · q"
            }
            Screen::Bookmarks => {
                "j/k move · enter jump · d delete · esc/m back · J/K scroll preview · q quit"
            }
            Screen::History => {
                "j/k move · enter jump · d delete · esc/H back · J/K scroll preview · q quit"
            }
        },
    }
}

fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.store.theme.clone();
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);
    let (prompt, text, cursor) = match &app.mode {
        Mode::Normal => (None, None, 0usize),
        Mode::Search(input) => (Some("/"), Some(input.text.clone()), input.cursor),
        Mode::Goto(input) => (Some("goto: "), Some(input.text.clone()), input.cursor),
        Mode::Repl(input) => (Some("nix-repl> "), Some(input.text.clone()), input.cursor),
        Mode::BookmarkName(input) => (
            Some("bookmark name: "),
            Some(input.text.clone()),
            input.cursor,
        ),
    };

    match (prompt, text) {
        (Some(prompt), Some(text)) => {
            let shown = format!("{}{}", prompt, text);
            frame.render_widget(
                Paragraph::new(shown.as_str()).style(fg_style(&theme, theme.foreground)),
                rows[0],
            );
            let x = rows[0].x + (prompt.len() + cursor) as u16;
            if x < rows[0].x + rows[0].width {
                frame.set_cursor_position((x, rows[0].y));
            }
        }
        _ => {
            let text = if !app.status.is_empty() {
                app.status.clone()
            } else if app.repl_output.is_some() && !app.repl_preview_open {
                "repl output hidden — Ctrl-R to show".to_string()
            } else {
                String::new()
            };
            frame.render_widget(
                Paragraph::new(text).style(fg_style(&theme, theme.status_text)),
                rows[0],
            );
        }
    }

    // Always-visible keybinding hints.
    frame.render_widget(
        Paragraph::new(hints_for(app)).style(fg_style(&theme, theme.hint_text)),
        rows[1],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oscillating_boxes_sweeps_in_place() {
        // Constant width, exactly one filled box, position ping-pongs.
        let frames: Vec<String> = (0..9).map(|i| oscillating_boxes(i * 120, 5)).collect();
        assert!(frames.iter().all(|f| f.chars().count() == 5));
        assert!(frames.iter().all(|f| f.matches('■').count() == 1));
        assert_eq!(frames[0], "■□□□□");
        assert_eq!(frames[4], "□□□□■");
        assert_eq!(frames[8], "■□□□□"); // full cycle back to start
        assert_eq!(oscillating_boxes(0, 1), "■");
    }
}
