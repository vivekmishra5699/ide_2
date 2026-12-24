//! The Keyboard Shortcuts editor (⌘K ⌘S, or the settings page's Keyboard
//! category): every command with its keys, `when` and source (default,
//! user, extension); search by name or by pressing keys; change a binding
//! by pressing the new keys (chords too), add a second one, remove, reset,
//! edit its `when`; conflicts inline ("also bound to …" in overlapping
//! contexts) and a conflicts filter. Every change is a small edit of
//! `keybindings.json` (`keymap_file.rs`), applied at once. Drawn by
//! `keymap_view.rs`.

use std::collections::{HashMap, HashSet};

use winit::event::MouseScrollDelta;
use winit::keyboard::NamedKey;

use crate::commands::{Combo, KeyId, KeyInput, ALT, PRIMARY};
use crate::field::{FieldEvent, FieldState};
use crate::keymap::{self, Binding, Keys, Source, Target, Widget};
use crate::keymap_file;
use crate::keymap_when::When;
use crate::{App, ToastKind};

/// One line of the table: a binding, or a command with none.
#[derive(Clone, Debug)]
pub struct Row {
    pub target: Target,
    pub label: String,
    pub id: String,
    pub keys: Option<Keys>,
    pub keys_text: String,
    /// The `when` shown (an implied one included).
    pub when: String,
    /// The binding's own `when` (what an edit keeps).
    pub own_when: Option<String>,
    pub source: Source,
    /// The keybindings.json entry it comes from.
    pub entry: Option<usize>,
    /// The extension's own key string.
    pub ext_key: Option<String>,
    /// Other commands on the same keys whose contexts may overlap.
    pub conflicts: Vec<String>,
    /// The user's file changes this command.
    pub modified: bool,
    effective: Option<When>,
    /// What these keys run where the editor was opened from (the "Here"
    /// filter keeps the rows that win there).
    pub wins_here: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Browse,
    /// Waiting for the new keys of the selected row (`add`: as a second
    /// binding).
    Keys { add: bool, strokes: Vec<Combo> },
    /// Editing the selected row's `when`.
    When { text: String, field: FieldState, error: Option<String> },
}

/// A click in the editor (`OverlayHit::Keymap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KmHit {
    /// The settings page's button: open the editor.
    Open,
    Backdrop,
    Close,
    Search,
    Record,
    Conflicts,
    Here,
    OpenJson,
    Row(usize),
    Change(usize),
    Add(usize),
    Remove(usize),
    Reset(usize),
    When(usize),
    Consume,
}

pub struct KeymapEditor {
    pub query: String,
    pub field: FieldState,
    /// Search by pressing keys.
    pub recording: bool,
    pub recorded: Vec<Combo>,
    pub conflicts_only: bool,
    /// Only what the keys do where the editor was opened from (a cheat
    /// sheet of that context).
    pub here_only: bool,
    /// That context's name (`editor`, `terminal`…).
    pub here: String,
    pub rows: Vec<Row>,
    /// Rows shown (indices into `rows`).
    pub shown: Vec<usize>,
    /// Index into `shown`.
    pub selected: usize,
    pub scroll: usize,
    pub mode: Mode,
    /// A line under the table (what the last change did, or why not).
    pub note: Option<(String, bool)>,
    /// Rows the table has room for (set by the view).
    pub page: usize,
}

/// What the renderer draws (`keymap_view.rs`).
#[derive(Clone, Debug)]
pub struct KeymapEditorView {
    pub query: String,
    pub field: FieldState,
    pub recording: bool,
    pub recorded: String,
    pub conflicts_only: bool,
    pub here_only: bool,
    pub here: String,
    pub conflict_count: usize,
    pub total: usize,
    pub rows: Vec<Row>,
    /// Shown index of `rows[0]`.
    pub first: usize,
    pub shown_len: usize,
    pub selected: usize,
    pub mode: Mode,
    pub note: Option<(String, bool)>,
    pub path: String,
    pub capture_conflicts: Vec<String>,
}

fn keys_text(k: Option<Keys>) -> String {
    k.map(keymap::keys_display).unwrap_or_default()
}

impl KeymapEditor {
    fn new(rows: Vec<Row>) -> Self {
        let mut e = KeymapEditor { query: String::new(), field: FieldState::default(), recording: false, recorded: Vec::new(), conflicts_only: false, here_only: false, here: String::new(), rows, shown: Vec::new(), selected: 0, scroll: 0, mode: Mode::Browse, note: None, page: 18 };
        e.refilter();
        e
    }

