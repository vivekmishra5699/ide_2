//! Getting started: the Welcome page and the sheets it leads to — clone a
//! repository, import from VS Code, the setup check, About — and the state
//! of a window with no folder open.
//!
//! The page covers the editor area (like the Code Canvas), so the side bar,
//! the terminal and the panels keep working beside it. The sheets are modal
//! and also open from commands (File and Help menus, the palette).
//!
//! What the buttons do lives in `clone.rs`, `vscode_import.rs`,
//! `setup_check.rs` and `ext_compat.rs`; here is the state, the events of
//! the worker threads and the keyboard. Drawing: `onboarding_view.rs`, which
//! reports back where everything went (`OnbOut`), so Tab and the arrow keys
//! walk exactly what is on screen.
//!
//! With no folder open the workspace root is an empty folder of our own
//! (`no_folder_dir`). It is never listed in Open Recent, never searched for a
//! repository, and terminals and Save As start in the home folder instead.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use winit::event::{ElementState, MouseScrollDelta};
use winit::keyboard::{Key, NamedKey};

use crate::clone::{self, Progress, Repo};
use crate::commands::{Command, KeyInput};
use crate::ext::market::{self, Listing};
use crate::ext_compat::{self, Level};
use crate::field::{FieldEvent, FieldState};
use crate::settings::{self, Settings};
use crate::setup_check::{self, CheckId, Fix, Job, State};
use crate::tabs::tilde;
use crate::vscode_import::{self, Plan, Source, ThemePlan};
use crate::{App, OpenFile, ToastKind, UserEvent};

/// How long a page or sheet takes to settle into place.
const SETTLE: Duration = Duration::from_millis(160);
/// Extensions downloaded at the same time during an import.
const INSTALLERS: usize = 4;
/// The toast button that opens a finished clone.
pub const CLONE_TOAST: u64 = u64::MAX - 100;

/// Everything on the page and the sheets that can be clicked (or reached
/// with Tab).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnbHit {
    // The page.
    Page,
    ClosePage,
    OpenFolder,
    Clone,
    NewFile,
    OpenFile,
    Recent(usize),
    MoreRecent,
    Import,
    Setup,
    Guide,
    Shortcuts,
    Notes,
    Theme(usize),
    MoreThemes,
    Reopen,
    // Every sheet.
    Backdrop,
    Consume,
    CloseSheet,
    // Clone.
    CloneUrl,
    CloneDir,
    CloneBrowse,
    CloneGo,
    CloneStop,
    CloneTerminal,
    CloneOpen,
    CloneOpenNew,
    // Import.
    ImpSource(usize),
    ImpPart(Part),
    ImpExt(usize),
    ImpDetails,
    ImpAll,
    ImpGo,
    // Setup check.
    Fix(CheckId),
    StopFix,
    Recheck,
    // About.
    CopyInfo,
    Report,
}

impl OnbHit {
    fn is_field(self) -> bool {
        matches!(self, OnbHit::CloneUrl | OnbHit::CloneDir)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sheet {
    Clone,
    Import,
    Setup,
    About,
}

/// One part of an import that can be ticked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Settings,
    Theme,
    Icons,
    Keys,
    Snippets,
}

pub const PARTS: [Part; 5] = [Part::Settings, Part::Theme, Part::Icons, Part::Keys, Part::Snippets];

/// Whether Open VSX has an extension.
#[derive(Clone, Debug)]
pub enum Avail {
    Asking,
    There(Box<Listing>),
    Missing,
    /// Couldn't ask (offline…).
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Choose,
    Running,
    Done,
}

/// The import sheet: what was found, what is ticked, how it went.
#[derive(Default)]
pub struct Import {
    /// `None`: not looked yet.
    pub found: Option<Vec<(Source, Plan)>>,
    looking: bool,
    pub source: usize,
    pub parts: HashSet<Part>,
    /// Ticked extensions, by index in the plan.
    pub exts: HashSet<usize>,
    /// The settings' old and new values are shown.
    pub details: bool,
    pub avail: HashMap<String, Avail>,
    pub phase: Phase,
    /// What happened, once it did: `(went well, in words)`.
    pub report: Vec<(bool, String)>,
    /// Extensions being installed, and how each went (by lower-case id).
    pub installing: HashSet<String>,
    pub installed: HashMap<String, Result<(), String>>,
    /// To put on when its extension has arrived: colour theme, icon theme.
    theme_after: Option<(String, String)>,
    icons_after: Option<(String, String)>,
    /// Imported before: from what.
    pub before: Option<String>,
}

impl Import {
    pub fn plan(&self) -> Option<&(Source, Plan)> {
        self.found.as_ref()?.get(self.source)
    }

    /// Whether anything worth importing was found.
    pub fn any(&self) -> bool {
        self.found.as_ref().is_some_and(|f| f.iter().any(|(_, p)| !p.is_empty()))
    }

    /// The parts this profile has.
    pub fn has(&self, part: Part) -> bool {
        self.plan().is_some_and(|(_, p)| match part {
            Part::Settings => !p.settings.is_empty() || !p.ext_settings.is_empty(),
            Part::Theme => p.theme.is_some(),
            Part::Icons => p.icon_theme.is_some(),
            Part::Keys => p.keybindings > 0,
            Part::Snippets => !p.snippets.is_empty(),
        })
    }

    pub fn missing(&self, ext: &str) -> bool {
        matches!(self.avail.get(&ext.to_ascii_lowercase()), Some(Avail::Missing))
    }

    pub fn nothing_chosen(&self) -> bool {
        self.parts.is_empty() && self.exts.is_empty()
    }
}

/// Which heading a check stands under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Essential,
    /// A language this project is written in.
    Project,
    /// Optional, and other languages: nothing is wrong without them.
    Other,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub id: CheckId,
    pub group: Group,
    pub state: State,
    /// A fix that failed: why.
    pub failed: Option<String>,
}

#[derive(Default)]
pub struct Setup {
    pub rows: Vec<Check>,
    /// Counts looks, so a late answer of an earlier one is dropped.
    run: u64,
    /// The installation in progress, and the last thing it said.
    pub job: Option<(CheckId, String)>,
    handle: Option<Job>,
}

impl Setup {
    /// Something is still being looked at.
    pub fn looking(&self, everything: bool) -> bool {
        self.rows.iter().any(|r| r.state == State::Checking && (everything || r.group != Group::Other))
    }

    /// What this Mac is missing that matters here.
    pub fn missing(&self) -> Vec<&Check> {
        self.rows.iter().filter(|r| r.group != Group::Other && matches!(r.state, State::Missing(..))).collect()
    }
}

/// The clone sheet.
#[derive(Default)]
pub struct Cloning {
    pub url: String,
    pub url_field: FieldState,
    pub dir: String,
    pub dir_field: FieldState,
    /// What the address means, or why it doesn't mean anything.
    pub repo: Option<Result<Repo, String>>,
    /// Why the copy can't go there.
    pub problem: Option<String>,
    pub running: bool,
    pub progress: Option<Progress>,
    /// What went wrong, and whether a terminal may help.
    pub error: Option<(String, bool)>,
    /// Finished: where it is.
    pub done: Option<PathBuf>,
    /// The repository has submodules (left for later).
    pub submodules: bool,
    run: u64,
    job: Option<Job>,
}

impl Cloning {
    pub fn dest(&self) -> Option<PathBuf> {
        let repo = self.repo.as_ref()?.as_ref().ok()?;
        (!self.dir.trim().is_empty()).then(|| clone::expand(self.dir.trim()).join(&repo.name))
    }

    pub fn ready(&self) -> bool {
        !self.running && self.problem.is_none() && self.dest().is_some()
    }

    /// The address or the folder was edited.
    fn check(&mut self) {
        self.error = None;
        self.done = None;
        self.repo = (!self.url.trim().is_empty()).then(|| clone::parse(&self.url));
        self.problem = self.dest().and_then(|d| clone::dest_problem(&d));
    }
}

/// What the drawing reports back.
#[derive(Clone, Debug, Default)]
pub struct OnbOut {
    /// What Tab walks, in order: the thing, where it is, and whether it
    /// scrolls with the content.
    pub order: Vec<(OnbHit, [f32; 4], bool)>,
    /// How far the page and the sheet can scroll.
    pub page_max: f32,
    pub sheet_max: f32,
    /// The part of the sheet (or page) that scrolls: top and bottom.
    pub body: (f32, f32),
}

#[derive(Default)]
pub struct Onboarding {
    /// The Welcome page is up.
    pub welcome: bool,
    pub scroll: f32,
    page_since: Option<Instant>,
    /// The buffer in front when the page came up: another one in front ends
    /// the page.
    over: Option<u64>,
    pub sheet: Option<Sheet>,
    pub sheet_scroll: f32,
    sheet_since: Option<Instant>,
    /// What Enter would press (keyboard only).
    pub focus: Option<OnbHit>,
    pub recent: Vec<(PathBuf, bool)>,
    pub import: Import,
    pub setup: Setup,
    pub clone: Cloning,
    /// The browser panel shows the guide or the release notes. Inside:
    /// whether its console was folded before (it is, while a guide shows).
    pub help_page: Option<bool>,
    /// Copied for the drawing each frame.
    pub theme: String,
    pub reopen: bool,
    pub folder: Option<String>,
    pub keys: PageKeys,
    pub info: Vec<(String, String)>,
    /// The import sheet: settings that would change (name, old, new), how
    /// many are the same already; the extensions installed here.
    pub changes: (Vec<(String, String, String)>, usize),
    /// The user's `settings.json` as it was when the import sheet opened.
    own: Value,
    pub here: HashSet<String>,
    /// 0..1: how far the page and the sheet have settled.
    pub page_t: f32,
    pub sheet_t: f32,
}

