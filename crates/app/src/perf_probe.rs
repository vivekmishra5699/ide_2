//! UI-thread timing for `IDE2_PERF=1` runs, and a stall log for everyone.
//!
//! * **busy per frame**: everything the UI thread did between two frames
//!   (input handlers, worker results, timers) plus the frame itself, minus
//!   the time spent waiting for a drawable. This is what a keystroke or a
//!   wheel notch costs end to end; the older `perf[...]` figure covers the
//!   renderer only. Printed as `busy[LABEL]: N frames  p50 … p95 … max …`
//!   next to `perf[LABEL]` by `cmd perf:report:LABEL`.
//! * **stalls**: any single event handler that keeps the UI thread for
//!   longer than `IDE2_STALL_MS` (default 50 ms) is logged with what it was
//!   (`stall[user_event] 83.1 ms Diagnostics { file_uri: …`), so a freeze
//!   can be traced to its cause without a profiler attached. Without
//!   `IDE2_PERF` stalls over 100 ms are still logged (warn level).
//!
//! State is thread-local: only the UI thread creates spans.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

struct State {
    depth: u32,
    /// Busy time at depth 0 since the last frame (µs).
    pending_us: u64,
    /// Busy µs per frame since the last report.
    busy: Vec<u32>,
    /// Drawable wait inside the current frame (µs), set by the renderer path.
    frame_wait_us: u64,
}

thread_local! {
    static ST: RefCell<State> = const { RefCell::new(State { depth: 0, pending_us: 0, busy: Vec::new(), frame_wait_us: 0 }) };
}

fn perf_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("IDE2_PERF").is_some())
}

fn stall_limit() -> Duration {
    static LIM: OnceLock<Duration> = OnceLock::new();
    *LIM.get_or_init(|| {
        let default = if perf_on() { 50 } else { 100 };
        Duration::from_millis(std::env::var("IDE2_STALL_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(default))
    })
}

/// A `fmt::Write` that keeps the first `cap` bytes and then stops the
/// formatter (so `Debug` of a 5,000-item event costs nothing extra).
struct Capped {
    s: String,
    cap: usize,
}

impl std::fmt::Write for Capped {
    fn write_str(&mut self, t: &str) -> std::fmt::Result {
        let room = self.cap.saturating_sub(self.s.len());
        if t.len() <= room {
            self.s.push_str(t);
            Ok(())
        } else {
            let mut end = room;
            while end > 0 && !t.is_char_boundary(end) {
                end -= 1;
            }
            self.s.push_str(&t[..end]);
            Err(std::fmt::Error)
        }
    }
}

/// The first 80 bytes of `v`'s `Debug` form (only formatted when timing is
/// on; otherwise empty).
pub fn label(v: &dyn std::fmt::Debug) -> String {
    if !perf_on() {
        return String::new();
    }
    let mut c = Capped { s: String::new(), cap: 80 };
    let _ = write!(c, "{v:?}");
    c.s
}

/// One timed stretch of UI-thread work; reports on drop.
pub struct Span {
    start: Instant,
    what: &'static str,
    detail: String,
    frame: bool,
}

/// Start timing a handler. `frame` marks the redraw handler (its busy time
/// closes the frame).
pub fn span(what: &'static str, detail: String, frame: bool) -> Span {
    ST.with(|s| s.borrow_mut().depth += 1);
    Span { start: Instant::now(), what, detail, frame }
}

/// The drawable wait inside the frame being drawn, subtracted from it.
pub fn frame_wait(us: u64) {
    ST.with(|s| s.borrow_mut().frame_wait_us = us);
}

impl Drop for Span {
    fn drop(&mut self) {
        let el = self.start.elapsed();
        let us = el.as_micros() as u64;
        // A frame's wait for a drawable is the compositor's pacing, not work.
        let wait_us = ST.with(|s| {
            let mut s = s.borrow_mut();
            s.depth = s.depth.saturating_sub(1);
            let mut wait = 0;
            if s.depth == 0 {
                if self.frame {
                    wait = std::mem::take(&mut s.frame_wait_us);
                    let total = s.pending_us + us.saturating_sub(wait);
                    s.pending_us = 0;
                    if perf_on() {
                        s.busy.push(total.min(u32::MAX as u64) as u32);
                    }
                } else {
                    s.pending_us += us;
                }
            }
            wait
        });
        let work = el.saturating_sub(Duration::from_micros(wait_us));
        if work >= stall_limit() {
            let ms = work.as_secs_f64() * 1e3;
            if perf_on() {
                eprintln!("stall[{}] {ms:.1} ms {}", self.what, self.detail);
            } else {
                tracing::warn!("UI thread blocked {ms:.0} ms in {}", self.what);
            }
        } else if wait_us > 200_000 && perf_on() {
            eprintln!("drawable wait {:.0} ms ({})", wait_us as f64 / 1e3, self.detail);
        }
    }
}

pub fn reset() {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.busy.clear();
        s.pending_us = 0;
    });
}

