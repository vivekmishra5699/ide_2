//! Script hooks and `dump` lines for the "polish" features: smooth
//! scrolling (`smooth_scroll.rs`), zen mode and centred layout (`zen.rs`),
//! jump labels (`jump.rs`).

use crate::App;

impl App {
    /// `cmd polish:…` in a script:
    /// `smooth:on|off` (scripted runs start without smooth scrolling).
    pub(crate) fn polish_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "smooth" => {
                self.smooth.forced = match arg {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => None,
                };
            }
            // `scrollto:ROW` — the active editor to display row ROW, as a
            // second view kept in step would (glides when on).
            "scrollto" => {
                if let Ok(row) = arg.parse::<u32>() {
                    self.animate_scroll_to(self.active_idx, row, true);
                }
            }
            // `webeval:JS`: run JS in the browser panel's page, print the
            // result as `WEBEVAL …` (the Markdown preview's math).
            "webeval" => {
                self.web.eval_with(arg, |v| eprintln!("WEBEVAL {v}"));
            }
            // `pdf:probe`, `pdf:shot:PATH`, `pdf:find:TEXT` (`pdf.rs`).
            "pdf" => self.pdf_test_hook(arg),
            _ => eprintln!("SCRIPT ! unknown polish hook {rest:?}"),
        }
        self.request_redraw();
    }

    /// `STATE …` lines for `dump`.
    pub(crate) fn polish_state_lines(&self) -> Vec<String> {
        let mut out = vec![self.smooth_state_line(), self.zen_state_line(), self.jump_state_line()];
        out.extend(self.pdf_state_lines());
        out
    }

    /// Keys taken before the usual handling: true when used up.
    pub(crate) fn polish_key(&mut self, ev: &crate::commands::KeyInput) -> bool {
        if self.jump_active() {
            return self.jump_key(ev);
        }
        self.zen_key(ev)
    }

    /// A mouse button went down: glides stop where they are shown (so the
    /// click lands on the text under the pointer) and jump labels go.
    pub(crate) fn polish_mouse_down(&mut self) {
        self.smooth_scroll_settle(None);
        if self.jump_active() {
            self.cancel_jump();
        }
    }
}
