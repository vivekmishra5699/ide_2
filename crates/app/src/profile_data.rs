//! Profiles: what a profiled run wrote — the Python sampler's JSON
//! (`assets/profiler/ide2_profile.py`), V8 and Bun `.cpuprofile`s — turned
//! into time per source line and per function for the heat map and the Hot
//! Spots list. Pure functions; running programs and reading their output is
//! `profiler.rs`.
//!
//! Terms:
//! * **own** time of a line or function: samples in which it is the
//!   innermost frame of the user's code — the line itself plus the library
//!   and runtime code it called (the line is what the user can change).
//! * **total** time: samples in which it is anywhere on the stack, so own
//!   time plus time in the user's functions it called.
//! * **busy** time: every sample except idle ones (Node's `(idle)`, Python
//!   threads other than the main one parked in the standard library). Shares
//!   are of busy time.
//! * **library** code: `node_modules`, `site-packages`, the Python standard
//!   library, runtime internals. Grouped by package; never gets lines.
//!
//! The parsers fill a `RawProfile` (stacks of `(function, line)` with a
//! weight); `aggregate` sums it; `compare` matches two runs' hot spots.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::source_map::SourceMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runtime {
    Python,
    Node,
    Bun,
}

impl Runtime {
    pub fn label(self) -> &'static str {
        match self {
            Runtime::Python => "Python",
            Runtime::Node => "Node.js",
            Runtime::Bun => "Bun",
        }
    }
}

/// A function as the profiler saw it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FrameKey {
    /// A file path, or the runtime's name for code that has none
    /// (`node:internal/…`, `<frozen os>`, `(garbage collector)`).
    pub file: String,
    pub func: String,
    /// 0-based line of its definition, when known.
    pub def_line: Option<u32>,
}

impl FrameKey {
    /// Code at the top level of a module (always ~100% total: not ranked).
    pub fn is_module_level(&self) -> bool {
        matches!(self.func.as_str(), "<module>" | "(top level)" | "(module)")
    }
}

pub struct RawSample {
    /// Root first: (frame, 0-based line running in it when known).
    pub stack: Vec<(u32, Option<u32>)>,
    pub us: f64,
    /// Samples this stands for (fractional when a V8 node's ticks are
    /// split over its lines).
    pub n: f64,
}

#[derive(Default)]
pub struct RawProfile {
    pub frames: Vec<FrameKey>,
    index: HashMap<FrameKey, u32>,
    pub samples: Vec<RawSample>,
    /// Longest process run, µs.
    pub wall_us: f64,
    pub idle_us: f64,
    /// Sampler wake-ups (all threads at once), for the rate.
    pub ticks: f64,
    pub processes: usize,
    /// Processes whose profile had none of the user's code (`npx`, tsx's
    /// launcher): left out.
    pub launchers: usize,
    pub exit_code: Option<i32>,
}

impl RawProfile {
    pub fn frame(&mut self, key: FrameKey) -> u32 {
        if let Some(&i) = self.index.get(&key) {
            return i;
        }
        let i = self.frames.len() as u32;
        self.frames.push(key.clone());
        self.index.insert(key, i);
        i
    }
}

/// Where a frame's code lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Home {
    User(PathBuf),
    /// A library or the runtime: the group it is shown under.
    Lib(String),
}

pub const PROFILER_GROUP: &str = "ide2 profiler";

/// User code or which library group, from a frame's file.
pub fn home_of(file: &str, runtime: Runtime) -> Home {
    let runtime_name = match runtime {
        Runtime::Python => "Python runtime",
        Runtime::Node => "Node.js internals",
        Runtime::Bun => "Bun internals",
    };
    if file.is_empty() || file.starts_with('(') || file.starts_with("node:") || file.starts_with("internal/") || file.starts_with("bun:") || file.starts_with("native ") {
        return Home::Lib(runtime_name.into());
    }
    if file.starts_with('<') {
        // `<frozen os>`, `<string>`.
        return Home::Lib(if file.starts_with("<frozen") { "Python standard library".into() } else { runtime_name.into() });
    }
    let f = file.replace('\\', "/");
    let name = f.rsplit('/').next().unwrap_or("");
    if name == "ide2_profile.py" || name == "ide2_profile_hook.cjs" {
        return Home::Lib(PROFILER_GROUP.into());
    }
    if let Some(i) = f.rfind("/node_modules/") {
        let rest = &f[i + "/node_modules/".len()..];
        let mut parts = rest.split('/');
        let first = parts.next().unwrap_or("");
        let pkg = if first.starts_with('@') { format!("{first}/{}", parts.next().unwrap_or("")) } else { first.to_string() };
        return Home::Lib(format!("{pkg} · node_modules"));
    }
    for marker in ["/site-packages/", "/dist-packages/"] {
        if let Some(i) = f.rfind(marker) {
            let rest = &f[i + marker.len()..];
            let first = rest.split('/').next().unwrap_or("");
            let pkg = first.trim_end_matches(".py");
            return Home::Lib(format!("{pkg} · site-packages"));
        }
    }
    // The standard library: `…/lib/python3.12/json/encoder.py`.
    if let Some(i) = f.find("/lib/python") {
        let rest = &f[i + "/lib/python".len()..];
        if rest.starts_with(|c: char| c.is_ascii_digit()) {
            return Home::Lib("Python standard library".into());
        }
    }
    if !f.starts_with('/') {
        return Home::Lib(runtime_name.into());
    }
    Home::User(PathBuf::from(file))
}

/// `p` with `.` and `..` resolved lexically.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A `file://` URL or plain path → a path (None for anything else).
pub fn url_to_file(url: &str) -> Option<PathBuf> {
    if let Some(rest) = url.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        return Some(PathBuf::from(crate::source_map::percent_decode(rest.split(['?', '#']).next().unwrap_or(""))));
    }
    url.starts_with('/').then(|| PathBuf::from(url))
}

/// A source map's `sources` entry, relative to the generated file it maps.
fn source_path(source: &str, generated: &Path) -> Option<PathBuf> {
    if let Some(p) = url_to_file(source) {
        return Some(normalize(&p));
    }
    if source.contains("://") || source.is_empty() {
        return None;
    }
    Some(normalize(&generated.parent().unwrap_or(Path::new("/")).join(source)))
}

/// Python functions that a thread sits in while it waits for work.
const PY_WAITS: &[&str] = &["wait", "_wait_for_tstate_lock", "get", "select", "poll", "acquire", "join", "sleep", "accept", "recv", "recv_into", "read", "readline", "readinto", "_worker", "run_forever", "_run_once", "control", "serve_forever"];