/// Print and clear the busy-per-frame stats (`perf:report:LABEL`).
pub fn report(label: &str) {
    let mut v = ST.with(|s| std::mem::take(&mut s.borrow_mut().busy));
    if v.is_empty() {
        return;
    }
    v.sort_unstable();
    let pct = |q: f64| v[((v.len() - 1) as f64 * q) as usize] as f64 / 1000.0;
    eprintln!("busy[{label}]: {} frames  p50 {:.2} ms  p95 {:.2} ms  max {:.2} ms", v.len(), pct(0.5), pct(0.95), pct(1.0));
}

/// Milliseconds since launch, for `TIMING` lines.
pub fn since_start_ms() -> f64 {
    crate::START.get().map(|t| t.elapsed().as_secs_f64() * 1e3).unwrap_or(0.0)
}

/// Large-input test hooks (`cmd perfh:…`, see `qa/perf/README.md`).
impl crate::App {
    pub(crate) fn perf_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            // Paste a file's text at the caret(s), as ⌘V would (no system clipboard).
            "paste" => {
                let Ok(text) = std::fs::read_to_string(arg) else {
                    eprintln!("SCRIPT ! perfh:paste: cannot read {arg}");
                    return;
                };
                let t0 = Instant::now();
                self.active_file_mut().editor.paste(&text, false);
                self.active_file_mut().editor.reveal_cursor();
                self.after_buffer_edit();
                self.sync_lsp_after_edit();
                eprintln!("TIMING paste {} lines: {:.1} ms (edit + sync)", text.lines().count(), t0.elapsed().as_secs_f64() * 1e3);
            }
            // N synthetic diagnostics for the active file, delivered as a
            // server's publication through the real event path.
            "diags" => {
                let n: usize = arg.parse().unwrap_or(1000);
                let f = self.active_file();
                let lines = f.editor.buffer.line_count().max(1);
                let uri = f.uri.clone();
                let diagnostics: Vec<crate::lsp::Diagnostic> = (0..n)
                    .map(|i| {
                        let line = ((i * 7919) % lines) as u32;
                        let raw = serde_json::json!({
                            "range": {"start": {"line": line, "character": 4}, "end": {"line": line, "character": 12}},
                            "severity": 1 + (i % 3), "source": "Pyright", "code": "reportUnusedVariable",
                            "message": format!("Variable \"value_{i}\" is not accessed"),
                            "codeDescription": {"href": "https://github.com/microsoft/pyright/blob/main/docs/configuration.md#reportUnusedVariable"},
                        });
                        crate::lsp::Diagnostic {
                            start_line: line,
                            start_col: 4,
                            end_line: line,
                            end_col: 12,
                            severity: 1 + (i % 3) as u32,
                            message: format!("Variable \"value_{i}\" is not accessed"),
                            server: "perf",
                            source: Some("Pyright".into()),
                            code: Some("reportUnusedVariable".into()),
                            unnecessary: i % 5 == 0,
                            raw: std::sync::Arc::new(raw),
                        }
                    })
                    .collect();
                let _ = self.proxy.send_event(crate::UserEvent::Diagnostics { file_uri: uri, server: "perf", diagnostics });
            }
            // N cursors: the caret's column on N consecutive lines from the caret.
            "cursors" => {
                let n: usize = arg.parse().unwrap_or(1000);
                let buf = &mut self.active_file_mut().editor.buffer;
                let (line, col) = buf.offset_to_line_col(buf.selections.primary().head);
                let total = buf.line_count();
                let sels: Vec<ide_buffer::selection::Selection> = (line..(line + n).min(total))
                    .map(|l| {
                        let len = buf.rope().line(l).len_chars().saturating_sub(1);
                        ide_buffer::selection::Selection::cursor(buf.rope().line_to_char(l) + col.min(len))
                    })
                    .collect();
                buf.selections.set_all(sels);
            }
            "mark" => eprintln!("TIMING {arg} at {:.1} ms", since_start_ms()),
            // The colours on screen against a fresh parse of the text as it
            // is now (the incremental highlighting is right after edits).
            "hlcheck" => {
                let f = self.active_file();
                let Some(lang) = crate::syntax::Lang::from_path(&f.path) else {
                    eprintln!("STATE hlcheck: no grammar");
                    return;
                };
                let text = f.editor.buffer.text();
                let (top, rows) = (f.editor.viewport.top_line as usize, f.editor.viewport.height_rows as usize);
                let mut fresh = crate::syntax::SyntaxHighlighter::new();
                let t = text.clone();
                if !fresh.sync("check", lang, 1, move || t) {
                    eprintln!("STATE hlcheck: fresh parse failed");
                    return;
                }
                let total = f.editor.buffer.line_count();
                let (mut n, mut bad, mut first) = (0, 0, None);
                let lines = fresh.highlight_range(top..(top + rows).min(total));
                for (k, want) in lines.iter().enumerate() {
                    let l = top + k;
                    let Some(got) = self.renderer.as_ref().and_then(|r| r.shown_spans(l)) else { continue };
                    n += 1;
                    let want: Vec<(u32, u32, u16)> = want.iter().map(|s| (s.start, s.end, s.kind)).collect();
                    if got != want {
                        bad += 1;
                        first.get_or_insert(l + 1);
                    }
                }
                eprintln!("STATE hlcheck: lines={n} mismatches={bad} first_bad_line={first:?}");
            }
            "resize" => {
                let (w, h) = arg.split_once('x').unwrap_or(("1400", "900"));
                if let (Some(win), Ok(w), Ok(h)) = (self.window.as_ref(), w.parse::<f64>(), h.parse::<f64>()) {
                    let _ = win.request_inner_size(winit::dpi::LogicalSize::new(w, h));
                }
            }
            // Open the first N files (sorted) of a folder, as tabs.
            "tabs" => {
                let (dir, n) = arg.rsplit_once(':').unwrap_or((arg, "30"));
                let n: usize = n.parse().unwrap_or(30);
                let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir).map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file()).collect()).unwrap_or_default();
                paths.sort();
                for p in paths.into_iter().take(n) {
                    self.open_file(p);
                }
            }
            _ => eprintln!("SCRIPT ! unknown perfh hook {rest:?}"),
        }
    }
}

