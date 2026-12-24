//! Run with Profiler: where a program's time went, shown on the code itself.
//!
//! * **Run with Profiler** (⌃⌘R, the Run menu, the flame button above the
//!   code) runs what Run (⌘R) would, in its own terminal tab, with a
//!   sampling profiler attached: Python through `ide2_profile.py` (a helper
//!   thread sampling `sys._current_frames()`; written to the config dir),
//!   Node.js with `--cpu-prof` (TypeScript through tsx too, put back on the
//!   `.ts` lines through source maps), Bun with `--cpu-prof`. When the
//!   program exits — or is stopped with Ctrl+C — the profile is loaded.
//! * The heat map: a strip in the gutter beside every line that took time
//!   (solid: the line's own time; hollow: time in the user's functions it
//!   called), a wash behind the hottest lines, notes after hot lines
//!   (`180 ms · 31%`, breakdown on hover) and function totals at their
//!   definitions (`line_notes.rs`), marks on the scrollbar and minimap.
//! * **Hot Spots** (bottom panel): the project's lines or functions, most
//!   time first, libraries grouped below; the previous run's numbers beside
//!   each (`180 ms → 92 ms, −50%`).
//!
//! Parsing and sums: `profile_data.rs`. Drawing: `profiler_view.rs`.
//! Nothing here runs while no profile is loaded and no run is pending.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::line_notes::{LineNote, NoteKind, NoteSource, Origin};
use crate::profile_data::{self as pd, Compare, Profile, Runtime, Trend};
use crate::tools::shell_quote;
use crate::{App, BottomTab, ToastKind, UserEvent};

const PY_SCRIPT: &str = include_str!("../assets/profiler/ide2_profile.py");
const HOOK_SCRIPT: &str = include_str!("../assets/profiler/ide2_profile_hook.cjs");

/// Lines and functions below this share of the run get no note.
const NOTE_MIN: f64 = 0.005;
/// A line's calls into the user's own functions show (hollow strip, `→`
/// note) from this share.
const CALLS_MIN: f64 = 0.01;
/// A function's total at its definition from this share.
const FUNC_MIN: f64 = 0.01;
const MAX_LINE_ROWS: usize = 300;

/// A run started with "Run with Profiler", until its profile is loaded.
pub struct PendingRun {
    pub id: u64,
    /// Its terminal.
    pub term: u32,
    pub runtime: Runtime,
    pub dir: PathBuf,
    /// `python split.py`.
    pub label: String,
    pub target: Option<PathBuf>,
    pub started_ms: i64,
    /// When the command line goes into the shell.
    typed_at: Instant,
    seen_running: bool,
    next_check: Instant,
}

/// One row of the Hot Spots list.
#[derive(Clone, Debug)]
pub struct HotRow {
    pub kind: RowKind,
    pub label: String,
    /// Fainter, after the label (`in burn`, `own 12 ms`).
    pub detail: String,
    pub time: String,
    pub share: String,
    /// Bar length (of the list's longest).
    pub frac: f32,
    pub heat: f32,
    pub change: Option<(String, Trend)>,
    /// `split.py:7`.
    pub loc: String,
    pub path: Option<PathBuf>,
    /// 0-based, in the text the program ran.
    pub line: u32,
    pub group: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Line,
    Func,
    /// "Libraries and runtime" heading.
    Section,
    Group { open: bool },
    LibFunc,
    /// A caveat about the data.
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotMode {
    Lines,
    Functions,
}

/// Click targets (`OverlayHit::Profile`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfHit {
    Row(u16),
    Mode(HotMode),
    ToggleHeat,
    Clear,
    /// Run the last profiled target again.
    Rerun,
    /// The buttons above the code.
    RunFile,
    RunProfiled,
}

/// The active file's heat, in its buffer's lines (what the renderer draws).
#[derive(Default)]
pub struct HeatView {
    pub path: PathBuf,
    /// (buffer id, version, profile).
    stamp: (u64, u64, u64),
    /// Lines that took time, sorted.
    pub marks: Vec<HeatMark>,
}

#[derive(Clone, Copy, Debug)]
pub struct HeatMark {
    pub line: u32,
    /// Heat (0..1) of the line's own time; negative: none.
    pub own: f32,
    /// Heat of the time in the user's functions it called; negative: none.
    pub calls: f32,
}

/// The run buttons above the code.
#[derive(Clone, Copy, Debug)]
pub struct RunBar {
    /// The file's language can be profiled.
    pub profilable: bool,
    /// A profiled run is going (or loading).
    pub busy: bool,
}

/// The Hot Spots tab's header, worked out before drawing.
pub struct HotSpotsParts {
    summary: String,
    change: Option<(String, Trend)>,
    stale: Vec<PathBuf>,
}

impl HotSpotsParts {
    pub fn view(self, p: &Profiler) -> HotSpotsView<'_> {
        HotSpotsView { p, summary: self.summary, change: self.change, stale: self.stale }
    }
}

/// What the Hot Spots tab draws.
pub struct HotSpotsView<'a> {
    pub p: &'a Profiler,
    /// `python split.py · ran 3.1 s · 760 samples at 250 Hz · 14:02`.
    pub summary: String,
    /// The whole run against the previous one.
    pub change: Option<(String, Trend)>,
    /// Files edited since the run.
    pub stale: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Profiler {
    pub run: Option<PendingRun>,
    pub current: Option<Arc<Profile>>,
    current_id: u64,
    pub previous: Option<Arc<Profile>>,
    pub compare: Option<Compare>,
    /// The heat map is shown (a loaded profile can be hidden).
    pub heat_on: bool,
    pub mode: Option<HotMode>,
    pub scroll: usize,
    pub expanded: HashSet<String>,
    pub loading: bool,
    /// Why the last run gave no profile, or why a file can't be profiled.
    pub message: Option<String>,
    origins: HashMap<PathBuf, Arc<Origin>>,
    pub view: Option<HeatView>,
    /// Files saved or changed on disk since the profile was taken.
    changed: HashSet<PathBuf>,
    pub rows: Vec<HotRow>,
    /// Row picked from a note (highlighted).
    pub selected: Option<usize>,
    /// The last profiled file and command, for Rerun.
    last: Option<PathBuf>,
    /// The run being read, and the last one that gave no profile (Hot
    /// Spots says so instead of showing an older run's).
    reading: Option<String>,
    pub failed: Option<String>,
    /// Arguments per file (Run with Arguments…), for this session: plain
    /// Run, Profile and Run again use them too.
    pub args: HashMap<PathBuf, String>,
    seq: u64,
    /// Time each heat re-map took (µs), while `IDE2_PERF` is on.
    sync_us: Vec<u32>,
}

impl Profiler {
    pub fn mode(&self) -> HotMode {
        self.mode.unwrap_or(HotMode::Lines)
    }
}

/// A finished run's profile, from the loading thread.
#[derive(Clone)]
pub struct Loaded {
    pub id: u64,
    pub result: Result<Arc<Profile>, String>,
}