    pub fn refilter(&mut self) {
        let words: Vec<String> = self.query.to_lowercase().split_whitespace().map(str::to_string).collect();
        let rec = &self.recorded;
        self.shown = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| !self.conflicts_only || !r.conflicts.is_empty())
            .filter(|(_, r)| !self.here_only || r.wins_here)
            .filter(|(_, r)| {
                if self.recording || !rec.is_empty() {
                    return match (r.keys, rec.as_slice()) {
                        (_, []) => true,
                        (Some(k), [a]) => k.0 == *a,
                        (Some(k), [a, b]) => k.0 == *a && k.1 == Some(*b),
                        _ => false,
                    };
                }
                if words.is_empty() {
                    return true;
                }
                let spec = r.keys.map(keymap::keys_spec).unwrap_or_default();
                let hay = format!("{} {} {} {} {} {}", r.label, r.id, r.keys_text, spec, r.when, r.source.label()).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect();
        self.selected = self.selected.min(self.shown.len().saturating_sub(1));
        self.reveal();
    }

    fn reveal(&mut self) {
        let page = self.page.max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + page {
            self.scroll = self.selected + 1 - page;
        }
        self.scroll = self.scroll.min(self.shown.len().saturating_sub(page));
    }

    pub fn current(&self) -> Option<&Row> {
        self.shown.get(self.selected).and_then(|&i| self.rows.get(i))
    }

    fn step(&mut self, d: isize) {
        let n = self.shown.len();
        if n == 0 {
            return;
        }
        self.selected = (self.selected as isize + d).clamp(0, n as isize - 1) as usize;
        self.reveal();
    }

    pub fn view(&self, path: String) -> KeymapEditorView {
        let page = self.page.max(1);
        let first = self.scroll.min(self.shown.len().saturating_sub(1));
        let rows: Vec<Row> = self.shown.iter().skip(first).take(page + 1).filter_map(|&i| self.rows.get(i).cloned()).collect();
        let capture_conflicts = match &self.mode {
            Mode::Keys { strokes, .. } if !strokes.is_empty() => {
                let keys = (strokes[0], strokes.get(1).copied());
                let own = self.current().map(|r| r.target.clone());
                let mut out: Vec<String> = self.rows.iter().filter(|r| r.keys == Some(keys) && Some(&r.target) != own.as_ref()).map(|r| if r.when.is_empty() { r.label.clone() } else { format!("{} ({})", r.label, r.when) }).collect();
                out.dedup();
                out
            }
            _ => Vec::new(),
        };
        KeymapEditorView {
            query: self.query.clone(),
            field: self.field,
            recording: self.recording,
            recorded: self.recorded.iter().map(|c| keymap::keys_display((*c, None))).collect::<Vec<_>>().join(" "),
            conflicts_only: self.conflicts_only,
            here_only: self.here_only,
            here: self.here.clone(),
            conflict_count: self.rows.iter().filter(|r| !r.conflicts.is_empty()).count(),
            total: self.rows.len(),
            rows,
            first,
            shown_len: self.shown.len(),
            selected: self.selected,
            mode: self.mode.clone(),
            note: self.note.clone(),
            path,
            capture_conflicts,
        }
    }

    pub fn state_lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "STATE keymap-editor: rows={} shown={} selected={:?} query={:?} recording={} recorded={:?} conflicts_only={} here_only={} ({}) mode={:?} note={:?}",
            self.rows.len(),
            self.shown.len(),
            self.current().map(|r| format!("{} [{}] when={:?} {}", r.id, r.keys_text, r.when, r.source.label())),
            self.query,
            self.recording,
            self.recorded.iter().map(|c| keymap::keys_display((*c, None))).collect::<Vec<_>>(),
            self.conflicts_only,
            self.here_only,
            self.here,
            match &self.mode {
                Mode::Browse => "browse".to_string(),
                Mode::Keys { add, strokes } => format!("keys(add={add}, {:?})", strokes.iter().map(|c| keymap::keys_display((*c, None))).collect::<Vec<_>>()),
                Mode::When { text, error, .. } => format!("when({text:?}, error={error:?})"),
            },
            self.note.as_ref().map(|n| n.0.as_str()),
        )];
        for &i in self.shown.iter().skip(self.scroll).take(12) {
            let r = &self.rows[i];
            out.push(format!(
                "STATE keymap-row: {} | {} | {} | {} | {}{}",
                r.label,
                r.keys_text,
                r.when,
                r.source.label(),
                r.id,
                if r.conflicts.is_empty() { String::new() } else { format!(" | also: {}", r.conflicts.join(", ")) }
            ));
        }
        out
    }
}