/// The shortcuts shown on the page (they follow the user's keymap).
#[derive(Default, Clone)]
pub struct PageKeys {
    pub open_folder: Option<String>,
    pub clone: Option<String>,
    pub new_file: Option<String>,
    pub open_file: Option<String>,
}

#[derive(Clone, Debug)]
pub enum OnbEvent {
    /// The editors found on this Mac, and what an import would bring.
    Sources(Vec<(Source, Plan)>),
    Checked { run: u64, id: CheckId, state: State },
    FixLine { id: CheckId, line: String },
    FixDone { id: CheckId, result: Result<(), String> },
    CloneLine { run: u64, progress: Progress },
    CloneDone { run: u64, dest: PathBuf, result: Result<(), String> },
    /// Whether Open VSX has an extension the import offers.
    Looked { id: String, avail: Avail },
    ExtInstalled { id: String, result: Result<PathBuf, String> },
}

/// The workspace root of a window with no folder open.
pub fn no_folder_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = settings::config_dir().join("no-folder");
        let _ = std::fs::create_dir_all(&d);
        d
    })
}

/// A window's title.
pub fn window_title(root: &Path) -> String {
    if root == no_folder_dir() { "ide_2".into() } else { format!("ide_2 — {}", root.display()) }
}

/// Where the import and the page keep what they remember.
fn memory_path() -> PathBuf {
    settings::config_dir().join("onboarding.json")
}

/// Whether the keys of `cmd` belong to the editor the page covers.
fn for_the_editor(cmd: Command) -> bool {
    use Command as C;
    match cmd.category() {
        "Edit" | "Selection" | "Code" => true,
        "Find" => !matches!(cmd, C::FindInFiles | C::ReplaceInFiles | C::QuickTextSearch | C::StructuralSearch),
        _ => matches!(cmd, C::Save | C::SaveAs | C::GoToLine | C::GoToSymbol | C::RenameFile | C::DeleteFile | C::ReloadFile | C::NextTab | C::PrevTab | C::Tab(_) | C::SplitEditor | C::Fold | C::Unfold | C::FoldAll | C::UnfoldAll),
    }
}