/// Add the Python sampler's output (`profile-<pid>.json`).
pub fn add_python(raw: &mut RawProfile, json: &str) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("Python profile is not JSON: {e}"))?;
    if v.get("format").and_then(|f| f.as_str()) != Some("ide2-python-profile") {
        return Err("not a Python profile".into());
    }
    let cwd = PathBuf::from(v.get("cwd").and_then(|c| c.as_str()).unwrap_or("/"));
    let mut ids = Vec::new();
    for f in v.get("frames").and_then(|f| f.as_array()).into_iter().flatten() {
        let file = f.get(0).and_then(|x| x.as_str()).unwrap_or("");
        let file = if file.starts_with('<') || file.starts_with('/') || file.is_empty() { file.to_string() } else { normalize(&cwd.join(file)).to_string_lossy().into_owned() };
        let file = if file.starts_with('/') { normalize(Path::new(&file)).to_string_lossy().into_owned() } else { file };
        let func = f.get(1).and_then(|x| x.as_str()).unwrap_or("?").to_string();
        let def_line = f.get(2).and_then(|x| x.as_u64()).filter(|&l| l > 0).map(|l| l as u32 - 1);
        ids.push(raw.frame(FrameKey { file, func, def_line }));
    }
    for s in v.get("samples").and_then(|s| s.as_array()).into_iter().flatten() {
        let us = s.get("us").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let n = s.get("count").and_then(|x| x.as_f64()).unwrap_or(1.0);
        let main = s.get("main").and_then(|x| x.as_bool()).unwrap_or(true);
        let mut stack = Vec::new();
        for e in s.get("stack").and_then(|x| x.as_array()).into_iter().flatten() {
            let Some(&fi) = e.get(0).and_then(|x| x.as_u64()).and_then(|i| ids.get(i as usize)) else { continue };
            let line = e.get(1).and_then(|x| x.as_u64()).filter(|&l| l > 0).map(|l| l as u32 - 1);
            stack.push((fi, line));
        }
        let Some(&(leaf, _)) = stack.last() else { continue };
        if !main {
            let k = &raw.frames[leaf as usize];
            let short = k.func.rsplit('.').next().unwrap_or("");
            if matches!(home_of(&k.file, Runtime::Python), Home::Lib(_)) && PY_WAITS.contains(&short) {
                raw.idle_us += us;
                continue;
            }
        }
        raw.samples.push(RawSample { stack, us, n });
    }
    raw.wall_us = raw.wall_us.max(v.get("duration_us").and_then(|x| x.as_f64()).unwrap_or(0.0));
    raw.ticks += v.get("ticks").and_then(|x| x.as_f64()).unwrap_or(0.0);
    raw.processes += 1;
    raw.exit_code = v.get("exit_code").and_then(|x| x.as_i64()).map(|c| c as i32);
    Ok(())
}

struct CpuNode {
    func: String,
    url: String,
    line: i64,
    col: i64,
    children: Vec<u64>,
    ticks: Vec<(u32, f64)>,
}

/// Add one `.cpuprofile` (V8's `--cpu-prof`, or Bun's). `maps` gives the
/// source map of a generated file, if it has one. Returns false when the
/// profile held none of the user's code (a launcher process), which is
/// then left out.
pub fn add_cpuprofile(raw: &mut RawProfile, json: &str, runtime: Runtime, maps: &mut dyn FnMut(&Path) -> Option<Arc<SourceMap>>) -> Result<bool, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("CPU profile is not JSON: {e}"))?;
    let mut nodes: Vec<(u64, CpuNode)> = Vec::new();
    for n in v.get("nodes").and_then(|n| n.as_array()).ok_or("CPU profile has no nodes")? {
        let id = n.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
        let cf = n.get("callFrame");
        let s = |k: &str| cf.and_then(|c| c.get(k)).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let i = |k: &str| cf.and_then(|c| c.get(k)).and_then(|x| x.as_i64()).unwrap_or(-1);
        let children = n.get("children").and_then(|c| c.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
        let ticks = n
            .get("positionTicks")
            .and_then(|p| p.as_array())
            .map(|a| a.iter().filter_map(|t| Some((t.get("line")?.as_u64()? as u32, t.get("ticks")?.as_f64()?))).collect())
            .unwrap_or_default();
        nodes.push((id, CpuNode { func: s("functionName"), url: s("url"), line: i("lineNumber"), col: i("columnNumber"), children, ticks }));
    }
    let at: HashMap<u64, usize> = nodes.iter().enumerate().map(|(k, (id, _))| (*id, k)).collect();
    let mut parent: Vec<Option<usize>> = vec![None; nodes.len()];
    for (k, (_, n)) in nodes.iter().enumerate() {
        for c in &n.children {
            if let Some(&ci) = at.get(c) {
                parent[ci] = Some(k);
            }
        }
    }
    // Time per sample: until the next one (the last gets the typical
    // gap). A gap far longer than the sampling interval is time nothing
    // ran: it counts as idle, not as the sample before it. V8 samples
    // `(idle)` itself, so its gaps are regular; Bun samples nothing while
    // idle, so a short burst of work after a pause shows only as a long
    // gap — capped at twice the 1 ms interval it is run with.
    let samples: Vec<u64> = v.get("samples").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
    let deltas: Vec<f64> = v.get("timeDeltas").and_then(|s| s.as_array()).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0).max(0.0)).collect()).unwrap_or_default();
    let start = v.get("startTime").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let end = v.get("endTime").and_then(|x| x.as_f64()).unwrap_or(start);
    let span = (end - start).max(0.0);
    let typical = {
        let mut d: Vec<f64> = deltas.iter().copied().filter(|&d| d > 0.0).collect();
        d.sort_by(f64::total_cmp);
        d.get(d.len() / 2).copied().unwrap_or(if samples.is_empty() { 0.0 } else { span / samples.len() as f64 })
    };
    let cap = if runtime == Runtime::Bun { 2000.0 } else { typical * 4.0 };
    let mut gaps = 0.0;
    let mut self_us = vec![0.0f64; nodes.len()];
    let mut self_n = vec![0.0f64; nodes.len()];
    for (k, id) in samples.iter().enumerate() {
        let Some(&ni) = at.get(id) else { continue };
        let d = deltas.get(k + 1).copied().unwrap_or(typical);
        let w = d.min(cap);
        gaps += d - w;
        self_us[ni] += w;
        self_n[ni] += 1.0;
    }
    // Each node as a frame (and, for V8, the map its lines go through).
    struct Framed {
        frame: Option<u32>,
        /// Bun: the line the frame was at (every frame has one).
        pos: Option<u32>,
        map: Option<(Arc<SourceMap>, PathBuf)>,
    }
    let mut framed: Vec<Framed> = Vec::with_capacity(nodes.len());
    let mut new_frames: Vec<FrameKey> = Vec::new();
    for (_, n) in &nodes {
        if n.func == "(root)" || n.func == "(idle)" {
            framed.push(Framed { frame: None, pos: None, map: None });
            continue;
        }
        let path = url_to_file(&n.url).map(|p| normalize(&p));
        let mut key = FrameKey { file: path.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| n.url.clone()), func: n.func.clone(), def_line: None };
        let mut map = None;
        let mut pos = None;
        match runtime {
            Runtime::Bun => {
                // Bun numbers lines from 1 and gives where the frame *is*,
                // not where its function starts.
                pos = (n.line > 0).then(|| n.line as u32 - 1);
                if key.func.is_empty() {
                    key.func = "(anonymous)".into();
                }
            }
            _ => {
                key.def_line = (n.line >= 0).then_some(n.line as u32);
                if let Some(p) = path.as_ref() {
                    if let Some(m) = maps(p) {
                        if let Some((src, l, _)) = m.lookup(n.line.max(0) as u32, n.col.max(0) as u32) {
                            if let Some(sp) = m.sources.get(src as usize).and_then(|s| source_path(s, p)) {
                                key.file = sp.to_string_lossy().into_owned();
                                key.def_line = Some(l);
                            }
                        }
                        map = Some((m, p.clone()));
                    }
                }
                if key.func.is_empty() {
                    // A module's code (CommonJS wraps it in a function).
                    let top = (n.line <= 0 && n.col <= 0) || (map.is_some() && key.def_line == Some(0));
                    key.func = if top { "(top level)".into() } else { "(anonymous)".into() };
                }
            }
        }
        new_frames.push(key);
        framed.push(Framed { frame: Some(new_frames.len() as u32 - 1), pos, map });
    }
    // Stacks per node that ran, in local frame numbers.
    let mut out: Vec<RawSample> = Vec::new();
    let mut idle = 0.0;
    for k in 0..nodes.len() {
        if self_n[k] == 0.0 {
            continue;
        }
        if nodes[k].1.func == "(idle)" {
            idle += self_us[k];
            continue;
        }
        let mut chain = Vec::new();
        let mut c = Some(k);
        while let Some(i) = c {
            if let Some(f) = framed[i].frame {
                chain.push((i, f));
            }
            c = parent[i];
        }
        chain.reverse();
        if chain.is_empty() {
            continue;
        }
        let stack: Vec<(u32, Option<u32>)> = chain.iter().map(|&(i, f)| (f, framed[i].pos)).collect();
        let node = &nodes[k].1;
        if runtime == Runtime::Bun || node.ticks.is_empty() {
            out.push(RawSample { stack, us: self_us[k], n: self_n[k] });
            continue;
        }
        // V8: the node's ticks per (generated, 1-based) line.
        let total: f64 = node.ticks.iter().map(|t| t.1).sum();
        if total <= 0.0 {
            out.push(RawSample { stack, us: self_us[k], n: self_n[k] });
            continue;
        }
        let leaf_file = new_frames[stack.last().unwrap().0 as usize].file.clone();
        let mut per_line: BTreeMap<Option<u32>, f64> = BTreeMap::new();
        for &(l, t) in &node.ticks {
            let gl = l.saturating_sub(1);
            let line = match &framed[k].map {
                Some((m, generated)) => m.line_origin(gl).and_then(|(src, ol)| {
                    let sp = m.sources.get(src as usize).and_then(|s| source_path(s, generated))?;
                    (sp.to_string_lossy() == leaf_file.as_str()).then_some(ol)
                }),
                None => Some(gl),
            };
            *per_line.entry(line).or_default() += t;
        }
        for (line, t) in per_line {
            let mut st = stack.clone();
            st.last_mut().unwrap().1 = line;
            out.push(RawSample { stack: st, us: self_us[k] * t / total, n: self_n[k] * t / total });
        }
    }
    raw.processes += 1;
    let user = out.iter().any(|s| s.stack.iter().any(|&(f, _)| matches!(home_of(&new_frames[f as usize].file, runtime), Home::User(_))));
    if !user {
        raw.launchers += 1;
        return Ok(false);
    }
    let ids: Vec<u32> = new_frames.into_iter().map(|k| raw.frame(k)).collect();
    for mut s in out {
        for e in &mut s.stack {
            e.0 = ids[e.0 as usize];
        }
        raw.samples.push(s);
    }
    raw.idle_us += idle + gaps;
    raw.wall_us = raw.wall_us.max(span);
    raw.ticks += samples.len() as f64;
    Ok(true)
}

