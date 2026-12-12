//! Application state and key handling. All `nix eval` work happens on a
//! background thread pool (`Job`/`Reply` over std mpsc channels); the UI
//! thread never blocks on Nix. A monotonically increasing generation
//! number tags every request so stale results (e.g. after a refresh) are
//! simply dropped. Prefetch/kinds jobs additionally carry a prefetch
//! epoch: navigating into an item bumps the epoch, and queued (not yet
//! started) jobs from the old epoch are dropped without evaluating.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::widgets::ListState;

use crate::attrpath::{format_path, format_segment, parse_path, prefixes, split_last_dot};
use crate::config::{Action, Store};
use crate::nix::{self, ChildInfo, Node, ReplOutcome};

/// Whether `(column, row)` lies inside `area`.
fn rect_contains(area: Rect, column: u16, row: u16) -> bool {
    area.width > 0
        && area.height > 0
        && column >= area.x
        && column < area.x.saturating_add(area.width)
        && row >= area.y
        && row < area.y.saturating_add(area.height)
}

pub enum Job {
    /// Shallow node fetch (cheap: forces nothing below the target).
    /// `prefetch` jobs are cancellable via `epoch` (see module docs);
    /// essential fetches (current/selected/parent) are never cancelled.
    Fetch {
        gen: u64,
        path: Vec<String>,
        prefetch: bool,
        epoch: u64,
        /// Non-empty when `path` starts with a repl assignment variable.
        assignments: Vec<(String, String)>,
    },
    /// Batched kind annotations for the children of `path`.
    /// Cancellable via `epoch` like prefetch fetches.
    Kinds {
        gen: u64,
        path: Vec<String>,
        epoch: u64,
        assignments: Vec<(String, String)>,
    },
    Repl {
        gen: u64,
        line: String,
        current: Vec<String>,
        assignments: Vec<(String, String)>,
    },
}

pub enum Reply {
    Fetched {
        gen: u64,
        path: Vec<String>,
        result: Result<Node, String>,
    },
    KindsDone {
        gen: u64,
        path: Vec<String>,
        result: Result<Vec<ChildInfo>, String>,
    },
    /// A queued prefetch/kinds job was dropped before evaluating.
    Cancelled {
        gen: u64,
        path: Vec<String>,
    },
    KindsCancelled {
        gen: u64,
        path: Vec<String>,
    },
    ReplDone {
        gen: u64,
        line: String,
        outcome: Result<ReplOutcome, String>,
    },
}

/// How many `nix eval` subprocesses may run at once: all cores, clamped
/// to a sane range. Prefetching a whole list queues many fetches; the
/// pool keeps the machine sane while still evaluating items in parallel
/// instead of one after another.
fn max_parallel_evals() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8)
}

/// Per-thread worker state: at most one persistent repl process.
struct WorkerState {
    repl: Option<crate::repl::ReplProcess>,
    repl_gen: u64,
    /// Cached whether the root value is an attribute set (needed to
    /// generate assignment-scoped expressions).
    root_is_attrs: Option<bool>,
}

impl WorkerState {
    fn ensure_repl(&mut self, nix: &str, root_expr: &str, pool_gen: &Arc<AtomicU64>) -> bool {
        if self.repl.is_none() {
            match crate::repl::ReplProcess::spawn(nix, root_expr) {
                Ok(p) => {
                    self.repl = Some(p);
                    self.repl_gen = pool_gen.load(Ordering::SeqCst);
                    self.root_is_attrs = None;
                }
                Err(_) => return false,
            }
        }
        true
    }

    fn drop_repl(&mut self) {
        self.repl = None;
        self.root_is_attrs = None;
    }

    fn root_is_attrs(&mut self, nix: &str, root_expr: &str, pool_gen: &Arc<AtomicU64>) -> bool {
        if let Some(v) = self.root_is_attrs {
            return v;
        }
        let result = if self.ensure_repl(nix, root_expr, pool_gen) {
            match self.repl.as_mut().unwrap().shallow(&[]) {
                Ok(node) => Ok(matches!(node, Node::Attrs(_))),
                Err(_) => {
                    self.drop_repl();
                    nix::fetch_shallow(nix, root_expr, &[]).map(|n| matches!(n, Node::Attrs(_)))
                }
            }
        } else {
            nix::fetch_shallow(nix, root_expr, &[]).map(|n| matches!(n, Node::Attrs(_)))
        };
        let value = result.unwrap_or(false);
        self.root_is_attrs = Some(value);
        value
    }

    /// Shallow fetch via the persistent repl, falling back to a fresh
    /// `nix eval` subprocess on any repl failure (spawn, protocol,
    /// evaluation error — the subprocess surfaces the real message).
    fn shallow(
        &mut self,
        nix: &str,
        root_expr: &str,
        pool_gen: &Arc<AtomicU64>,
        path: &[String],
    ) -> Result<Node, String> {
        if !self.ensure_repl(nix, root_expr, pool_gen) {
            return nix::fetch_shallow(nix, root_expr, path);
        }
        match self.repl.as_mut().unwrap().shallow(path) {
            Ok(node) => Ok(node),
            Err(_) => {
                self.drop_repl();
                nix::fetch_shallow(nix, root_expr, path)
            }
        }
    }

    fn shallow_scoped(
        &mut self,
        nix: &str,
        root_expr: &str,
        pool_gen: &Arc<AtomicU64>,
        assignments: &[(String, String)],
        path: &[String],
    ) -> Result<Node, String> {
        let root_is_attrs = self.root_is_attrs(nix, root_expr, pool_gen);
        if !self.ensure_repl(nix, root_expr, pool_gen) {
            return nix::fetch_shallow_scoped(nix, root_expr, assignments, root_is_attrs, path);
        }
        match self
            .repl
            .as_mut()
            .unwrap()
            .shallow_scoped(assignments, root_is_attrs, path)
        {
            Ok(node) => Ok(node),
            Err(_) => {
                self.drop_repl();
                nix::fetch_shallow_scoped(nix, root_expr, assignments, root_is_attrs, path)
            }
        }
    }

    fn kinds(
        &mut self,
        nix: &str,
        root_expr: &str,
        pool_gen: &Arc<AtomicU64>,
        path: &[String],
    ) -> Result<Vec<ChildInfo>, String> {
        if !self.ensure_repl(nix, root_expr, pool_gen) {
            return nix::fetch_kinds(nix, root_expr, path);
        }
        match self.repl.as_mut().unwrap().kinds(path) {
            Ok(infos) => Ok(infos),
            Err(_) => {
                self.drop_repl();
                nix::fetch_kinds(nix, root_expr, path)
            }
        }
    }

    fn kinds_scoped(
        &mut self,
        nix: &str,
        root_expr: &str,
        pool_gen: &Arc<AtomicU64>,
        assignments: &[(String, String)],
        path: &[String],
    ) -> Result<Vec<ChildInfo>, String> {
        let root_is_attrs = self.root_is_attrs(nix, root_expr, pool_gen);
        if !self.ensure_repl(nix, root_expr, pool_gen) {
            return nix::fetch_kinds_scoped(nix, root_expr, assignments, root_is_attrs, path);
        }
        match self
            .repl
            .as_mut()
            .unwrap()
            .kinds_scoped(assignments, root_is_attrs, path)
        {
            Ok(infos) => Ok(infos),
            Err(_) => {
                self.drop_repl();
                nix::fetch_kinds_scoped(nix, root_expr, assignments, root_is_attrs, path)
            }
        }
    }
}

/// Spawn the worker pool: `max_parallel_evals()` long-lived threads,
/// each owning at most one persistent `nix repl` process (spawned
/// lazily on its first fetch job, restarted whenever `pool_gen`
/// changes — i.e. on refresh). Jobs are pulled from a shared queue;
/// the lock is held only while receiving, never while evaluating.
pub fn spawn_worker(
    nix: String,
    root_expr: String,
    prefetch_epoch: Arc<AtomicU64>,
    pool_gen: Arc<AtomicU64>,
) -> (Sender<Job>, Receiver<Reply>) {
    let (job_tx, job_rx) = channel::<Job>();
    let (reply_tx, reply_rx) = channel::<Reply>();
    let job_rx = Arc::new(std::sync::Mutex::new(job_rx));
    for _ in 0..max_parallel_evals() {
        let job_rx = job_rx.clone();
        let reply_tx = reply_tx.clone();
        let nix = nix.clone();
        let root_expr = root_expr.clone();
        let prefetch_epoch = prefetch_epoch.clone();
        let pool_gen = pool_gen.clone();
        std::thread::spawn(move || {
            let mut state = WorkerState {
                repl: None,
                repl_gen: 0,
                root_is_attrs: None,
            };
            loop {
                let job = {
                    let lock = job_rx.lock().unwrap();
                    lock.recv()
                };
                let Ok(job) = job else { break };

                // Drop not-yet-started cancellable jobs from an old
                // epoch (the user has since navigated into an item).
                let cancelled = match &job {
                    Job::Fetch {
                        prefetch: true,
                        epoch,
                        ..
                    } => *epoch != prefetch_epoch.load(Ordering::SeqCst),
                    Job::Kinds { epoch, .. } => *epoch != prefetch_epoch.load(Ordering::SeqCst),
                    _ => false,
                };
                if cancelled {
                    let reply = match job {
                        Job::Fetch { gen, path, .. } => Reply::Cancelled { gen, path },
                        Job::Kinds { gen, path, .. } => Reply::KindsCancelled { gen, path },
                        Job::Repl { .. } => unreachable!("repl jobs are never cancelled"),
                    };
                    let _ = reply_tx.send(reply);
                    continue;
                }

                // Refresh bumped the pool generation: kill the stale
                // repl (its root value is memoized) and respawn lazily.
                if state.repl.is_some() && state.repl_gen != pool_gen.load(Ordering::SeqCst) {
                    state.drop_repl();
                }

                let reply = match job {
                    Job::Fetch {
                        gen,
                        path,
                        assignments,
                        ..
                    } => {
                        let result = if assignments.is_empty() {
                            state.shallow(&nix, &root_expr, &pool_gen, &path)
                        } else {
                            state.shallow_scoped(&nix, &root_expr, &pool_gen, &assignments, &path)
                        };
                        Reply::Fetched { gen, path, result }
                    }
                    Job::Kinds {
                        gen,
                        path,
                        assignments,
                        ..
                    } => {
                        let result = if assignments.is_empty() {
                            state.kinds(&nix, &root_expr, &pool_gen, &path)
                        } else {
                            state.kinds_scoped(&nix, &root_expr, &pool_gen, &assignments, &path)
                        };
                        Reply::KindsDone { gen, path, result }
                    }
                    Job::Repl {
                        gen,
                        line,
                        current,
                        assignments,
                    } => {
                        let outcome =
                            nix::eval_repl(&nix, &root_expr, &current, &line, &assignments);
                        Reply::ReplDone { gen, line, outcome }
                    }
                };
                if reply_tx.send(reply).is_err() {
                    break;
                }
            }
        });
    }
    (job_tx, reply_rx)
}

