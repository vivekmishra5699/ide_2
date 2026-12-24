//! Tells the editor when the host stops answering: one piece of extension
//! code has been running (or the host has been stuck in one message) for
//! longer than `limit`, and which extension it belongs to.
//!
//! The JavaScript thread cannot report on itself while it is stuck, so a
//! small thread watches two clocks the JavaScript thread keeps: when the
//! current turn of code started (updated from the engine's interrupt
//! handler, which runs every few thousand operations while code runs) and
//! when the current message from the editor started. While nothing runs the
//! thread sleeps on a condition variable: an idle host wakes nobody.
//!
//! Messages: `ide2/hostBlocked { seconds, extension }` once per stuck turn,
//! then `ide2/hostResponsive` when it is over.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

struct Clocks {
    epoch: Instant,
    /// Start of the code running now (ms since `epoch`, 0 = none).
    turn_start: AtomicU64,
    /// When the interrupt handler last ran (ms): code is still running.
    last_seen: AtomicU64,
    /// Start of the message being handled (ms, 0 = none).
    message_start: AtomicU64,
    /// The extension whose code ran last.
    extension: Mutex<String>,
    wake: Condvar,
    asleep: Mutex<bool>,
}

static CLOCKS: OnceLock<Clocks> = OnceLock::new();

fn clocks() -> &'static Clocks {
    CLOCKS.get_or_init(|| Clocks {
        epoch: Instant::now(),
        turn_start: AtomicU64::new(0),
        last_seen: AtomicU64::new(0),
        message_start: AtomicU64::new(0),
        extension: Mutex::new(String::new()),
        wake: Condvar::new(),
        asleep: Mutex::new(true),
    })
}

fn now_ms(c: &Clocks) -> u64 {
    c.epoch.elapsed().as_millis() as u64 + 1
}

fn wake_up(c: &Clocks) {
    if let Ok(mut asleep) = c.asleep.lock() {
        if *asleep {
            *asleep = false;
            c.wake.notify_one();
        }
    }
}

/// From the interrupt handler: code is running, and (`new_turn`) a new
/// piece of it started at `start`.
pub fn code_running(start: Instant, new_turn: bool) {
    let c = clocks();
    let now = now_ms(c);
    c.last_seen.store(now, Ordering::Relaxed);
    if new_turn || c.turn_start.load(Ordering::Relaxed) == 0 {
        c.turn_start.store(start.saturating_duration_since(c.epoch).as_millis() as u64 + 1, Ordering::Relaxed);
        wake_up(c);
    }
}

/// The main loop picked up a message from the editor (`true`) or finished
/// it and the jobs it queued (`false`).
pub fn message(busy: bool) {
    let c = clocks();
    if busy {
        c.message_start.store(now_ms(c), Ordering::Relaxed);
        wake_up(c);
    } else {
        c.message_start.store(0, Ordering::Relaxed);
    }
}

/// The extension whose code runs now (`__host.running(id)`).
pub fn set_extension(id: &str) {
    if let Ok(mut e) = clocks().extension.lock() {
        if *e != id {
            e.clear();
            e.push_str(id);
        }
    }
}

/// How long the host has been stuck (ms), or 0.
fn stuck_for(c: &Clocks) -> u64 {
    let now = now_ms(c);
    let mut longest = 0;
    let seen = c.last_seen.load(Ordering::Relaxed);
    let turn = c.turn_start.load(Ordering::Relaxed);
    // Code counts as running only while the interrupt handler keeps being
    // called (it is, every few ms, while JavaScript runs).
    if turn != 0 && seen != 0 && now.saturating_sub(seen) < 400 {
        longest = now.saturating_sub(turn);
    }
    let msg = c.message_start.load(Ordering::Relaxed);
    if msg != 0 {
        longest = longest.max(now.saturating_sub(msg));
    }
    longest
}

/// Start the watching thread (once). `limit`: how long counts as stuck.
pub fn start(limit: Duration) {
    let c = clocks();
    let limit_ms = limit.as_millis() as u64;
    let _ = std::thread::Builder::new().name("exthost-watchdog".into()).spawn(move || {
        let mut reported = false;
        loop {
            // Sleep until something runs.
            {
                let Ok(mut asleep) = c.asleep.lock() else { return };
                while *asleep {
                    asleep = match c.wake.wait(asleep) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
            }
            // Something runs: look twice a second until it is over.
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let stuck = stuck_for(c);
                if stuck >= limit_ms && !reported {
                    reported = true;
                    let ext = c.extension.lock().map(|e| e.clone()).unwrap_or_default();
                    let msg = serde_json::json!({ "jsonrpc": "2.0", "method": "ide2/hostBlocked", "params": { "seconds": stuck / 1000, "extension": ext } });
                    crate::write_frame(&msg.to_string());
                }
                if stuck == 0 {
                    if reported {
                        reported = false;
                        crate::write_frame(&serde_json::json!({ "jsonrpc": "2.0", "method": "ide2/hostResponsive", "params": {} }).to_string());
                    }
                    c.turn_start.store(0, Ordering::Relaxed);
                    if let Ok(mut asleep) = c.asleep.lock() {
                        // Unless something started again meanwhile.
                        if stuck_for(c) == 0 {
                            *asleep = true;
                        }
                    }
                    break;
                }
            }
        }
    });
}