/// The rows of the table, conflicts worked out.
fn build_rows(list: &[Binding], user: &keymap::UserFile, ext: &[(String, String)]) -> Vec<Row> {
    let modified: HashSet<String> = user.entries.iter().filter_map(|e| e.command.as_deref()).filter_map(|c| keymap::target_by_id(c.trim_start_matches('-'))).map(|t| t.id()).collect();
    let mut rows = Vec::new();
    let mut bound: HashSet<String> = HashSet::new();
    for b in list.iter().rev() {
        let id = b.target.id();
        bound.insert(id.clone());
        rows.push(Row {
            label: b.target.label(),
            keys: Some(b.keys),
            keys_text: keys_text(Some(b.keys)),
            when: b.when_text(),
            own_when: b.when.as_ref().map(|w| w.to_string()),
            source: b.source,
            entry: b.entry,
            ext_key: None,
            conflicts: Vec::new(),
            modified: modified.contains(&id),
            effective: b.effective_when(),
            wins_here: false,
            id,
            target: b.target.clone(),
        });
    }
    for (key, command) in ext {
        if keymap::ext_removed(key, command) {
            continue;
        }
        let keys = keymap::parse_keys(key).ok();
        bound.insert(command.clone());
        rows.push(Row {
            target: Target::Ext(command.clone()),
            label: command.clone(),
            id: command.clone(),
            keys,
            keys_text: keys_text(keys),
            when: String::new(),
            own_when: None,
            source: Source::Extension,
            entry: None,
            ext_key: Some(key.clone()),
            conflicts: Vec::new(),
            modified: modified.contains(command),
            effective: None,
            wins_here: true,
        });
    }
    let unbound = keymap::all_commands().into_iter().map(Target::Cmd).chain(Widget::ALL.iter().map(|w| Target::Widget(*w)));
    for t in unbound {
        let id = t.id();
        if bound.contains(&id) {
            continue;
        }
        rows.push(Row { label: t.label(), modified: modified.contains(&id), id, target: t, keys: None, keys_text: String::new(), when: String::new(), own_when: None, source: Source::Default, entry: None, ext_key: None, conflicts: Vec::new(), effective: None, wins_here: false });
    }
    // Conflicts: same keys, another command, contexts that may overlap.
    let mut by_keys: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        if let Some(k) = r.keys {
            by_keys.entry(keymap::keys_spec(k)).or_default().push(i);
        }
    }
    for group in by_keys.values().filter(|g| g.len() > 1) {
        for &i in group {
            let mut also: Vec<String> = Vec::new();
            for &j in group {
                if i == j || rows[i].target == rows[j].target {
                    continue;
                }
                // A context default (⌘C in the explorer, ⌘K in the Debug
                // Console…) overrides the plain one where it holds by design:
                // only the user's or an extension's bindings conflict.
                if rows[i].source == Source::Default && rows[j].source == Source::Default && (rows[i].own_when.is_some() || rows[j].own_when.is_some()) {
                    continue;
                }
                if When::may_overlap(rows[i].effective.as_ref(), rows[j].effective.as_ref()) {
                    let l = rows[j].label.clone();
                    if !also.contains(&l) {
                        also.push(l);
                    }
                }
            }
            rows[i].conflicts = also;
        }
    }
    // A chord whose first key is also a key of its own (the user's ⌘E ⌘E
    // against ⌘E): the single key never fires where both hold.
    let singles: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].keys.is_some_and(|k| k.1.is_none())).collect();
    for i in 0..rows.len() {
        let Some((first, Some(_))) = rows[i].keys else { continue };
        for &j in &singles {
            let r = &rows[j];
            if r.keys.map(|k| k.0) != Some(first) || r.target == rows[i].target || (rows[i].source != Source::User && r.source != Source::User) {
                continue;
            }
            if When::may_overlap(rows[i].effective.as_ref(), r.effective.as_ref()) {
                let (li, lj) = (rows[i].label.clone(), format!("{} (its first key)", r.label));
                if !rows[i].conflicts.contains(&lj) {
                    rows[i].conflicts.push(lj);
                }
                let shadowed = format!("{li} (a chord starting with this key)");
                if !rows[j].conflicts.contains(&shadowed) {
                    rows[j].conflicts.push(shadowed);
                }
            }
        }
    }
    rows.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()).then(a.keys.is_none().cmp(&b.keys.is_none())).then(a.keys_text.cmp(&b.keys_text)));
    rows
}