#[derive(Debug)]
enum CacheEntry {
    Loading,
    /// A fetched node. Kept on screen while a background revalidation
    /// (`ensure_fetch` past `CACHE_FRESH_FOR`, or an explicit refresh)
    /// runs — stale-while-revalidate.
    Ready {
        node: Node,
        fetched_at: Instant,
    },
    Error(String),
}

/// Cached entries younger than this are served without revalidating.
const CACHE_FRESH_FOR: Duration = Duration::from_secs(10);

/// Lists up to this many children are prefetched whole (in parallel).
const PREFETCH_ALL_LIMIT: usize = 512;
/// For larger lists, prefetch only this many items either side of the
/// selection.
const PREFETCH_WINDOW: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Browser,
    Bookmarks,
    History,
}

/// A single-line text input with a character cursor.
#[derive(Clone)]
pub struct Input {
    pub text: String,
    pub cursor: usize, // in characters
}

impl Input {
    fn new(text: String) -> Self {
        let cursor = text.chars().count();
        Input { text, cursor }
    }
    fn byte_index(&self) -> usize {
        self.text
            .char_indices()
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }
    fn insert(&mut self, c: char) {
        let idx = self.byte_index();
        self.text.insert(idx, c);
        self.cursor += 1;
    }
    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            let idx = self.byte_index();
            self.text.remove(idx);
        }
    }
    fn delete(&mut self) {
        if self.cursor < self.text.chars().count() {
            let idx = self.byte_index();
            self.text.remove(idx);
        }
    }
    /// Handle the editing keys shared by all input modes.
    /// Returns true if Enter/Esc was pressed.
    pub fn handle(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Char(c) => self.insert(c),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.text.chars().count());
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.chars().count(),
            KeyCode::Enter | KeyCode::Esc => return true,
            _ => {}
        }
        false
    }
}

pub enum Mode {
    Normal,
    Search(Input),
    Goto(Input),
    Repl(Input),
    BookmarkName(Input),
}

pub struct App {
    pub store: Store,
    pub root_label: String,
    pub screen: Screen,
    pub mode: Mode,

    stack: Vec<Vec<String>>, // prefixes of the current path; last == current
    cache: HashMap<Vec<String>, CacheEntry>,
    selections: HashMap<Vec<String>, usize>,
    inflight: HashSet<Vec<String>>,
    fetch_started: HashMap<Vec<String>, Instant>,
    /// Bumped when the user navigates into an item; queued prefetch and
    /// kinds jobs stamped with an older epoch are dropped by workers.
    prefetch_epoch: Arc<AtomicU64>,
    /// Bumped on refresh: worker repl processes from older generations
    /// are killed and respawned (their root value is memoized).
    pool_gen: Arc<AtomicU64>,
    /// Batched kind annotations per path, with the same freshness rules
    /// as node fetches. Only fetched for the list currently on screen.
    kinds_cache: HashMap<Vec<String>, (Vec<ChildInfo>, Instant)>,
    kinds_inflight: HashSet<Vec<String>>,
    kinds_started: HashMap<Vec<String>, Instant>,
    gen: u64,
    repl_gen: u64,
    job_tx: Sender<Job>,
    reply_rx: Receiver<Reply>,

    pub bookmark_sel: usize,
    pub history_sel: usize,
    /// Vertical scroll offset (rows) of the preview pane, clamped to
    /// the wrapped content when drawing.
    pub preview_scroll: u16,
    /// Path whose preview is currently shown; when it changes the
    /// scroll offset resets to the top.
    pub preview_target: Option<Vec<String>>,
    pub browser_state: ListState,
    pub bookmarks_state: ListState,
    pub history_state: ListState,

    search_query: String,
    pub repl_output: Option<String>,
    pub repl_preview_open: bool,
    repl_pending: bool,
    repl_hist_idx: Option<usize>,
    repl_draft: String,
    /// Session variables from repl assignment lines (`a = { … }`),
    /// passed as a let-bound snapshot on every repl evaluation.
    repl_assignments: Vec<(String, String)>,
    /// Root children merged with assignment names (sorted), when any
    /// repl assignments exist; None = use the real root children.
    virtual_root_children: Option<Vec<String>>,
    /// Assignments from the in-flight repl line, stored on success.
    pending_assignments: Option<Vec<(String, String)>>,
    /// (parent path, segment) awaiting landing verification after a
    /// fallback pop — see `resolve_fallback_landing`.
    fallback_check: Option<(Vec<String>, String)>,
    repl_completion: Option<(Vec<String>, usize)>, // (candidates, idx)
    busy_since: Option<Instant>,

    pub status: String,
    pub should_quit: bool,
    pub external_repl_requested: bool,
    /// Text queued by the yank action for the main loop to copy.
    pending_yank: Option<String>,
    pub list_height: u16,
    /// Pane rectangles from the last draw, for mouse hit-testing.
    pub layout_list: Rect,
    pub layout_preview: Rect,
    pub layout_repl: Option<Rect>,
    /// Repl box scroll offset counted back from the tail (0 = follow).
    pub repl_scroll: u16,

    pending_top: bool,
    goto_snapshot: Option<(Vec<Vec<String>>, HashMap<Vec<String>, usize>)>,
    goto_completion: Option<(Vec<String>, Vec<String>, usize)>, // (parent, candidates, idx)
    last_goto_parent: Vec<String>,
}

impl App {
    pub fn new(store: Store, root_label: String, nix: String, root_expr: String) -> App {
        let prefetch_epoch = Arc::new(AtomicU64::new(0));
        let pool_gen = Arc::new(AtomicU64::new(0));
        let (job_tx, reply_rx) =
            spawn_worker(nix, root_expr, prefetch_epoch.clone(), pool_gen.clone());
        let warning = store.warning.clone();
        let mut app = App {
            store,
            root_label,
            screen: Screen::Browser,
            mode: Mode::Normal,
            stack: vec![Vec::new()],
            cache: HashMap::new(),
            selections: HashMap::new(),
            inflight: HashSet::new(),
            fetch_started: HashMap::new(),
            prefetch_epoch,
            pool_gen,
            kinds_cache: HashMap::new(),
            kinds_inflight: HashSet::new(),
            kinds_started: HashMap::new(),
            gen: 0,
            repl_gen: 0,
            job_tx,
            reply_rx,
            bookmark_sel: 0,
            history_sel: 0,
            preview_scroll: 0,
            preview_target: None,
            browser_state: ListState::default(),
            bookmarks_state: ListState::default(),
            history_state: ListState::default(),
            search_query: String::new(),
            repl_output: None,
            repl_preview_open: false,
            repl_pending: false,
            repl_hist_idx: None,
            repl_draft: String::new(),
            repl_assignments: Vec::new(),
            virtual_root_children: None,
            pending_assignments: None,
            fallback_check: None,
            repl_completion: None,
            busy_since: None,
            status: warning.unwrap_or_default(),
            should_quit: false,
            external_repl_requested: false,
            pending_yank: None,
            list_height: 10,
            layout_list: Rect::default(),
            layout_preview: Rect::default(),
            layout_repl: None,
            repl_scroll: 0,
            pending_top: false,
            goto_snapshot: None,
            goto_completion: None,
            last_goto_parent: Vec::new(),
        };
        app.ensure_fetch(&[]);
        app
    }

    // ---------- path / cache helpers ----------

    pub fn current_path(&self) -> &[String] {
        self.stack.last().expect("stack is never empty")
    }

    pub fn node_at(&self, path: &[String]) -> Option<&Node> {
        match self.cache.get(path) {
            Some(CacheEntry::Ready { node, .. }) => Some(node),
            _ => None,
        }
    }

    /// Batched kind info for the children of `path` (from the same fetch
    /// that produced the node), if known.
    pub fn child_infos(&self, path: &[String]) -> Option<&[ChildInfo]> {
        self.kinds_cache
            .get(path)
            .map(|(infos, _)| infos.as_slice())
    }

    /// Fetch kind annotations for the children of `path` (displayed list
    /// only), cached with the same freshness window as nodes.
    pub fn ensure_kinds(&mut self, path: &[String]) {
        self.ensure_kinds_inner(path, false);
    }

    pub fn ensure_kinds_forced(&mut self, path: &[String]) {
        self.ensure_kinds_inner(path, true);
    }

    fn ensure_kinds_inner(&mut self, path: &[String], force: bool) {
        if self.kinds_inflight.contains(path) {
            return;
        }
        if !force {
            if let Some((_, fetched_at)) = self.kinds_cache.get(path) {
                if fetched_at.elapsed() < CACHE_FRESH_FOR {
                    return;
                }
            }
        }
        self.mark_busy();
        self.kinds_inflight.insert(path.to_vec());
        self.kinds_started.insert(path.to_vec(), Instant::now());
        let _ = self.job_tx.send(Job::Kinds {
            gen: self.gen,
            assignments: self.assignments_for(path),
            path: path.to_vec(),
            epoch: self.prefetch_epoch.load(Ordering::SeqCst),
        });
    }

    /// Is this list item still loading (its own fetch, or its parent's
    /// kind annotations) — drives the per-item loading animation.
    pub fn item_pending(&self, parent: &[String], name: &str) -> bool {
        let mut child = parent.to_vec();
        child.push(name.to_string());
        self.inflight.contains(&child) || self.kinds_inflight.contains(parent)
    }