impl std::fmt::Debug for Loaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.result {
            Ok(p) => write!(f, "Loaded({}, {} files, {} samples)", self.id, p.files.len(), p.busy_n),
            Err(e) => write!(f, "Loaded({}, error {e:?})", self.id),
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// Languages "Run with Profiler" handles.
fn profilable_ext(e: &str) -> bool {
    matches!(e, "py" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx")
}

/// Files Run (⌘R) runs (the run buttons show for them).
fn runnable_ext(e: &str) -> bool {
    profilable_ext(e) || matches!(e, "rs" | "go" | "c" | "cc" | "cpp" | "cxx" | "dart" | "sh" | "bash" | "zsh" | "rb" | "php" | "java" | "swift" | "lua")
}

/// The project runs JavaScript with Bun (lockfile, `bunfig.toml`, or a
/// `bun` shebang on the file).
fn uses_bun(root: &Path, file: &Path) -> bool {
    if let Some(dir) = crate::tasks::find_up(root, Some(file), "package.json") {
        if crate::tasks::package_manager(&dir) == "bun" {
            return true;
        }
    }
    if crate::tasks::find_up(root, Some(file), "bunfig.toml").is_some() {
        return true;
    }
    std::fs::read_to_string(file).ok().and_then(|t| t.lines().next().map(|l| l.starts_with("#!") && l.contains("bun"))).unwrap_or(false)
}

/// The helper scripts, written to the config dir when missing or changed.
fn write_helpers() -> Result<(PathBuf, PathBuf), String> {
    let dir = crate::settings::config_dir().join("profiler");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let put = |name: &str, text: &str| -> Result<PathBuf, String> {
        let p = dir.join(name);
        if std::fs::read_to_string(&p).ok().as_deref() != Some(text) {
            std::fs::write(&p, text).map_err(|e| format!("Could not write {}: {e}", p.display()))?;
        }
        Ok(p)
    };
    Ok((put("ide2_profile.py", PY_SCRIPT)?, put("ide2_profile_hook.cjs", HOOK_SCRIPT)?))
}

/// A fresh directory for a run's output (older runs' are removed).
fn new_run_dir(base: &Path) -> Result<PathBuf, String> {
    let runs = base.join("runs");
    let _ = std::fs::create_dir_all(&runs);
    if let Ok(rd) = std::fs::read_dir(&runs) {
        let mut old: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        old.sort();
        let n = old.len();
        for p in old.into_iter().take(n.saturating_sub(3)) {
            let _ = std::fs::remove_dir_all(p);
        }
    }
    let mut dir = runs.join(now_ms().to_string());
    let mut k = 1;
    while dir.exists() {
        dir = runs.join(format!("{}-{k}", now_ms()));
        k += 1;
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// What a profiled run of `file` types into the shell: `(label, line, cwd,
/// runtime)`, or why it can't be profiled.
pub fn profiled_command(root: &Path, file: &Path, dir: &Path, script: &Path, hook: &Path) -> Result<(String, String, PathBuf, Runtime), String> {
    let ext = ext_of(file);
    if matches!(ext.as_str(), "rs" | "go" | "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "m" | "mm" | "swift") {
        return Err("Profiling Rust, Go, C/C++ and Swift is not supported yet: sampling native code needs its symbols worked out and, on macOS, administrator rights to attach. Python, Node.js (JavaScript/TypeScript) and Bun programs can be profiled.".into());
    }
    let task = crate::tasks::run_file(root, file).ok_or_else(|| format!("Nothing to run for {}", file.file_name().and_then(|n| n.to_str()).unwrap_or("this file")))?;
    let q = |p: &Path| shell_quote(&p.to_string_lossy());
    let env = format!("IDE2_PROFILE_DIR={}", q(dir));
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    match ext.as_str() {
        "py" => {
            let py = crate::tools::project_python(root, Some(file));
            let line = format!("{} {} {} {}", q(&py), q(script), q(dir), q(file));
            Ok((format!("python {name}"), line, task.cwd, Runtime::Python))
        }
        e if profilable_ext(e) => {
            if uses_bun(root, file) {
                let line = format!("{env} bun --cpu-prof --cpu-prof-dir {} --preload {} {}", q(dir), q(hook), q(file));
                let cwd = crate::tasks::find_up(root, Some(file), "package.json").unwrap_or(task.cwd);
                Ok((format!("bun {name}"), line, cwd, Runtime::Bun))
            } else {
                let opts = format!("--require \"{}\" --cpu-prof --cpu-prof-dir \"{}\"", hook.display(), dir.display());
                let line = format!("{env} TSX_DISABLE_CACHE=1 NODE_OPTIONS={} {}", shell_quote(&opts), task.command);
                Ok((task.label.clone(), line, task.cwd, Runtime::Node))
            }
        }
        _ if task.source == "npm" => {
            // The project's dev/start script.
            if task.command.starts_with("bun ") {
                // BUN_OPTIONS reaches the bun the script starts, but takes no quotes.
                if dir.to_string_lossy().contains(char::is_whitespace) || hook.to_string_lossy().contains(char::is_whitespace) {
                    return Err("Profiling a Bun package script needs a profiler folder without spaces in its path; run a file with Bun instead (open it and Run with Profiler).".into());
                }
                let line = format!("{env} BUN_OPTIONS='--cpu-prof --cpu-prof-dir={} --preload={}' {}", dir.display(), hook.display(), task.command);
                Ok((task.label.clone(), line, task.cwd, Runtime::Bun))
            } else {
                let opts = format!("--require \"{}\" --cpu-prof --cpu-prof-dir \"{}\"", hook.display(), dir.display());
                let line = format!("{env} TSX_DISABLE_CACHE=1 NODE_OPTIONS={} {}", shell_quote(&opts), task.command);
                Ok((task.label.clone(), line, task.cwd, Runtime::Node))
            }
        }
        _ => Err(format!("{} can't be profiled yet: the profiler works with Python, Node.js (JavaScript/TypeScript) and Bun programs.", task.label)),
    }
}

/// The definition line of `func`, the function running at `line` of
/// `text` (Bun gives positions, not definitions): the innermost
/// definition around it that names it, else a line above that defines it.
fn find_def(hl: &mut crate::syntax::SyntaxHighlighter, path: &Path, text: &str, func: &str, line: u32) -> Option<u32> {
    if func.is_empty() || func.starts_with('(') {
        return None;
    }
    let word = |hay: &str| {
        hay.match_indices(func).any(|(i, _)| {
            let before = hay[..i].chars().next_back();
            let after = hay[i + func.len()..].chars().next();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$') && !after.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
        })
    };
    if let Some(lang) = crate::syntax::Lang::from_path(path) {
        if hl.sync(&format!("\u{0}profile:{}", path.display()), lang, 0, || text.to_string()) {
            let scopes = hl.scopes_at(line as usize);
            if let Some(s) = scopes.iter().rev().find(|s| word(&s.label)) {
                return Some(s.start_line as u32);
            }
        }
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let from = (line as usize).min(lines.len().saturating_sub(1));
    (from.saturating_sub(3000)..=from).rev().find(|&i| {
        let l = lines[i];
        word(l) && (l.contains("function") || l.contains("=>") || l.contains(&format!("{func}(")) || l.contains("class "))
    })
    .map(|i| i as u32)
}

/// Whether `line` calls `name` (`name(`, `a.name(`, `name?.(`) rather
/// than defining it.
fn calls_on(line: &str, name: &str) -> bool {
    let code = match line.find("//") {
        Some(i) if !line[..i].contains(['"', '\'', '`']) => &line[..i],
        _ => line,
    };
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    code.match_indices(name).any(|(i, _)| {
        if code[..i].chars().next_back().is_some_and(ident) {
            return false;
        }
        let after = code[i + name.len()..].trim_start();
        if !(after.starts_with('(') || after.starts_with("?.(") || after.starts_with('`')) {
            return false;
        }
        let before = code[..i].trim_end();
        let defines = before.ends_with("function") || before.ends_with("function*") || ((before.is_empty() || matches!(before.rsplit(' ').next(), Some("async" | "static" | "get" | "set" | "public" | "private" | "protected"))) && code.trim_end().ends_with('{'));
        !defines
    })
}

/// The lines of `caller` (a function defined at its `def_line`, or a
/// module's top level: the whole file) that call `name`.
fn find_call(hl: &mut crate::syntax::SyntaxHighlighter, text: &str, caller: &pd::FrameKey, name: &str) -> Vec<u32> {
    let lines: Vec<&str> = text.split('\n').collect();
    let last = lines.len().saturating_sub(1);
    let (a, b) = match caller.def_line {
        Some(d) if !caller.is_module_level() => {
            let d = d as usize;
            let path = Path::new(&caller.file);
            let end = crate::syntax::Lang::from_path(path)
                .filter(|&lang| hl.sync(&format!("\u{0}profile:{}", path.display()), lang, 0, || text.to_string()))
                .and_then(|_| hl.scopes_at(d).into_iter().rev().find(|s| s.start_line == d).map(|s| s.end_line));
            (d, end.unwrap_or(d + 200).min(last))
        }
        _ => (0, last),
    };
    (a..=b.min(last)).filter(|&i| calls_on(lines[i], name)).map(|i| i as u32).take(8).collect()
}

/// Read and sum a finished run's output (on a worker thread).
fn load_run(dir: &Path, runtime: Runtime) -> Result<Profile, String> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).map_err(|e| format!("Could not read the profile: {e}"))?.flatten().map(|e| e.path()).collect();
    entries.sort();
    let name = |p: &Path| p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    // Source maps the hook saved: generated file → map.
    let mut maps: HashMap<PathBuf, Option<Arc<crate::source_map::SourceMap>>> = HashMap::new();
    for p in entries.iter().filter(|p| name(p).starts_with("maps-") && name(p).ends_with(".json")) {
        let Ok(text) = std::fs::read_to_string(p) else { continue };
        let Ok(serde_json::Value::Object(o)) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        for (file, payload) in o {
            if let Ok(m) = crate::source_map::SourceMap::parse(&payload.to_string()) {
                if let Some(path) = pd::url_to_file(&file) {
                    maps.insert(pd::normalize(&path), Some(Arc::new(m)));
                }
            }
        }
    }
    // Other generated JavaScript names its map (`//# sourceMappingURL=`).
    let mut map_for = |p: &Path| -> Option<Arc<crate::source_map::SourceMap>> {
        if let Some(m) = maps.get(p) {
            return m.clone();
        }
        let ext = ext_of(p);
        let found = (matches!(ext.as_str(), "js" | "mjs" | "cjs") && !p.to_string_lossy().contains("/node_modules/"))
            .then(|| std::fs::read_to_string(p).ok())
            .flatten()
            .and_then(|text| {
                let url = crate::source_map::find_map_url(&text)?;
                let json = if url.starts_with("data:") { crate::source_map::decode_data_url(&url)? } else { std::fs::read_to_string(p.parent()?.join(crate::source_map::percent_decode(&url))).ok()? };
                crate::source_map::SourceMap::parse(&json).ok().map(Arc::new)
            });
        maps.insert(p.to_path_buf(), found.clone());
        found
    };
    let mut raw = pd::RawProfile::default();
    let mut errors = Vec::new();
    let mut files = 0;
    for p in &entries {
        let n = name(p);
        let is_py = n.starts_with("profile-") && n.ends_with(".json");
        let is_cpu = n.ends_with(".cpuprofile");
        if !is_py && !is_cpu {
            continue;
        }
        files += 1;
        let text = match std::fs::read_to_string(p) {
            Ok(t) => t,
            Err(e) => {
                errors.push(format!("{n}: {e}"));
                continue;
            }
        };
        let r = if is_py { pd::add_python(&mut raw, &text) } else { pd::add_cpuprofile(&mut raw, &text, runtime, &mut map_for).map(|_| ()) };
        if let Err(e) = r {
            errors.push(format!("{n}: {e}"));
        }
    }
    if files == 0 {
        return Err("The program ended without writing a profile — see its terminal for why.".into());
    }
    if raw.samples.is_empty() {
        let why = if let Some(e) = errors.first() {
            e.clone()
        } else if raw.launchers > 0 && raw.launchers == raw.processes {
            "none of the profiled processes ran code of this project".into()
        } else if raw.wall_us > 0.0 {
            return Err(format!(
                "This run finished in {} — too short to sample. Profile something that runs for at least a few hundred milliseconds.",
                pd::fmt_dur(raw.wall_us, 2)
            ));
        } else {
            "the program ended before the first sample".into()
        };
        return Err(format!("No samples in this run: {why}."));
    }
    let mut hl = crate::syntax::SyntaxHighlighter::new();
    let mut texts: HashMap<PathBuf, Option<String>> = HashMap::new();
    let mut inferred = 0;
    if runtime == Runtime::Bun {
        pd::resolve_def_lines(&mut raw, runtime, &mut |p, func, line| {
            let text = texts.entry(p.to_path_buf()).or_insert_with(|| std::fs::read_to_string(p).ok()).clone()?;
            find_def(&mut hl, p, &text, func, line)
        });
    } else if runtime == Runtime::Node {
        inferred = pd::infer_call_lines(&mut raw, runtime, &mut |caller, name| {
            let p = PathBuf::from(&caller.file);
            let Some(text) = texts.entry(p.clone()).or_insert_with(|| std::fs::read_to_string(&p).ok()).clone() else { return Vec::new() };
            find_call(&mut hl, &text, caller, name)
        });
    }
    let mut prof = pd::aggregate(raw, runtime);
    if inferred > 0 {
        if let Some(n) = prof.notes.iter_mut().find(|n| n.starts_with("Node.js reports")) {
            *n = "Node.js reports no call lines: a call is put on the one line of the caller that names the function called; when no line or several do, it shows only in the caller's total.".into();
        }
    }
    for path in prof.files.keys() {
        if let Ok(t) = std::fs::read_to_string(path) {
            prof.texts.insert(path.clone(), Arc::from(t.as_str()));
        }
    }
    Ok(prof)
}

impl App {
    // ------------------------------------------------------------ running

    /// "Run with Profiler": what Run would run for the active file, with a
    /// profiler attached, in its own terminal tab.
    pub(crate) fn profile_run_active(&mut self) {
        let Some(file) = self.active_path() else {
            self.toast(ToastKind::Info, "Open the file you want to run with the profiler");
            return;
        };
        self.profile_run_file(file);
    }

    pub(crate) fn profile_run_file(&mut self, file: PathBuf) {
        // Every file written first (Save All waits on formatters).
        if self.run_after_save(crate::debug_ui::AfterSave::Profile(file.clone())) {
            return;
        }
        let (script, hook) = match write_helpers() {
            Ok(x) => x,
            Err(e) => {
                self.toast(ToastKind::Error, e);
                return;
            }
        };
        let root = self.workspace_root.clone();
        // Before making a folder: a language that can't be profiled says so.
        if let Err(e) = profiled_command(&root, &file, Path::new("/x"), &script, &hook) {
            // The first sentence as a toast; the whole of it in Hot Spots.
            let short = e.split(": ").next().unwrap_or(&e).trim_end_matches('.').to_string();
            self.profiler.message = Some(e);
            if self.profiler.current.is_none() {
                self.profile_show_hot_spots();
            }
            self.toast(ToastKind::Info, format!("{short}."));
            return;
        }
        let base = crate::settings::config_dir().join("profiler");
        let dir = match new_run_dir(&base) {
            Ok(d) => d,
            Err(e) => {
                self.toast(ToastKind::Error, e);
                return;
            }
        };
        let (mut label, mut line, cwd, runtime) = match profiled_command(&root, &file, &dir, &script, &hook) {
            Ok(x) => x,
            Err(e) => {
                self.toast(ToastKind::Info, e);
                return;
            }
        };
        // The file's arguments, as typed (the shell reads the quoting); a
        // package script gets them after `--`.
        if let Some(args) = self.profiler.args.get(&file).filter(|a| !a.trim().is_empty()) {
            let script = crate::tasks::run_file(&root, &file).is_none_or(|t| t.source == "npm");
            line = format!("{line}{} {args}", if script { " --" } else { "" });
            label = format!("{label} {args}");
        }
        self.save_all();
        // A run still going is replaced (its terminal closes).
        if let Some(old) = self.profiler.run.take() {
            if let Some(i) = self.terminals.iter().position(|t| t.session.id == old.term) {
                self.kill_terminal(i);
            }
        }
        let task = format!("Profile: {label}");
        if let Some(i) = self.terminals.iter().position(|t| t.task.as_deref() == Some(task.as_str())) {
            self.kill_terminal(i);
        }
        let Some(term) = self.new_terminal(Some(task.clone())) else { return };
        let typed = if cwd == root { line } else { format!("cd {} && {line}", shell_quote(&cwd.to_string_lossy())) };
        let now = Instant::now();
        // Let the new shell start and print its prompt first (as Run does).
        self.pending_term_input = Some((term, format!("{typed}\n"), now + Duration::from_millis(450)));
        self.timeline_task(&task, &typed);
        self.profiler.seq += 1;
        self.profiler.message = None;
        self.profiler.failed = None;
        self.profiler.last = Some(file.clone());
        self.profiler.run = Some(PendingRun {
            id: self.profiler.seq,
            term,
            runtime,
            dir,
            label,
            target: Some(file),
            started_ms: now_ms(),
            typed_at: now + Duration::from_millis(450),
            seen_running: false,
            next_check: now + Duration::from_millis(600),
        });
        self.request_redraw();
    }

    /// Watch a pending run: done when the shell has its prompt back (the
    /// program, every process of it, ended) and the profile is there.
    /// Returns when to look again; `None` when nothing is pending.
    pub(crate) fn profile_tick(&mut self, now: Instant) -> Option<Instant> {
        let run = self.profiler.run.as_mut()?;
        if now < run.next_check {
            return Some(run.next_check);
        }
        run.next_check = now + Duration::from_millis(200);
        let next = run.next_check;
        let (term, typed_at, dir, runtime) = (run.term, run.typed_at, run.dir.clone(), run.runtime);
        let Some(t) = self.terminals.iter().find(|t| t.session.id == term) else {
            self.profiler.run = None;
            self.profiler.message = Some("The profiled run's terminal was closed before the program finished.".into());
            self.request_redraw();
            return None;
        };
        if now < typed_at + Duration::from_millis(100) {
            return Some(next);
        }
        let running = t.session.command_running();
        let have = std::fs::read_dir(&dir).map(|rd| {
            rd.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                match runtime {
                    Runtime::Python => n.starts_with("profile-") && n.ends_with(".json"),
                    _ => n.ends_with(".cpuprofile"),
                }
            })
        });
        let have = have.unwrap_or(false);
        let run = self.profiler.run.as_mut()?;
        match running {
            Some(true) => {
                run.seen_running = true;
                return Some(next);
            }
            Some(false) if have || run.seen_running => {}
            // The shell has not run the command yet, or it failed to start:
            // give up after a while with nothing to show.
            Some(false) if now > typed_at + Duration::from_secs(10) => {}
            None if have => {}
            _ => return Some(next),
        }
        let run = self.profiler.run.take()?;
        self.profiler.loading = true;
        self.profiler.reading = Some(run.label.clone());
        let proxy = self.proxy.clone();
        let (id, label, target, when) = (run.id, run.label.clone(), run.target.clone(), run.started_ms);
        std::thread::Builder::new()
            .name("ide2-profile-load".into())
            .spawn(move || {
                let result = load_run(&run.dir, run.runtime).map(|mut p| {
                    p.command = label;
                    p.target = target;
                    p.when_ms = when;
                    Arc::new(p)
                });
                let _ = proxy.send_event(UserEvent::ProfileLoaded(Box::new(Loaded { id, result })));
            })
            .ok();
        self.request_redraw();
        None
    }

    /// A run's profile was read.
    pub(crate) fn profile_loaded(&mut self, l: Box<Loaded>) {
        self.profiler.loading = false;
        let p = match l.result {
            Ok(p) => p,
            Err(e) => {
                // This run is what Hot Spots shows now: the profile before
                // it is put aside (still compared with the next one), not
                // left on screen as if it were this run's.
                if let Some(cur) = self.profiler.current.take() {
                    self.profiler.previous = Some(cur);
                }
                self.profiler.compare = None;
                self.profiler.view = None;
                self.profiler.origins.clear();
                self.profiler.rows.clear();
                self.profiler.changed.clear();
                self.profiler.selected = None;
                self.line_notes.clear_notes(NoteSource::Profile);
                self.profiler.failed = self.profiler.reading.take().or_else(|| Some("This run".into()));
                self.profiler.message = Some(e.clone());
                self.bottom_tab = BottomTab::HotSpots;
                self.terminal_visible = true;
                self.terminal_focused = false;
                self.toast(ToastKind::Info, e);
                self.request_redraw();
                return;
            }
        };
        self.profiler.failed = None;
        self.profiler.reading = None;
        // Runs of the same program are compared.
        if let Some(cur) = self.profiler.current.take() {
            self.profiler.previous = Some(cur);
        }
        self.profiler.compare = self.profiler.previous.as_ref().filter(|prev| prev.target == p.target).map(|prev| pd::compare(prev, &p));
        self.profiler.current_id += 1;
        self.profiler.current = Some(p.clone());
        self.profiler.heat_on = true;
        self.profiler.changed.clear();
        self.profiler.scroll = 0;
        self.profiler.selected = None;
        self.profiler.message = None;
        self.profiler.origins = p.texts.iter().map(|(k, t)| (k.clone(), Origin::from_text(t))).collect();
        self.profile_apply_notes();
        self.profile_rebuild_rows();
        self.bottom_tab = BottomTab::HotSpots;
        self.terminal_visible = true;
        self.terminal_focused = false;
        let top = p.top_lines.first().map(|(path, l)| {
            let own = p.line(path, *l).map(|s| (s.own_us, s.own_n)).unwrap_or_default();
            format!(" · hottest: {}:{} ({})", path.file_name().and_then(|n| n.to_str()).unwrap_or(""), l + 1, pd::fmt_share(p.share(own.0), own.1))
        });
        self.toast(ToastKind::Success, format!("Profiled {} · {} samples{}", pd::fmt_dur(p.wall_us, 2), p.busy_n.round(), top.unwrap_or_default()));
        self.request_redraw();
    }

    // ------------------------------------------------------------ notes

    /// Put the current profile's notes on its files (or take them off).
    fn profile_apply_notes(&mut self) {
        self.line_notes.clear_notes(NoteSource::Profile);
        self.profiler.view = None;
        let Some(p) = self.profiler.current.clone() else { return };
        if !self.profiler.heat_on {
            self.request_redraw();
            return;
        }
        for (path, fh) in &p.files {
            let mut notes: Vec<LineNote> = Vec::new();
            for (k, ls) in fh.lines.iter().enumerate() {
                let own = p.share(ls.own_us);
                let calls = p.share(ls.total_us - ls.own_us);
                if own >= NOTE_MIN && ls.own_n >= 3.0 {
                    let kind = if own >= 0.10 { NoteKind::Error } else if own >= 0.02 { NoteKind::Warn } else { NoteKind::Info };
                    let badge = if calls >= CALLS_MIN { format!("+{} in calls", pd::fmt_time(ls.total_us - ls.own_us, ls.total_n - ls.own_n)) } else { String::new() };
                    notes.push(LineNote { line: ls.line, text: format!("{} · {}", pd::fmt_time(ls.own_us, ls.own_n), pd::fmt_share(own, ls.own_n)), badge, kind, detail: self.profile_line_detail(&p, path, ls), link: k as u64 });
                } else if calls >= CALLS_MIN {
                    notes.push(LineNote {
                        line: ls.line,
                        text: format!("→ {} · {}", pd::fmt_time(ls.total_us, ls.total_n), pd::fmt_share(p.share(ls.total_us), ls.total_n)),
                        badge: String::new(),
                        kind: NoteKind::Muted,
                        detail: self.profile_line_detail(&p, path, ls),
                        link: k as u64,
                    });
                }
            }
            for &f in &fh.funcs {
                let fs = &p.funcs[f as usize];
                let Some(def) = fs.key.def_line else { continue };
                if fs.key.is_module_level() || p.share(fs.total_us) < FUNC_MIN {
                    continue;
                }
                let badge = if p.share(fs.total_us - fs.own_us) < CALLS_MIN {
                    String::new()
                } else if p.share(fs.own_us) < NOTE_MIN {
                    "all in calls".into()
                } else {
                    format!("own {}", pd::fmt_time(fs.own_us, fs.own_n))
                };
                notes.push(LineNote {
                    line: def,
                    text: format!("ƒ {} · {}", pd::fmt_time(fs.total_us, fs.total_n), pd::fmt_share(p.share(fs.total_us), fs.total_n)),
                    badge,
                    kind: NoteKind::Accent,
                    detail: self.profile_func_detail(&p, f),
                    link: (1 << 32) | f as u64,
                });
            }
            let origin = self.profiler.origins.get(path).cloned();
            if origin.is_some() {
                self.line_notes.set_notes(NoteSource::Profile, path, notes, origin);
            }
        }
        self.request_redraw();
    }

    fn profile_line_detail(&self, p: &Profile, path: &Path, ls: &pd::LineStat) -> String {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let func = ls.func.map(|f| p.func_name(f).to_string());
        let mut md = match func.as_deref() {
            Some(f) if !matches!(f, "<module>" | "(top level)" | "(module)") => format!("**Line {}** in `{f}` · {name}\n\n", ls.line + 1),
            _ => format!("**Line {}** · {name}\n\n", ls.line + 1),
        };
        let t = |us: f64, n: f64| format!("{} ({})", pd::fmt_time(us, n), pd::fmt_share(p.share(us), n));
        md.push_str(&format!("Own time: **{}** — this line", t(ls.own_us, ls.own_n)));
        if ls.lib_us > 0.0 {
            md.push_str(&format!(", {} of it in library or runtime code it called", pd::fmt_time(ls.lib_us, ls.own_n)));
        }
        md.push_str("\n\n");
        let calls = ls.total_us - ls.own_us;
        if calls > 0.0 {
            md.push_str(&format!("In your functions it calls: {}\n\n", t(calls, ls.total_n - ls.own_n)));
        }
        md.push_str(&format!("Total: {} · {} samples\n\n", t(ls.total_us, ls.total_n), ls.total_n.round()));
        if !ls.calls.is_empty() {
            md.push_str("Calls into:\n");
            for (f, us) in ls.calls.iter().take(5) {
                md.push_str(&format!("- `{}` {}\n", p.func_name(*f), pd::fmt_dur(*us, 2)));
            }
            md.push('\n');
        }
        if !ls.libs.is_empty() {
            md.push_str("Into libraries:\n");
            for (g, us) in ls.libs.iter().take(4) {
                md.push_str(&format!("- {} {}\n", p.groups[*g as usize].name, pd::fmt_dur(*us, 2)));
            }
            md.push('\n');
        }
        if let Some(prev) = self.profiler.compare.as_ref().and_then(|c| c.lines.get(&(path.to_path_buf(), ls.line))) {
            md.push_str(&format!("Previous run: {}\n\n", pd::fmt_change(*prev, (ls.own_us, ls.own_n)).0));
        }
        md.push_str("Click for the Hot Spots list.");
        md
    }

    fn profile_func_detail(&self, p: &Profile, f: u32) -> String {
        let fs = &p.funcs[f as usize];
        let name = fs.path.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("");
        let t = |us: f64, n: f64| format!("{} ({})", pd::fmt_time(us, n), pd::fmt_share(p.share(us), n));
        let mut md = format!("**{}** · {name}:{}\n\n", fs.key.func, fs.key.def_line.map(|l| l + 1).unwrap_or(0));
        md.push_str(&format!("Total: **{}** — the function and everything it called\n\n", t(fs.total_us, fs.total_n)));
        md.push_str(&format!("Own: {} — its own lines (and library code they call)\n\n", t(fs.own_us, fs.own_n)));
        if !fs.callers.is_empty() {
            md.push_str("Called from:\n");
            for (c, us) in fs.callers.iter().take(5) {
                md.push_str(&format!("- `{}` {}\n", p.func_name(*c), pd::fmt_dur(*us, 2)));
            }
            md.push('\n');
        }
        if !fs.callees.is_empty() {
            md.push_str("Calls:\n");
            for (c, us) in fs.callees.iter().take(5) {
                md.push_str(&format!("- `{}` {}\n", p.func_name(*c), pd::fmt_dur(*us, 2)));
            }
            md.push('\n');
        }
        if let Some(prev) = self.profiler.compare.as_ref().and_then(|c| c.funcs.get(&f)) {
            md.push_str(&format!("Previous run: {}\n\n", pd::fmt_change(*prev, (fs.total_us, fs.total_n)).0));
        }
        md.push_str("Click for the Hot Spots list.");
        md
    }

    /// A profile note was clicked: show its row in Hot Spots.
    pub(crate) fn profile_note_clicked(&mut self, link: u64) {
        let Some(p) = self.profiler.current.clone() else { return };
        let path = self.active_file().path.clone();
        let want_func = link >> 32 == 1;
        let mode = if want_func { HotMode::Functions } else { HotMode::Lines };
        if self.profiler.mode() != mode {
            self.profiler.mode = Some(mode);
            self.profile_rebuild_rows();
        }
        let target_line = if want_func {
            p.funcs.get((link & 0xffff_ffff) as usize).and_then(|f| f.key.def_line)
        } else {
            p.files.get(&path).and_then(|fh| fh.lines.get(link as usize)).map(|l| l.line)
        };
        let pos = self.profiler.rows.iter().position(|r| r.path.as_deref() == Some(path.as_path()) && Some(r.line) == target_line && matches!(r.kind, RowKind::Line | RowKind::Func));
        self.profiler.selected = pos;
        if let Some(i) = pos {
            self.profiler.scroll = i.saturating_sub(2);
        }
        self.bottom_tab = BottomTab::HotSpots;
        self.terminal_visible = true;
        self.request_redraw();
    }

    // ------------------------------------------------- run with arguments

    /// "Run with Arguments…" / "Run with Profiler (Arguments)…": a one-line
    /// prompt for the active file's arguments, holding the last ones.
    pub(crate) fn run_args_prompt(&mut self, profile: bool) {
        let Some(file) = self.active_path() else {
            self.toast(ToastKind::Info, "Open the file you want to run");
            return;
        };
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("the file").to_string();
        let last = self.profiler.args.get(&file).cloned().unwrap_or_default();
        let what = if profile { "Profile" } else { "Run" };
        self.open_pick(crate::PickKind::RunArgs(profile), &format!("{what} {name} with these arguments (as in a shell: --name \"two words\")"), Vec::new(), Vec::new(), None);
        if let Some(p) = self.palette.as_mut() {
            p.query = last.clone();
            p.field = crate::field::FieldState::at_end(&last);
        }
        self.request_redraw();
    }

    /// The prompt's Enter: remember the arguments for the file, then run it.
    pub(crate) fn run_args_accept(&mut self, profile: bool, typed: &str) {
        self.palette = None;
        let Some(file) = self.active_path() else { return };
        let args = typed.trim().to_string();
        if args.is_empty() {
            self.profiler.args.remove(&file);
        } else {
            self.profiler.args.insert(file, args);
        }
        if profile {
            self.profile_run_active();
        } else {
            self.run_command(crate::commands::Command::Run);
        }
    }

    /// `task` (what Run runs for `file`) with the file's arguments.
    pub(crate) fn with_run_args(&self, file: &Path, mut task: crate::tasks::Task) -> crate::tasks::Task {
        if let Some(args) = self.profiler.args.get(file).filter(|a| !a.trim().is_empty()) {
            // Cargo passes what follows `--` to the program.
            let sep = if task.source == "cargo" || task.source == "npm" { " --" } else { "" };
            task.command = format!("{}{sep} {args}", task.command);
            task.label = format!("{} {args}", task.label);
        }
        task
    }

    // ------------------------------------------------------------ heat map

    /// The active file's heat in its buffer's lines; cheap unless the
    /// buffer changed. Runs before drawing.
    pub(crate) fn sync_profile_heat(&mut self) {
        let Some(p) = self.profiler.current.as_ref() else { return };
        if !self.profiler.heat_on {
            self.profiler.view = None;
            return;
        }
        let f = self.active_file();
        let Some(fh) = p.files.get(&f.path).filter(|_| f.is_doc()) else {
            self.profiler.view = None;
            return;
        };
        let stamp = (f.editor.buffer.id.0, f.editor.buffer.version(), self.profiler.current_id);
        if self.profiler.view.as_ref().is_some_and(|v| v.path == f.path && v.stamp == stamp) {
            return;
        }
        let t0 = Instant::now();
        let map = match self.profiler.origins.get(&f.path) {
            Some(origin) => {
                // `sync_line_notes` (just before) hashed this buffer already
                // when the file has notes.
                let cur = self.line_notes.buffer_origin(&f.path, (stamp.0, stamp.1)).unwrap_or_else(|| Origin::from_buffer(&f.editor.buffer));
                if **origin == *cur { None } else { Some(origin.map_to(&cur)) }
            }
            None => None,
        };
        let lines = f.editor.buffer.line_count() as u32;
        let mut marks: Vec<HeatMark> = fh
            .lines
            .iter()
            .filter_map(|ls| {
                let line = match &map {
                    Some(m) => m.get(ls.line as usize).copied().flatten()?,
                    None => (ls.line < lines).then_some(ls.line)?,
                };
                let own = if ls.own_us > 0.0 { pd::heat(p.share(ls.own_us)) } else { -1.0 };
                let calls_share = p.share(ls.total_us - ls.own_us);
                let calls = if calls_share >= CALLS_MIN * 0.5 { pd::heat(calls_share) } else { -1.0 };
                (own >= 0.0 || calls >= 0.0).then_some(HeatMark { line, own, calls })
            })
            .collect();
        marks.sort_by_key(|m| m.line);
        self.profiler.view = Some(HeatView { path: f.path.clone(), stamp, marks });
        if self.perf.is_some() {
            self.profiler.sync_us.push(t0.elapsed().as_micros() as u32);
        }
    }

    /// The heat to draw on the active editor.
    pub(crate) fn profile_heat_view(&self) -> Option<&HeatView> {
        self.profiler.view.as_ref().filter(|v| v.path == self.active_file().path)
    }

    /// The run buttons above the active file, if it is runnable.
    pub(crate) fn profile_run_bar(&self) -> Option<RunBar> {
        let f = self.active_file();
        if f.untitled || !f.is_doc() {
            return None;
        }
        let e = ext_of(&f.path);
        runnable_ext(&e).then(|| RunBar { profilable: profilable_ext(&e), busy: self.profiler.run.is_some() || self.profiler.loading })
    }

    // ------------------------------------------------------------ controls

    pub(crate) fn profile_clear(&mut self) {
        if self.profiler.current.is_none() && self.profiler.previous.is_none() {
            self.toast(ToastKind::Info, "No profile to clear");
            return;
        }
        self.profiler.current = None;
        self.profiler.previous = None;
        self.profiler.compare = None;
        self.profiler.view = None;
        self.profiler.origins.clear();
        self.profiler.rows.clear();
        self.profiler.changed.clear();
        self.profiler.selected = None;
        self.line_notes.clear_notes(NoteSource::Profile);
        self.request_redraw();
    }

    pub(crate) fn profile_toggle_heat(&mut self) {
        if self.profiler.current.is_none() {
            self.toast(ToastKind::Info, "No profile loaded: Run with Profiler (⌃⌘R) first");
            return;
        }
        self.profiler.heat_on = !self.profiler.heat_on;
        self.profile_apply_notes();
    }

    pub(crate) fn profile_show_hot_spots(&mut self) {
        self.bottom_tab = BottomTab::HotSpots;
        self.terminal_visible = true;
        self.terminal_focused = false;
        self.request_redraw();
    }

    /// A file was saved or changed on disk: a profile of it is stale.
    pub(crate) fn profile_file_changed(&mut self, path: &Path) {
        if self.profiler.current.as_ref().is_some_and(|p| p.files.contains_key(path)) && self.profiler.changed.insert(path.to_path_buf()) {
            self.request_redraw();
        }
    }

    pub(crate) fn profile_click(&mut self, hit: ProfHit) {
        match hit {
            ProfHit::Row(i) => self.profile_row_clicked(i as usize),
            ProfHit::Mode(m) => {
                self.profiler.mode = Some(m);
                self.profiler.scroll = 0;
                self.profiler.selected = None;
                self.profile_rebuild_rows();
            }
            ProfHit::ToggleHeat => self.profile_toggle_heat(),
            ProfHit::Clear => self.profile_clear(),
            ProfHit::Rerun => match self.profiler.last.clone().or_else(|| self.profiler.current.as_ref().and_then(|p| p.target.clone())) {
                Some(f) => self.profile_run_file(f),
                None => self.profile_run_active(),
            },
            // ⌥-click: ask for the arguments first.
            ProfHit::RunFile if self.modifiers.alt_key() => self.run_args_prompt(false),
            ProfHit::RunProfiled if self.modifiers.alt_key() => self.run_args_prompt(true),
            ProfHit::RunFile => self.run_command(crate::commands::Command::Run),
            ProfHit::RunProfiled => self.profile_run_active(),
        }
        self.request_redraw();
    }

    fn profile_row_clicked(&mut self, i: usize) {
        let Some(row) = self.profiler.rows.get(i).cloned() else { return };
        if let Some(g) = row.group.clone() {
            if !self.profiler.expanded.remove(&g) {
                self.profiler.expanded.insert(g);
            }
            self.profile_rebuild_rows();
            return;
        }
        let Some(path) = row.path.clone() else { return };
        self.profiler.selected = Some(i);
        self.open_file(path.clone());
        if self.active_file().path != path {
            return;
        }
        // Where that line is now, if the file was edited since.
        let line = match self.profiler.origins.get(&path) {
            Some(o) => o.map_to(&Origin::from_buffer(&self.active_file().editor.buffer)).get(row.line as usize).copied().flatten().unwrap_or(row.line),
            None => row.line,
        };
        self.goto_line_col(line, 0);
        self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
        self.focus_editor();
        self.request_redraw();
    }

    /// Wheel over the Hot Spots list.
    pub(crate) fn profile_wheel(&mut self, delta: winit::event::MouseScrollDelta) -> bool {
        if !(self.terminal_visible && self.bottom_tab == BottomTab::HotSpots) {
            return false;
        }
        let Some((mx, my)) = self.mouse_pos else { return false };
        if !self.is_in_terminal_panel(mx, my) {
            return false;
        }
        let lines = match delta {
            winit::event::MouseScrollDelta::LineDelta(_, dy) => (dy.round() as i32) * 3,
            winit::event::MouseScrollDelta::PixelDelta(p) => self.scroll.add_pixels(p.y as f32),
        };
        let n = self.profiler.rows.len();
        self.profiler.scroll = (self.profiler.scroll as i64 - lines as i64).clamp(0, n.saturating_sub(1) as i64) as usize;
        self.request_redraw();
        true
    }

    // ------------------------------------------------------------ Hot Spots

    /// Lay out the list's rows (on load and when the mode or a group's
    /// state changes).
    pub(crate) fn profile_rebuild_rows(&mut self) {
        let Some(p) = self.profiler.current.clone() else {
            self.profiler.rows.clear();
            return;
        };
        let cmp = self.profiler.compare.as_ref();
        let root = self.workspace_root.clone();
        let loc = |path: &Path, line: Option<u32>| -> String {
            let rel = path.strip_prefix(&root).unwrap_or(path).display().to_string();
            match line {
                Some(l) => format!("{rel}:{}", l + 1),
                None => rel,
            }
        };
        let mut rows: Vec<HotRow> = Vec::new();
        // Bars share one scale, libraries included.
        let lib_max = p.groups.iter().filter(|g| g.name != pd::PROFILER_GROUP).map(|g| g.self_us).fold(0.0, f64::max);
        match self.profiler.mode() {
            HotMode::Lines => {
                let max = p.top_lines.first().and_then(|(path, l)| p.line(path, *l)).map(|s| s.own_us).unwrap_or(1.0).max(lib_max).max(1.0);
                for (path, l) in p.top_lines.iter().take(MAX_LINE_ROWS) {
                    let Some(ls) = p.line(path, *l) else { continue };
                    let code = p.line_text(path, *l).map(|t| t.trim().to_string()).unwrap_or_default();
                    let func = ls.func.map(|f| p.func_name(f).to_string());
                    let detail = match func {
                        Some(f) if !matches!(f.as_str(), "<module>" | "(top level)" | "(module)") => format!("in {f}"),
                        _ => String::new(),
                    };
                    rows.push(HotRow {
                        kind: RowKind::Line,
                        label: code,
                        detail,
                        time: pd::fmt_time(ls.own_us, ls.own_n),
                        share: pd::fmt_share(p.share(ls.own_us), ls.own_n),
                        frac: (ls.own_us / max) as f32,
                        heat: pd::heat(p.share(ls.own_us)),
                        change: Some(match cmp.and_then(|c| c.lines.get(&(path.clone(), *l))) {
                            Some(prev) => pd::fmt_change(*prev, (ls.own_us, ls.own_n)),
                            None if cmp.is_some() => ("new".into(), Trend::Slower),
                            None => (String::new(), Trend::Same),
                        })
                        .filter(|c| !c.0.is_empty()),
                        loc: loc(path, Some(*l)),
                        path: Some(path.clone()),
                        line: *l,
                        group: None,
                    });
                }
            }
            HotMode::Functions => {
                let max = p.top_funcs.first().map(|&f| p.funcs[f as usize].total_us).unwrap_or(1.0).max(lib_max).max(1.0);
                for &f in p.top_funcs.iter().take(MAX_LINE_ROWS) {
                    let fs = &p.funcs[f as usize];
                    let Some(path) = fs.path.clone() else { continue };
                    rows.push(HotRow {
                        kind: RowKind::Func,
                        label: fs.key.func.clone(),
                        detail: format!("own {}", pd::fmt_time(fs.own_us, fs.own_n)),
                        time: pd::fmt_time(fs.total_us, fs.total_n),
                        share: pd::fmt_share(p.share(fs.total_us), fs.total_n),
                        frac: (fs.total_us / max) as f32,
                        heat: pd::heat(p.share(fs.total_us)),
                        change: match cmp.map(|c| c.funcs.get(&f)) {
                            Some(Some(prev)) => Some(pd::fmt_change(*prev, (fs.total_us, fs.total_n))),
                            Some(None) => Some(("new".into(), Trend::Slower)),
                            None => None,
                        },
                        loc: loc(&path, fs.key.def_line),
                        line: fs.key.def_line.unwrap_or(0),
                        path: Some(path),
                        group: None,
                    });
                }
            }
        }
        // Libraries and the runtime: one collapsed row each, below.
        let mut groups: Vec<u32> = (0..p.groups.len() as u32).filter(|&g| p.groups[g as usize].self_us > 0.0 && p.groups[g as usize].name != pd::PROFILER_GROUP).collect();
        groups.sort_by(|a, b| p.groups[*b as usize].self_us.total_cmp(&p.groups[*a as usize].self_us));
        if !groups.is_empty() {
            let lib_total: f64 = groups.iter().map(|&g| p.groups[g as usize].self_us).sum();
            rows.push(HotRow {
                kind: RowKind::Section,
                label: "Libraries and runtime".into(),
                detail: "time inside them — already counted on your lines that called them".into(),
                time: pd::fmt_dur(lib_total, 2),
                share: pd::fmt_share(p.share(lib_total), 100.0),
                frac: 0.0,
                heat: 0.0,
                change: None,
                loc: String::new(),
                path: None,
                line: 0,
                group: None,
            });
            let max = match self.profiler.mode() {
                HotMode::Lines => p.top_lines.first().and_then(|(path, l)| p.line(path, *l)).map(|s| s.own_us),
                HotMode::Functions => p.top_funcs.first().map(|&f| p.funcs[f as usize].total_us),
            }
            .unwrap_or(0.0)
            .max(lib_max)
            .max(1.0);
            for g in groups {
                let lg = &p.groups[g as usize];
                let open = self.profiler.expanded.contains(&lg.name);
                rows.push(HotRow {
                    kind: RowKind::Group { open },
                    label: lg.name.clone(),
                    detail: format!("{} function{}", lg.funcs.len(), if lg.funcs.len() == 1 { "" } else { "s" }),
                    time: pd::fmt_time(lg.self_us, lg.self_n),
                    share: pd::fmt_share(p.share(lg.self_us), lg.self_n),
                    frac: (lg.self_us / max) as f32,
                    heat: pd::heat(p.share(lg.self_us)),
                    change: cmp.and_then(|c| c.groups.get(&g)).map(|prev| pd::fmt_change(*prev, (lg.self_us, lg.self_n))),
                    loc: String::new(),
                    path: None,
                    line: 0,
                    group: Some(lg.name.clone()),
                });
                if open {
                    for &f in lg.funcs.iter().take(25) {
                        let fs = &p.funcs[f as usize];
                        let file = PathBuf::from(&fs.key.file);
                        let on_disk = file.is_absolute();
                        rows.push(HotRow {
                            kind: RowKind::LibFunc,
                            label: fs.key.func.clone(),
                            detail: String::new(),
                            time: pd::fmt_time(fs.self_us, fs.self_n),
                            share: pd::fmt_share(p.share(fs.self_us), fs.self_n),
                            frac: (fs.self_us / max) as f32,
                            heat: pd::heat(p.share(fs.self_us)),
                            change: None,
                            loc: if on_disk { format!("{}{}", file.file_name().and_then(|n| n.to_str()).unwrap_or(""), fs.key.def_line.map(|l| format!(":{}", l + 1)).unwrap_or_default()) } else { fs.key.file.clone() },
                            path: on_disk.then_some(file),
                            line: fs.key.def_line.unwrap_or(0),
                            group: None,
                        });
                    }
                }
            }
        }
        for n in &p.notes {
            rows.push(HotRow { kind: RowKind::Note, label: n.clone(), detail: String::new(), time: String::new(), share: String::new(), frac: 0.0, heat: 0.0, change: None, loc: String::new(), path: None, line: 0, group: None });
        }
        self.profiler.rows = rows;
        self.profiler.scroll = self.profiler.scroll.min(self.profiler.rows.len().saturating_sub(1));
    }

    /// One line about the run, for the list's header.
    fn profile_summary(&self) -> String {
        let Some(p) = self.profiler.current.as_ref() else { return String::new() };
        let mut s = format!("{} · ran {} · {} samples", p.command, pd::fmt_dur(p.wall_us, 3), p.busy_n.round());
        if p.rate_hz >= 1.0 {
            let hz = p.rate_hz;
            s.push_str(&if hz >= 950.0 { format!(" at {:.1} kHz", hz / 1000.0) } else { format!(" at {:.0} Hz", (hz / 10.0).round() * 10.0) });
        }
        if p.when_ms > 0 {
            s.push_str(&format!(" · {}", crate::timeline::fmt_when(p.when_ms, now_ms())));
        }
        if let Some(c) = p.exit_code.filter(|&c| c != 0) {
            s.push_str(&format!(" · exit {c}"));
        }
        if p.launchers > 0 {
            s.push_str(&format!(" · {} launcher process{} left out", p.launchers, if p.launchers == 1 { "" } else { "es" }));
        }
        s
    }

    /// What the Hot Spots tab's header shows (only while it shows).
    pub(crate) fn hot_spots_parts(&self) -> Option<HotSpotsParts> {
        if !(self.terminal_visible && self.bottom_tab == BottomTab::HotSpots) {
            return None;
        }
        let mut stale: Vec<PathBuf> = Vec::new();
        if let Some(p) = self.profiler.current.as_ref() {
            for path in p.files.keys() {
                let dirty = self.files.iter().any(|f| &f.path == path && f.editor.buffer.is_modified());
                if dirty || self.profiler.changed.contains(path) {
                    stale.push(path.clone());
                }
            }
        }
        let change = self.profiler.compare.as_ref().map(|c| pd::fmt_change((c.wall.0, 1e6), (c.wall.1, 1e6)));
        Some(HotSpotsParts { summary: self.profile_summary(), change, stale })
    }

    // ------------------------------------------------------------ harness

    /// Test hooks: `profile:run`, `profile:clear`, `profile:heat`,
    /// `profile:mode:lines|funcs`, `profile:row:N` (click row N, 0-based),
    /// `profile:list` (show Hot Spots), `profile:load:DIR:python|node|bun`
    /// (load a run's output folder as if that run just ended).
    pub(crate) fn profile_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "run" => self.profile_run_active(),
            "clear" => self.profile_clear(),
            "heat" => self.profile_toggle_heat(),
            "list" => {
                self.bottom_tab = BottomTab::HotSpots;
                self.terminal_visible = true;
            }
            "mode" => self.profile_click(ProfHit::Mode(if arg.starts_with('f') { HotMode::Functions } else { HotMode::Lines })),
            "row" => self.profile_click(ProfHit::Row(arg.parse().unwrap_or(0))),
            "load" => {
                let (dir, rt) = arg.rsplit_once(':').unwrap_or((arg, "python"));
                let runtime = match rt {
                    "node" => Runtime::Node,
                    "bun" => Runtime::Bun,
                    _ => Runtime::Python,
                };
                self.profiler.seq += 1;
                let id = self.profiler.seq;
                let result = load_run(Path::new(dir), runtime).map(|mut p| {
                    p.command = format!("{} (loaded)", runtime.label());
                    Arc::new(p)
                });
                self.profile_loaded(Box::new(Loaded { id, result }));
            }
            _ => eprintln!("SCRIPT ! unknown profile hook {rest:?}"),
        }
        self.request_redraw();
    }

    pub(crate) fn profile_state_lines(&self) -> Vec<String> {
        let pr = &self.profiler;
        if pr.current.is_none() && pr.run.is_none() && pr.message.is_none() && !pr.loading {
            return Vec::new();
        }
        let rel = |p: &Path| p.strip_prefix(&self.workspace_root).unwrap_or(p).display().to_string();
        let mut out = vec![format!(
            "STATE profile: run={} loading={} loaded={} heat={} mode={:?} rows={} scroll={} selected={:?} notes={} compare={} message={:?} failed={:?}",
            pr.run.as_ref().map(|r| format!("{:?}({} seen_running={})", r.runtime, r.label, r.seen_running)).unwrap_or_else(|| "none".into()),
            pr.loading,
            pr.current.is_some(),
            if pr.heat_on { "on" } else { "off" },
            pr.mode(),
            pr.rows.len(),
            pr.scroll,
            pr.selected,
            self.line_notes.count(NoteSource::Profile),
            pr.compare.is_some(),
            pr.message,
            pr.failed,
        )];
        if let Some(p) = pr.current.as_ref() {
            out.push(format!(
                "STATE profile-run: runtime={} command={:?} wall_ms={:.0} busy_ms={:.0} samples={} rate_hz={:.0} processes={} launchers={} exit={:?} idle_ms={:.0}",
                p.runtime.label(),
                p.command,
                p.wall_us / 1000.0,
                p.busy_us / 1000.0,
                p.busy_n.round(),
                p.rate_hz,
                p.processes,
                p.launchers,
                p.exit_code,
                p.idle_us / 1000.0
            ));
            for (path, fh) in &p.files {
                let mut hot: Vec<&pd::LineStat> = fh.lines.iter().filter(|l| l.own_us > 0.0 || l.total_us > l.own_us).collect();
                hot.sort_by(|a, b| b.own_us.total_cmp(&a.own_us).then(b.total_us.total_cmp(&a.total_us)));
                let lines: Vec<String> = hot
                    .iter()
                    .take(8)
                    .map(|l| format!("{}:own={:.0}ms/{:.1}%,total={:.0}ms/{:.1}%", l.line + 1, l.own_us / 1000.0, p.share(l.own_us) * 100.0, l.total_us / 1000.0, p.share(l.total_us) * 100.0))
                    .collect();
                let funcs: Vec<String> = fh
                    .funcs
                    .iter()
                    .map(|&f| &p.funcs[f as usize])
                    .filter(|f| f.total_us > 0.0 && !f.key.is_module_level())
                    .map(|f| format!("{}@{}:total={:.0}ms/{:.1}%,own={:.0}ms", f.key.func, f.key.def_line.map(|l| l + 1).unwrap_or(0), f.total_us / 1000.0, p.share(f.total_us) * 100.0, f.own_us / 1000.0))
                    .collect();
                out.push(format!("STATE profile-file: {} own={:.0}ms lines=[{}] funcs=[{}]", rel(path), fh.own_us / 1000.0, lines.join(" "), funcs.join(" ")));
            }
            let groups: Vec<String> = p.groups.iter().filter(|g| g.self_us > 0.0).map(|g| format!("{}={:.0}ms", g.name, g.self_us / 1000.0)).collect();
            out.push(format!("STATE profile-libs: [{}]", groups.join(", ")));
        }
        if let Some(v) = self.profile_heat_view() {
            let marks: Vec<String> = v.marks.iter().take(12).map(|m| format!("{}:{:.2}/{:.2}", m.line + 1, m.own, m.calls)).collect();
            out.push(format!("STATE profile-heat: file={} marks={} [{}]", rel(&v.path), v.marks.len(), marks.join(" ")));
        }
        if !pr.sync_us.is_empty() {
            let mut v = pr.sync_us.clone();
            v.sort_unstable();
            out.push(format!("STATE profile-perf: heat re-maps={} p50={}us p95={}us max={}us", v.len(), v[v.len() / 2], v[(v.len() - 1) * 95 / 100], v[v.len() - 1]));
        }
        if !self.line_notes.sync_us.is_empty() {
            let mut v = self.line_notes.sync_us.clone();
            v.sort_unstable();
            out.push(format!("STATE profile-perf: note syncs={} p50={}us p95={}us max={}us", v.len(), v[v.len() / 2], v[(v.len() - 1) * 95 / 100], v[v.len() - 1]));
        }
        for (i, r) in pr.rows.iter().take(14).enumerate() {
            out.push(format!("STATE profile-row {i}: {:?} {:?} {} {} {} {:?} {}", r.kind, r.label, r.time, r.share, r.loc, r.change.as_ref().map(|c| c.0.as_str()).unwrap_or(""), r.detail));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiled_commands_per_language() {
        let d = std::env::temp_dir().join(format!("ide2-prof-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("bunapp")).unwrap();
        std::fs::write(d.join("a.py"), "print(1)\n").unwrap();
        std::fs::write(d.join("a.js"), "1\n").unwrap();
        std::fs::write(d.join("a.rs"), "fn main(){}\n").unwrap();
        std::fs::write(d.join("bunapp/package.json"), "{}").unwrap();
        std::fs::write(d.join("bunapp/bun.lock"), "").unwrap();
        std::fs::write(d.join("bunapp/b.ts"), "1\n").unwrap();
        let (dir, script, hook) = (Path::new("/c/runs/1"), Path::new("/c/ide2_profile.py"), Path::new("/c/hook.cjs"));
        let (_, line, _, rt) = profiled_command(&d, &d.join("a.py"), dir, script, hook).unwrap();
        assert_eq!(rt, Runtime::Python);
        assert!(line.contains("/c/ide2_profile.py /c/runs/1 ") && line.ends_with("a.py"), "{line}");
        let (_, line, _, rt) = profiled_command(&d, &d.join("a.js"), dir, script, hook).unwrap();
        assert_eq!(rt, Runtime::Node);
        assert!(line.starts_with("IDE2_PROFILE_DIR=/c/runs/1 TSX_DISABLE_CACHE=1 NODE_OPTIONS='--require \"/c/hook.cjs\" --cpu-prof --cpu-prof-dir \"/c/runs/1\"' node "), "{line}");
        let (_, line, cwd, rt) = profiled_command(&d, &d.join("bunapp/b.ts"), dir, script, hook).unwrap();
        assert_eq!((rt, cwd), (Runtime::Bun, d.join("bunapp")));
        assert!(line.contains("bun --cpu-prof --cpu-prof-dir /c/runs/1 --preload /c/hook.cjs "), "{line}");
        let e = profiled_command(&d, &d.join("a.rs"), dir, script, hook).unwrap_err();
        assert!(e.starts_with("Profiling Rust"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn call_lines_are_found_by_name() {
        assert!(calls_on("  while (performance.now() < end) {", "now"));
        assert!(calls_on("    return burn(b);", "burn"));
        assert!(calls_on("total += ten();", "ten"));
        assert!(!calls_on("function ten(): number {", "ten"));
        assert!(!calls_on("  async ten() {", "ten"));
        assert!(!calls_on("  // ten() is slow", "ten"));
        assert!(!calls_on("  const often = 1;", "ten"));
        let text = "function burn(b) {\n  const end = performance.now() + b;\n  while (performance.now() < end) {}\n}\nfunction ten() {\n  return burn(30);\n}\nten();\n";
        let mut hl = crate::syntax::SyntaxHighlighter::new();
        let key = |func: &str, def: Option<u32>| pd::FrameKey { file: "/p/a.js".into(), func: func.into(), def_line: def };
        assert_eq!(find_call(&mut hl, text, &key("burn", Some(0)), "now"), vec![1, 2]);
        assert_eq!(find_call(&mut hl, text, &key("ten", Some(4)), "burn"), vec![5]);
        assert_eq!(find_call(&mut hl, text, &key("(top level)", Some(0)), "ten"), vec![7]);
    }

    #[test]
    fn bun_definitions_are_found_from_positions() {
        let text = "function burn(ms: number) {\n  let x = 0;\n  while (x < ms) {\n    x += 1;\n  }\n  return x;\n}\nconst ten = () => burn(10);\n";
        let mut hl = crate::syntax::SyntaxHighlighter::new();
        let p = Path::new("/p/a.ts");
        assert_eq!(find_def(&mut hl, p, text, "burn", 3), Some(0));
        assert_eq!(find_def(&mut hl, p, text, "ten", 7), Some(7));
        assert_eq!(find_def(&mut hl, p, text, "(anonymous)", 3), None);
    }
}
