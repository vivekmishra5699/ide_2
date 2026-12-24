//! Zen mode and the centred layout.
//!
//! Zen mode (View: Toggle Zen Mode, ⌃⌘Z; VS Code's chord ⌘K Z belongs to
//! the keymap track) hides the side bar, the activity bar, the status bar,
//! the tab strip and breadcrumbs, the bottom panel and the right column,
//! centres the editor at a readable width (`zen_centered_width` columns,
//! 0 = full width), keeps or hides line numbers (`zen_line_numbers`) and,
//! with `zen_full_screen`, goes full screen (never in a test run: recorded
//! as `STATE external: full screen`). Esc Esc or the command leaves it and
//! puts back exactly the layout from before. Panels opened while in zen
//! mode show as usual.
//!
//! The centred layout on its own (View: Toggle Centered Layout) narrows the
//! editor column the same way and leaves everything else.
//!
//! The renderer side (bands drawn over the hidden chrome, the narrowed
//! editor span) is `zen_view.rs`.

use std::time::{Duration, Instant};

use crate::App;

/// What the renderer needs to know.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ZenView {
    /// Zen mode: tab strip, breadcrumbs, status bar and activity bar hidden.
    pub chrome_hidden: bool,
    /// Editor column width in character columns (0 = full width).
    pub center_cols: u32,
    /// Line numbers left out (zen mode with `zen_line_numbers` off).
    pub hide_numbers: bool,
    /// The column's width in pixels (set by the renderer from the font).
    pub center_px: f32,
}

/// The layout zen mode replaced, put back on leaving.
#[derive(Clone, Debug, PartialEq)]
struct Saved {
    sidebar_visible: bool,
    terminal_visible: bool,
    terminal_focused: bool,
    chat_visible: bool,
    browser_visible: bool,
    /// Zen mode made the window full screen (so leaving undoes it).
    went_full_screen: bool,
}

#[derive(Debug, Default)]
pub struct Zen {
    saved: Option<Saved>,
    /// The centred layout on its own.
    pub centered: bool,
    last_esc: Option<Instant>,
    /// Enter zen mode when the window exists (it was on last time).
    restore: bool,
}

/// Two Escapes closer than this leave zen mode.
const ESC_ESC: Duration = Duration::from_millis(600);

impl App {
    pub(crate) fn zen_on(&self) -> bool {
        self.zen.saved.is_some()
    }

    /// The renderer's view of zen mode / the centred layout.
    pub(crate) fn zen_view(&self) -> ZenView {
        let s = &self.user_settings;
        if self.zen_on() {
            ZenView { chrome_hidden: true, center_cols: s.zen_centered_width, hide_numbers: !s.zen_line_numbers, center_px: 0.0 }
        } else if self.zen.centered {
            let cols = if s.zen_centered_width == 0 { 100 } else { s.zen_centered_width };
            ZenView { chrome_hidden: false, center_cols: cols, hide_numbers: false, center_px: 0.0 }
        } else {
            ZenView::default()
        }
    }

    /// Hand the renderer the current zen state (sidebar width included).
    fn zen_sync(&mut self) {
        let v = self.zen_view();
        let sidebar = self.sidebar_visible;
        if let Some(r) = self.renderer.as_mut() {
            r.set_zen(v);
            r.set_sidebar_visible(sidebar);
        }
        self.sync_right_layout();
        self.sync_viewport();
        self.request_redraw();
    }

    /// Zen mode was on when the workspace was left: enter it once the
    /// window exists (`zen_after_window`).
    pub(crate) fn zen_restore_later(&mut self) {
        if self.renderer.is_some() {
            if !self.zen_on() {
                self.toggle_zen_mode();
            }
        } else {
            self.zen.restore = true;
        }
    }

    /// The window and renderer were just made.
    pub(crate) fn zen_after_window(&mut self) {
        if std::mem::take(&mut self.zen.restore) && !self.zen_on() {
            self.toggle_zen_mode();
        }
    }

    pub(crate) fn toggle_zen_mode(&mut self) {
        if self.zen_on() {
            self.leave_zen();
            return;
        }
        let full = self.user_settings.zen_full_screen;
        let mut went_full_screen = false;
        if full {
            if !crate::external_suppressed("full screen (zen mode)".into()) {
                if let Some(w) = self.window.as_ref() {
                    if w.fullscreen().is_none() {
                        w.set_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));
                        went_full_screen = true;
                    }
                }
            }
        }
        self.zen.saved = Some(Saved {
            sidebar_visible: self.sidebar_visible,
            terminal_visible: self.terminal_visible,
            terminal_focused: self.terminal_focused,
            chat_visible: self.chat.visible,
            browser_visible: self.browser.visible,
            went_full_screen,
        });
        // Not saved to settings: leaving puts the side bar back.
        self.sidebar_visible = false;
        self.terminal_visible = false;
        self.terminal_focused = false;
        self.chat.visible = false;
        self.chat.focused = false;
        self.chat.menu = None;
        if self.browser.visible {
            self.set_browser_visible(false);
        }
        self.focus_editor();
        self.zen_sync();
    }

    pub(crate) fn leave_zen(&mut self) {
        let Some(s) = self.zen.saved.take() else { return };
        self.sidebar_visible = s.sidebar_visible;
        self.terminal_visible = s.terminal_visible;
        self.terminal_focused = s.terminal_focused && s.terminal_visible;
        self.chat.visible = s.chat_visible;
        if s.browser_visible != self.browser.visible {
            self.set_browser_visible(s.browser_visible);
        }
        if s.went_full_screen {
            if let Some(w) = self.window.as_ref() {
                w.set_fullscreen(None);
            }
        }
        self.zen.last_esc = None;
        self.zen_sync();
    }

    pub(crate) fn toggle_centered_layout(&mut self) {
        self.zen.centered = !self.zen.centered;
        self.zen_sync();
    }

    /// A key while in zen mode: the second of two quick Escapes leaves it
    /// (the first does what Escape always does). True when used.
    pub(crate) fn zen_key(&mut self, ev: &crate::commands::KeyInput) -> bool {
        if !self.zen_on() {
            return false;
        }
        let pressed = ev.state == winit::event::ElementState::Pressed;
        let esc = matches!(ev.logical_key, winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)) && self.modifiers.is_empty();
        if !pressed {
            return false;
        }
        if !esc {
            self.zen.last_esc = None;
            return false;
        }
        let now = Instant::now();
        if self.zen.last_esc.is_some_and(|t| now.duration_since(t) < ESC_ESC) {
            self.leave_zen();
            return true;
        }
        self.zen.last_esc = Some(now);
        false
    }

    /// `STATE zen: …` for `dump`.
    pub(crate) fn zen_state_line(&self) -> String {
        let (x0, x1) = self.renderer.as_ref().map(|r| r.editor_span()).unwrap_or((0.0, 0.0));
        let sidebar_w = self.renderer.as_ref().map(|r| r.sidebar_w).unwrap_or(0.0);
        format!(
            "STATE zen: on={} centered={} sidebar={} sidebar_w={sidebar_w:.0} terminal={} chat={} browser={} span={x0:.0}..{x1:.0} numbers={}",
            self.zen_on(),
            self.zen.centered,
            self.sidebar_visible,
            self.terminal_visible,
            self.chat.visible,
            self.browser.visible,
            !self.zen_view().hide_numbers
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_view_changes_nothing() {
        let v = ZenView::default();
        assert!(!v.chrome_hidden && v.center_cols == 0 && !v.hide_numbers);
    }
}