    /// Elapsed time for an item's loading animation.
    pub fn item_fetch_elapsed(&self, parent: &[String], name: &str) -> Option<Duration> {
        let mut child = parent.to_vec();
        child.push(name.to_string());
        self.fetch_started
            .get(&child)
            .or_else(|| self.kinds_started.get(parent))
            .map(|t| t.elapsed())
    }

    pub fn child_info_of(&self, parent: &[String], name: &str) -> Option<&ChildInfo> {
        self.child_infos(parent)
            .and_then(|infos| infos.iter().find(|i| i.name == name))
    }

    pub fn error_at(&self, path: &[String]) -> Option<&str> {
        match self.cache.get(path) {
            Some(CacheEntry::Error(e)) => Some(e.as_str()),
            _ => None,
        }
    }

    pub fn children_of(&self, path: &[String]) -> Option<&[String]> {
        self.node_at(path).and_then(Node::children)
    }

    /// Selection index for a path, clamped to its children if known.
    /// Children as displayed: at the root, repl assignment names are
    /// merged in (sorted) so assignments appear in the tree.
    pub fn children_of_display(&self, path: &[String]) -> Option<Vec<String>> {
        if path.is_empty() {
            if let Some(merged) = &self.virtual_root_children {
                return Some(merged.clone());
            }
        }
        self.children_of(path).map(|c| c.to_vec())
    }

    fn display_len(&self, path: &[String]) -> Option<usize> {
        if path.is_empty() {
            if let Some(merged) = &self.virtual_root_children {
                return Some(merged.len());
            }
        }
        self.children_of(path).map(|c| c.len())
    }

    fn display_child_name(&self, path: &[String], idx: usize) -> Option<String> {
        if path.is_empty() {
            if let Some(merged) = &self.virtual_root_children {
                return merged.get(idx).cloned();
            }
        }
        self.children_of(path).and_then(|c| c.get(idx)).cloned()
    }

    /// Rebuild the merged root list from the real root children plus
    /// assignment names. Called when the root node arrives and when a
    /// repl assignment is stored.
    fn refresh_virtual_root(&mut self) {
        if self.repl_assignments.is_empty() {
            self.virtual_root_children = None;
            return;
        }
        let Some(real) = self.children_of(&[]).map(|c| c.to_vec()) else {
            self.virtual_root_children = None;
            return;
        };
        let mut merged = real;
        for (name, _) in &self.repl_assignments {
            if !merged.contains(name) {
                merged.push(name.clone());
            }
        }
        merged.sort();
        self.virtual_root_children = Some(merged);
    }

    /// Assignment snapshot for jobs whose path starts with a repl
    /// variable (empty for ordinary root-relative paths).
    fn assignments_for(&self, path: &[String]) -> Vec<(String, String)> {
        match path.first() {
            Some(first) if self.repl_assignments.iter().any(|(n, _)| n == first) => {
                self.repl_assignments.clone()
            }
            _ => Vec::new(),
        }
    }

    pub fn selection_of(&self, path: &[String]) -> usize {
        let sel = self.selections.get(path).copied().unwrap_or(0);
        match self.display_len(path) {
            Some(len) if len > 0 => sel.min(len - 1),
            _ => 0,
        }
    }

    pub fn selected_child_path(&self) -> Option<Vec<String>> {
        let current = self.current_path().to_vec();
        let name = self.display_child_name(&current, self.selection_of(&current))?;
        let mut path = current;
        path.push(name);
        Some(path)
    }

    pub fn ensure_fetch(&mut self, path: &[String]) {
        self.ensure_fetch_inner(path, false, false);
    }

    /// Like `ensure_fetch`, but revalidates even a fresh cached entry
    /// (the cached value stays on screen until the new one arrives).
    pub fn ensure_fetch_forced(&mut self, path: &[String]) {
        self.ensure_fetch_inner(path, true, false);
    }

    /// Cancellable prefetch fetch (dropped if the user navigates into
    /// an item before it starts evaluating).
    fn ensure_prefetch(&mut self, path: &[String]) {
        self.ensure_fetch_inner(path, false, true);
    }