/// V8 gives no call lines: a frame of the user's code that called
/// something has no line. `find(caller, callee name)` lists the lines of
/// the caller (a function, or a module's top level) that call the callee by
/// name. One line: the frame gets it. Several: the one where the caller
/// itself spent (nearly) all its own time among them, if there is one.
/// So time in built-ins and in calls lands on lines. Returns how many
/// stack entries got a line.
pub fn infer_call_lines(raw: &mut RawProfile, runtime: Runtime, find: &mut dyn FnMut(&FrameKey, &str) -> Vec<u32>) -> usize {
    let user: Vec<bool> = raw.frames.iter().map(|f| matches!(home_of(&f.file, runtime), Home::User(_))).collect();
    // Each frame's own time per line (from its ticks).
    let mut own: HashMap<(u32, u32), f64> = HashMap::new();
    for s in &raw.samples {
        if let Some(&(f, Some(l))) = s.stack.last() {
            *own.entry((f, l)).or_default() += s.us;
        }
    }
    let frames = &raw.frames;
    let mut memo: HashMap<(u32, u32), Option<u32>> = HashMap::new();
    let mut n = 0;
    for s in raw.samples.iter_mut() {
        for i in 0..s.stack.len().saturating_sub(1) {
            let (f, line) = s.stack[i];
            if line.is_some() || !user[f as usize] {
                continue;
            }
            let callee = s.stack[i + 1].0;
            let got = *memo.entry((f, callee)).or_insert_with(|| {
                let (fk, ck) = (&frames[f as usize], &frames[callee as usize]);
                let name = ck.func.rsplit('.').next().unwrap_or("");
                if name.is_empty() || name.starts_with('(') || !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                    return None;
                }
                if fk.def_line.is_none() && !fk.is_module_level() {
                    return None;
                }
                let lines = find(fk, name);
                if lines.len() <= 1 {
                    return lines.first().copied();
                }
                let w: Vec<f64> = lines.iter().map(|&l| own.get(&(f, l)).copied().unwrap_or(0.0)).collect();
                let sum: f64 = w.iter().sum();
                let (best, &top) = w.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
                (sum > 0.0 && top >= 0.75 * sum).then_some(lines[best])
            });
            if let Some(l) = got {
                s.stack[i].1 = Some(l);
                n += 1;
            }
        }
    }
    n
}