/// `IDE2_EVENT_TRACE=1`: one `EVT <event> redraw=<n> at <ms> ms` line per
/// worker result handled, where `n` is how many frames its handler asked for
/// (milliseconds on the clock of `IDE2_GPU_TRACE`'s `GPU frame … at` lines).
/// A result that changes what is on screen but asks for no frame stays
/// invisible until the next input now that an idle window draws nothing.
pub struct EventTrace {
    asks: std::sync::Arc<std::sync::atomic::AtomicU64>,
    before: u64,
    what: String,
}

pub fn event_trace_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("IDE2_EVENT_TRACE").is_some())
}

/// Event-loop wake-ups (`about_to_wait` calls) so far, counted under
/// `IDE2_EVENT_TRACE` and printed with each script step's `AT` line: an idle
/// window should add about one a second (the heartbeat), not thousands (a
/// stale due time spinning the loop).
static WAKES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn count_wake() {
    if event_trace_on() {
        WAKES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn wakes() -> u64 {
    WAKES.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn event_trace(asks: &std::sync::Arc<std::sync::atomic::AtomicU64>, v: &dyn std::fmt::Debug) -> Option<EventTrace> {
    if !event_trace_on() {
        return None;
    }
    let mut c = Capped { s: String::new(), cap: 90 };
    let _ = write!(c, "{v:?}");
    Some(EventTrace { asks: asks.clone(), before: asks.load(std::sync::atomic::Ordering::Relaxed), what: c.s.replace('\n', " ") })
}

impl Drop for EventTrace {
    fn drop(&mut self) {
        let n = self.asks.load(std::sync::atomic::Ordering::Relaxed) - self.before;
        let ms = crate::START.get().map_or(0, |t| t.elapsed().as_millis());
        eprintln!("EVT {} redraw={n} at {ms} ms", self.what);
    }
}