    /// Drop all queued prefetch/kinds jobs from the previous list.
    fn bump_prefetch_epoch(&self) {
        self.prefetch_epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn ensure_fetch_inner(&mut self, path: &[String], force: bool, prefetch: bool) {
        if self.inflight.contains(path) {
            return;
        }
        match self.cache.get(path) {
            Some(CacheEntry::Ready { fetched_at, .. }) => {
                if !force && fetched_at.elapsed() < CACHE_FRESH_FOR {
                    return;
                }
                // Keep showing the cached entry; revalidate in background.
            }
            Some(CacheEntry::Loading) => return,
            Some(CacheEntry::Error(_)) if !force => return,
            _ => {
                self.cache.insert(path.to_vec(), CacheEntry::Loading);
            }
        }
        if self.inflight.is_empty() && self.busy_since.is_none() {
            self.busy_since = Some(Instant::now());
        }
        self.inflight.insert(path.to_vec());
        self.fetch_started.insert(path.to_vec(), Instant::now());
        let _ = self.job_tx.send(Job::Fetch {
            gen: self.gen,
            assignments: self.assignments_for(path),
            path: path.to_vec(),
            prefetch,
            epoch: if prefetch {
                self.prefetch_epoch.load(Ordering::SeqCst)
            } else {
                0
            },
        });
    }

    /// Kick off fetches for the children of `parent` in parallel (the
    /// worker pool caps how many run at once), so entering any of them
    /// later is instant. Small lists are prefetched whole; large ones
    /// only around the current selection.
    pub fn prefetch_children(&mut self, parent: &[String]) {
        let children: Vec<String> = match self.children_of_display(parent) {
            Some(c) => c,
            None => return,
        };
        let len = children.len();
        let (start, end) = if len <= PREFETCH_ALL_LIMIT {
            (0, len)
        } else {
            let sel = self.selection_of(parent);
            (
                sel.saturating_sub(PREFETCH_WINDOW),
                (sel + PREFETCH_WINDOW + 1).min(len),
            )
        };
        for name in &children[start..end] {
            let mut child = parent.to_vec();
            child.push(name.clone());
            self.ensure_prefetch(&child);
        }
    }

    /// Fetch the currently selected child so the preview can show it.
    fn ensure_selection_fetch(&mut self) {
        if let Some(child) = self.selected_child_path() {
            self.ensure_fetch(&child);
            // Previewing a container shows its children's types: fetch
            // kinds for it too (once known to be a container; freshly
            // arrived nodes are covered by the reply handler).
            if self.children_of(&child).is_some() {
                self.ensure_kinds(&child);
            }
        }
    }

    pub fn navigate_to(&mut self, path: &[String], record: bool) {
        // Navigating into a path supersedes queued prefetches/kinds for
        // the previous list: workers drop them without evaluating.
        self.bump_prefetch_epoch();
        self.stack = prefixes(path);
        // Point each parent's selection at the segment we came from.
        for (i, parent) in prefixes(path).iter().enumerate().take(path.len()) {
            let segment = &path[i];
            if let Some(children) = self.children_of_display(parent) {
                if let Some(pos) = children.iter().position(|c| c == segment) {
                    self.selections.insert(parent.clone(), pos);
                }
            }
        }
        if let Some((_, parent)) = path.split_last() {
            let parent = parent.to_vec();
            self.ensure_fetch(&parent);
        }
        self.ensure_fetch(path);
        self.screen = Screen::Browser;
        if record {
            self.record_history(path);
        }
        self.ensure_selection_fetch();
        let current = self.current_path().to_vec();
        self.prefetch_children(&current);
        if self.children_of(&current).is_some() {
            self.ensure_kinds(&current);
        }
    }

    fn record_history(&mut self, path: &[String]) {
        self.store.history.retain(|p| p != path);
        self.store.history.insert(0, path.to_vec());
        self.store.history.truncate(100);
        self.store.save_history();
    }

    /// Re-evaluate the current path (and neighbours) in the background.
    /// Cached values stay visible until fresh ones arrive.
    pub fn refresh(&mut self) {
        self.gen += 1;
        self.preview_scroll = 0;
        // Restart persistent repl workers (fresh root evaluation) and
        // drop queued prefetches/kinds from before the refresh.
        self.pool_gen.fetch_add(1, Ordering::SeqCst);
        self.bump_prefetch_epoch();
        self.inflight.clear();
        self.fetch_started.clear();
        self.kinds_inflight.clear();
        self.kinds_started.clear();
        self.busy_since = None;
        let current = self.current_path().to_vec();
        if let Some((_, parent)) = current.split_last() {
            let parent = parent.to_vec();
            self.ensure_fetch_forced(&parent);
        }
        self.ensure_fetch_forced(&current);
        self.ensure_selection_fetch_forced();
        if self.children_of(&current).is_some() {
            self.ensure_kinds_forced(&current);
        }
        self.status = "Refreshing…".to_string();
    }

    fn ensure_selection_fetch_forced(&mut self) {
        if let Some(child) = self.selected_child_path() {
            self.ensure_fetch_forced(&child);
        }
    }

    // ---------- worker replies ----------

    pub fn poll_replies(&mut self) -> bool {
        let mut any = false;
        while let Ok(reply) = self.reply_rx.try_recv() {
            any = true;
            match reply {
                Reply::Fetched { gen, path, result } => {
                    if gen != self.gen {
                        continue; // stale (a refresh happened meanwhile)
                    }
                    self.inflight.remove(&path);
                    self.fetch_started.remove(&path);
                    let arrived_path = path.clone();
                    let arrived_is_current = arrived_path == self.current_path();
                    let mut arrived_container = false;
                    match result {
                        Ok(node) => {
                            arrived_container = node.children().is_some();
                            let was_container = matches!(
                                self.cache.get(&path),
                                Some(CacheEntry::Ready {
                                    node: Node::Attrs(_) | Node::List(_),
                                    ..
                                })
                            );
                            if let Some(children) = node.children() {
                                let len = children.len();
                                let sel = self.selections.entry(path.clone()).or_insert(0);
                                if len == 0 {
                                    *sel = 0;
                                } else if *sel >= len {
                                    *sel = len - 1;
                                }
                            }
                            let is_root = path.is_empty();
                            self.cache.insert(
                                path,
                                CacheEntry::Ready {
                                    node,
                                    fetched_at: Instant::now(),
                                },
                            );
                            if is_root {
                                self.refresh_virtual_root();
                            }
                            if self
                                .fallback_check
                                .as_ref()
                                .is_some_and(|(p, _)| p == &arrived_path)
                            {
                                self.resolve_fallback_landing(&arrived_path);
                            } else if arrived_is_current
                                && was_container
                                && !arrived_container
                                && self.stack.len() > 1
                            {
                                // The current node itself retyped from a
                                // container to a leaf (e.g. file edit +
                                // refresh, or a repl reassignment):
                                // fall back to its parent container with
                                // this segment selected there.
                                self.fallback_one_level();
                            }
                        }
                        Err(e) => {
                            if arrived_is_current {
                                // The path on screen no longer evaluates
                                // (e.g. an attribute was renamed and the
                                // user refreshed): drop the stale entry
                                // and fall back one level; that level's
                                // own reply repeats this if needed. At
                                // the root there is nowhere to fall to —
                                // the error stays visible there.
                                self.cache.insert(path.clone(), CacheEntry::Error(e));
                                self.fallback_one_level();
                            } else if matches!(
                                self.cache.get(&path),
                                Some(CacheEntry::Ready { .. })
                            ) {
                                // Failed background revalidation: keep the
                                // cached value, but stamp it fresh so we
                                // don't immediately revalidate forever.
                                if let Some(CacheEntry::Ready { fetched_at, .. }) =
                                    self.cache.get_mut(&path)
                                {
                                    *fetched_at = Instant::now();
                                }
                            } else {
                                self.cache.insert(path, CacheEntry::Error(e));
                            }
                        }
                    }
                    // Priority order: selected child first, then (only for
                    // the list on screen) its children's prefetches and
                    // kind annotations. Prefetching children of every
                    // arrived node would force grandchildren everywhere.
                    self.ensure_selection_fetch();
                    if arrived_container && arrived_is_current {
                        self.prefetch_children(&arrived_path);
                        self.ensure_kinds(&arrived_path);
                    }
                    // Bookmarks/history preview targets: annotate their
                    // children in the preview body too.
                    if arrived_container && !arrived_is_current {
                        let target = match self.screen {
                            Screen::Bookmarks => self
                                .store
                                .bookmarks
                                .get(self.bookmark_sel)
                                .map(|b| b.path.clone()),
                            Screen::History => self.store.history.get(self.history_sel).cloned(),
                            Screen::Browser => None,
                        };
                        if target.as_ref() == Some(&arrived_path) {
                            self.ensure_kinds(&arrived_path);
                        }
                    }
                    if matches!(self.mode, Mode::Goto(_)) {
                        self.sync_goto_live();
                    }
                }
                Reply::KindsDone { gen, path, result } => {
                    if gen != self.gen {
                        continue;
                    }
                    self.kinds_inflight.remove(&path);
                    self.kinds_started.remove(&path);
                    match result {
                        Ok(infos) => {
                            self.kinds_cache.insert(path, (infos, Instant::now()));
                        }
                        Err(_) => {
                            // Keep previously cached annotations, stamped
                            // fresh so we don't retry in a tight loop.
                            if let Some((_, fetched_at)) = self.kinds_cache.get_mut(&path) {
                                *fetched_at = Instant::now();
                            }
                        }
                    }
                }
                Reply::Cancelled { gen, path } => {
                    if gen != self.gen {
                        continue;
                    }
                    self.inflight.remove(&path);
                    self.fetch_started.remove(&path);
                    // Back to "unknown" (unless a cached value exists) so
                    // a later visit re-queues the fetch normally.
                    if matches!(self.cache.get(&path), Some(CacheEntry::Loading)) {
                        self.cache.remove(&path);
                    }
                    // The cancelled job may have been deduping an essential
                    // fetch (current/selected/parent): re-queue it now as
                    // a non-cancellable fetch so it cannot get stuck.
                    let current = self.current_path().to_vec();
                    let is_current = path == current;
                    let is_parent = current
                        .split_last()
                        .is_some_and(|(_, parent)| path.as_slice() == parent);
                    let is_selected = self.selected_child_path().is_some_and(|p| p == path);
                    if is_current || is_parent || is_selected {
                        self.ensure_fetch(&path);
                    }
                }
                Reply::KindsCancelled { gen, path } => {
                    if gen != self.gen {
                        continue;
                    }
                    self.kinds_inflight.remove(&path);
                    self.kinds_started.remove(&path);
                    // Keep any previously cached annotations. If this was
                    // the current list's kinds, re-queue them.
                    if path.as_slice() == self.current_path() {
                        self.ensure_kinds(&path);
                    }
                }
                Reply::ReplDone { gen, line, outcome } => {
                    if gen != self.repl_gen {
                        continue;
                    }
                    self.repl_pending = false;
                    self.repl_preview_open = true;
                    let pending = self.pending_assignments.take();
                    match outcome {
                        Ok(ReplOutcome::Navigate(path)) => {
                            self.repl_output =
                                Some(format!("nix-repl> {}\n{}", line, format_path(&path)));
                            self.navigate_to(&path, true);
                            self.status = format!("→ {}", format_path(&path));
                        }
                        Ok(ReplOutcome::Output(text)) => {
                            // Assignment line succeeded: persist its
                            // variables for subsequent repl lines, and
                            // surface them at the root of the tree.
                            if let Some(pairs) = pending {
                                let prev_selected = if self.current_path().is_empty() {
                                    self.selected_child_path().and_then(|p| p.last().cloned())
                                } else {
                                    None
                                };
                                let new_names: Vec<String> =
                                    pairs.iter().map(|(n, _)| n.clone()).collect();
                                for (name, rhs) in pairs {
                                    match self.repl_assignments.iter_mut().find(|(n, _)| *n == name)
                                    {
                                        Some(slot) => slot.1 = rhs,
                                        None => self.repl_assignments.push((name, rhs)),
                                    }
                                }
                                self.refresh_virtual_root();
                                // Fetch the new variables so their root
                                // rows gain annotations right away.
                                for name in &new_names {
                                    self.ensure_fetch(&[name.clone()]);
                                }
                                if let Some(name) = prev_selected {
                                    if let Some(pos) = self
                                        .children_of_display(&[])
                                        .and_then(|c| c.iter().position(|x| x == &name))
                                    {
                                        self.selections.insert(Vec::new(), pos);
                                    }
                                }
                                if self.current_path().is_empty() {
                                    self.ensure_selection_fetch();
                                }
                                // If we are inside a reassigned variable,
                                // force-revalidate the current path: if
                                // its shape changed underneath us, the
                                // fetch error walks us back stepwise to
                                // the deepest level that still exists.
                                let current = self.current_path().to_vec();
                                if let Some(first) = current.first() {
                                    if new_names.iter().any(|n| n == first) {
                                        self.ensure_fetch_forced(&current);
                                        if self.children_of(&current).is_some() {
                                            self.ensure_kinds_forced(&current);
                                        }
                                    }
                                }
                            }
                            self.repl_output = Some(format!("nix-repl> {}\n{}", line, text));
                            self.repl_scroll = 0;
                        }
                        Err(e) => {
                            self.repl_output = Some(format!("nix-repl> {}\nerror: {}", line, e));
                            self.repl_scroll = 0;
                        }
                    }
                }
            }
        }
        if self.inflight.is_empty() && self.kinds_inflight.is_empty() && !self.repl_pending {
            self.busy_since = None;
        }
        any
    }

    /// Step one level up after the current path stopped evaluating
    /// (e.g. it was renamed on disk and then refreshed), and verify the
    /// parent with a forced fetch. If the parent's fetch also fails,
    /// its reply repeats this — landing on the deepest ancestor that
    /// still evaluates (at worst the root, where the error is shown).
    /// After a fallback pop, verify the landed parent still contains
    /// the segment we came from. If it doesn't (renamed/removed — the
    /// parent may even be an empty set now), pop again; if the parent
    /// became a leaf, that's a valid landing. Restores the selection
    /// to the segment's actual new position when keeping the level.
    fn resolve_fallback_landing(&mut self, parent: &[String]) {
        let Some((check_parent, segment)) = self.fallback_check.take() else {
            return;
        };
        if check_parent.as_slice() != parent || parent != self.current_path() {
            return; // user navigated away meanwhile: just drop the check
        }
        enum Act {
            Keep(usize),
            Pop,
            LeafKeep,
            RootMissing,
        }
        let act = match self.node_at(parent) {
            Some(Node::Attrs(keys) | Node::List(keys)) => {
                // At the root, assignments are displayed merged with
                // the real children — look the segment up there.
                let pos = if parent.is_empty() {
                    self.children_of_display(parent)
                        .and_then(|c| c.iter().position(|k| k == &segment))
                } else {
                    keys.iter().position(|k| k == &segment)
                };
                match pos {
                    Some(pos) => Act::Keep(pos),
                    None if parent.is_empty() => Act::RootMissing,
                    None => Act::Pop,
                }
            }
            // A parent that itself became a leaf is not a useful
            // landing spot (its list pane would be a dead end): keep
            // popping, unless it's the root itself.
            _ if parent.is_empty() => Act::LeafKeep,
            _ => Act::Pop,
        };
        match act {
            Act::Keep(pos) => {
                self.selections.insert(parent.to_vec(), pos);
            }
            Act::Pop => self.fallback_one_level(),
            Act::LeafKeep => {}
            Act::RootMissing => {
                self.selections.insert(Vec::new(), 0);
            }
        }
    }

    fn fallback_one_level(&mut self) {
        if self.stack.len() <= 1 {
            self.fallback_check = None;
            return;
        }
        let segment = self.current_path().last().cloned().unwrap_or_default();
        self.stack.pop();
        let now = self.current_path().to_vec();
        self.fallback_check = Some((now.clone(), segment));
        self.status = format!("Path changed — fell back to {}", format_path(&now));
        self.ensure_fetch_forced(&now);
        self.prefetch_children(&now);
        if self.children_of(&now).is_some() {
            self.ensure_kinds(&now);
        }
    }

    // ---------- selection movement ----------

    fn move_selection(&mut self, path: &[String], delta: i64) {
        let len = match self.display_len(path) {
            Some(len) => len,
            None => return,
        };
        if len == 0 {
            return;
        }
        let cur = self.selection_of(path) as i64;
        // Single-step movement wraps around both ends; page/half-page
        // jumps clamp.
        let next = if delta == 1 || delta == -1 {
            (cur + delta).rem_euclid(len as i64) as usize
        } else {
            (cur + delta).clamp(0, len as i64 - 1) as usize
        };
        self.selections.insert(path.to_vec(), next);
    }

    fn move_to(&mut self, path: &[String], index: usize) {
        let len = match self.display_len(path) {
            Some(len) if len > 0 => len,
            _ => return,
        };
        self.selections.insert(path.to_vec(), index.min(len - 1));
    }

    fn half_page(&self) -> i64 {
        ((self.list_height / 2).max(1)) as i64
    }
    fn full_page(&self) -> i64 {
        (self.list_height.max(1)) as i64
    }

    // ---------- search ----------

    fn do_search_jump(&mut self, next: bool) {
        let current = self.current_path().to_vec();
        let query = self.search_query.clone();
        let children: Vec<String> = match self.children_of_display(&current) {
            Some(c) => c,
            None => return,
        };
        if children.is_empty() || query.is_empty() {
            return;
        }
        let sel = self.selection_of(&current);
        let start = if next { sel + 1 } else { sel };
        if let Some(idx) = find_match(&children, &query, start, next) {
            self.selections.insert(current, idx);
            self.ensure_selection_fetch();
        }
    }

    // ---------- goto (path navigator) ----------

    fn sync_goto_live(&mut self) {
        let text = match &self.mode {
            Mode::Goto(input) => input.text.clone(),
            _ => return,
        };
        let Some(segments) = parse_path(&text) else {
            return;
        };
        if segments.is_empty() {
            return;
        }
        let (last, parent) = segments.split_last().unwrap();
        self.ensure_fetch(parent);
        let pos = match self.children_of_display(parent) {
            Some(children) => children.iter().position(|c| c == last),
            None => None,
        };
        if let Some(pos) = pos {
            self.stack = prefixes(parent);
            self.selections.insert(parent.to_vec(), pos);
            self.last_goto_parent = parent.to_vec();
            let full = segments.clone();
            self.ensure_fetch(&full);
        }
    }

    fn goto_tab_complete(&mut self) {
        let text = match &self.mode {
            Mode::Goto(input) => input.text.clone(),
            _ => return,
        };
        let Some(segments) = parse_path(&text) else {
            return;
        };
        let (last, parent) = match segments.split_last() {
            Some(pair) => pair,
            None => return,
        };
        let parent = parent.to_vec();
        self.ensure_fetch(&parent);
        let children: Vec<String> = match self.children_of_display(&parent) {
            Some(c) => c,
            None => return,
        };
        // Continue an ongoing completion cycle if the input still shows
        // the candidate we last inserted.
        let (candidates, idx) = match &self.goto_completion {
            Some((p, cands, idx)) if *p == parent && cands.get(*idx) == Some(last) => {
                (cands.clone(), (*idx + 1) % cands.len())
            }
            _ => {
                let cands: Vec<String> = children
                    .iter()
                    .filter(|c| c.starts_with(last))
                    .cloned()
                    .collect();
                if cands.is_empty() {
                    self.status = "No completion".to_string();
                    return;
                }
                (cands, 0)
            }
        };
        let candidate = candidates[idx].clone();
        self.goto_completion = Some((parent.clone(), candidates, idx));
        let mut full = parent;
        full.push(candidate);
        if let Mode::Goto(input) = &mut self.mode {
            input.text = format_path(&full);
            input.cursor = input.text.chars().count();
        }
        self.sync_goto_live();
    }

    // ---------- repl ----------

    fn submit_repl(&mut self, line: String) {
        let line = line.trim().to_string();
        if line.is_empty() {
            return;
        }
        if self.store.repl_history.last() != Some(&line) {
            self.store.repl_history.push(line.clone());
            let excess = self.store.repl_history.len().saturating_sub(500);
            if excess > 0 {
                self.store.repl_history.drain(0..excess);
            }
            self.store.save_repl_history();
        }
        self.repl_hist_idx = None;
        self.repl_draft.clear();
        self.repl_gen += 1;
        self.repl_pending = true;
        self.repl_completion = None;
        self.repl_preview_open = true;
        self.pending_assignments = nix::parse_assignments(&line);
        self.mark_busy();
        self.status = "Evaluating…".to_string();
        let _ = self.job_tx.send(Job::Repl {
            gen: self.repl_gen,
            assignments: self.repl_assignments.clone(),
            line,
            current: self.current_path().to_vec(),
        });
    }

    fn repl_history_move(
        hist: &[String],
        idx: &mut Option<usize>,
        draft: &mut String,
        input: &mut Input,
        down: bool,
    ) {
        if hist.is_empty() {
            return;
        }
        if idx.is_none() && !down {
            *draft = input.text.clone();
        }
        let next = match (*idx, down) {
            (None, true) => return,
            (None, false) => hist.len() - 1,
            (Some(i), false) => i.saturating_sub(1),
            (Some(i), true) => i + 1,
        };
        if next >= hist.len() {
            *idx = None;
            input.text = std::mem::take(draft);
        } else {
            *idx = Some(next);
            input.text = hist[next].clone();
        }
        input.cursor = input.text.chars().count();
    }

    // ---------- key handling ----------

    pub fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) {
        if kind != KeyEventKind::Press && kind != KeyEventKind::Repeat {
            return;
        }
        // Ctrl-C quits from normal mode, cancels input modes.
        if code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL) {
            if matches!(self.mode, Mode::Normal) {
                self.should_quit = true;
            } else {
                self.cancel_mode();
            }
            return;
        }