/// Frames of the user's code without a definition line (Bun gives none):
/// ask `find(file, function, first line seen in it)` for one.
pub fn resolve_def_lines(raw: &mut RawProfile, runtime: Runtime, find: &mut dyn FnMut(&Path, &str, u32) -> Option<u32>) {
    let mut first: HashMap<u32, u32> = HashMap::new();
    for s in &raw.samples {
        for &(f, l) in &s.stack {
            if let Some(l) = l {
                let e = first.entry(f).or_insert(l);
                *e = (*e).min(l);
            }
        }
    }
    for (i, k) in raw.frames.iter_mut().enumerate() {
        if k.def_line.is_some() || k.is_module_level() {
            continue;
        }
        let Home::User(p) = home_of(&k.file, runtime) else { continue };
        if let Some(&l) = first.get(&(i as u32)) {
            k.def_line = find(&p, &k.func, l);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LineStat {
    /// 0-based, in the text the program ran.
    pub line: u32,
    /// The function it is in.
    pub func: Option<u32>,
    pub own_us: f64,
    pub own_n: f64,
    /// Part of `own` spent in library / runtime code the line called.
    pub lib_us: f64,
    pub total_us: f64,
    pub total_n: f64,
    /// The user's functions this line called: (function, µs).
    pub calls: Vec<(u32, f64)>,
    /// Library groups this line called into: (group, µs).
    pub libs: Vec<(u32, f64)>,
}

#[derive(Clone, Debug)]
pub struct FuncStat {
    pub key: FrameKey,
    /// The file, for the user's code.
    pub path: Option<PathBuf>,
    /// The library group otherwise.
    pub group: Option<u32>,
    pub own_us: f64,
    pub own_n: f64,
    pub lib_us: f64,
    pub total_us: f64,
    pub total_n: f64,
    /// As the innermost frame of all (library functions' time).
    pub self_us: f64,
    pub self_n: f64,
    /// The user's functions calling it / it calls: (function, µs).
    pub callers: Vec<(u32, f64)>,
    pub callees: Vec<(u32, f64)>,
}

#[derive(Clone, Debug, Default)]
pub struct FileHeat {
    /// By line.
    pub lines: Vec<LineStat>,
    pub own_us: f64,
    /// Its functions (indices into `Profile::funcs`), by definition line.
    pub funcs: Vec<u32>,
}

impl FileHeat {
    pub fn line(&self, l: u32) -> Option<&LineStat> {
        self.lines.binary_search_by_key(&l, |s| s.line).ok().map(|i| &self.lines[i])
    }
}

#[derive(Clone, Debug)]
pub struct LibGroup {
    pub name: String,
    /// Time inside it (it is the innermost frame).
    pub self_us: f64,
    pub self_n: f64,
    /// Its functions, most time first.
    pub funcs: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub runtime: Runtime,
    pub wall_us: f64,
    pub busy_us: f64,
    pub busy_n: f64,
    pub idle_us: f64,
    /// Samples per second (per thread).
    pub rate_hz: f64,
    pub processes: usize,
    pub launchers: usize,
    pub exit_code: Option<i32>,
    /// Caveats about this profile's data, shown in the list.
    pub notes: Vec<String>,
    /// The user's files.
    pub files: BTreeMap<PathBuf, FileHeat>,
    pub funcs: Vec<FuncStat>,
    pub groups: Vec<LibGroup>,
    /// The user's lines, most own time first.
    pub top_lines: Vec<(PathBuf, u32)>,
    /// The user's functions (not module level), most total time first.
    pub top_funcs: Vec<u32>,
    // Set by the app.
    /// What ran (`python split.py`).
    pub command: String,
    pub target: Option<PathBuf>,
    /// When the run started (ms since the epoch).
    pub when_ms: i64,
    /// The text each file had when the profile was loaded.
    pub texts: HashMap<PathBuf, Arc<str>>,
}

impl Profile {
    pub fn share(&self, us: f64) -> f64 {
        if self.busy_us > 0.0 { us / self.busy_us } else { 0.0 }
    }

    pub fn line(&self, path: &Path, l: u32) -> Option<&LineStat> {
        self.files.get(path)?.line(l)
    }

    /// `burn` / `Foo.bar`, for lists.
    pub fn func_name(&self, f: u32) -> &str {
        self.funcs.get(f as usize).map(|s| s.key.func.as_str()).unwrap_or("?")
    }

    /// Text of line `l` of `path` as the program ran it.
    pub fn line_text(&self, path: &Path, l: u32) -> Option<&str> {
        self.texts.get(path)?.split('\n').nth(l as usize).map(|t| t.trim_end_matches('\r'))
    }
}

fn add_to(v: &mut Vec<(u32, f64)>, k: u32, w: f64) {
    match v.iter_mut().find(|e| e.0 == k) {
        Some(e) => e.1 += w,
        None => v.push((k, w)),
    }
}

/// Sum the samples into lines, functions and library groups.
pub fn aggregate(raw: RawProfile, runtime: Runtime) -> Profile {
    let homes: Vec<Home> = raw.frames.iter().map(|f| home_of(&f.file, runtime)).collect();
    let mut groups: Vec<LibGroup> = Vec::new();
    let mut group_ix: HashMap<String, u32> = HashMap::new();
    let mut funcs: Vec<FuncStat> = Vec::with_capacity(raw.frames.len());
    for (k, h) in raw.frames.iter().zip(&homes) {
        let (path, group) = match h {
            Home::User(p) => (Some(p.clone()), None),
            Home::Lib(name) => {
                let g = *group_ix.entry(name.clone()).or_insert_with(|| {
                    groups.push(LibGroup { name: name.clone(), self_us: 0.0, self_n: 0.0, funcs: Vec::new() });
                    groups.len() as u32 - 1
                });
                (None, Some(g))
            }
        };
        funcs.push(FuncStat { key: k.clone(), path, group, own_us: 0.0, own_n: 0.0, lib_us: 0.0, total_us: 0.0, total_n: 0.0, self_us: 0.0, self_n: 0.0, callers: Vec::new(), callees: Vec::new() });
    }
    let mut lines: HashMap<(PathBuf, u32), LineStat> = HashMap::new();
    let (mut busy_us, mut busy_n) = (0.0, 0.0);
    let mut seen_f: Vec<u32> = Vec::new();
    let mut seen_l: Vec<(u32, u32)> = Vec::new();
    let mut seen_e: Vec<(u32, u32, Option<u32>)> = Vec::new();
    let mut user: Vec<usize> = Vec::new();
    for s in &raw.samples {
        let (w, n) = (s.us, s.n);
        busy_us += w;
        busy_n += n;
        let Some(&(leaf, _)) = s.stack.last() else { continue };
        funcs[leaf as usize].self_us += w;
        funcs[leaf as usize].self_n += n;
        if let Some(g) = funcs[leaf as usize].group {
            groups[g as usize].self_us += w;
            groups[g as usize].self_n += n;
        }
        user.clear();
        user.extend(s.stack.iter().enumerate().filter(|(_, (f, _))| funcs[*f as usize].path.is_some()).map(|(i, _)| i));
        if let Some(&u) = user.last() {
            let (f, line) = s.stack[u];
            let into_lib = u + 1 < s.stack.len();
            let fs = &mut funcs[f as usize];
            fs.own_us += w;
            fs.own_n += n;
            if into_lib {
                fs.lib_us += w;
            }
            if let Some(l) = line {
                let path = fs.path.clone().unwrap();
                let ls = lines.entry((path, l)).or_insert_with(|| LineStat { line: l, func: Some(f), ..Default::default() });
                ls.own_us += w;
                ls.own_n += n;
                if into_lib {
                    ls.lib_us += w;
                    if let Some(g) = funcs[s.stack[u + 1].0 as usize].group {
                        add_to(&mut ls.libs, g, w);
                    }
                }
            }
        }
        seen_f.clear();
        seen_l.clear();
        seen_e.clear();
        for &(f, line) in &s.stack {
            if !seen_f.contains(&f) {
                seen_f.push(f);
                funcs[f as usize].total_us += w;
                funcs[f as usize].total_n += n;
            }
            if let (Some(l), true) = (line, funcs[f as usize].path.is_some()) {
                if !seen_l.contains(&(f, l)) {
                    seen_l.push((f, l));
                    let path = funcs[f as usize].path.clone().unwrap();
                    let ls = lines.entry((path, l)).or_insert_with(|| LineStat { line: l, func: Some(f), ..Default::default() });
                    ls.total_us += w;
                    ls.total_n += n;
                }
            }
        }
        // Calls between the user's functions (through any library frames).
        for pair in user.windows(2) {
            let (a, la) = s.stack[pair[0]];
            let (b, _) = s.stack[pair[1]];
            if a == b || seen_e.contains(&(a, b, la)) {
                continue;
            }
            if !seen_e.iter().any(|e| e.0 == a && e.1 == b) {
                add_to(&mut funcs[a as usize].callees, b, w);
                add_to(&mut funcs[b as usize].callers, a, w);
            }
            seen_e.push((a, b, la));
            if let Some(l) = la {
                let path = funcs[a as usize].path.clone().unwrap();
                if let Some(ls) = lines.get_mut(&(path, l)) {
                    add_to(&mut ls.calls, b, w);
                }
            }
        }
    }
    let mut files: BTreeMap<PathBuf, FileHeat> = BTreeMap::new();
    let mut top_lines: Vec<(PathBuf, u32, f64)> = Vec::new();
    for ((path, l), mut ls) in lines {
        ls.calls.sort_by(|a, b| b.1.total_cmp(&a.1));
        ls.libs.sort_by(|a, b| b.1.total_cmp(&a.1));
        if ls.own_us > 0.0 {
            top_lines.push((path.clone(), l, ls.own_us));
        }
        let fh = files.entry(path).or_default();
        fh.own_us += ls.own_us;
        fh.lines.push(ls);
    }
    for fh in files.values_mut() {
        fh.lines.sort_by_key(|s| s.line);
    }
    for (i, f) in funcs.iter_mut().enumerate() {
        f.callers.sort_by(|a, b| b.1.total_cmp(&a.1));
        f.callees.sort_by(|a, b| b.1.total_cmp(&a.1));
        if let Some(p) = f.path.as_ref() {
            files.entry(p.clone()).or_default().funcs.push(i as u32);
        }
        if let Some(g) = f.group {
            if f.self_us > 0.0 {
                groups[g as usize].funcs.push(i as u32);
            }
        }
    }
    for fh in files.values_mut() {
        fh.funcs.sort_by_key(|&f| funcs[f as usize].key.def_line);
    }
    for g in &mut groups {
        g.funcs.sort_by(|a, b| funcs[*b as usize].self_us.total_cmp(&funcs[*a as usize].self_us));
    }
    top_lines.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    let mut top_funcs: Vec<u32> = (0..funcs.len() as u32).filter(|&f| funcs[f as usize].path.is_some() && funcs[f as usize].total_us > 0.0 && !funcs[f as usize].key.is_module_level()).collect();
    top_funcs.sort_by(|a, b| funcs[*b as usize].total_us.total_cmp(&funcs[*a as usize].total_us));
    let rate_hz = if raw.wall_us > 0.0 { raw.ticks / (raw.wall_us / 1e6) / raw.processes.saturating_sub(raw.launchers).max(1) as f64 } else { 0.0 };
    let mut notes = Vec::new();
    if busy_n < 100.0 {
        notes.push(format!("Only {} samples: the numbers are rough. A longer run gives steadier ones.", busy_n.round()));
    }
    match runtime {
        Runtime::Python => notes.push("Wall-clock sampling: time a line spends waiting (sleep, I/O, locks) counts on that line, and so does time a busy machine did not run the program.".into()),
        Runtime::Node => notes.push("Node.js reports lines only for JavaScript that was itself running; time in built-ins and libraries shows on the calling function.".into()),
        Runtime::Bun => notes.push("Bun reports the line of the last call in optimized code, so time in a hot loop can land on its call lines; function totals are exact.".into()),
    }
    Profile {
        runtime,
        wall_us: raw.wall_us,
        busy_us,
        busy_n,
        idle_us: raw.idle_us,
        rate_hz,
        processes: raw.processes,
        launchers: raw.launchers,
        exit_code: raw.exit_code,
        notes,
        files,
        funcs,
        groups,
        top_lines: top_lines.into_iter().map(|(p, l, _)| (p, l)).collect(),
        top_funcs,
        command: String::new(),
        target: None,
        when_ms: 0,
        texts: HashMap::new(),
    }
}

/// The previous run's numbers for the current run's hot spots.
#[derive(Clone, Debug, Default)]
pub struct Compare {
    /// Wall time: (previous, current) µs.
    pub wall: (f64, f64),
    /// Current (file, line) → previous (own µs, samples).
    pub lines: HashMap<(PathBuf, u32), (f64, f64)>,
    /// Current function → previous (total µs, samples).
    pub funcs: HashMap<u32, (f64, f64)>,
    /// Current library group → previous (self µs, samples).
    pub groups: HashMap<u32, (f64, f64)>,
}

/// Match `cur`'s hot spots to `prev`'s: lines by their text (nearest line
/// number among equal lines, so edits above them don't break the match; a
/// line whose text changed has no match), functions by file and name.
pub fn compare(prev: &Profile, cur: &Profile) -> Compare {
    let mut out = Compare { wall: (prev.wall_us, cur.wall_us), ..Default::default() };
    let norm = |t: &str| t.trim().to_string();
    for (path, l) in &cur.top_lines {
        let Some(pf) = prev.files.get(path) else { continue };
        let cand = |pl: &LineStat| pl.own_us > 0.0;
        let found = match (cur.line_text(path, *l), prev.texts.contains_key(path)) {
            (Some(t), true) => {
                let t = norm(t);
                pf.lines.iter().filter(|pl| cand(pl) && prev.line_text(path, pl.line).map(norm).as_deref() == Some(t.as_str())).min_by_key(|pl| (pl.line as i64 - *l as i64).abs())
            }
            _ => pf.line(*l).filter(|pl| cand(pl)),
        };
        if let Some(pl) = found {
            out.lines.insert((path.clone(), *l), (pl.own_us, pl.own_n));
        }
    }
    for (i, f) in cur.funcs.iter().enumerate() {
        if f.total_us <= 0.0 {
            continue;
        }
        let best = prev.funcs.iter().filter(|p| p.key.file == f.key.file && p.key.func == f.key.func && p.total_us > 0.0).min_by_key(|p| match (p.key.def_line, f.key.def_line) {
            (Some(a), Some(b)) => (a as i64 - b as i64).abs(),
            _ => 0,
        });
        if let Some(p) = best {
            out.funcs.insert(i as u32, (p.total_us, p.total_n));
        }
    }
    for (i, g) in cur.groups.iter().enumerate() {
        if let Some(p) = prev.groups.iter().find(|p| p.name == g.name) {
            out.groups.insert(i as u32, (p.self_us, p.self_n));
        }
    }
    out
}

// ---------------------------------------------------------------- numbers

/// Significant digits the sampling error allows: a count of `n` samples is
/// good to about 1/√n.
pub fn sig_digits(n: f64) -> u32 {
    if n >= 1000.0 {
        3
    } else if n >= 25.0 {
        2
    } else {
        1
    }
}

/// `v` rounded to `sig` significant digits, without trailing noise.
fn round_sig(v: f64, sig: u32) -> String {
    if v <= 0.0 || !v.is_finite() {
        return "0".into();
    }
    let mag = v.log10().floor() as i32;
    let decimals = (sig as i32 - 1 - mag).max(0) as usize;
    let step = 10f64.powi(mag - sig as i32 + 1);
    let r = (v / step).round() * step;
    format!("{r:.decimals$}")
}

/// `184 ms`, `1.2 s`, shown to the precision `sig` digits.
pub fn fmt_dur(us: f64, sig: u32) -> String {
    let ms = us / 1000.0;
    if us <= 0.0 {
        return "0 ms".into();
    }
    if ms < 1.0 {
        return "<1 ms".into();
    }
    if ms < 999.5 {
        let s = round_sig(ms, sig);
        if s == "1000" { "1 s".into() } else { format!("{s} ms") }
    } else {
        format!("{} s", round_sig(ms / 1000.0, sig.max(2)))
    }
}

/// A time measured from `n` samples: rounded to what they support, `~`
/// when there are few.
pub fn fmt_time(us: f64, n: f64) -> String {
    let s = fmt_dur(us, sig_digits(n));
    if n < 10.0 && us > 0.0 && !s.starts_with('<') { format!("~{s}") } else { s }
}

/// Share of the busy time, whole percent (`<1%`, `~3%` from few samples).
pub fn fmt_share(frac: f64, n: f64) -> String {
    let p = frac * 100.0;
    if p <= 0.0 {
        return "0%".into();
    }
    if p < 1.0 {
        return "<1%".into();
    }
    if n < 10.0 { format!("~{p:.0}%") } else { format!("{p:.0}%") }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trend {
    Faster,
    Slower,
    /// Within sampling noise.
    Same,
}

/// `184 ms → 92 ms, −50%`, and whether that is more than noise.
pub fn fmt_change(prev: (f64, f64), cur: (f64, f64)) -> (String, Trend) {
    let (p, pn) = prev;
    let (c, cn) = cur;
    let rel = if p > 0.0 { (c - p) / p } else { 0.0 };
    // Two counts' relative error, two sigmas.
    let noise = 2.0 * (1.0 / pn.max(1.0) + 1.0 / cn.max(1.0)).sqrt();
    let pct = (rel * 100.0).round();
    let sign = if pct < 0.0 { "−" } else { "+" };
    let trend = if rel.abs() <= noise { Trend::Same } else if rel < 0.0 { Trend::Faster } else { Trend::Slower };
    let mut s = format!("{} → {}, {sign}{}%", fmt_time(p, pn), fmt_time(c, cn), pct.abs());
    if trend == Trend::Same {
        s.push_str(" (noise)");
    }
    (s, trend)
}

/// Heat 0..1 for a share of the busy time, on a log scale: 0.1% → 0,
/// 1% → ⅓, 10% → ⅔, 100% → 1.
pub fn heat(frac: f64) -> f32 {
    ((frac.max(1e-6).log10() + 3.0) / 3.0).clamp(0.0, 1.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn py_profile(samples: serde_json::Value, frames: serde_json::Value) -> String {
        serde_json::json!({
            "format": "ide2-python-profile", "version": 1, "pid": 1, "duration_us": 1_000_000, "interval_us": 2000,
            "ticks": 500, "cwd": "/w", "exit_code": 0, "frames": frames, "samples": samples,
        })
        .to_string()
    }

    /// `main.py`: <module> calls ten() (line 20) and sixty() (line 22);
    /// both call burn(), whose line 7 is hot; sixty also calls json.dumps.
    fn split_raw() -> RawProfile {
        let frames = serde_json::json!([
            ["/w/main.py", "<module>", 1],
            ["/w/main.py", "ten", 10],
            ["/w/main.py", "sixty", 16],
            ["/w/main.py", "burn", 3],
            ["/usr/lib/python3.12/json/encoder.py", "JSONEncoder.encode", 183],
            ["/usr/lib/python3.12/threading.py", "Condition.wait", 320],
            ["/usr/lib/python3.12/threading.py", "Thread._bootstrap", 990],
        ]);
        let samples = serde_json::json!([
            {"main": true, "count": 100, "us": 100_000, "stack": [[0, 20], [1, 11], [3, 7]]},
            {"main": true, "count": 500, "us": 500_000, "stack": [[0, 22], [2, 17], [3, 7]]},
            {"main": true, "count": 100, "us": 100_000, "stack": [[0, 22], [2, 17], [3, 6]]},
            {"main": true, "count": 300, "us": 300_000, "stack": [[0, 22], [2, 18], [4, 200]]},
            // An idle worker thread: not busy time.
            {"main": false, "count": 1000, "us": 1_000_000, "stack": [[6, 1000], [5, 330]]},
        ]);
        let mut raw = RawProfile::default();
        add_python(&mut raw, &py_profile(samples, frames)).unwrap();
        raw
    }

    #[test]
    fn python_lines_own_and_total_time() {
        let p = aggregate(split_raw(), Runtime::Python);
        assert_eq!(p.busy_us, 1_000_000.0, "the idle thread is left out");
        assert_eq!(p.idle_us, 1_000_000.0);
        let main = Path::new("/w/main.py");
        // burn's hot line: 600 ms own, 60%.
        let l7 = p.line(main, 6).unwrap();
        assert_eq!((l7.own_us, l7.total_us), (600_000.0, 600_000.0));
        // `return burn()` in sixty: nothing of its own, 600 ms in calls.
        let l17 = p.line(main, 16).unwrap();
        assert_eq!((l17.own_us, l17.total_us), (0.0, 600_000.0));
        assert_eq!(p.func_name(l17.calls[0].0), "burn");
        // The json.dumps line: its own time is the library's, which it called.
        let l18 = p.line(main, 17).unwrap();
        assert_eq!((l18.own_us, l18.lib_us), (300_000.0, 300_000.0));
        assert_eq!(p.groups[l18.libs[0].0 as usize].name, "Python standard library");
        // Ranking by own time: line 7, then the json line, then 6 and 11's call.
        assert_eq!(p.top_lines[0], (main.to_path_buf(), 6));
        assert_eq!(p.top_lines[1], (main.to_path_buf(), 17));
        // Functions: total (inclusive) at their definitions.
        let sixty = p.funcs.iter().position(|f| f.key.func == "sixty").unwrap() as u32;
        assert_eq!(p.funcs[sixty as usize].total_us, 900_000.0);
        assert_eq!(p.funcs[sixty as usize].key.def_line, Some(15));
        assert_eq!(p.top_funcs[0], sixty);
        let burn = &p.funcs[p.funcs.iter().position(|f| f.key.func == "burn").unwrap()];
        assert_eq!((burn.own_us, burn.total_us), (700_000.0, 700_000.0));
        assert_eq!(burn.callers.len(), 2);
        assert!(p.funcs.iter().all(|f| f.key.func != "<module>" || !p.top_funcs.contains(&(p.funcs.iter().position(|g| g.key == f.key).unwrap() as u32))));
        let g = p.groups.iter().find(|g| g.name == "Python standard library").unwrap();
        assert_eq!(g.self_us, 300_000.0, "json's time; the idle thread's is not counted");
    }

    #[test]
    fn library_homes() {
        let h = |f: &str| home_of(f, Runtime::Node);
        assert_eq!(h("/p/node_modules/@scope/pkg/dist/a.js"), Home::Lib("@scope/pkg · node_modules".into()));
        assert_eq!(h("/p/node_modules/.pnpm/lodash@4/node_modules/lodash/x.js"), Home::Lib("lodash · node_modules".into()));
        assert_eq!(h("node:internal/modules/cjs/loader"), Home::Lib("Node.js internals".into()));
        assert_eq!(h(""), Home::Lib("Node.js internals".into()));
        assert_eq!(h("/p/src/a.ts"), Home::User("/p/src/a.ts".into()));
        let py = |f: &str| home_of(f, Runtime::Python);
        assert_eq!(py("/v/lib/python3.12/site-packages/numpy/core/x.py"), Home::Lib("numpy · site-packages".into()));
        assert_eq!(py("/opt/homebrew/Cellar/python@3.14/3.14.0/Frameworks/Python.framework/Versions/3.14/lib/python3.14/json/encoder.py"), Home::Lib("Python standard library".into()));
        assert_eq!(py("<frozen runpy>"), Home::Lib("Python standard library".into()));
        assert_eq!(py("/cfg/profiler/ide2_profile.py"), Home::Lib(PROFILER_GROUP.into()));
    }

    fn node(id: u64, func: &str, url: &str, line: i64, col: i64, children: &[u64], ticks: &[(u32, u32)]) -> serde_json::Value {
        serde_json::json!({
            "id": id, "callFrame": {"functionName": func, "scriptId": "1", "url": url, "lineNumber": line, "columnNumber": col},
            "hitCount": 0, "children": children,
            "positionTicks": ticks.iter().map(|(l, t)| serde_json::json!({"line": l, "ticks": t})).collect::<Vec<_>>(),
        })
    }

    fn cpuprofile(nodes: Vec<serde_json::Value>, samples: &[u64]) -> String {
        let n = samples.len();
        serde_json::json!({"nodes": nodes, "startTime": 0, "endTime": n as u64 * 1000, "samples": samples, "timeDeltas": vec![1000; n]}).to_string()
    }

    #[test]
    fn node_cpuprofile_ticks_become_lines() {
        // (root) → (top level) → work() → (idle) elsewhere; work's ticks:
        // 30 on line 5, 10 on line 6 (1-based).
        let nodes = vec![
            node(1, "(root)", "", -1, -1, &[2, 4, 5], &[]),
            node(2, "", "file:///p/app.js", 0, 0, &[3], &[(9, 1)]),
            node(3, "work", "file:///p/app.js", 2, 13, &[], &[(5, 30), (6, 10)]),
            node(4, "(idle)", "", -1, -1, &[], &[]),
            node(5, "(garbage collector)", "", -1, -1, &[], &[]),
        ];
        let mut samples = vec![3u64; 40];
        samples.extend([2, 4, 4, 4, 4, 5]);
        let mut raw = RawProfile::default();
        assert!(add_cpuprofile(&mut raw, &cpuprofile(nodes, &samples), Runtime::Node, &mut |_| None).unwrap());
        let p = aggregate(raw, Runtime::Node);
        assert_eq!(p.busy_n, 42.0, "idle samples are left out");
        let app = Path::new("/p/app.js");
        assert_eq!(p.line(app, 4).unwrap().own_us, 30_000.0);
        assert_eq!(p.line(app, 5).unwrap().own_us, 10_000.0);
        let work = &p.funcs[p.top_funcs[0] as usize];
        assert_eq!((work.key.func.as_str(), work.key.def_line, work.total_us), ("work", Some(2), 40_000.0));
        assert!(p.groups.iter().any(|g| g.name == "Node.js internals" && g.self_us == 1000.0));
    }

    #[test]
    fn node_calls_are_put_on_the_line_that_makes_them() {
        // (top level) → burn (def line 0) → now (a built-in). burn's own
        // ticks are on line 3 (1-based); `now` is called on lines 2 and 3.
        let nodes = vec![
            node(1, "(root)", "", -1, -1, &[2], &[]),
            node(2, "", "file:///p/b.js", 0, 0, &[3], &[]),
            node(3, "burn", "file:///p/b.js", 0, 13, &[4], &[(3, 10)]),
            node(4, "now", "node:internal/perf/utils", 20, 2, &[], &[]),
        ];
        let mut samples = vec![3u64; 10];
        samples.extend([4u64; 30]);
        let mut raw = RawProfile::default();
        add_cpuprofile(&mut raw, &cpuprofile(nodes, &samples), Runtime::Node, &mut |_| None).unwrap();
        let n = infer_call_lines(&mut raw, Runtime::Node, &mut |caller, name| match (caller.func.as_str(), name) {
            ("burn", "now") => vec![1, 2],
            ("(top level)", "burn") => vec![7],
            _ => Vec::new(),
        });
        assert!(n > 0);
        let p = aggregate(raw, Runtime::Node);
        let b = Path::new("/p/b.js");
        // now's 30 samples join burn's own 10 on line 3 (0-based 2).
        let l = p.line(b, 2).unwrap();
        assert_eq!((l.own_n, l.lib_us), (40.0, 30_000.0));
        assert_eq!(p.line(b, 7).unwrap().total_n, 40.0, "the top level's call line");
        assert!(p.line(b, 1).is_none());
    }

    #[test]
    fn launcher_processes_are_left_out() {
        let nodes = vec![node(1, "(root)", "", -1, -1, &[2], &[]), node(2, "run", "file:///usr/lib/node_modules/npm/lib/cli.js", 3, 0, &[], &[(4, 5)])];
        let mut raw = RawProfile::default();
        assert!(!add_cpuprofile(&mut raw, &cpuprofile(nodes, &[2, 2, 2]), Runtime::Node, &mut |_| None).unwrap());
        assert_eq!((raw.processes, raw.launchers, raw.samples.len()), (1, 1, 0));
    }

    /// Base64 VLQ of one value (for building test source maps).
    fn vlq(v: i64) -> String {
        const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut x = if v < 0 { ((-v) << 1) | 1 } else { v << 1 } as u64;
        let mut s = String::new();
        loop {
            let mut d = (x & 31) as u8;
            x >>= 5;
            if x > 0 {
                d |= 32;
            }
            s.push(B64[d as usize] as char);
            if x == 0 {
                break;
            }
        }
        s
    }

    #[test]
    fn typescript_lines_come_back_through_the_source_map() {
        // Generated (tsx) lines 0..3 come from .ts lines 0, 4, 9, 10.
        let orig = [0i64, 4, 9, 10];
        let mut prev = 0;
        let mappings: Vec<String> = orig
            .iter()
            .map(|&l| {
                let seg = format!("{}{}{}{}", vlq(2), vlq(0), vlq(l - prev), vlq(0));
                prev = l;
                seg
            })
            .collect();
        let map = serde_json::json!({"version": 3, "sources": ["file:///p/src/app.ts"], "mappings": mappings.join(";")}).to_string();
        let map = Arc::new(SourceMap::parse(&map).unwrap());
        // `work` starts at generated line 1 (→ .ts line 4); its ticks are on
        // generated lines 3 and 4 (1-based) → .ts lines 9 and 10.
        let nodes = vec![
            node(1, "(root)", "", -1, -1, &[2], &[]),
            node(2, "", "file:///p/src/app.ts", 0, 0, &[3], &[]),
            node(3, "work", "file:///p/src/app.ts", 1, 2, &[], &[(3, 6), (4, 2)]),
        ];
        let mut raw = RawProfile::default();
        let mut asked = Vec::new();
        add_cpuprofile(&mut raw, &cpuprofile(nodes, &[3; 8]), Runtime::Node, &mut |p| {
            asked.push(p.to_path_buf());
            Some(map.clone())
        })
        .unwrap();
        assert!(asked.contains(&PathBuf::from("/p/src/app.ts")));
        let p = aggregate(raw, Runtime::Node);
        let ts = Path::new("/p/src/app.ts");
        assert_eq!(p.line(ts, 9).unwrap().own_n, 6.0);
        assert_eq!(p.line(ts, 10).unwrap().own_n, 2.0);
        assert_eq!(p.funcs[p.top_funcs[0] as usize].key.def_line, Some(4));
    }

    #[test]
    fn long_gaps_between_samples_are_idle() {
        // Bun samples nothing while idle: a 50 ms gap after the second
        // sample must not count as 50 ms in that sample's function (at
        // most twice its 1 ms interval).
        let nodes = vec![node(1, "(root)", "", -1, -1, &[2], &[]), node(2, "tick", "/p/t.ts", 3, 1, &[], &[])];
        let json = serde_json::json!({"nodes": nodes, "startTime": 0, "endTime": 53_000, "samples": [2, 2, 2, 2], "timeDeltas": [1000, 1000, 50_000, 1000]}).to_string();
        let mut raw = RawProfile::default();
        add_cpuprofile(&mut raw, &json, Runtime::Bun, &mut |_| None).unwrap();
        let p = aggregate(raw, Runtime::Bun);
        assert_eq!(p.busy_us, 1000.0 + 2000.0 + 1000.0 + 1000.0);
        assert_eq!(p.idle_us, 48_000.0);
    }

    #[test]
    fn bun_positions_give_call_site_lines() {
        // Bun: 1-based positions of each frame; module code at line 16
        // calls burn, which is at line 5.
        let nodes = vec![
            node(1, "(root)", "", -1, -1, &[2], &[]),
            node(2, "(module)", "/p/a.ts", 16, 8, &[3], &[]),
            node(3, "burn", "/p/a.ts", 5, 22, &[4], &[]),
            node(4, "now", "", -1, -1, &[], &[]),
        ];
        let mut raw = RawProfile::default();
        add_cpuprofile(&mut raw, &cpuprofile(nodes, &[3, 3, 3, 4]), Runtime::Bun, &mut |_| None).unwrap();
        let mut asked = Vec::new();
        resolve_def_lines(&mut raw, Runtime::Bun, &mut |p, f, l| {
            asked.push((p.to_path_buf(), f.to_string(), l));
            Some(1)
        });
        assert_eq!(asked, vec![(PathBuf::from("/p/a.ts"), "burn".to_string(), 4)]);
        let p = aggregate(raw, Runtime::Bun);
        let a = Path::new("/p/a.ts");
        assert_eq!(p.line(a, 4).unwrap().own_n, 4.0, "time in `now` counts on the line that called it");
        let call = p.line(a, 15).unwrap();
        assert_eq!((call.own_n, call.total_n), (0.0, 4.0));
        assert_eq!(p.funcs[p.top_funcs[0] as usize].key.def_line, Some(1));
    }

    fn with_text(mut p: Profile, path: &str, text: &str) -> Profile {
        p.texts.insert(PathBuf::from(path), Arc::from(text));
        p
    }

    #[test]
    fn comparison_follows_lines_by_text() {
        let prev = with_text(aggregate(split_raw(), Runtime::Python), "/w/main.py", &(0..30).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n"));
        // The new run: two lines inserted at the top, so burn's hot line 6
        // is now line 8; it took half the time.
        let frames = serde_json::json!([["/w/main.py", "<module>", 1], ["/w/main.py", "burn", 5]]);
        let samples = serde_json::json!([{"main": true, "count": 300, "us": 300_000, "stack": [[0, 24], [1, 9]]}]);
        let mut raw = RawProfile::default();
        add_python(&mut raw, &py_profile(samples, frames)).unwrap();
        let text: Vec<String> = ["new a".to_string(), "new b".to_string()].into_iter().chain((0..30).map(|i| format!("line {i}"))).collect();
        let cur = with_text(aggregate(raw, Runtime::Python), "/w/main.py", &text.join("\n"));
        let c = compare(&prev, &cur);
        assert_eq!(c.lines.get(&(PathBuf::from("/w/main.py"), 8)), Some(&(600_000.0, 600.0)));
        let burn = cur.funcs.iter().position(|f| f.key.func == "burn").unwrap() as u32;
        assert_eq!(c.funcs.get(&burn), Some(&(700_000.0, 700.0)));
        let (s, t) = fmt_change((600_000.0, 600.0), (300_000.0, 300.0));
        assert_eq!((s.as_str(), t), ("600 ms → 300 ms, −50%", Trend::Faster));
        let (s, t) = fmt_change((100_000.0, 50.0), (96_000.0, 48.0));
        assert_eq!(t, Trend::Same, "{s}");
        assert!(s.ends_with("(noise)"));
    }

    #[test]
    fn numbers_keep_to_what_the_samples_support() {
        assert_eq!(fmt_time(184_000.0, 92.0), "180 ms");
        assert_eq!(fmt_time(184_000.0, 1500.0), "184 ms");
        assert_eq!(fmt_time(184_000.0, 5.0), "~200 ms");
        assert_eq!(fmt_time(1_840_000.0, 920.0), "1.8 s");
        assert_eq!(fmt_time(12_340_000.0, 5000.0), "12.3 s");
        assert_eq!(fmt_time(400.0, 1.0), "<1 ms");
        assert_eq!(fmt_share(0.31, 200.0), "31%");
        assert_eq!(fmt_share(0.004, 200.0), "<1%");
        assert_eq!(fmt_share(0.05, 4.0), "~5%");
        assert!(heat(0.001) < 0.01 && (heat(0.1) - 0.667).abs() < 0.01 && heat(1.0) == 1.0);
    }
}