/// A free name for a copy of the settings as they were.
fn backup_path(settings_file: &Path) -> PathBuf {
    let dir = settings_file.parent().unwrap_or(Path::new("."));
    (1..).map(|n| dir.join(if n == 1 { "settings.before-import.json".into() } else { format!("settings.before-import-{n}.json") })).find(|p| !p.exists()).unwrap_or_else(|| dir.join("settings.before-import.json"))
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// "12 settings, the theme, 3 shortcuts and 14 extensions".
pub fn plan_summary(p: &Plan) -> String {
    let mut parts = Vec::new();
    let settings = p.settings.len() + p.ext_settings.len();
    if settings > 0 {
        parts.push(plural(settings, "setting"));
    }
    if let Some((name, _)) = &p.theme {
        parts.push(if name.to_lowercase().ends_with("theme") { format!("the {name}") } else { format!("the {name} theme") });
    }
    if p.keybindings > 0 {
        parts.push(plural(p.keybindings, "keyboard shortcut"));
    }
    if p.snippet_count() > 0 {
        parts.push(plural(p.snippet_count(), "snippet"));
    }
    if !p.extensions.is_empty() {
        parts.push(plural(p.extensions.len(), "extension"));
    }
    match parts.pop() {
        None => String::new(),
        Some(last) if parts.is_empty() => last,
        Some(last) => format!("{} and {last}", parts.join(", ")),
    }
}

/// macOS's version, read without starting a program.
fn os_version() -> String {
    let plist = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").unwrap_or_default();
    let v = plist.split("<key>ProductVersion</key>").nth(1).and_then(|s| s.split("<string>").nth(1)).and_then(|s| s.split("</string>").next()).unwrap_or("").trim();
    match (cfg!(target_os = "macos"), v) {
        (true, "") => "macOS".into(),
        (true, v) => format!("macOS {v}"),
        _ => std::env::consts::OS.into(),
    }
}

impl App {
    /// No folder is open in this window.
    pub(crate) fn no_folder(&self) -> bool {
        self.workspace_root == no_folder_dir()
    }

    /// Where terminals and file dialogs start: the project, else home.
    pub(crate) fn start_dir(&self) -> PathBuf {
        if self.no_folder() { dirs::home_dir().unwrap_or_else(|| self.workspace_root.clone()) } else { self.workspace_root.clone() }
    }

    fn onb_send(&self) -> impl Fn(OnbEvent) + Clone + Send + 'static {
        let proxy = self.proxy.clone();
        move |ev| {
            let _ = proxy.send_event(UserEvent::Onboard(ev));
        }
    }

    // ------------------------------------------------------------ the page

    pub(crate) fn welcome_open(&mut self) {
        self.onb_close_sheet();
        self.settings_panel.visible = false;
        self.canvas.visible = false;
        if self.find.visible {
            self.close_find();
        }
        self.focus_editor();
        let o = &mut self.onb;
        o.welcome = true;
        o.scroll = 0.0;
        o.focus = None;
        o.page_since = Some(Instant::now());
        o.over = None;
        if o.import.before.is_none() {
            o.import.before = std::fs::read_to_string(memory_path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.get("imported_from")?.as_str().map(str::to_string));
        }
        self.onb_read_recent();
        self.onb_look_for_editors();
        self.setup_look(false);
        self.request_redraw();
    }

    /// Started without a folder and with nothing to show: the page.
    pub(crate) fn welcome_at_start(&mut self) {
        if !self.no_folder() {
            return;
        }
        // The empty buffer behind it is no file: ⌘S asks where to save.
        for f in self.files.iter_mut().filter(|f| f.path.parent() == Some(no_folder_dir()) && !f.path.exists()) {
            f.untitled = true;
        }
        if self.files.iter().all(|f| f.untitled && f.editor.buffer.len_chars() == 0) {
            self.welcome_open();
        }
    }

    pub(crate) fn welcome_close(&mut self) {
        if std::mem::take(&mut self.onb.welcome) {
            self.onb.focus = None;
            self.request_redraw();
        }
    }

    fn onb_read_recent(&mut self) {
        let root = self.workspace_root.clone();
        self.onb.recent = crate::workspace_store::load().recent.into_iter().filter(|r| r.path != root).map(|r| (r.path.is_dir(), r.path)).map(|(there, p)| (p, there)).collect();
    }

    /// Before each frame: what the drawing needs that lives elsewhere, and
    /// whether the page should still be there.
    pub(crate) fn onb_before_render(&mut self) {
        let front = self.files.get(self.active_idx).map(|f| f.editor.buffer.id.0);
        if self.onb.welcome {
            match self.onb.over {
                None => self.onb.over = front,
                // Another file came to the front: it is what's wanted now.
                Some(_) if self.onb.over != front => self.welcome_close(),
                _ => {}
            }
        }
        if !self.onb.welcome && self.onb.sheet.is_none() {
            return;
        }
        let glide = self.smooth_scroll_enabled();
        let settled = |since: Option<Instant>| match since {
            Some(s) if glide => {
                let u = 1.0 - (s.elapsed().as_secs_f32() / SETTLE.as_secs_f32()).clamp(0.0, 1.0);
                1.0 - u * u * u
            }
            _ => 1.0,
        };
        let key = |c: Command| c.shortcut();
        self.onb.keys = PageKeys { open_folder: key(Command::OpenFolder), clone: key(Command::CloneRepository), new_file: key(Command::NewFile), open_file: key(Command::OpenFile) };
        if self.onb.sheet == Some(Sheet::Import) {
            self.onb.changes = self.onb.import.plan().map(|(_, p)| settings_changes(p, &self.user_settings, &self.onb.own)).unwrap_or_default();
            self.onb.here = self.ext_registry.installed.iter().map(|e| e.manifest.id.to_ascii_lowercase()).collect();
        }
        self.onb.page_t = settled(self.onb.page_since);
        self.onb.sheet_t = settled(self.onb.sheet_since);
        self.onb.theme = self.user_settings.theme.clone();
        self.onb.reopen = self.user_settings.reopen_last_folder;
        self.onb.folder = (!self.no_folder()).then(|| self.workspace_root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    }

    /// After each frame: stay inside what there is to scroll, and draw again
    /// while something still settles.
    pub(crate) fn onb_after_render(&mut self) {
        if !self.onb.welcome && self.onb.sheet.is_none() {
            return;
        }
        let Some(out) = self.renderer.as_ref().map(|r| (r.onb_out.page_max, r.onb_out.sheet_max)) else { return };
        let o = &mut self.onb;
        let before = (o.scroll, o.sheet_scroll);
        o.scroll = o.scroll.clamp(0.0, out.0.max(0.0));
        o.sheet_scroll = o.sheet_scroll.clamp(0.0, out.1.max(0.0));
        if o.page_t >= 1.0 {
            o.page_since = None;
        }
        if o.sheet_t >= 1.0 {
            o.sheet_since = None;
        }
        if before != (o.scroll, o.sheet_scroll) || o.page_since.is_some() || o.sheet_since.is_some() {
            self.request_redraw();
        }
    }

    /// The window got the keyboard back: something may have been installed
    /// in the meantime.
    pub(crate) fn onb_window_focused(&mut self) {
        let shown = self.onb.welcome || self.onb.sheet == Some(Sheet::Setup);
        if shown && self.onb.setup.job.is_none() && !self.onb.setup.looking(true) && !self.onb.setup.missing().is_empty() {
            self.setup_look_again(true);
        }
    }

    /// A command is about to run (menu, palette, shortcut): a sheet makes
    /// way, and so does the page when the command is about the editor.
    pub(crate) fn onb_before_command(&mut self, cmd: Command) {
        self.onb_close_sheet();
        if self.onb.welcome && (for_the_editor(cmd) || matches!(cmd, Command::ToggleCodeCanvas)) {
            self.welcome_close();
        }
    }

    // ----------------------------------------------------------- the sheets

    pub(crate) fn onb_open_sheet(&mut self, sheet: Sheet) {
        self.menu_bar.close();
        self.palette = None;
        self.ctx_menu = None;
        self.settings_panel.visible = false;
        self.keymap.editor = None;
        self.ext.detail = None;
        self.dismiss_overlays();
        let again = self.onb.sheet == Some(sheet);
        self.onb.sheet = Some(sheet);
        if !again {
            self.onb.sheet_since = Some(Instant::now());
            self.onb.sheet_scroll = 0.0;
            self.onb.focus = None;
        }
        match sheet {
            Sheet::Clone => self.clone_prepare(),
            Sheet::Import => {
                let own = std::fs::read_to_string(Settings::path()).ok().and_then(|t| crate::settings_layers::parse_object(&t).ok());
                self.onb.own = own.map(Value::Object).unwrap_or_default();
                if self.onb.import.phase == Phase::Done {
                    self.onb.import.phase = Phase::Choose;
                    self.onb.import.report.clear();
                    self.onb.import.installed.clear();
                    // Read again: what is there may have changed since.
                    self.onb.import.found = None;
                }
                self.onb_look_for_editors();
                self.import_look_up();
            }
            Sheet::Setup => self.setup_look(true),
            Sheet::About => self.onb.info = self.system_info(),
        }
        self.request_redraw();
    }

    /// Put the sheet away. What it started (a clone, an installation) goes
    /// on, and says so when it is done.
    pub(crate) fn onb_close_sheet(&mut self) {
        if self.onb.sheet.take().is_some() {
            self.onb.focus = None;
            self.request_redraw();
        }
    }

    // ------------------------------------------------------ keys and clicks

    /// Keys while a sheet is up: it owns the keyboard.
    pub(crate) fn onb_sheet_key(&mut self, ev: &KeyInput) -> bool {
        if ev.state != ElementState::Pressed {
            return true;
        }
        let Some(sheet) = self.onb.sheet else { return false };
        let mods = self.modifiers;
        if let Some(cmd) = crate::commands::lookup(ev, mods).filter(|c| matches!(c, Command::Quit | Command::CloseTab)) {
            match cmd {
                Command::CloseTab => self.onb_close_sheet(),
                _ => self.run_command(cmd),
            }
            return true;
        }
        // A text field first.
        if let Some(hit) = self.onb.focus.filter(|h| h.is_field()) {
            let c = &mut self.onb.clone;
            let r = if hit == OnbHit::CloneUrl { c.url_field.key(&mut c.url, ev, mods, false) } else { c.dir_field.key(&mut c.dir, ev, mods, false) };
            match r {
                FieldEvent::Edited => {
                    c.check();
                    self.request_redraw();
                    return true;
                }
                FieldEvent::Moved => {
                    self.request_redraw();
                    return true;
                }
                FieldEvent::Submit => {
                    self.onb_press(self.onb_primary(sheet));
                    return true;
                }
                FieldEvent::Cancel | FieldEvent::Ignored => {}
            }
        }
        self.onb_walk(ev, sheet);
        true
    }

    /// Keys on the page (`None`: it isn't up).
    pub(crate) fn onb_page_key(&mut self, ev: &KeyInput) -> Option<bool> {
        if !self.onb.welcome {
            return None;
        }
        match crate::commands::lookup(ev, self.modifiers) {
            Some(Command::CloseTab) => self.welcome_close(),
            Some(cmd) if for_the_editor(cmd) => {}
            Some(cmd) => {
                self.run_command(cmd);
            }
            None if self.modifiers.super_key() || self.modifiers.control_key() => {}
            None => {
                if ev.logical_key == Key::Named(NamedKey::Escape) {
                    self.welcome_close();
                } else {
                    self.onb_walk(ev, Sheet::About);
                }
            }
        }
        Some(true)
    }

    /// Tab, the arrows, Page Up / Down, Enter and Esc on a page or sheet.
    fn onb_walk(&mut self, ev: &KeyInput, sheet: Sheet) {
        let on_sheet = self.onb.sheet.is_some();
        let page = self.renderer.as_ref().map_or(300.0, |r| (r.onb_out.body.1 - r.onb_out.body.0 - 40.0).max(60.0));
        // The far end as last drawn (a "very large" scroll would round the
        // page's height away).
        let end = self.renderer.as_ref().map_or(0.0, |r| if on_sheet { r.onb_out.sheet_max } else { r.onb_out.page_max });
        let scroll = if on_sheet { &mut self.onb.sheet_scroll } else { &mut self.onb.scroll };
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => self.onb_close_sheet(),
            Key::Named(NamedKey::Tab) => self.onb_step(if self.modifiers.shift_key() { -1 } else { 1 }),
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowRight) => self.onb_step(1),
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowLeft) => self.onb_step(-1),
            Key::Named(NamedKey::PageDown) => *scroll += page,
            Key::Named(NamedKey::PageUp) => *scroll = (*scroll - page).max(0.0),
            Key::Named(NamedKey::Home) => *scroll = 0.0,
            Key::Named(NamedKey::End) => *scroll = end,
            Key::Named(NamedKey::Enter | NamedKey::Space) => match self.onb.focus {
                Some(hit) => self.onb_press(Some(hit)),
                None if on_sheet => self.onb_press(self.onb_primary(sheet)),
                None => {}
            },
            _ => {}
        }
        self.request_redraw();
    }

    /// Move the keyboard's focus along what is on screen.
    fn onb_step(&mut self, dir: i32) {
        let Some(r) = self.renderer.as_ref() else { return };
        let out = &r.onb_out;
        let n = out.order.len() as i32;
        if n == 0 {
            return;
        }
        let at = self.onb.focus.and_then(|f| out.order.iter().position(|(h, ..)| *h == f));
        let next = match at {
            Some(i) => (i as i32 + dir).rem_euclid(n),
            None if dir > 0 => 0,
            None => n - 1,
        };
        let (hit, [_, y, _, h], scrolls) = out.order[next as usize];
        let (top, bottom) = out.body;
        self.onb.focus = Some(hit);
        match hit {
            OnbHit::CloneUrl => self.onb.clone.url_field.select_all(&self.onb.clone.url),
            OnbHit::CloneDir => self.onb.clone.dir_field.select_all(&self.onb.clone.dir),
            _ => {}
        }
        if scrolls {
            let s = if self.onb.sheet.is_some() { &mut self.onb.sheet_scroll } else { &mut self.onb.scroll };
            if y < top {
                *s = (*s - (top - y) - 12.0).max(0.0);
            } else if y + h > bottom {
                *s += y + h - bottom + 12.0;
            }
        }
    }

    /// What Enter does on a sheet when nothing has the focus.
    fn onb_primary(&self, sheet: Sheet) -> Option<OnbHit> {
        match sheet {
            Sheet::Clone if self.onb.clone.done.is_some() => Some(OnbHit::CloneOpen),
            Sheet::Clone => Some(OnbHit::CloneGo),
            Sheet::Import if self.onb.import.phase == Phase::Choose => Some(OnbHit::ImpGo),
            _ => Some(OnbHit::CloseSheet),
        }
    }

    fn onb_press(&mut self, hit: Option<OnbHit>) {
        if let Some(h) = hit {
            self.onb_click(h);
        }
    }

    pub(crate) fn onb_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y * 40.0,
            MouseScrollDelta::PixelDelta(p) => -p.y as f32,
        };
        if self.onb.sheet.is_some() {
            self.onb.sheet_scroll = (self.onb.sheet_scroll + dy).max(0.0);
        } else if self.onb_page_under_mouse() {
            self.onb.scroll = (self.onb.scroll + dy).max(0.0);
        } else {
            return false;
        }
        self.request_redraw();
        true
    }

    /// The pointer is on the page (nothing of the editor is there).
    pub(crate) fn onb_page_under_mouse(&self) -> bool {
        self.onb.welcome && self.mouse_pos.zip(self.renderer.as_ref()).is_some_and(|((x, y), r)| r.canvas_rect().contains(x, y))
    }

    pub(crate) fn onb_click(&mut self, hit: OnbHit) {
        // A click moves the focus only into fields: rings are for the
        // keyboard.
        if hit.is_field() {
            self.onb.focus = Some(hit);
        }
        match hit {
            OnbHit::Page => self.focus_editor(),
            OnbHit::Consume => {}
            OnbHit::ClosePage => self.welcome_close(),
            OnbHit::OpenFolder => self.run_command(Command::OpenFolder),
            OnbHit::Clone => self.onb_open_sheet(Sheet::Clone),
            OnbHit::NewFile => self.run_command(Command::NewFile),
            OnbHit::OpenFile => self.run_command(Command::OpenFile),
            OnbHit::Recent(i) => {
                if let Some((p, _)) = self.onb.recent.get(i).cloned() {
                    self.open_recent_folder(p, self.modifiers.super_key());
                }
            }
            OnbHit::MoreRecent => self.run_command(Command::OpenRecent),
            OnbHit::Import => self.onb_open_sheet(Sheet::Import),
            OnbHit::Setup => self.onb_open_sheet(Sheet::Setup),
            OnbHit::Guide => self.run_command(Command::GettingStarted),
            OnbHit::Shortcuts => self.run_command(Command::OpenKeyboardShortcuts),
            OnbHit::Notes => {
                self.onb_close_sheet();
                self.run_command(Command::ReleaseNotes);
            }
            OnbHit::Theme(i) => {
                if let Some((id, _)) = settings::THEMES.get(i) {
                    self.user_settings.theme = id.to_string();
                    self.persist_settings();
                }
            }
            OnbHit::MoreThemes => self.run_command(Command::SelectColorTheme),
            OnbHit::Reopen => {
                self.user_settings.reopen_last_folder = !self.user_settings.reopen_last_folder;
                self.persist_settings();
            }
            OnbHit::Backdrop | OnbHit::CloseSheet => self.onb_close_sheet(),
            OnbHit::CloneUrl | OnbHit::CloneDir => {}
            OnbHit::CloneBrowse => self.clone_browse(),
            OnbHit::CloneGo => self.clone_go(),
            OnbHit::CloneStop => self.clone_stop(),
            OnbHit::CloneTerminal => self.clone_in_terminal(),
            OnbHit::CloneOpen | OnbHit::CloneOpenNew => {
                if let Some(d) = self.onb.clone.done.take() {
                    self.onb_close_sheet();
                    self.open_recent_folder(d, hit == OnbHit::CloneOpenNew);
                }
            }
            OnbHit::ImpSource(i) => self.import_choose_source(i),
            OnbHit::ImpPart(p) => {
                if self.onb.import.phase == Phase::Choose && self.import_part_ok(p) && !self.onb.import.parts.remove(&p) {
                    self.onb.import.parts.insert(p);
                }
            }
            OnbHit::ImpExt(i) => {
                if self.onb.import.phase == Phase::Choose && self.import_ext_ok(i) && !self.onb.import.exts.remove(&i) {
                    self.onb.import.exts.insert(i);
                }
            }
            OnbHit::ImpDetails => self.onb.import.details = !self.onb.import.details,
            OnbHit::ImpAll => self.import_select_all(),
            OnbHit::ImpGo => self.import_go(),
            OnbHit::Fix(id) => self.setup_fix(id),
            OnbHit::StopFix => {
                if let Some(j) = self.onb.setup.handle.take() {
                    std::thread::spawn(move || j.cancel());
                }
            }
            OnbHit::Recheck => self.setup_look_again(false),
            OnbHit::CopyInfo => self.copy_system_info(),
            OnbHit::Report => self.run_command(Command::ReportIssue),
        }
        self.request_redraw();
    }

    /// The button on a toast ("Open" on a finished clone).
    pub(crate) fn onb_toast_button(&mut self, id: u64) -> bool {
        if id != CLONE_TOAST {
            return false;
        }
        if let Some(d) = self.onb.clone.done.take() {
            self.open_recent_folder(d, false);
        }
        true
    }

    // --------------------------------------------------------------- clone

    fn clone_prepare(&mut self) {
        let recent: Vec<PathBuf> = std::iter::once(self.workspace_root.clone()).filter(|_| !self.no_folder()).chain(crate::workspace_store::load().recent.into_iter().map(|r| r.path)).collect();
        // An address on the clipboard is most likely what this is about.
        let pasted = crate::clip::Clipboard::new().and_then(|mut c| c.get_text()).ok().filter(|t| t.len() < 400 && (t.contains("://") || t.trim().starts_with("git"))).filter(|t| clone::parse(t).is_ok());
        let c = &mut self.onb.clone;
        if c.running || c.done.is_some() {
            return;
        }
        if c.dir.is_empty() {
            c.dir = tilde(&clone::default_parent(&recent, &dirs::home_dir().unwrap_or_default()));
        }
        if let Some(t) = pasted {
            c.url = t.trim().to_string();
        }
        c.url_field.select_all(&c.url);
        c.check();
        self.onb.focus = Some(OnbHit::CloneUrl);
    }

    fn clone_browse(&mut self) {
        if crate::dialog_suppressed("file dialog: Clone into") {
            return;
        }
        let start = clone::expand(self.onb.clone.dir.trim());
        if let Some(d) = rfd::FileDialog::new().set_title("Clone into").set_directory(start).pick_folder() {
            self.onb.clone.dir = tilde(&d);
            self.onb.clone.dir_field = FieldState::default();
            self.onb.clone.check();
        }
    }

    fn clone_go(&mut self) {
        let send = self.onb_send();
        let c = &mut self.onb.clone;
        // The folder may have changed since the last key.
        c.check();
        if c.repo.is_none() {
            c.error = Some(("Paste the address of a repository.".into(), false));
        }
        let (true, Some(Ok(repo)), Some(dest)) = (c.ready(), c.repo.clone(), c.dest()) else { return };
        c.run += 1;
        c.running = true;
        c.progress = Some(Progress { text: "Connecting…".into(), part: None });
        let job = Job::default();
        c.job = Some(job.clone());
        let run = c.run;
        let _ = std::thread::Builder::new().name("ide2-clone".into()).spawn(move || {
            // git reports many times a second; a few are enough to watch.
            let last = Mutex::new((None::<Progress>, Instant::now() - Duration::from_secs(1)));
            let line = {
                let send = send.clone();
                move |l: String| {
                    let Some(p) = clone::progress(&l) else { return };
                    let Ok(mut seen) = last.lock() else { return };
                    if seen.0.as_ref() != Some(&p) && seen.1.elapsed() > Duration::from_millis(90) {
                        *seen = (Some(p.clone()), Instant::now());
                        send(OnbEvent::CloneLine { run, progress: p });
                    }
                }
            };
            let send_line = Mutex::new(line);
            let result = clone::clone(&job, &repo, &dest, &|l| {
                if let Ok(f) = send_line.lock() {
                    f(l);
                }
            });
            send(OnbEvent::CloneDone { run, dest, result });
        });
    }

    fn clone_stop(&mut self) {
        if let Some(j) = self.onb.clone.job.take() {
            // Its last answer says it was cancelled.
            std::thread::spawn(move || j.cancel());
        }
    }

    fn clone_in_terminal(&mut self) {
        let c = &self.onb.clone;
        let (Some(Ok(repo)), Some(dest)) = (&c.repo, c.dest()) else { return };
        let line = format!("git clone {} {}", crate::tools::shell_quote(&repo.url), crate::tools::shell_quote(&dest.to_string_lossy()));
        if let Some(p) = dest.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        self.onb_close_sheet();
        self.run_in_terminal("Clone", &line);
        self.toast(ToastKind::Info, format!("Once it has finished, open {} with File › Open Folder", tilde(&dest)));
    }

    fn clone_done(&mut self, dest: PathBuf, result: Result<(), String>) {
        let (shown, alone) = (self.onb.sheet == Some(Sheet::Clone), self.no_folder());
        let c = &mut self.onb.clone;
        c.running = false;
        c.job = None;
        c.progress = None;
        match result {
            Ok(()) => {
                c.submodules = dest.join(".gitmodules").is_file();
                let sub = c.submodules;
                let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if shown && alone {
                    // Nothing open here that opening it could disturb.
                    self.onb_close_sheet();
                    self.open_recent_folder(dest, false);
                    self.toast(ToastKind::Success, format!("Cloned {name}"));
                    if sub {
                        self.toast(ToastKind::Info, "This repository has submodules. Get them with: git submodule update --init");
                    }
                    let dir = std::mem::take(&mut self.onb.clone.dir);
                    self.onb.clone = Cloning { dir, ..Default::default() };
                    return;
                }
                c.done = Some(dest);
                c.url.clear();
                if !shown {
                    self.toast(ToastKind::Success, format!("Cloned {name}"));
                    if let Some(t) = self.toasts.last_mut() {
                        t.button = Some(("Open", CLONE_TOAST));
                        t.until = Instant::now() + Duration::from_secs(12);
                    }
                }
            }
            Err(e) if e == "Cancelled" => {}
            Err(e) => {
                let (text, terminal) = clone::explain(&e);
                if !shown {
                    self.toast(ToastKind::Error, format!("The clone failed. {text}"));
                }
                self.onb.clone.error = Some((text, terminal));
            }
        }
    }

    // -------------------------------------------------------------- import

    /// Look for other editors and read their settings (once, on a thread).
    fn onb_look_for_editors(&mut self) {
        let im = &mut self.onb.import;
        if im.found.is_some() || im.looking {
            return;
        }
        im.looking = true;
        let send = self.onb_send();
        let _ = std::thread::Builder::new().name("ide2-find-editors".into()).spawn(move || {
            let found = vscode_import::sources().into_iter().map(|s| {
                let p = vscode_import::scan(&s, &crate::text::code_font_installed);
                (s, p)
            });
            send(OnbEvent::Sources(found.filter(|(_, p)| !p.is_empty() || !p.problems.is_empty()).collect()));
        });
    }

    fn import_choose_source(&mut self, i: usize) {
        if self.onb.import.phase != Phase::Choose || self.onb.import.found.as_ref().is_none_or(|f| i >= f.len()) {
            return;
        }
        self.onb.import.source = i;
        self.onb.sheet_scroll = 0.0;
        self.import_tick_defaults();
        self.import_look_up();
    }

    /// Tick what is known to be useful here.
    fn import_tick_defaults(&mut self) {
        let im = &self.onb.import;
        let parts: HashSet<Part> = PARTS.into_iter().filter(|p| im.has(*p)).collect();
        let exts: HashSet<usize> = im.plan().map(|(_, p)| p.extensions.iter().enumerate().filter(|(_, e)| e.verdict.as_ref().is_some_and(ext_compat::import_by_default) && self.ext_registry.get(&e.id.to_ascii_lowercase()).is_none()).map(|(i, _)| i).collect()).unwrap_or_default();
        self.onb.import.parts = parts;
        self.onb.import.exts = exts;
    }

    /// Ask Open VSX which of the profile's extensions it has (only while the
    /// sheet that says so is up).
    fn import_look_up(&mut self) {
        if self.onb.sheet != Some(Sheet::Import) || self.onb.import.phase != Phase::Choose {
            return;
        }
        let Some((_, plan)) = self.onb.import.plan() else { return };
        let mut ids: Vec<String> = plan.extensions.iter().map(|e| e.id.to_ascii_lowercase()).collect();
        if let Some((_, ThemePlan::Extension { ext, .. })) = &plan.theme {
            ids.push(ext.to_ascii_lowercase());
        }
        ids.extend(plan.icon_theme.iter().map(|(_, ext, _)| ext.to_ascii_lowercase()));
        let mut queue = VecDeque::new();
        for id in ids {
            let known = matches!(self.onb.import.avail.get(&id), Some(Avail::Asking | Avail::There(_) | Avail::Missing));
            if !known && self.ext_registry.get(&id).is_none() {
                self.onb.import.avail.insert(id.clone(), Avail::Asking);
                queue.push_back(id);
            }
        }
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..INSTALLERS {
            let (queue, send) = (queue.clone(), self.onb_send());
            let _ = std::thread::Builder::new().name("ide2-ext-lookup".into()).spawn(move || {
                while let Some(id) = queue.lock().ok().and_then(|mut q| q.pop_front()) {
                    let avail = look_up(&id);
                    send(OnbEvent::Looked { id, avail });
                }
            });
        }
    }

    fn import_ext_ok(&self, i: usize) -> bool {
        let im = &self.onb.import;
        im.plan().and_then(|(_, p)| p.extensions.get(i)).is_some_and(|e| !im.missing(&e.id) && self.ext_registry.get(&e.id.to_ascii_lowercase()).is_none())
    }

    /// Whether a part can be imported: a theme needs its extension.
    pub(crate) fn import_part_ok(&self, part: Part) -> bool {
        let im = &self.onb.import;
        let ext = im.plan().and_then(|(_, p)| match (part, &p.theme, &p.icon_theme) {
            (Part::Theme, Some((_, ThemePlan::Extension { ext, .. })), _) => Some(ext.clone()),
            (Part::Icons, _, Some((_, ext, _))) => Some(ext.clone()),
            _ => None,
        });
        im.has(part) && ext.is_none_or(|e| !im.missing(&e) || self.ext_registry.get(&e.to_ascii_lowercase()).is_some())
    }

    fn import_select_all(&mut self) {
        let n = self.onb.import.plan().map_or(0, |(_, p)| p.extensions.len());
        let all: HashSet<usize> = (0..n).filter(|i| self.import_ext_ok(*i)).collect();
        let im = &mut self.onb.import;
        if im.phase == Phase::Choose {
            im.exts = if im.exts == all { HashSet::new() } else { all };
        }
    }

    /// Do it. Everything local is done here at once; the extensions arrive
    /// one after another (`ExtInstalled`).
    fn import_go(&mut self) {
        let im = &self.onb.import;
        if im.phase != Phase::Choose || im.nothing_chosen() {
            return;
        }
        let Some((src, plan)) = im.plan().cloned() else { return };
        let on = |p: Part| im.parts.contains(&p) && self.import_part_ok(p);
        let (settings_on, theme_on, icons_on, keys_on, snippets_on) = (on(Part::Settings), on(Part::Theme), on(Part::Icons), on(Part::Keys), on(Part::Snippets));
        let mut want: Vec<String> = im.exts.iter().filter_map(|i| plan.extensions.get(*i)).map(|e| e.id.to_ascii_lowercase()).collect();
        let mut report: Vec<(bool, String)> = Vec::new();
        let mut theme_after = None;
        let mut icons_after = None;
        if let (true, Some((_, ThemePlan::Extension { ext, label }))) = (theme_on, &plan.theme) {
            want.push(ext.to_ascii_lowercase());
            theme_after = Some((ext.to_ascii_lowercase(), label.clone()));
        }
        if let (true, Some((_, ext, id))) = (icons_on, &plan.icon_theme) {
            want.push(ext.to_ascii_lowercase());
            icons_after = Some((ext.to_ascii_lowercase(), id.clone()));
        }
        want.sort();
        want.dedup();
        let here: HashSet<String> = self.ext_registry.installed.iter().map(|e| e.manifest.id.to_ascii_lowercase()).collect();

        if settings_on {
            // An extension's own settings only when it is, or will be, here.
            let ext_settings: Vec<(String, Value)> = plan.ext_settings.iter().filter(|(id, ..)| want.contains(&id.to_ascii_lowercase()) || here.contains(&id.to_ascii_lowercase())).map(|(_, k, v)| (k.clone(), v.clone())).collect();
            report.push(self.import_settings(&plan, &ext_settings));
        }
        if let (true, Some((name, ThemePlan::BuiltIn { id, exact }))) = (theme_on, &plan.theme) {
            self.user_settings.theme = id.to_string();
            self.persist_settings();
            let ours = settings::THEMES.iter().find(|(t, _)| t == id).map_or(*id, |(_, l)| l);
            report.push((true, if *exact { format!("Theme: {ours}") } else { format!("Theme: {ours}, the closest to {name}") }));
        }
        if keys_on {
            report.push(match self.keymap_import_from(&src.user_dir.join("keybindings.json")) {
                Ok(k) => {
                    let mut t = format!("{} added", plural(k.applied, "keyboard shortcut"));
                    if k.already > 0 {
                        t.push_str(&format!(", {} already there", k.already));
                    }
                    if !k.unknown.is_empty() {
                        t.push_str(&format!(". {} for commands ide_2 doesn't have: {}", k.unknown.len(), crate::vscode_import::some_of(&k.unknown, 4)));
                    }
                    (true, t)
                }
                Err(e) => (false, format!("Keyboard shortcuts: {e}")),
            });
        }
        if snippets_on {
            report.push(self.import_snippets(&plan));
        }
        want.retain(|id| !here.contains(id));

        let im = &mut self.onb.import;
        im.phase = Phase::Running;
        im.report = report;
        im.installed.clear();
        im.installing = want.iter().cloned().collect();
        im.theme_after = theme_after;
        im.icons_after = icons_after;
        im.before = Some(src.name.clone());
        let _ = std::fs::write(memory_path(), serde_json::json!({ "imported_from": src.name }).to_string());
        self.onb.sheet_scroll = 0.0;
        self.onb.focus = None;
        if want.is_empty() {
            self.import_finish();
            return;
        }
        let root = self.ext_registry.root().to_path_buf();
        let _ = std::fs::create_dir_all(&root);
        let queue: VecDeque<(String, Option<Box<Listing>>)> = want
            .into_iter()
            .map(|id| {
                let l = match self.onb.import.avail.get(&id) {
                    Some(Avail::There(l)) => Some(l.clone()),
                    _ => None,
                };
                (id, l)
            })
            .collect();
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..INSTALLERS {
            let (queue, send, root) = (queue.clone(), self.onb_send(), root.clone());
            let _ = std::thread::Builder::new().name("ide2-ext-import".into()).spawn(move || {
                while let Some((id, listing)) = queue.lock().ok().and_then(|mut q| q.pop_front()) {
                    let listing = match listing.map_or_else(|| look_up(&id), Avail::There) {
                        Avail::There(l) => Ok(l),
                        Avail::Missing => Err("It isn't on Open VSX.".to_string()),
                        _ => Err("Open VSX can't be reached.".to_string()),
                    };
                    let result = listing.and_then(|l| market::download_and_install(&l, &root));
                    send(OnbEvent::ExtInstalled { id, result });
                }
            });
        }
    }

    /// The settings of an import, into `settings.json`. The file as it was
    /// is kept beside it.
    fn import_settings(&mut self, plan: &Plan, ext: &[(String, Value)]) -> (bool, String) {
        let path = Settings::path();
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        let new = match vscode_import::settings_text(&old, &plan.settings, ext) {
            Ok(t) => t,
            Err(e) => return (false, format!("Settings: your settings.json has an error at {e}, so it was left alone.")),
        };
        if new == old {
            return (true, "Settings: they were the same already".into());
        }
        let backup = backup_path(&path);
        if !old.trim().is_empty() {
            if let Err(e) = std::fs::write(&backup, &old) {
                return (false, format!("Settings: nothing was changed, because the old file could not be kept ({e})."));
            }
        }
        // Whole or not at all.
        let temp = path.with_extension("json.importing");
        if let Err(e) = std::fs::write(&temp, &new).and_then(|_| std::fs::rename(&temp, &path)) {
            let _ = std::fs::remove_file(&temp);
            return (false, format!("Settings: could not write settings.json ({e})."));
        }
        self.settings_user_file_changed();
        let kept = if old.trim().is_empty() { String::new() } else { format!(". Your old ones are in {}", backup.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()) };
        (true, format!("{} imported{kept}", plural(plan.settings.len() + ext.len(), "setting")))
    }

    fn import_snippets(&mut self, plan: &Plan) -> (bool, String) {
        let dir = crate::ext::user_snippets_dir();
        let _ = std::fs::create_dir_all(&dir);
        let (mut added, mut failed) = (0, Vec::new());
        for f in &plan.snippets {
            let dest = dir.join(&f.name);
            let r = std::fs::read_to_string(&f.path).map_err(|e| e.to_string()).and_then(|incoming| {
                let have = std::fs::read_to_string(&dest).ok();
                let (text, n) = vscode_import::merge_snippets(have.as_deref(), &incoming).map_err(|e| format!("error at {e}"))?;
                std::fs::write(&dest, text).map_err(|e| e.to_string())?;
                Ok(n)
            });
            match r {
                Ok(n) => added += n,
                Err(e) => failed.push(format!("{} ({e})", f.name)),
            }
        }
        self.ext_registry.forget_snippets();
        if failed.is_empty() { (true, format!("{} added", plural(added, "snippet"))) } else { (false, format!("Snippets: {added} added, but these files could not be read: {}", failed.join(", "))) }
    }

    /// Every extension has arrived (or failed): put the themes on.
    fn import_finish(&mut self) {
        let installed: Vec<String> = self.onb.import.installed.iter().filter(|(_, r)| r.is_ok()).map(|(id, _)| id.clone()).collect();
        if !installed.is_empty() {
            self.ext_contributions_changed();
        }
        if let Some((ext, label)) = self.onb.import.theme_after.take() {
            let themes = self.ext_registry.themes();
            let of = |t: &&crate::ext::ThemeRef| t.ext_id.eq_ignore_ascii_case(&ext);
            let found = themes.iter().filter(of).find(|t| t.label.eq_ignore_ascii_case(&label)).or_else(|| themes.iter().find(of)).map(|t| t.label.clone());
            let line = match found {
                Some(l) => {
                    self.user_settings.theme = l.clone();
                    self.persist_settings();
                    (true, format!("Theme: {l}"))
                }
                None => (false, format!("Theme: {label} could not be installed, so your theme stays as it was.")),
            };
            self.onb.import.report.push(line);
        }
        if let Some((ext, id)) = self.onb.import.icons_after.take() {
            let keys = self.ext_registry.icon_themes();
            let of = |k: &&(String, String, String)| k.0.to_ascii_lowercase().starts_with(&format!("{ext}/"));
            let found = keys.iter().filter(of).find(|k| k.0.to_ascii_lowercase().ends_with(&format!("/{}", id.to_ascii_lowercase()))).or_else(|| keys.iter().find(of)).cloned();
            let line = match found {
                Some((key, label, _)) => {
                    self.set_icon_theme(&key);
                    (true, format!("File icons: {label}"))
                }
                None => (false, "File icons: the icon theme could not be installed.".into()),
            };
            self.onb.import.report.push(line);
        }
        let im = &mut self.onb.import;
        im.phase = Phase::Done;
        let failed = im.installed.values().filter(|r| r.is_err()).count() + im.report.iter().filter(|(ok, _)| !ok).count();
        if self.onb.sheet != Some(Sheet::Import) {
            let from = self.onb.import.before.clone().unwrap_or_default();
            if failed == 0 {
                self.toast(ToastKind::Success, format!("Imported from {from}"));
            } else {
                self.toast(ToastKind::Info, format!("Imported from {from}, except for {}. File › Import from VS Code tries again.", plural(failed, "item")));
            }
        }
        self.ext_refresh_list();
    }

    // --------------------------------------------------------- setup check

    /// Look at everything (or, for the page's card, at what matters here).
    fn setup_look(&mut self, all: bool) {
        let files = self.workspace_files.clone();
        let mine = setup_check::languages_of(files.iter().map(|p| p.as_path()));
        let want: Vec<(CheckId, Group)> = setup_check::ESSENTIALS
            .iter()
            .filter(|c| **c != CheckId::ShellCommand)
            .map(|c| (*c, Group::Essential))
            .chain(mine.iter().map(|c| (*c, Group::Project)))
            .chain(all.then_some((CheckId::ShellCommand, Group::Other)))
            .chain(setup_check::LANGUAGES.iter().filter(|c| all && !mine.contains(c)).map(|c| (*c, Group::Other)))
            .collect();
        let old = std::mem::take(&mut self.onb.setup.rows);
        let known = |id: CheckId| old.iter().find(|r| r.id == id).cloned();
        self.onb.setup.rows = want.iter().map(|(id, group)| known(*id).map(|r| Check { group: *group, ..r }).unwrap_or(Check { id: *id, group: *group, state: State::Checking, failed: None })).collect();
        // Seen before: shown at once and only looked at again on request.
        let new: Vec<CheckId> = want.iter().map(|w| w.0).filter(|id| known(*id).is_none()).collect();
        self.setup_probe(new);
    }

    /// `only_missing`: what was fine a moment ago still is.
    fn setup_look_again(&mut self, only_missing: bool) {
        let mut ids = Vec::new();
        for r in &mut self.onb.setup.rows {
            if only_missing && r.state.ok() {
                continue;
            }
            ids.push(r.id);
            if !only_missing {
                r.state = State::Checking;
                r.failed = None;
            }
        }
        self.setup_probe(ids);
    }

    fn setup_probe(&mut self, ids: Vec<CheckId>) {
        if ids.is_empty() {
            return;
        }
        self.onb.setup.run += 1;
        let run = self.onb.setup.run;
        let root = self.start_dir();
        let n = ids.len().min(4);
        let queue = Arc::new(Mutex::new(VecDeque::from(ids)));
        for _ in 0..n {
            let (queue, send, root) = (queue.clone(), self.onb_send(), root.clone());
            let _ = std::thread::Builder::new().name("ide2-setup-check".into()).spawn(move || {
                while let Some(id) = queue.lock().ok().and_then(|mut q| q.pop_front()) {
                    send(OnbEvent::Checked { run, id, state: setup_check::probe(id, &root) });
                }
            });
        }
        self.request_redraw();
    }

    fn setup_fix(&mut self, id: CheckId) {
        if self.onb.setup.job.is_some() {
            return;
        }
        let Some(Check { state: State::Missing(_, Some(fix)), .. }) = self.onb.setup.rows.iter().find(|r| r.id == id).cloned() else { return };
        // A test run installs nothing unless it says it means to.
        let pretend = |what: String| std::env::var_os("IDE2_SETUP_ALLOW_INSTALL").is_none() && crate::external_suppressed(what);
        match fix {
            Fix::Page { url, .. } => crate::open_in_browser(url),
            Fix::ShellCommand => {
                self.cli_install_command();
                self.setup_probe(vec![id]);
            }
            Fix::AppleTools => {
                if !crate::external_suppressed("run: xcode-select --install".into()) {
                    let _ = std::process::Command::new("/usr/bin/xcode-select").arg("--install").spawn();
                    self.toast(ToastKind::Info, "Follow Apple's installer, then come back here");
                }
            }
            Fix::Terminal { label, line, enter } => {
                if enter && pretend(format!("terminal: {line}")) {
                    return;
                }
                self.onb_close_sheet();
                if enter {
                    self.run_in_terminal(label, &line);
                } else if let Some(term) = self.new_terminal(Some(label.to_string())) {
                    // Typed but not run: it has blanks to fill in.
                    self.pending_term_input = Some((term, line, Instant::now() + Duration::from_millis(450)));
                }
            }
            Fix::Run { argv, .. } => {
                if pretend(format!("install: {}", argv.join(" "))) {
                    return;
                }
                self.setup_run(id, move |job, line| {
                    let mut cmd = std::process::Command::new(&argv[0]);
                    cmd.args(&argv[1..]);
                    job.run(cmd, line)
                });
            }
            Fix::PrivateNode => {
                if pretend("install: private Node.js".into()) {
                    return;
                }
                self.setup_run(id, setup_check::install_node);
            }
        }
    }

    fn setup_run(&mut self, id: CheckId, work: impl FnOnce(&Job, &(dyn Fn(String) + Sync)) -> Result<(), String> + Send + 'static) {
        let job = Job::default();
        self.onb.setup.handle = Some(job.clone());
        self.onb.setup.job = Some((id, "Starting…".into()));
        if let Some(r) = self.onb.setup.rows.iter_mut().find(|r| r.id == id) {
            r.failed = None;
        }
        let proxy = Mutex::new(self.proxy.clone());
        let _ = std::thread::Builder::new().name("ide2-setup-fix".into()).spawn(move || {
            let send = |ev: OnbEvent| {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(UserEvent::Onboard(ev));
                }
            };
            let result = work(&job, &|line| send(OnbEvent::FixLine { id, line }));
            send(OnbEvent::FixDone { id, result });
        });
    }

    fn setup_fixed(&mut self, id: CheckId, result: Result<(), String>) {
        self.onb.setup.job = None;
        self.onb.setup.handle = None;
        let shown = self.onb.sheet == Some(Sheet::Setup);
        match result {
            Ok(()) => {
                // Servers given up on for want of this may start now.
                self.lsp_unavailable.clear();
                let p = self.active_file().path.clone();
                if self.active_file().is_doc() && !self.active_file().untitled {
                    self.ensure_lsp_for(&p);
                }
                if !shown {
                    self.toast(ToastKind::Success, format!("Installed {}", id.title()));
                }
            }
            Err(e) if e == "Cancelled" => {}
            Err(e) => {
                let first = e.lines().next().unwrap_or("It stopped without saying why.").to_string();
                if !shown {
                    self.toast(ToastKind::Error, format!("{} could not be installed: {first}", id.title()));
                }
                if let Some(r) = self.onb.setup.rows.iter_mut().find(|r| r.id == id) {
                    r.failed = Some(first);
                }
            }
        }
        // Git's own answer decides the name check too.
        self.setup_probe(if id == CheckId::Git { vec![id, CheckId::GitIdentity] } else { vec![id] });
    }

    // -------------------------------------------------------------- events

    pub(crate) fn on_onb_event(&mut self, ev: OnbEvent) {
        match ev {
            OnbEvent::Sources(found) => {
                self.onb.import.looking = false;
                self.onb.import.source = 0;
                self.onb.import.found = Some(found);
                self.import_tick_defaults();
                self.import_look_up();
            }
            OnbEvent::Looked { id, avail } => {
                if matches!(avail, Avail::Missing) {
                    let gone: Vec<usize> = self.onb.import.plan().map(|(_, p)| p.extensions.iter().enumerate().filter(|(_, e)| e.id.eq_ignore_ascii_case(&id)).map(|(i, _)| i).collect()).unwrap_or_default();
                    for i in gone {
                        self.onb.import.exts.remove(&i);
                    }
                }
                self.onb.import.avail.insert(id, avail);
                for p in PARTS {
                    if !self.import_part_ok(p) {
                        self.onb.import.parts.remove(&p);
                    }
                }
            }
            OnbEvent::ExtInstalled { id, result } => {
                let r = result.and_then(|dir| self.ext_registry.installed_at(&dir)).map(|_| ());
                if let Err(e) = &r {
                    tracing::warn!("import: {id}: {e}");
                }
                self.onb.import.installing.remove(&id);
                self.onb.import.installed.insert(id, r);
                if self.onb.import.installing.is_empty() && self.onb.import.phase == Phase::Running {
                    self.import_finish();
                }
            }
            OnbEvent::Checked { run, id, state } => {
                if run == self.onb.setup.run || self.onb.setup.rows.iter().any(|r| r.id == id && r.state == State::Checking) {
                    if let Some(r) = self.onb.setup.rows.iter_mut().find(|r| r.id == id) {
                        if state.ok() {
                            r.failed = None;
                        }
                        r.state = state;
                    }
                }
            }
            OnbEvent::FixLine { id, line } => {
                if let Some((at, text)) = self.onb.setup.job.as_mut().filter(|j| j.0 == id) {
                    let _ = at;
                    *text = line;
                }
            }
            OnbEvent::FixDone { id, result } => self.setup_fixed(id, result),
            OnbEvent::CloneLine { run, progress } => {
                let c = &mut self.onb.clone;
                if run == c.run && c.running {
                    c.progress = Some(progress);
                }
            }
            OnbEvent::CloneDone { run, dest, result } => {
                if run == self.onb.clone.run {
                    self.clone_done(dest, result);
                }
            }
        }
        if self.onb.sheet.is_some() || self.onb.welcome {
            self.request_redraw();
        }
    }

    // ---------------------------------------------------------------- help

    /// Facts about this copy of the app for a bug report: nothing about the
    /// person or their project.
    pub(crate) fn system_info(&self) -> Vec<(String, String)> {
        let mut out = vec![
            ("Version".to_string(), env!("CARGO_PKG_VERSION").to_string()),
            ("System".to_string(), format!("{} ({})", os_version(), std::env::consts::ARCH)),
            ("Theme".to_string(), self.user_settings.theme.clone()),
        ];
        let mut exts: Vec<String> = self.ext_registry.installed.iter().filter(|e| e.enabled).map(|e| format!("{} {}", e.manifest.id, e.manifest.version)).collect();
        exts.sort();
        out.push(("Extensions".to_string(), if exts.is_empty() { "none".into() } else { exts.join(", ") }));
        out
    }

    fn info_text(&self) -> String {
        self.system_info().into_iter().map(|(k, v)| format!("{k}: {v}\n")).collect()
    }

    pub(crate) fn copy_system_info(&mut self) {
        self.set_clipboard(&self.info_text());
        self.toast(ToastKind::Success, "Copied the version and system details");
    }

    /// Help › Report an Issue: a report to fill in, in a new tab.
    pub(crate) fn report_issue(&mut self) {
        let text = format!(
            "# Problem report\n\n## What happened\n\n\n\n## What you expected\n\n\n\n## How to make it happen again\n\n1. \n\n## About this copy of ide_2\n\n{}\n",
            self.system_info().into_iter().map(|(k, v)| format!("- {k}: {v}\n")).collect::<String>()
        );
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let mut f = OpenFile::new(self.workspace_root.join("Problem report.md"), text, id);
        f.untitled = true;
        f.group = self.focused_group();
        // Ready to type under the first heading.
        f.editor.goto_line_col(4, 0);
        self.files.push(f);
        self.active_idx = self.files.len() - 1;
        self.dismiss_overlays();
        self.on_active_file_changed();
        self.focus_editor();
        self.toast(ToastKind::Info, "Describe the problem, then save the report or copy it to send it");
        self.request_redraw();
    }

    /// Show one of the bundled Markdown pages in the browser panel.
    pub(crate) fn show_help(&mut self, title: &str, text: &str) {
        let Some(theme) = self.renderer.as_ref().map(|r| r.theme) else { return };
        let html = crate::markdown::render_page(text, no_folder_dir(), title, &theme);
        if !self.browser.visible {
            self.set_browser_visible(true);
        }
        let Some(win) = self.window.clone() else { return };
        match self.web.load_html(&win, &self.proxy, &html) {
            Ok(()) => {
                self.md_preview = None;
                let folded = std::mem::replace(&mut self.browser.strip_collapsed, true);
                self.onb.help_page.get_or_insert(folded);
                self.browser.url_input = title.to_string();
                self.browser.url_focused = false;
                self.browser.failed = None;
                self.browser.status.clear();
                self.browser.status_error = false;
                self.browser.title = title.to_string();
            }
            Err(e) => self.toast(ToastKind::Error, format!("Could not show {title}: {e}")),
        }
        self.request_redraw();
    }

    /// Another page takes the place of the guide.
    pub(crate) fn help_page_left(&mut self) {
        if let Some(folded) = self.onb.help_page.take() {
            self.browser.strip_collapsed = folded;
        }
    }

    /// "Configure User Snippets": the file for the active file's language.
    pub(crate) fn configure_snippets(&mut self) {
        let f = self.active_file();
        let lang = if f.untitled || !f.is_doc() { "global".to_string() } else { ide_lsp_client::registry::document_language_id_for_path(&f.path).to_string() };
        let (name, what) = if lang == "global" || lang == "plaintext" { ("global.code-snippets".to_string(), "every language".to_string()) } else { (format!("{lang}.json"), lang) };
        let path = crate::ext::user_snippets_dir().join(name);
        if !path.exists() {
            let _ = std::fs::create_dir_all(crate::ext::user_snippets_dir());
            let text = format!(
                "{{\n  // Your snippets for {what}, in the format VS Code uses. Type the prefix,\n  // then pick the snippet from the list. $1, $2 are the places Tab goes to,\n  // $0 is where the cursor ends up.\n  //\n  // \"Print a value\": {{\n  //   \"prefix\": \"pv\",\n  //   \"body\": [\"print(${{1:value}})$0\"],\n  //   \"description\": \"Print a value\"\n  // }}\n}}\n"
            );
            if let Err(e) = std::fs::write(&path, text) {
                self.toast(ToastKind::Error, format!("Could not create {}: {e}", path.display()));
                return;
            }
        }
        self.open_file(path);
    }

    /// The commands of this module.
    pub(crate) fn onb_command(&mut self, cmd: Command) {
        match cmd {
            Command::Welcome => self.welcome_open(),
            Command::CloneRepository => self.onb_open_sheet(Sheet::Clone),
            Command::ImportFromVsCode => self.onb_open_sheet(Sheet::Import),
            Command::SetupCheck => self.onb_open_sheet(Sheet::Setup),
            Command::About => self.onb_open_sheet(Sheet::About),
            Command::GettingStarted => self.show_help("Getting Started", include_str!("../help/getting-started.md")),
            Command::ReleaseNotes => self.show_help("What's New", include_str!("../help/whats-new.md")),
            Command::ReportIssue => self.report_issue(),
            Command::CopySystemInfo => self.copy_system_info(),
            Command::ConfigureSnippets => self.configure_snippets(),
            _ => {}
        }
    }

    // --------------------------------------------------------------- tests

    pub(crate) fn onb_state_lines(&self) -> Vec<String> {
        let o = &self.onb;
        let mut out = vec![format!("STATE welcome: up={} no_folder={} focus={:?} scroll={:.0} recent={:?} title={:?}", o.welcome, self.no_folder(), o.focus, o.scroll, o.recent.iter().map(|(p, there)| format!("{}{}", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), if *there { "" } else { " (gone)" })).collect::<Vec<_>>(), window_title(&self.workspace_root))];
        out.push(format!("STATE sheet: {:?} scroll={:.0}", o.sheet, o.sheet_scroll));
        let c = &o.clone;
        if !c.url.is_empty() || c.running || c.done.is_some() || c.error.is_some() {
            out.push(format!("STATE clone: url={:?} dir={:?} dest={:?} running={} progress={:?} problem={:?} bad={:?} error={:?} done={:?}", c.url, c.dir, c.dest(), c.running, c.progress, c.problem, c.repo.as_ref().and_then(|r| r.as_ref().err()), c.error, c.done));
        }
        let im = &o.import;
        if let Some(found) = &im.found {
            out.push(format!("STATE import: sources={:?} at={} phase={:?} parts={:?} exts={} installing={} before={:?}", found.iter().map(|(s, _)| &s.name).collect::<Vec<_>>(), im.source, im.phase, PARTS.iter().filter(|p| im.parts.contains(p)).collect::<Vec<_>>(), im.exts.len(), im.installing.len(), im.before));
            if let Some((_, p)) = im.plan() {
                out.push(format!("STATE import-plan: {}", plan_summary(p)));
                for (i, e) in p.extensions.iter().enumerate() {
                    let v = e.verdict.as_ref().map(|v| v.level.label()).unwrap_or("?");
                    let a = match im.avail.get(&e.id.to_ascii_lowercase()) {
                        Some(Avail::Asking) => "asking",
                        Some(Avail::There(_)) => "there",
                        Some(Avail::Missing) => "missing",
                        Some(Avail::Unknown) => "unreachable",
                        None => "-",
                    };
                    let how = im.installed.get(&e.id.to_ascii_lowercase()).map(|r| match r {
                        Ok(()) => "installed".to_string(),
                        Err(e) => format!("failed: {e}"),
                    });
                    out.push(format!("STATE import-ext: {} [{}] {v} openvsx={a} {}", e.id, if im.exts.contains(&i) { "x" } else { " " }, how.unwrap_or_default()));
                }
            }
            for (ok, l) in &im.report {
                out.push(format!("STATE import-report: {} {l}", if *ok { "ok" } else { "FAILED" }));
            }
        }
        for r in &o.setup.rows {
            let s = match &r.state {
                State::Checking => "checking".to_string(),
                // (Never a person's name in a log.)
                State::Ok(_) if r.id == CheckId::GitIdentity => "ok".into(),
                State::Ok(v) => format!("ok {v}"),
                State::Missing(why, fix) => format!("missing: {why} fix={:?}", fix.as_ref().map(Fix::explain)),
            };
            out.push(format!("STATE setup: {:?} {:?} {s}{}", r.id, r.group, r.failed.as_ref().map(|f| format!(" failed: {f}")).unwrap_or_default()));
        }
        if let Some((id, line)) = &o.setup.job {
            out.push(format!("STATE setup-job: {id:?} {line}"));
        }
        out
    }

    /// `cmd onb:…` for scripts: `state`, `clone:URL`, `dir:PATH`,
    /// `focus:lost-and-found` (the window got the keyboard back).
    pub(crate) fn onb_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "state" => self.onb_state_lines().iter().for_each(|l| eprintln!("{l}")),
            "clone" | "dir" => {
                let c = &mut self.onb.clone;
                if verb == "clone" { c.url = arg.into() } else { c.dir = arg.into() }
                c.check();
            }
            "refocus" => self.onb_window_focused(),
            "menus" => {
                #[cfg(target_os = "macos")]
                for l in crate::native_menu::dump() {
                    eprintln!("MENU {l}");
                }
            }
            _ => eprintln!("SCRIPT ! unknown onb hook {rest:?}"),
        }
        self.request_redraw();
    }
}