        match &mut self.mode {
            Mode::Normal => self.handle_normal(code, modifiers),
            Mode::Search(_) => self.handle_search_key(code),
            Mode::Goto(_) => self.handle_goto_key(code),
            Mode::Repl(_) => self.handle_repl_key(code),
            Mode::BookmarkName(_) => self.handle_bookmark_key(code),
        }
    }

    fn cancel_mode(&mut self) {
        if let Some((stack, selections)) = self.goto_snapshot.take() {
            self.stack = stack;
            self.selections = selections;
        }
        self.goto_completion = None;
        self.mode = Mode::Normal;
    }

    // ---------- mouse ----------

    /// Wheel notch size: rows for the preview/repl, items for the list.
    const WHEEL_STEP: i64 = 3;

    pub fn handle_mouse(&mut self, m: MouseEvent) {
        if !matches!(self.mode, Mode::Normal) {
            return;
        }
        match m.kind {
            MouseEventKind::ScrollDown => self.mouse_wheel(m.column, m.row, Self::WHEEL_STEP),
            MouseEventKind::ScrollUp => self.mouse_wheel(m.column, m.row, -Self::WHEEL_STEP),
            // Left: enter a container or yank a leaf. Right: go back.
            MouseEventKind::Down(MouseButton::Left) => self.mouse_left(m.column, m.row),
            MouseEventKind::Down(MouseButton::Right) => self.perform_action(Action::Back),
            _ => {}
        }
    }

    fn mouse_wheel(&mut self, column: u16, row: u16, delta: i64) {
        if let Some(area) = self.layout_repl {
            if rect_contains(area, column, row) {
                // `repl_scroll` counts back from the tail, so scrolling
                // up (negative delta) means moving *into* the offset.
                let max = self.repl_max_scroll() as i64;
                self.repl_scroll = (self.repl_scroll as i64 - delta).clamp(0, max) as u16;
                return;
            }
        }
        if rect_contains(self.layout_list, column, row) {
            match self.screen {
                Screen::Browser => {
                    let current = self.current_path().to_vec();
                    self.move_selection(&current, delta);
                    self.ensure_selection_fetch();
                }
                Screen::Bookmarks => {
                    let len = self.store.bookmarks.len();
                    if len > 0 {
                        self.bookmark_sel =
                            (self.bookmark_sel as i64 + delta).clamp(0, len as i64 - 1) as usize;
                        self.ensure_list_preview_fetch();
                    }
                }
                Screen::History => {
                    let len = self.store.history.len();
                    if len > 0 {
                        self.history_sel =
                            (self.history_sel as i64 + delta).clamp(0, len as i64 - 1) as usize;
                        self.ensure_list_preview_fetch();
                    }
                }
            }
            return;
        }
        if rect_contains(self.layout_preview, column, row) {
            let max = u16::MAX as i64;
            self.preview_scroll = (self.preview_scroll as i64 + delta).clamp(0, max) as u16;
        }
    }

    fn mouse_left(&mut self, column: u16, row: u16) {
        if rect_contains(self.layout_list, column, row) {
            self.click_list_row(row);
        } else if rect_contains(self.layout_preview, column, row) {
            self.start_yank();
        }
    }

    /// Select the clicked list row; a container is entered, a leaf is
    /// yanked (matching what left click means per the user's request).
    fn click_list_row(&mut self, row: u16) {
        let inner_top = self.layout_list.y + 1;
        let inner_h = self.layout_list.height.saturating_sub(2);
        if row < inner_top || row >= inner_top + inner_h {
            return;
        }
        let line = (row - inner_top) as usize;
        match self.screen {
            Screen::Browser => {
                let current = self.current_path().to_vec();
                let Some(len) = self.display_len(&current) else {
                    return;
                };
                let idx = self.browser_state.offset() + line;
                if idx >= len {
                    return;
                }
                self.selections.insert(current.clone(), idx);
                let Some(name) = self.display_child_name(&current, idx) else {
                    return;
                };
                let mut child = current;
                child.push(name);
                self.ensure_selection_fetch();
                if self.leaf_kind(&child).is_some() {
                    self.start_yank();
                } else {
                    self.perform_action(Action::EnterItem);
                }
            }
            Screen::Bookmarks => {
                let len = self.store.bookmarks.len();
                let idx = self.bookmarks_state.offset() + line;
                if idx < len {
                    self.bookmark_sel = idx;
                    self.perform_action(Action::EnterItem);
                }
            }
            Screen::History => {
                let len = self.store.history.len();
                let idx = self.history_state.offset() + line;
                if idx < len {
                    self.history_sel = idx;
                    self.perform_action(Action::EnterItem);
                }
            }
        }
    }

    fn repl_max_scroll(&self) -> usize {
        let (Some(area), Some(out)) = (self.layout_repl, self.repl_output.as_ref()) else {
            return 0;
        };
        let inner = area.height.saturating_sub(2).max(1) as usize;
        out.lines().count().saturating_sub(inner)
    }

    fn handle_normal(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let Some(action) = self.store.action_keys(code, modifiers) else {
            self.pending_top = false;
            return;
        };

        // 'gg' motion: a plain-character Top binding needs a double press.
        if action == Action::Top {
            let is_plain_char = matches!(code, KeyCode::Char(_))
                && !modifiers.contains(KeyModifiers::CONTROL)
                && !modifiers.contains(KeyModifiers::ALT);
            if is_plain_char && !self.pending_top {
                self.pending_top = true;
                return;
            }
            self.pending_top = false;
        } else {
            self.pending_top = false;
        }

        self.perform_action(action);
    }

    /// Run an action, shared by the keyboard and mouse handlers.
    fn perform_action(&mut self, action: Action) {
        // Actions available on every screen.
        match action {
            Action::Quit => {
                self.should_quit = true;
                return;
            }
            Action::Bookmarks => {
                self.screen = if self.screen == Screen::Bookmarks {
                    Screen::Browser
                } else {
                    Screen::Bookmarks
                };
                self.ensure_list_preview_fetch();
                return;
            }
            Action::History => {
                self.screen = if self.screen == Screen::History {
                    Screen::Browser
                } else {
                    Screen::History
                };
                self.ensure_list_preview_fetch();
                return;
            }
            Action::ExternalRepl => {
                self.external_repl_requested = true;
                return;
            }
            Action::Refresh => {
                self.refresh();
                return;
            }
            Action::Repl => {
                self.repl_preview_open = true;
                self.repl_completion = None;
                self.mode = Mode::Repl(Input::new(String::new()));
                return;
            }
            Action::ToggleReplPreview => {
                self.repl_preview_open = !self.repl_preview_open;
                self.repl_scroll = 0;
                return;
            }
            Action::Yank => {
                self.start_yank();
                return;
            }
            Action::PreviewScrollDown => {
                self.preview_scroll = self.preview_scroll.saturating_add(1);
                return;
            }
            Action::PreviewScrollUp => {
                self.preview_scroll = self.preview_scroll.saturating_sub(1);
                return;
            }
            Action::BookmarkAdd => {
                self.start_bookmark_name();
                return;
            }
            _ => {}
        }

        match self.screen {
            Screen::Browser => self.handle_browser_action(action),
            Screen::Bookmarks => self.handle_bookmarks_action(action),
            Screen::History => self.handle_history_action(action),
        }
        self.ensure_list_preview_fetch();
    }

    fn handle_browser_action(&mut self, action: Action) {
        let current = self.current_path().to_vec();
        match action {
            Action::Down => {
                self.move_selection(&current, 1);
                self.ensure_selection_fetch();
            }
            Action::Up => {
                self.move_selection(&current, -1);
                self.ensure_selection_fetch();
            }
            Action::Back => {
                if self.stack.len() > 1 {
                    self.stack.pop();
                    let now = self.current_path().to_vec();
                    self.ensure_fetch(&now);
                    self.ensure_selection_fetch();
                }
            }
            Action::EnterItem => {
                if let Some(child) = self.selected_child_path() {
                    // Leaves (strings, ints, lambdas, ...) have nothing
                    // to descend into — stay put and say so.
                    if let Some(kind) = self.leaf_kind(&child) {
                        self.status = format!("{kind} has no sub-values — y yanks it");
                        return;
                    }
                    // Stop the rest of the queued evals for this list.
                    self.bump_prefetch_epoch();
                    self.stack.push(child.clone());
                    self.ensure_fetch(&child);
                    self.record_history(&child);
                    self.ensure_selection_fetch();
                }
            }
            Action::Top => self.move_to(&current, 0),
            Action::Bottom => {
                let idx = self.display_len(&current).unwrap_or(0);
                self.move_to(&current, idx.saturating_sub(1));
            }
            Action::HalfPageDown => {
                let d = self.half_page();
                self.move_selection(&current, d);
                self.ensure_selection_fetch();
            }
            Action::HalfPageUp => {
                let d = self.half_page();
                self.move_selection(&current, -d);
                self.ensure_selection_fetch();
            }
            Action::PageDown => {
                let d = self.full_page();
                self.move_selection(&current, d);
                self.ensure_selection_fetch();
            }
            Action::PageUp => {
                let d = self.full_page();
                self.move_selection(&current, -d);
                self.ensure_selection_fetch();
            }
            Action::Search => {
                self.search_query.clear();
                self.mode = Mode::Search(Input::new(String::new()));
            }
            Action::SearchNext => self.do_search_jump(true),
            Action::SearchPrev => self.do_search_jump(false),
            Action::Goto => {
                self.goto_snapshot = Some((self.stack.clone(), self.selections.clone()));
                self.goto_completion = None;
                let current = self.current_path();
                let text = if current.is_empty() {
                    ".".to_string()
                } else {
                    format!("{}.", format_path(current))
                };
                self.mode = Mode::Goto(Input::new(text));
            }
            _ => {}
        }
        // Keep the visible window (and its neighbours) prefetched, and
        // its kind annotations fresh.
        let now = self.current_path().to_vec();
        self.prefetch_children(&now);
        if self.children_of(&now).is_some() {
            self.ensure_kinds(&now);
        }
    }

    fn handle_bookmarks_action(&mut self, action: Action) {
        let len = self.store.bookmarks.len();
        match action {
            Action::Down => {
                self.bookmark_sel = if len > 0 {
                    (self.bookmark_sel + 1) % len
                } else {
                    0
                };
            }
            Action::Up => {
                self.bookmark_sel = if len > 0 {
                    (self.bookmark_sel + len - 1) % len
                } else {
                    0
                }
            }
            Action::Top => self.bookmark_sel = 0,
            Action::Bottom => self.bookmark_sel = len.saturating_sub(1),
            Action::Back => self.screen = Screen::Browser,
            Action::EnterItem => {
                if let Some(b) = self
                    .store
                    .bookmarks
                    .get(self.bookmark_sel.min(len.saturating_sub(1)))
                {
                    let path = b.path.clone();
                    self.navigate_to(&path, true);
                }
            }
            Action::DeleteBookmark => {
                if len > 0 {
                    let idx = self.bookmark_sel.min(len - 1);
                    let removed = self.store.bookmarks.remove(idx);
                    self.store.save_bookmarks();
                    self.bookmark_sel = self
                        .bookmark_sel
                        .min(self.store.bookmarks.len().saturating_sub(1));
                    self.status = format!("Removed bookmark `{}`", removed.name);
                }
            }
            _ => {}
        }
    }

    fn handle_history_action(&mut self, action: Action) {
        let len = self.store.history.len();
        match action {
            Action::Down => {
                self.history_sel = if len > 0 {
                    (self.history_sel + 1) % len
                } else {
                    0
                };
            }
            Action::Up => {
                self.history_sel = if len > 0 {
                    (self.history_sel + len - 1) % len
                } else {
                    0
                }
            }
            Action::Top => self.history_sel = 0,
            Action::Bottom => self.history_sel = len.saturating_sub(1),
            Action::Back => self.screen = Screen::Browser,
            Action::EnterItem => {
                if !self.store.history.is_empty() {
                    let path = self.store.history[self.history_sel.min(len - 1)].clone();
                    self.navigate_to(&path, true);
                }
            }
            Action::DeleteBookmark => {
                if len > 0 {
                    let idx = self.history_sel.min(len - 1);
                    self.store.history.remove(idx);
                    self.store.save_history();
                    self.history_sel = self
                        .history_sel
                        .min(self.store.history.len().saturating_sub(1));
                }
            }
            _ => {}
        }
    }

    /// Fetch whatever the bookmarks/history preview is showing.
    fn ensure_list_preview_fetch(&mut self) {
        let target = match self.screen {
            Screen::Bookmarks => self
                .store
                .bookmarks
                .get(self.bookmark_sel)
                .map(|b| b.path.clone()),
            Screen::History => self.store.history.get(self.history_sel).cloned(),
            Screen::Browser => None,
        };
        if let Some(path) = target {
            self.ensure_fetch(&path);
            if self.children_of(&path).is_some() {
                self.ensure_kinds(&path);
            }
        }
    }

    /// If `path` is a leaf (scalar/function/error), its kind name;
    /// containers and not-yet-known paths return None.
    fn leaf_kind(&self, path: &[String]) -> Option<String> {
        match self.node_at(path) {
            Some(Node::Attrs(_) | Node::List(_)) => return None,
            Some(Node::Scalar { kind, .. }) => return Some(kind.clone()),
            Some(Node::Function) => return Some("lambda".to_string()),
            None => {}
        }
        let (last, parent) = path.split_last()?;
        let info = self.child_info_of(parent, last)?;
        match info.kind.as_str() {
            "set" | "list" => None,
            other => Some(other.to_string()),
        }
    }

    /// Text to yank for `path`: the scalar value if known, else the
    /// attribute path itself.
    fn yank_text_for(&self, path: &[String]) -> String {
        if let Some(Node::Scalar { value, .. }) = self.node_at(path) {
            return scalar_json_text(value);
        }
        if let Some((last, parent)) = path.split_last() {
            if let Some(info) = self.child_info_of(parent, last) {
                if let Some(value) = &info.value {
                    return scalar_json_text(value);
                }
            }
        }
        format_path(path)
    }

    fn start_yank(&mut self) {
        let target: Option<Vec<String>> = match self.screen {
            Screen::Browser => self
                .selected_child_path()
                .or_else(|| Some(self.current_path().to_vec())),
            Screen::Bookmarks => self
                .store
                .bookmarks
                .get(self.bookmark_sel)
                .map(|b| b.path.clone()),
            Screen::History => self.store.history.get(self.history_sel).cloned(),
        };
        match target {
            Some(path) => {
                self.pending_yank = Some(self.yank_text_for(&path));
                self.status = "Yanking…".to_string();
            }
            None => self.status = "Nothing to yank".to_string(),
        }
    }

    pub fn take_yank(&mut self) -> Option<String> {
        self.pending_yank.take()
    }

    fn start_bookmark_name(&mut self) {
        let (prefill, path) = match self.screen {
            Screen::Bookmarks => match self.store.bookmarks.get(self.bookmark_sel) {
                Some(b) => (b.name.clone(), Some(b.path.to_vec())),
                None => (String::new(), None),
            },
            _ => {
                let path = self
                    .selected_child_path()
                    .or_else(|| Some(self.current_path().to_vec()));
                let prefill = path
                    .as_ref()
                    .and_then(|p| p.last().cloned())
                    .unwrap_or_default();
                (prefill, path)
            }
        };
        if path.is_none() {
            self.status = "Nothing to bookmark".to_string();
            return;
        }
        // Stash the target path for BookmarkName submission.
        self.last_goto_parent = path.unwrap(); // reused as scratch space
        self.mode = Mode::BookmarkName(Input::new(prefill));
    }

    fn handle_search_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up => {
                self.do_search_jump(false);
                return;
            }
            KeyCode::Down => {
                self.do_search_jump(true);
                return;
            }
            _ => {}
        }
        let Mode::Search(input) = &mut self.mode else {
            return;
        };
        let before = input.text.clone();
        if input.handle(code) {
            // Enter or Esc: leave search mode, keep the query for n/N.
            self.search_query = match &self.mode {
                Mode::Search(i) => i.text.clone(),
                _ => String::new(),
            };
            self.mode = Mode::Normal;
            return;
        }
        if input.text != before {
            self.search_query = input.text.clone();
            self.do_search_jump(true);
        }
    }

    fn handle_goto_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.cancel_mode();
                return;
            }
            KeyCode::Tab => {
                self.goto_tab_complete();
                return;
            }
            KeyCode::Enter => {
                let text = match &self.mode {
                    Mode::Goto(i) => i.text.clone(),
                    _ => String::new(),
                };
                match parse_path(&text) {
                    Some(segments) => {
                        self.goto_snapshot = None;
                        self.goto_completion = None;
                        self.mode = Mode::Normal;
                        self.navigate_to(&segments, true);
                    }
                    None => {
                        self.status = format!("Not a valid path: {}", text);
                    }
                }
                return;
            }
            _ => {}
        }
        if let Mode::Goto(input) = &mut self.mode {
            let _ = input.handle(code);
        }
        self.goto_completion = None;
        self.sync_goto_live();
    }

    /// Tab completion in the repl: complete the last path segment against
    /// the children of its parent (root/current scope, like evaluation),
    /// plus keywords at the top level and `builtins.` members.
    fn repl_tab_complete(&mut self) {
        let text = match &self.mode {
            Mode::Repl(input) => input.text.clone(),
            _ => return,
        };
        let (head, tail) = split_last_dot(&text);
        let parent: Vec<String> = if head.is_empty() || head == "." {
            Vec::new()
        } else {
            match parse_path(&head) {
                Some(p) => p,
                None => {
                    self.status = "Cannot complete here".to_string();
                    return;
                }
            }
        };

        let mut pool: Vec<String> = Vec::new();
        if parent == ["builtins"] {
            pool.extend(BUILTIN_NAMES.iter().map(|s| s.to_string()));
        } else {
            self.ensure_fetch(&parent);
            match self.children_of(&parent) {
                Some(children) => pool.extend(children.iter().cloned()),
                None => {
                    self.status = "Loading completions… (Tab again)".to_string();
                    return;
                }
            }
            if parent.is_empty() {
                for kw in REPL_KEYWORDS {
                    if !pool.iter().any(|c| c == kw) {
                        pool.push(kw.to_string());
                    }
                }
            }
        }

        let candidates: Vec<String> = pool
            .iter()
            .filter(|c| c.starts_with(&tail))
            .cloned()
            .collect();
        if candidates.is_empty() {
            self.repl_completion = None;
            self.status = "No completions".to_string();
            return;
        }

        // Cycle on repeated Tab while the input still shows our last pick.
        let idx = match &self.repl_completion {
            Some((cands, i))
                if *cands == candidates && candidates.get(*i).is_some_and(|c| c == &tail) =>
            {
                (*i + 1) % candidates.len()
            }
            _ => 0,
        };
        let candidate = candidates[idx].clone();
        self.repl_completion = Some((candidates.clone(), idx));
        self.status = crate::nix::truncate(&format!("complete: {}", candidates.join(" ")), 140);

        let new_text = if head.is_empty() {
            candidate
        } else if head == "." {
            format!(".{}", format_segment(&candidate))
        } else {
            format!("{}.{}", head, format_segment(&candidate))
        };
        if let Mode::Repl(input) = &mut self.mode {
            input.text = new_text;
            input.cursor = input.text.chars().count();
        }
    }

    fn handle_repl_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Tab => {
                self.repl_tab_complete();
                return;
            }
            KeyCode::Up | KeyCode::Down => {
                self.repl_completion = None;
                if let Mode::Repl(input) = &mut self.mode {
                    let down = code == KeyCode::Down;
                    Self::repl_history_move(
                        &self.store.repl_history,
                        &mut self.repl_hist_idx,
                        &mut self.repl_draft,
                        input,
                        down,
                    );
                }
                return;
            }
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                return;
            }
            KeyCode::Enter => {
                let text = match &self.mode {
                    Mode::Repl(i) => i.text.clone(),
                    _ => String::new(),
                };
                self.mode = Mode::Normal;
                self.submit_repl(text);
                return;
            }
            _ => {}
        }
        self.repl_completion = None;
        if let Mode::Repl(input) = &mut self.mode {
            let _ = input.handle(code);
        }
    }

    fn handle_bookmark_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                return;
            }
            KeyCode::Enter => {
                let name = match &self.mode {
                    Mode::BookmarkName(i) => i.text.trim().to_string(),
                    _ => String::new(),
                };
                let path = std::mem::take(&mut self.last_goto_parent);
                let name = if name.is_empty() {
                    path.last().cloned().unwrap_or_else(|| format_path(&path))
                } else {
                    name
                };
                if let Some(existing) = self.store.bookmarks.iter_mut().find(|b| b.path == path) {
                    existing.name = name.clone();
                } else {
                    self.store.bookmarks.push(crate::config::Bookmark {
                        name: name.clone(),
                        path,
                    });
                }
                self.store.save_bookmarks();
                self.status = format!("Bookmarked as `{}`", name);
                self.mode = Mode::Normal;
                return;
            }
            _ => {}
        }
        if let Mode::BookmarkName(input) = &mut self.mode {
            let _ = input.handle(code);
        }
    }

    pub fn is_busy(&self) -> bool {
        !self.inflight.is_empty() || !self.kinds_inflight.is_empty() || self.repl_pending
    }

    /// How long the current round of background work has been running
    /// (drives the header progress gauge).
    pub fn busy_elapsed(&self) -> Duration {
        self.busy_since
            .map(|t| t.elapsed())
            .unwrap_or(Duration::ZERO)
    }

    fn mark_busy(&mut self) {
        if self.busy_since.is_none() {
            self.busy_since = Some(Instant::now());
        }
    }

    /// Sync the ratatui ListStates with our selectionsbefore rendering.
    pub fn sync_list_states(&mut self) {
        let current = self.current_path().to_vec();
        let browser_len = self.children_of(&current).map(|c| c.len()).unwrap_or(0);
        self.browser_state.select(if browser_len == 0 {
            None
        } else {
            Some(self.selection_of(&current))
        });
        self.bookmarks_state
            .select(if self.store.bookmarks.is_empty() {
                None
            } else {
                Some(self.bookmark_sel.min(self.store.bookmarks.len() - 1))
            });
        self.history_state.select(if self.store.history.is_empty() {
            None
        } else {
            Some(self.history_sel.min(self.store.history.len() - 1))
        });
    }
}