/// A change to keybindings.json, as text edits.
enum Edit {
    Append(String),
    Remove((usize, usize)),
    Field((usize, usize), &'static str, Option<String>),
}

impl App {
    fn keymap_editor_rows(&self, ctx: &keymap::KeyContext) -> Vec<Row> {
        let (list, user, _, _) = keymap::snapshot();
        let ext: Vec<(String, String)> = self.host.surface.keybindings.iter().map(|k| (k.key.clone(), k.command.clone())).collect();
        let mut rows = build_rows(&list, &user, &ext);
        for r in rows.iter_mut().filter(|r| r.source != Source::Extension) {
            r.wins_here = match r.keys {
                Some((a, None)) => keymap::resolve_first(a, ctx).1.is_some_and(|b| b.target == r.target),
                Some((a, Some(b))) => keymap::resolve_first(a, ctx).0 == keymap::First::Prefix && keymap::resolve_second(a, b, ctx).is_some_and(|w| w.target == r.target),
                None => false,
            };
        }
        rows
    }

    pub(crate) fn keymap_editor_open(&mut self) {
        self.settings_panel.visible = false;
        self.dismiss_overlays();
        let ctx = self.key_context();
        let rows = self.keymap_editor_rows(&ctx);
        let mut e = KeymapEditor::new(rows);
        e.here = ctx.focus.name();
        self.keymap.editor_context = Some(ctx);
        e.page = self.keymap_editor_page();
        self.keymap.editor = Some(e);
        self.request_redraw();
    }

    /// Rows that fit (the view's geometry: `keymap_view.rs`).
    fn keymap_editor_page(&self) -> usize {
        let h = self.renderer.as_ref().map(|r| r.window_dims().1).unwrap_or(900.0);
        crate::renderer::keymap_editor_rows_fit(h)
    }

    /// The keymap changed: new rows, the same command kept selected.
    pub(crate) fn keymap_editor_refresh(&mut self) {
        if self.keymap.editor.is_none() {
            return;
        }
        let ctx = self.keymap.editor_context.clone().unwrap_or_default();
        let rows = self.keymap_editor_rows(&ctx);
        let page = self.keymap_editor_page();
        let Some(e) = self.keymap.editor.as_mut() else { return };
        let keep = e.current().map(|r| (r.id.clone(), r.keys));
        e.rows = rows;
        e.page = page;
        e.refilter();
        if let Some((id, keys)) = keep {
            let pos = e.shown.iter().position(|&i| e.rows[i].id == id && e.rows[i].keys == keys).or_else(|| e.shown.iter().position(|&i| e.rows[i].id == id));
            if let Some(p) = pos {
                e.selected = p;
                e.reveal();
            }
        }
        self.request_redraw();
    }

    pub(crate) fn keymap_editor_view(&self) -> Option<KeymapEditorView> {
        self.keymap.editor.as_ref().map(|e| e.view(keymap::keybindings_path().display().to_string()))
    }

    pub(crate) fn keymap_editor_close(&mut self) {
        self.keymap.editor = None;
        self.request_redraw();
    }