/// Ask Open VSX for `publisher.name`.
fn look_up(id: &str) -> Avail {
    let Some((ns, name)) = id.split_once('.') else { return Avail::Missing };
    // They come from another program's files and go into an address.
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain(ns) || !plain(name) {
        return Avail::Missing;
    }
    match market::details(ns, name) {
        Ok(d) => Avail::There(Box::new(d.listing)),
        Err(e) if e.contains("404") => Avail::Missing,
        Err(_) => Avail::Unknown,
    }
}

/// The colour a verdict is shown in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Plain,
    Warn,
    Bad,
}

pub fn tone_of(l: Level) -> Tone {
    match l {
        Level::Works => Tone::Good,
        Level::Partial => Tone::Warn,
        Level::BuiltIn | Level::Untested => Tone::Plain,
        Level::Broken => Tone::Bad,
    }
}

/// Old and new values of the settings an import changes, and how many are
/// the same already.
pub fn settings_changes(plan: &Plan, now: &Settings, own: &Value) -> (Vec<(String, String, String)>, usize) {
    let have = serde_json::to_value(now).unwrap_or_default();
    let (mut out, mut same) = (Vec::new(), 0);
    for m in &plan.settings {
        let title = vscode_import::setting_title(&m.id).to_string();
        match &m.lang {
            // For one language: only the file itself has those.
            Some(l) => match own.get(l).and_then(|o| o.get(&m.id)) {
                Some(o) if *o == m.value => same += 1,
                old => out.push((format!("{title} for {}", l.trim_matches(['[', ']'])), old.map(vscode_import::show_value).unwrap_or_default(), vscode_import::show_value(&m.value))),
            },
            None => {
                let old = have.get(&m.id);
                let equal = old.is_some_and(|o| o == &m.value || o.as_f64().zip(m.value.as_f64()).is_some_and(|(a, b)| a == b));
                if equal {
                    same += 1;
                } else {
                    out.push((title, old.map(vscode_import::show_value).unwrap_or_default(), vscode_import::show_value(&m.value)));
                }
            }
        }
    }
    (out, same)
}