const REPL_KEYWORDS: &[&str] = &[
    "builtins", "true", "false", "null", "if", "then", "else", "let", "in", "with", "rec",
    "inherit", "assert", "or",
];

/// Common `builtins.` members for repl completion (a static list; the
/// inspector only ever forces one level at a time).
const BUILTIN_NAMES: &[&str] = &[
    "abort",
    "add",
    "attrNames",
    "attrValues",
    "baseNameOf",
    "ceil",
    "concatLists",
    "concatStringsSep",
    "decodeURI",
    "deepSeq",
    "elem",
    "elemAt",
    "encodeURI",
    "filter",
    "findFile",
    "floor",
    "fromJSON",
    "genList",
    "getEnv",
    "hasAttr",
    "head",
    "import",
    "intersectAttrs",
    "isAttrs",
    "isBool",
    "isFloat",
    "isFunction",
    "isInt",
    "isList",
    "isNull",
    "isPath",
    "isString",
    "length",
    "map",
    "mapAttrs",
    "mergeAttrs",
    "parseDrvName",
    "pathExists",
    "readDir",
    "readFile",
    "replaceStrings",
    "seq",
    "sort",
    "split",
    "stringLength",
    "substring",
    "tail",
    "throw",
    "toFile",
    "toJSON",
    "toPath",
    "toString",
    "tryEval",
    "typeOf",
];