    /// Keys while the editor is open (it owns the keyboard).
    pub(crate) fn keymap_editor_key(&mut self, ev: &KeyInput) -> bool {
        let mods = self.modifiers;
        let stroke = keymap::stroke_of(ev, mods);
        let Some(e) = self.keymap.editor.as_mut() else { return false };
        let plain = |k: NamedKey| stroke.is_some_and(|s| s.mods == 0 && s.key == KeyId::Named(k));
        match e.mode.clone() {
            Mode::Keys { add, mut strokes } => {
                let Some(s) = stroke else { return true };
                if plain(NamedKey::Escape) {
                    e.mode = Mode::Browse;
                } else if plain(NamedKey::Enter) && !strokes.is_empty() {
                    e.mode = Mode::Browse;
                    let keys = (strokes[0], strokes.get(1).copied());
                    self.keymap_editor_set_keys(keys, add);
                } else {
                    if strokes.len() >= 2 {
                        strokes.clear();
                    }
                    strokes.push(s);
                    e.mode = Mode::Keys { add, strokes };
                }
            }
            Mode::When { mut text, mut field, .. } => match field.key(&mut text, ev, mods, false) {
                FieldEvent::Submit => {
                    e.mode = Mode::Browse;
                    self.keymap_editor_set_when(text);
                }
                FieldEvent::Cancel => e.mode = Mode::Browse,
                _ => {
                    let error = crate::keymap_when::parse(&text).err();
                    e.mode = Mode::When { text, field, error };
                }
            },
            Mode::Browse if e.recording => {
                let Some(s) = stroke else { return true };
                if plain(NamedKey::Escape) {
                    e.recording = false;
                } else if s.mods == (PRIMARY | ALT) && s.key == KeyId::Char('k') {
                    e.recording = false;
                } else if plain(NamedKey::Backspace) {
                    e.recorded.clear();
                } else {
                    if e.recorded.len() >= 2 {
                        e.recorded.clear();
                    }
                    e.recorded.push(s);
                }
                e.selected = 0;
                e.scroll = 0;
                e.refilter();
            }
            Mode::Browse => {
                let Some(s) = stroke else { return true };
                let cmd = s.mods & PRIMARY != 0;
                match s.key {
                    KeyId::Named(NamedKey::Escape) if s.mods == 0 => {
                        if e.query.is_empty() && e.recorded.is_empty() {
                            self.keymap_editor_close();
                            return true;
                        }
                        e.query.clear();
                        e.recorded.clear();
                        e.field = FieldState::default();
                        e.refilter();
                    }
                    KeyId::Named(NamedKey::ArrowDown) if s.mods == 0 => e.step(1),
                    KeyId::Named(NamedKey::ArrowUp) if s.mods == 0 => e.step(-1),
                    KeyId::Named(NamedKey::PageDown) => e.step(e.page as isize),
                    KeyId::Named(NamedKey::PageUp) => e.step(-(e.page as isize)),
                    KeyId::Named(NamedKey::Enter) if s.mods == 0 => e.mode = Mode::Keys { add: false, strokes: Vec::new() },
                    KeyId::Named(NamedKey::Enter) if cmd => e.mode = Mode::Keys { add: true, strokes: Vec::new() },
                    KeyId::Named(NamedKey::Backspace) if cmd => self.keymap_editor_remove(),
                    KeyId::Char('e') if s.mods == PRIMARY => self.keymap_editor_start_when(),
                    KeyId::Char('r') if s.mods == PRIMARY | ALT => self.keymap_editor_reset(),
                    KeyId::Char('k') if s.mods == PRIMARY | ALT => {
                        e.recording = true;
                        e.recorded.clear();
                        e.refilter();
                    }
                    KeyId::Char('w') | KeyId::Char(',') if s.mods == PRIMARY => {
                        self.keymap_editor_close();
                        return true;
                    }
                    _ => {
                        if e.field.key(&mut e.query, ev, mods, false) == FieldEvent::Edited {
                            e.selected = 0;
                            e.scroll = 0;
                            e.refilter();
                        }
                    }
                }
            }
        }
        self.request_redraw();
        true
    }

    pub(crate) fn keymap_editor_click(&mut self, hit: KmHit) {
        if hit == KmHit::Open {
            self.keymap_editor_open();
            return;
        }
        let Some(e) = self.keymap.editor.as_mut() else { return };
        let select = |e: &mut KeymapEditor, i: usize| {
            if i < e.shown.len() {
                e.selected = i;
                e.mode = Mode::Browse;
            }
        };
        match hit {
            KmHit::Backdrop | KmHit::Close => {
                self.keymap_editor_close();
                return;
            }
            KmHit::Search | KmHit::Consume | KmHit::Open => {}
            KmHit::Record => {
                e.recording = !e.recording;
                e.recorded.clear();
                e.refilter();
            }
            KmHit::Conflicts => {
                e.conflicts_only = !e.conflicts_only;
                e.selected = 0;
                e.scroll = 0;
                e.refilter();
            }
            KmHit::Here => {
                e.here_only = !e.here_only;
                e.selected = 0;
                e.scroll = 0;
                e.refilter();
            }
            KmHit::OpenJson => {
                self.keymap_editor_close();
                self.run_command(crate::commands::Command::OpenKeybindings);
                return;
            }
            KmHit::Row(i) => select(e, i),
            KmHit::Change(i) | KmHit::Add(i) => {
                select(e, i);
                e.mode = Mode::Keys { add: matches!(hit, KmHit::Add(_)), strokes: Vec::new() };
            }
            KmHit::Remove(i) => {
                select(e, i);
                self.keymap_editor_remove();
            }
            KmHit::Reset(i) => {
                select(e, i);
                self.keymap_editor_reset();
            }
            KmHit::When(i) => {
                select(e, i);
                self.keymap_editor_start_when();
            }
        }
        self.request_redraw();
    }