/// The folder a new window without a named one opens, when the setting asks
/// for the last one.
pub fn last_folder() -> Option<PathBuf> {
    if !Settings::load_or_default().reopen_last_folder {
        return None;
    }
    crate::workspace_store::load().recent.into_iter().map(|r| r.path).find(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vscode_import::MappedSetting;
    use serde_json::json;

    fn plan() -> Plan {
        let m = |id: &str, lang: Option<&str>, value: Value| MappedSetting { from: String::new(), id: id.into(), lang: lang.map(str::to_string), value };
        Plan { settings: vec![m("font_size", None, json!(17)), m("minimap", None, json!(Settings::default().minimap)), m("tab_width", Some("[python]"), json!(4))], ..Default::default() }
    }

    #[test]
    fn only_what_changes_is_shown() {
        let (list, same) = settings_changes(&plan(), &Settings::default(), &Value::Null);
        assert_eq!(same, 1);
        assert_eq!(list[0], ("Font size".into(), vscode_import::show_value(&serde_json::to_value(Settings::default()).unwrap()["font_size"]), "17".into()));
        assert_eq!(list[1], ("Tab size for python".into(), String::new(), "4".into()));
        // Brought over before: nothing changes any more.
        let (list, same) = settings_changes(&plan(), &Settings::default(), &json!({"[python]": {"tab_width": 4}}));
        assert_eq!((list.len(), same), (1, 2));
    }

    #[test]
    fn a_plan_in_one_sentence() {
        assert_eq!(plan_summary(&Plan::default()), "");
        assert_eq!(plan_summary(&plan()), "3 settings");
        let p = Plan { keybindings: 1, theme: Some(("Dracula".into(), ThemePlan::BuiltIn { id: "midnight", exact: false })), ..plan() };
        assert_eq!(plan_summary(&p), "3 settings, the Dracula theme and 1 keyboard shortcut");
    }

    #[test]
    fn the_first_backup_is_never_written_over() {
        let d = std::env::temp_dir().join(format!("ide2-onb-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let s = d.join("settings.json");
        assert_eq!(backup_path(&s), d.join("settings.before-import.json"));
        std::fs::write(d.join("settings.before-import.json"), "{}").unwrap();
        assert_eq!(backup_path(&s), d.join("settings.before-import-2.json"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn shortcuts_of_the_covered_editor_are_left_alone() {
        for c in [Command::Undo, Command::Save, Command::Find, Command::GoToLine, Command::FormatDocument] {
            assert!(for_the_editor(c), "{c:?}");
        }
        for c in [Command::CommandPalette, Command::OpenFolder, Command::ToggleTerminal, Command::FindInFiles, Command::NewFile, Command::Quit] {
            assert!(!for_the_editor(c), "{c:?}");
        }
    }

    #[test]
    fn ids_from_another_program_are_checked_before_they_are_asked_for() {
        assert!(matches!(look_up("no-dot"), Avail::Missing));
        assert!(matches!(look_up("a.b/../../c"), Avail::Missing));
        assert!(matches!(look_up("a?.b"), Avail::Missing));
    }
}