/// First index whose item matches `query` (case-insensitive substring, or
/// subsequence as a fuzzy fallback), starting after `start` when moving
/// forward (or before when backward), wrapping around.
fn find_match(children: &[String], query: &str, start: usize, forward: bool) -> Option<usize> {
    let q = query.to_lowercase();
    let n = children.len();
    if n == 0 {
        return None;
    }
    // Order to visit: from `start` onwards (or backwards), wrapping.
    let order: Vec<usize> = if forward {
        (start..n).chain(0..start.min(n)).collect()
    } else {
        (0..start.min(n))
            .rev()
            .chain((start.min(n)..n).rev())
            .collect()
    };
    // Prefer plain substring matches; fall back to subsequence (fuzzy).
    for pass in 0..2 {
        for &i in &order {
            let lower = children[i].to_lowercase();
            let hit = if pass == 0 {
                lower.contains(&q)
            } else {
                is_subsequence(&q, &lower)
            };
            if hit {
                return Some(i);
            }
        }
    }
    None
}

/// Plain-text rendering of a JSON scalar for yanking: strings raw,
/// null as `null`, everything else via its JSON form.
fn scalar_json_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut it = haystack.chars();
    needle.chars().all(|c| it.by_ref().any(|h| h == c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matching() {
        let items: Vec<String> = vec!["services".into(), "systemd".into(), "users".into()];
        assert_eq!(find_match(&items, "serv", 0, true), Some(0));
        assert_eq!(find_match(&items, "serv", 1, true), Some(0)); // wraps
        assert_eq!(find_match(&items, "smd", 1, true), Some(1)); // subsequence
        assert_eq!(find_match(&items, "zzz", 0, true), None);
        assert_eq!(find_match(&items, "users", 2, true), Some(2));
        assert_eq!(find_match(&items, "users", 1, false), Some(2)); // wraps backward
        assert_eq!(find_match(&items, "users", 1, true), Some(2));
    }

    /// Integration test: spawns real `nix eval` subprocesses against a
    /// temporary flake and checks that prefetching populates child nodes
    /// without navigating to them. Ignored by default because the Nix
    /// build sandbox has no `nix` on PATH; run manually with
    /// `cargo test -- --ignored` inside a dev shell.
    #[test]
    #[ignore = "spawns nix eval subprocesses"]
    fn prefetch_populates_children() {
        use std::time::Duration;
        let base =
            std::env::temp_dir().join(format!("renixspect-prefetch-test-{}", std::process::id()));
        let cfg = base.join("cfg");
        let flake = base.join("flake");
        std::fs::create_dir_all(&flake).unwrap();
        let mut attrs = String::new();
        for i in 0..20 {
            attrs.push_str(&format!("    a{:02} = {{ x = {}; }};\n", i, i));
        }
        std::fs::write(
            flake.join("flake.nix"),
            format!("{{ outputs = {{ self }}: {{ many = {{\n{attrs}    }}; }}; }}\n"),
        )
        .unwrap();

        let store = Store::load(cfg);
        let root_expr = format!("builtins.getFlake \"{}\"", flake.display());
        let mut app = App::new(store, "test".into(), "nix".into(), root_expr);

        let deadline = Instant::now() + Duration::from_secs(60);
        let mut navigated = false;
        while Instant::now() < deadline {
            app.poll_replies();
            if !navigated
                && app
                    .children_of(&[])
                    .is_some_and(|c| c.iter().any(|x| x == "many"))
            {
                app.navigate_to(&["many".to_string()], false);
                navigated = true;
            }
            if navigated
                && app
                    .node_at(&["many".to_string(), "a19".to_string()])
                    .is_some()
                && app
                    .child_info_of(&["many".to_string()], "a19")
                    .is_some_and(|i| i.kind == "set")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(navigated, "never saw root children");
        assert!(
            app.node_at(&["many".to_string(), "a19".to_string()])
                .is_some(),
            "a19 was not prefetched"
        );
        assert!(
            app.child_info_of(&["many".to_string()], "a19")
                .is_some_and(|i| i.kind == "set"),
            "kind annotations for many were not fetched"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Navigating into an item must drop queued prefetch evals for its
    /// siblings: after entering s00, s15 (queued behind the pool) must
    /// never be fetched.
    #[test]
    #[ignore = "spawns nix eval/repl subprocesses"]
    fn cancellation_drops_queued_prefetches() {
        use std::time::Duration;
        let base =
            std::env::temp_dir().join(format!("renixspect-cancel-test-{}", std::process::id()));
        let cfg = base.join("cfg");
        let flake = base.join("flake");
        std::fs::create_dir_all(&flake).unwrap();
        let mut attrs = String::new();
        for i in 0..16 {
            attrs.push_str(&format!(
                "    s{:02} = builtins.foldl' (a: b: a + b) 0 (builtins.genList (j: j) 1000000);\n",
                i
            ));
        }
        std::fs::write(
            flake.join("flake.nix"),
            format!("{{ outputs = {{ self }}: {{ many = {{\n{attrs}    }}; }}; }}\n"),
        )
        .unwrap();

        let store = Store::load(cfg);
        let root_expr = format!("builtins.getFlake \"{}\"", flake.display());
        let mut app = App::new(store, "test".into(), "nix".into(), root_expr);
        let s00 = vec!["many".to_string(), "s00".to_string()];
        let s15 = vec!["many".to_string(), "s15".to_string()];

        // Navigate into many; wait until its list (and prefetch) starts.
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut navigated = false;
        while Instant::now() < deadline {
            app.poll_replies();
            if !navigated
                && app
                    .children_of(&[])
                    .is_some_and(|c| c.iter().any(|x| x == "many"))
            {
                app.navigate_to(&["many".to_string()], false);
                navigated = true;
            }
            if navigated && app.node_at(&["many".to_string()]).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(navigated && app.node_at(&["many".to_string()]).is_some());

        // Immediately navigate into s00 (bumps the prefetch epoch).
        app.navigate_to(&s00, false);

        // Wait for s00, then give cancelled jobs ample time to (not) run.
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && app.node_at(&s00).is_none() {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.node_at(&s00).is_some(), "s00 never fetched");
        let settle = Instant::now() + Duration::from_secs(4);
        while Instant::now() < settle {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            app.node_at(&s15).is_none(),
            "s15 was fetched despite cancellation"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Repl assignment variables appear at the root of the tree and
    /// their values fetch/navigate like real attributes.
    #[test]
    #[ignore = "spawns nix eval/repl subprocesses"]
    fn assignment_vars_appear_at_root() {
        use std::time::Duration;
        let base =
            std::env::temp_dir().join(format!("renixspect-assign-test-{}", std::process::id()));
        let cfg = base.join("cfg");
        let flake = base.join("flake");
        std::fs::create_dir_all(&flake).unwrap();
        std::fs::write(
            flake.join("flake.nix"),
            "{ outputs = { self }: { cfg = { v = 41; }; }; }\n",
        )
        .unwrap();
        let store = Store::load(cfg);
        let root_expr = format!("builtins.getFlake \"{}\"", flake.display());
        let mut app = App::new(store, "test".into(), "nix".into(), root_expr);

        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && app.children_of(&[]).is_none() {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.children_of(&[]).is_some(), "root never loaded");

        app.repl_assignments
            .push(("a".to_string(), "{ x = 41; }".to_string()));
        app.refresh_virtual_root();
        let display = app.children_of_display(&[]).unwrap();
        assert!(
            display.iter().any(|x| x == "a"),
            "a not at root: {display:?}"
        );

        let a_path = vec!["a".to_string()];
        app.ensure_fetch(&a_path);
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && app.node_at(&a_path).is_none() {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            app.node_at(&a_path),
            Some(&Node::Attrs(vec!["x".to_string()])),
            "assignment a did not fetch as attrset"
        );

        let ax = vec!["a".to_string(), "x".to_string()];
        app.ensure_fetch(&ax);
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && app.node_at(&ax).is_none() {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(app.node_at(&ax), Some(Node::Scalar { kind, .. }) if kind == "int"),
            "a.x did not fetch as int: {:?}",
            app.node_at(&ax)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Renaming an attribute above the current path + refresh must fall
    /// back stepwise to the deepest ancestor that still evaluates —
    /// and then go idle (no perpetual revalidation loop).
    #[test]
    #[ignore = "spawns nix eval/repl subprocesses"]
    fn refresh_falls_back_on_rename() {
        use std::time::Duration;
        let base =
            std::env::temp_dir().join(format!("renixspect-rename-test-{}", std::process::id()));
        let cfg = base.join("cfg");
        let flake = base.join("flake");
        std::fs::create_dir_all(&flake).unwrap();
        let write_flake = |name: &str| {
            std::fs::write(
                flake.join("flake.nix"),
                format!(
                    "{{ outputs = {{ self }}: {{ many = {{ {name} = {{ x = 1; }}; other = 2; }}; }}; }}\n"
                ),
            )
            .unwrap();
        };
        write_flake("a");

        let store = Store::load(cfg);
        let root_expr = format!("builtins.getFlake \"{}\"", flake.display());
        let mut app = App::new(store, "test".into(), "nix".into(), root_expr);

        // Navigate deep: many.a.x
        let target = vec!["many".to_string(), "a".to_string(), "x".to_string()];
        let deadline = Instant::now() + Duration::from_secs(60);
        app.navigate_to(&target, false);
        while Instant::now() < deadline && app.node_at(&target).is_none() {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.node_at(&target).is_some(), "never reached many.a.x");

        // Rename a -> z on disk, then refresh inside the app.
        write_flake("z");
        app.refresh();

        // Must fall back stepwise to [many] (a and x are both gone).
        let many = vec!["many".to_string()];
        // `a` was renamed to `z`, so neither [many,a,x] nor [many,a]
        // nor keeping the stale segment under [many] is valid: the
        // fallback lands at the root with `many` selected.
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && !app.current_path().is_empty() {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            app.current_path().is_empty(),
            "did not fall back to root, at {:?}",
            app.current_path()
        );
        // Selection snaps to `many` when the root refetch lands and
        // the fallback landing check runs.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline
            && app
                .display_child_name(&[], app.selection_of(&[]))
                .as_deref()
                != Some("many")
        {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(10));
        }
        let selected = app.display_child_name(&[], app.selection_of(&[]));
        assert_eq!(
            selected.as_deref(),
            Some("many"),
            "root selection is not many"
        );
        // The parent's refreshed list arrives asynchronously right after.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline
            && !app
                .children_of(&many)
                .is_some_and(|c| c.iter().any(|x| x == "z"))
        {
            app.poll_replies();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            app.children_of(&many)
                .is_some_and(|c| c.iter().any(|x| x == "z")),
            "parent list does not show renamed attribute"
        );

        // And then go idle: no perpetual busy/revalidation loop.
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            app.poll_replies();
            if !app.is_busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!app.is_busy(), "still busy after fallback (load loop?)");
        let _ = std::fs::remove_dir_all(&base);
    }
}