    /// The wheel over the open editor scrolls the table.
    pub(crate) fn keymap_editor_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some(e) = self.keymap.editor.as_mut() else { return false };
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y * 3.0,
            MouseScrollDelta::PixelDelta(p) => -(p.y as f32) / 28.0,
        };
        let n = lines.round() as isize;
        let max = e.shown.len().saturating_sub(e.page.max(1)) as isize;
        e.scroll = (e.scroll as isize + n).clamp(0, max.max(0)) as usize;
        self.request_redraw();
        true
    }

    fn keymap_editor_start_when(&mut self) {
        let Some(e) = self.keymap.editor.as_mut() else { return };
        let Some(r) = e.current() else { return };
        if r.keys.is_none() {
            e.note = Some(("Give it keys first (Enter), then a when clause.".into(), true));
            return;
        }
        let text = r.own_when.clone().unwrap_or_default();
        let n = text.chars().count();
        e.mode = Mode::When { text, field: FieldState { cursor: n, anchor: Some(0) }, error: None };
    }

    /// Write `edits` (in order) to keybindings.json and apply them.
    fn keymap_editor_write(&mut self, edits: Vec<Edit>, done: String) {
        let path = keymap::keybindings_path();
        let mut text = std::fs::read_to_string(&path).unwrap_or_else(|_| keymap::TEMPLATE.to_string());
        if let Err(err) = keymap_file::parse(&text) {
            let msg = format!("keybindings.json has an error at {err}; fix it first (nothing was changed)");
            if let Some(e) = self.keymap.editor.as_mut() {
                e.note = Some((msg.clone(), true));
            }
            self.toast(ToastKind::Error, msg);
            return;
        }
        // Spans refer to the text as read: removals and field edits go from
        // the end of the file backwards, appends last.
        let mut spans: Vec<&Edit> = edits.iter().filter(|e| !matches!(e, Edit::Append(_))).collect();
        spans.sort_by_key(|e| match e {
            Edit::Remove(s) | Edit::Field(s, _, _) => std::cmp::Reverse(s.0),
            Edit::Append(_) => std::cmp::Reverse(0),
        });
        for e in spans {
            text = match e {
                Edit::Remove(s) => keymap_file::remove(&text, *s),
                Edit::Field(s, f, v) => keymap_file::set_field(&text, *s, f, v.as_deref()),
                Edit::Append(_) => text,
            };
        }
        for e in &edits {
            if let Edit::Append(entry) = e {
                text = keymap_file::append(&text, entry);
            }
        }
        if let Err(err) = std::fs::create_dir_all(crate::settings::config_dir()).and_then(|_| std::fs::write(&path, &text)) {
            self.toast(ToastKind::Error, format!("Could not write keybindings.json: {err}"));
            return;
        }
        self.keymap_reload(false);
        if let Some(e) = self.keymap.editor.as_mut() {
            e.note = Some((done, false));
        }
        self.request_redraw();
    }

    /// Give the selected row `keys` (or add them as a second binding).
    fn keymap_editor_set_keys(&mut self, keys: Keys, add: bool) {
        let Some(r) = self.keymap.editor.as_ref().and_then(|e| e.current().cloned()) else { return };
        let spec = keymap::keys_spec(keys);
        let shown = keymap::keys_display(keys);
        let user = keymap::snapshot().1;
        let span = |i: usize| user.entries.get(i).map(|e| e.span);
        let mut edits = Vec::new();
        match (&r.source, r.entry, add) {
            (Source::User, Some(i), false) => {
                let Some(s) = span(i) else { return };
                edits.push(Edit::Field(s, "key", Some(spec.clone())));
            }
            (Source::Extension, _, false) => {
                edits.push(Edit::Append(keymap_file::entry_text(Some(&spec), &r.id, None, None)));
                if let Some(old) = &r.ext_key {
                    edits.push(Edit::Append(keymap_file::entry_text(Some(old), &format!("-{}", r.id), None, None)));
                }
            }
            _ => {
                edits.push(Edit::Append(keymap_file::entry_text(Some(&spec), &r.id, r.own_when.as_deref(), None)));
                // Changing a default: it goes (with its key and `when`).
                if let (Some(old), false, Source::Default) = (r.keys, add, r.source) {
                    edits.push(Edit::Append(keymap_file::entry_text(Some(&keymap::keys_spec(old)), &format!("-{}", r.id), r.own_when.as_deref(), None)));
                }
            }
        }
        let what = if add { "added" } else { "is now" };
        self.keymap_editor_write(edits, format!("{} {what} {shown}", r.label));
    }

    fn keymap_editor_set_when(&mut self, when: String) {
        let Some(r) = self.keymap.editor.as_ref().and_then(|e| e.current().cloned()) else { return };
        if let Err(err) = crate::keymap_when::parse(&when) {
            if let Some(e) = self.keymap.editor.as_mut() {
                e.note = Some((format!("when: {err}"), true));
            }
            return;
        }
        let Some(keys) = r.keys else { return };
        let when = when.trim().to_string();
        let new_when = (!when.is_empty()).then_some(when.clone());
        let user = keymap::snapshot().1;
        let mut edits = Vec::new();
        match (r.source, r.entry) {
            (Source::User, Some(i)) => {
                let Some(e) = user.entries.get(i) else { return };
                edits.push(Edit::Field(e.span, "when", new_when));
            }
            (Source::Extension, _) => {
                let key = r.ext_key.clone().unwrap_or_else(|| keymap::keys_spec(keys));
                edits.push(Edit::Append(keymap_file::entry_text(Some(&key), &format!("-{}", r.id), None, None)));
                edits.push(Edit::Append(keymap_file::entry_text(Some(&key), &r.id, new_when.as_deref(), None)));
            }
            _ => {
                let key = keymap::keys_spec(keys);
                edits.push(Edit::Append(keymap_file::entry_text(Some(&key), &format!("-{}", r.id), r.own_when.as_deref(), None)));
                edits.push(Edit::Append(keymap_file::entry_text(Some(&key), &r.id, new_when.as_deref(), None)));
            }
        }
        let shown = if when.is_empty() { "everywhere".to_string() } else { format!("when {when}") };
        self.keymap_editor_write(edits, format!("{} {} now applies {shown}", r.label, r.keys_text));
    }

    fn keymap_editor_remove(&mut self) {
        let Some(r) = self.keymap.editor.as_ref().and_then(|e| e.current().cloned()) else { return };
        let Some(keys) = r.keys else { return };
        let user = keymap::snapshot().1;
        let edit = match (r.source, r.entry) {
            (Source::User, Some(i)) => match user.entries.get(i) {
                Some(e) => Edit::Remove(e.span),
                None => return,
            },
            (Source::Extension, _) => Edit::Append(keymap_file::entry_text(Some(r.ext_key.as_deref().unwrap_or(&keymap::keys_spec(keys))), &format!("-{}", r.id), None, None)),
            _ => Edit::Append(keymap_file::entry_text(Some(&keymap::keys_spec(keys)), &format!("-{}", r.id), r.own_when.as_deref(), None)),
        };
        self.keymap_editor_write(vec![edit], format!("{} {} removed", r.label, r.keys_text));
    }

    /// Back to the defaults: every entry of the file for this command goes.
    fn keymap_editor_reset(&mut self) {
        let Some(r) = self.keymap.editor.as_ref().and_then(|e| e.current().cloned()) else { return };
        let user = keymap::snapshot().1;
        let edits: Vec<Edit> = user
            .entries
            .iter()
            .filter(|e| e.command.as_deref().and_then(|c| keymap::target_by_id(c.trim_start_matches('-'))).is_some_and(|t| t.id() == r.id))
            .map(|e| Edit::Remove(e.span))
            .collect();
        if edits.is_empty() {
            if let Some(e) = self.keymap.editor.as_mut() {
                e.note = Some((format!("{} has its default keys", r.label), false));
            }
            return;
        }
        let n = edits.len();
        self.keymap_editor_write(edits, format!("{} reset ({n} entr{} removed)", r.label, if n == 1 { "y" } else { "ies" }));
    }

    /// `cmd keymap:editor:…`: `open`, `search:TEXT`, `select:ID`,
    /// `conflicts`, `record`, `close`.
    pub(crate) fn keymap_editor_hook(&mut self, arg: &str) {
        let (verb, rest) = arg.split_once(':').unwrap_or((arg, ""));
        if verb == "open" {
            self.keymap_editor_open();
            return;
        }
        let Some(e) = self.keymap.editor.as_mut() else {
            eprintln!("SCRIPT ! keymap editor is not open");
            return;
        };
        match verb {
            "search" => {
                e.query = rest.to_string();
                e.field = FieldState { cursor: rest.chars().count(), anchor: None };
                e.selected = 0;
                e.scroll = 0;
                e.refilter();
            }
            "select" => {
                // `select:ID` or `select:ID@KEYS` (spec).
                let (id, keys) = rest.split_once('@').map(|(a, b)| (a, Some(b))).unwrap_or((rest, None));
                let keys = keys.and_then(|k| keymap::parse_keys(k).ok());
                if let Some(p) = e.shown.iter().position(|&i| e.rows[i].id == id && (keys.is_none() || e.rows[i].keys == keys)) {
                    e.selected = p;
                    e.reveal();
                } else {
                    eprintln!("SCRIPT ! no shown row {rest:?}");
                }
            }
            "conflicts" => self.keymap_editor_click(KmHit::Conflicts),
            "here" => self.keymap_editor_click(KmHit::Here),
            "record" => self.keymap_editor_click(KmHit::Record),
            "close" => self.keymap_editor_close(),
            _ => eprintln!("SCRIPT ! unknown keymap editor hook {arg:?}"),
        }
        self.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_conflicts_and_search() {
        let km = keymap::build("[{ \"key\": \"cmd+shift+k\", \"command\": \"editor.action.commentLine\" }]").unwrap();
        let rows = build_rows(&km.list, &km.user, &[("ctrl+shift+alt+cmd+u".into(), "ext.thing".into())]);
        // Every command shows, bound or not.
        assert!(rows.iter().any(|r| r.target == Target::Cmd(crate::commands::Command::ImportVsCodeKeybindings)));
        let ext = rows.iter().find(|r| r.id == "ext.thing").unwrap();
        assert_eq!(ext.source, Source::Extension);
        assert!(ext.keys.is_some());
        // ⇧⌘K: the user's Toggle Line Comment against the default Delete Line.
        let mine = rows.iter().find(|r| r.source == Source::User).unwrap();
        assert!(mine.conflicts.iter().any(|c| c.contains("Delete Line")), "{:?}", mine.conflicts);
        assert!(mine.modified);
        // Contexts that exclude each other are no conflict: ⌘K clear
        // (terminalFocus) against the chords' ⌘K first stroke is another
        // key sequence; ⌥⌘Y stage vs. approve differ by context only.
        let clear = rows.iter().find(|r| r.target == Target::Cmd(crate::commands::Command::ClearTerminal)).unwrap();
        assert!(clear.conflicts.is_empty(), "{:?}", clear.conflicts);
        let mut e = KeymapEditor::new(rows);
        e.query = "toggle line comment".into();
        e.refilter();
        assert!(e.shown.iter().all(|&i| e.rows[i].label.to_lowercase().contains("toggle line comment")));
        assert!(!e.shown.is_empty());
        e.query.clear();
        e.recording = true;
        e.recorded = vec![keymap::parse_keys("cmd+k").unwrap().0];
        e.refilter();
        assert!(e.shown.len() > 5);
        assert!(e.shown.iter().all(|&i| e.rows[i].keys.is_some_and(|k| k.0 == e.recorded[0])));
        e.recording = false;
        e.recorded.clear();
        e.conflicts_only = true;
        e.refilter();
        assert!(e.shown.iter().all(|&i| !e.rows[i].conflicts.is_empty()));
        // Only the user's conflicts: no context default is listed against
        // the plain binding it overrides by design.
        for w in [Widget::ExplorerCopy, Widget::DebugConsoleClear, Widget::ChatAllowOnce] {
            let r = e.rows.iter().find(|r| r.target == Target::Widget(w)).unwrap();
            assert!(r.conflicts.is_empty(), "{:?}: {:?}", r.label, r.conflicts);
        }
        assert!(e.shown.len() <= 6, "{:?}", e.shown.iter().map(|&i| (&e.rows[i].label, &e.rows[i].conflicts)).collect::<Vec<_>>());
    }

    /// A user chord whose first key is a key of its own: both rows say so
    /// (qa2-app: the conflicts filter showed nothing for ⌘E ⌘E vs ⌘E).
    #[test]
    fn chord_prefix_shadowing_a_key_is_a_conflict() {
        let km = keymap::build("[{ \"key\": \"cmd+e cmd+e\", \"command\": \"editor.action.deleteLines\" }]").unwrap();
        let rows = build_rows(&km.list, &km.user, &[]);
        let chord = rows.iter().find(|r| r.source == Source::User).unwrap();
        assert!(chord.conflicts.iter().any(|c| c.contains("Use Selection for Find")), "{:?}", chord.conflicts);
        let single = rows.iter().find(|r| r.target == Target::Cmd(crate::commands::Command::UseSelectionForFind) && r.keys.is_some()).unwrap();
        assert!(single.conflicts.iter().any(|c| c.contains("Delete Line")), "{:?}", single.conflicts);
    }
}
