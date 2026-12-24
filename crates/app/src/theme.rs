//! Design tokens: color themes plus the spacing, radius, and type scales that
//! keep the chrome visually consistent.
//!
//! A `Theme` is a flat, `Copy` bundle covering every surface the app draws —
//! editor, chrome, panels, overlays, terminal, and chat — so no module needs
//! its own hardcoded colors. The active theme comes from `Settings::theme`
//! ("dark" | "light").
//!
//! The scales below exist so layout code stops inventing magic numbers. Sizes
//! step in multiples of 4px, radii in a short ramp keyed to element size, and
//! type in a five-step scale. Reach for the named constant, not the literal.

/// sRGB byte tuple → normalized `[f32; 4]` (matches `renderer::srgb`).
const fn c(r: u8, g: u8, b: u8, a: u8) -> [f32; 4] {
    [
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    ]
}

/// Spacing scale. Every gap, pad, and inset should come from here.
pub mod space {
    /// Hairline separation — icon to its label.
    pub const XXS: f32 = 2.0;
    pub const XS: f32 = 4.0;
    /// The workhorse: padding inside compact rows and buttons.
    pub const SM: f32 = 6.0;
    pub const MD: f32 = 8.0;
    pub const LG: f32 = 12.0;
    pub const XL: f32 = 16.0;
    pub const XXL: f32 = 24.0;
}

/// Corner radii. Small elements get `SM`, panels and popups `MD`/`LG`.
pub mod radius {
    /// Selection pills, badges, tree rows.
    pub const SM: f32 = 4.0;
    /// Buttons, inputs, tabs.
    pub const MD: f32 = 6.0;
    /// Popups, dropdowns, dialogs.
    pub const LG: f32 = 10.0;
    /// Fully round — pass a value larger than any half-extent.
    pub const FULL: f32 = 9999.0;
}

/// Type scale, in points at the app's base DPI.
pub mod font_size {
    /// Badges and counters.
    pub const XS: f32 = 11.0;
    /// Status bar, breadcrumbs, secondary chrome.
    pub const SM: f32 = 12.0;
    /// Default UI text: menus, tabs, tree rows.
    pub const MD: f32 = 13.0;
    /// Panel headings.
    pub const LG: f32 = 14.5;
}

/// Shadow presets: `(blur, spread, y_offset)`. Pair with `Theme::shadow`.
pub mod elevation {
    /// Resting surfaces that need only a hint of separation.
    pub const LOW: (f32, f32, f32) = (8.0, -2.0, 1.0);
    /// Dropdowns and popups.
    pub const MED: (f32, f32, f32) = (16.0, -4.0, 3.0);
    /// Modal overlays — the command palette.
    pub const HIGH: (f32, f32, f32) = (32.0, -8.0, 8.0);
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub is_light: bool,

    // ---- Core surfaces ----
    /// Editor canvas.
    pub bg_editor: [f32; 4],
    /// Title bar / tab strip.
    pub bg_title: [f32; 4],
    /// Sidebar, file tree.
    pub bg_sidebar: [f32; 4],
    pub bg_gutter: [f32; 4],
    pub bg_status: [f32; 4],
    /// Menu bar strip.
    pub bg_menu_bar: [f32; 4],
    /// Floating surfaces: menus, popups, completion, palette.
    pub bg_overlay: [f32; 4],
    /// Text inputs and search fields.
    pub bg_input: [f32; 4],

    // ---- Borders ----
    /// Panel separators and splitters. Deliberately low contrast.
    pub border: [f32; 4],
    /// Outlines on floating surfaces, which need to read against any backdrop.
    pub border_strong: [f32; 4],
    /// Focus ring on the active input.
    pub border_focus: [f32; 4],

    // ---- Interaction states ----
    /// Hover wash for rows, tabs, and menu items.
    pub bg_hover: [f32; 4],
    /// Pressed / active row.
    pub bg_active: [f32; 4],
    /// Selected row in a list (tree, completion, palette, search results).
    pub bg_selected: [f32; 4],

    // ---- Tabs ----
    pub tab_active_bg: [f32; 4],
    pub tab_inactive_bg: [f32; 4],
    /// Accent strip marking the active tab.
    pub tab_active_indicator: [f32; 4],
    /// Dot shown in place of the close button on a modified buffer.
    pub tab_modified: [f32; 4],

    // ---- Scrollbar ----
    pub scrollbar_track: [f32; 4],
    pub scrollbar_thumb: [f32; 4],
    pub scrollbar_thumb_hover: [f32; 4],

    // ---- Foreground ----
    /// Primary text.
    pub fg_text: [f32; 4],
    /// Secondary text: inactive tabs, detail columns, hints.
    pub fg_muted: [f32; 4],
    /// Tertiary text: placeholders, disabled items.
    pub fg_faint: [f32; 4],
    pub fg_gutter: [f32; 4],
    /// Line number on the cursor's line.
    pub fg_gutter_active: [f32; 4],
    pub fg_status_text: [f32; 4],

    // ---- Editor overlays ----
    pub cursor: [f32; 4],
    pub selection: [f32; 4],
    /// Wash behind the line holding the cursor.
    pub line_highlight: [f32; 4],
    /// Other occurrences of the search term.
    pub match_bg: [f32; 4],
    /// The match the cursor is currently on.
    pub match_current_bg: [f32; 4],
    /// Indent guides.
    pub indent_guide: [f32; 4],

    // ---- Accents ----
    pub accent: [f32; 4],
    /// Accent at low opacity, for fills behind accent-colored text.
    pub accent_soft: [f32; 4],

    // ---- Diagnostics ----
    pub error: [f32; 4],
    pub warning: [f32; 4],
    pub info: [f32; 4],
    pub hint: [f32; 4],

    // ---- Version control ----
    pub git_added: [f32; 4],
    pub git_modified: [f32; 4],
    pub git_deleted: [f32; 4],
    pub git_conflict: [f32; 4],
    pub git_ignored: [f32; 4],

    // ---- Terminal ----
    pub bg_terminal: [f32; 4],
    pub fg_terminal: [f32; 4],
    pub terminal_cursor: [f32; 4],

    // ---- Chat / AI panel ----
    pub bg_chat: [f32; 4],
    pub chat_user: [f32; 4],
    pub chat_assistant: [f32; 4],
    pub chat_system: [f32; 4],
    pub bg_code_block: [f32; 4],
    pub fg_code_block: [f32; 4],

    // ---- Debugger ----
    pub breakpoint: [f32; 4],
    pub debug_stopped: [f32; 4],
    pub debug_stopped_line_bg: [f32; 4],

    /// Drop-shadow color for floating surfaces. Alpha is baked in.
    pub shadow: [f32; 4],

    /// Syntax palette, indexed by `syntax::HIGHLIGHT_NAMES` position.
    pub syntax: [[f32; 4]; 28],
}

impl Theme {
    /// The light a raised surface catches along its top edge.
    pub fn highlight(&self) -> [f32; 4] {
        if self.is_light { [1.0, 1.0, 1.0, 0.70] } else { [1.0, 1.0, 1.0, 0.06] }
    }

    /// The shade under a raised control's bottom edge.
    pub fn shade(&self) -> [f32; 4] {
        if self.is_light { [0.0, 0.0, 0.0, 0.08] } else { [0.0, 0.0, 0.0, 0.35] }
    }

    /// The colour of a syntax category (`syntax::HIGHLIGHT_NAMES`).
    pub fn syntax_of(&self, name: &str) -> [f32; 4] {
        crate::syntax::HIGHLIGHT_NAMES.iter().position(|n| *n == name).map_or(self.fg_text, |i| self.syntax[i])
    }

    pub fn from_name(name: &str) -> Theme {
        match name.trim().to_ascii_lowercase().as_str() {
            "light" => Self::light(),
            "dark-modern" => Self::dark_modern(),
            "midnight" => Self::midnight(),
            "dark" | "" => Self::dark(),
            // A theme from an installed extension, by its label.
            // (Its extension may be disabled or gone: the default theme
            // stands in.)
            _ => crate::ext::theme_by_label(name.trim()).unwrap_or_else(Self::midnight),
        }
    }

    /// Neutral graphite with a saturated blue accent, after VS Code's
    /// "Dark Modern": near-black chrome, slightly lifted editor.
    pub fn dark_modern() -> Theme {
        let accent = c(0x00, 0x78, 0xd4, 0xff);
        Theme {
            bg_editor: c(0x1f, 0x1f, 0x1f, 0xff),
            bg_title: c(0x18, 0x18, 0x18, 0xff),
            bg_sidebar: c(0x18, 0x18, 0x18, 0xff),
            bg_gutter: c(0x1f, 0x1f, 0x1f, 0xff),
            bg_status: c(0x18, 0x18, 0x18, 0xff),
            bg_menu_bar: c(0x18, 0x18, 0x18, 0xff),
            bg_overlay: c(0x25, 0x25, 0x26, 0xff),
            bg_input: c(0x31, 0x31, 0x31, 0xff),
            border: c(0x2b, 0x2b, 0x2b, 0xff),
            border_strong: c(0x3c, 0x3c, 0x3c, 0xff),
            border_focus: accent,
            bg_selected: c(0x00, 0x78, 0xd4, 0x40),
            tab_active_bg: c(0x1f, 0x1f, 0x1f, 0xff),
            tab_inactive_bg: c(0x18, 0x18, 0x18, 0xff),
            tab_active_indicator: accent,
            fg_text: c(0xcc, 0xcc, 0xcc, 0xff),
            fg_muted: c(0x9d, 0x9d, 0x9d, 0xff),
            fg_faint: c(0x6e, 0x76, 0x81, 0xff),
            fg_gutter: c(0x6e, 0x76, 0x81, 0xff),
            fg_gutter_active: c(0xcc, 0xcc, 0xcc, 0xff),
            fg_status_text: c(0x9d, 0x9d, 0x9d, 0xff),
            cursor: c(0xae, 0xaf, 0xad, 0xff),
            selection: c(0x26, 0x4f, 0x78, 0xff),
            line_highlight: c(0xff, 0xff, 0xff, 0x0a),
            accent,
            accent_soft: c(0x00, 0x78, 0xd4, 0x2b),
            bg_terminal: c(0x18, 0x18, 0x18, 0xff),
            bg_chat: c(0x18, 0x18, 0x18, 0xff),
            terminal_cursor: accent,
            ..Self::dark()
        }
    }

    /// Deep blue-black, GitHub-dark inspired; high contrast for long days.
    pub fn midnight() -> Theme {
        let accent = c(0x58, 0xa6, 0xff, 0xff);
        Theme {
            bg_editor: c(0x0d, 0x11, 0x17, 0xff),
            bg_title: c(0x01, 0x04, 0x09, 0xff),
            bg_sidebar: c(0x01, 0x04, 0x09, 0xff),
            bg_gutter: c(0x0d, 0x11, 0x17, 0xff),
            bg_status: c(0x01, 0x04, 0x09, 0xff),
            bg_menu_bar: c(0x01, 0x04, 0x09, 0xff),
            bg_overlay: c(0x16, 0x1b, 0x22, 0xff),
            bg_input: c(0x0d, 0x11, 0x17, 0xff),
            border: c(0x21, 0x26, 0x2d, 0xff),
            border_strong: c(0x30, 0x36, 0x3d, 0xff),
            border_focus: accent,
            bg_selected: c(0x38, 0x8b, 0xfd, 0x33),
            tab_active_bg: c(0x0d, 0x11, 0x17, 0xff),
            tab_inactive_bg: c(0x01, 0x04, 0x09, 0xff),
            tab_active_indicator: c(0xf7, 0x81, 0x66, 0xff),
            fg_text: c(0xe6, 0xed, 0xf3, 0xff),
            fg_muted: c(0x8d, 0x96, 0xa0, 0xff),
            fg_faint: c(0x6e, 0x76, 0x81, 0xff),
            fg_gutter: c(0x6e, 0x76, 0x81, 0xff),
            fg_gutter_active: c(0xe6, 0xed, 0xf3, 0xff),
            fg_status_text: c(0x8d, 0x96, 0xa0, 0xff),
            cursor: accent,
            selection: c(0x26, 0x4f, 0x78, 0xcc),
            accent,
            accent_soft: c(0x38, 0x8b, 0xfd, 0x26),
            bg_terminal: c(0x01, 0x04, 0x09, 0xff),
            bg_chat: c(0x01, 0x04, 0x09, 0xff),
            bg_code_block: c(0x16, 0x1b, 0x22, 0xff),
            terminal_cursor: accent,
            ..Self::dark()
        }
    }

    /// Cool-neutral dark theme with a One Dark-derived syntax palette.
    /// The status bar deliberately matches the chrome rather than shouting in
    /// accent color — the accent is reserved for genuine emphasis.
    pub fn dark() -> Theme {
        Theme {
            is_light: false,

            bg_editor: c(0x1e, 0x20, 0x25, 0xff),
            bg_title: c(0x18, 0x1a, 0x1f, 0xff),
            bg_sidebar: c(0x18, 0x1a, 0x1f, 0xff),
            bg_gutter: c(0x1e, 0x20, 0x25, 0xff),
            bg_status: c(0x18, 0x1a, 0x1f, 0xff),
            bg_menu_bar: c(0x18, 0x1a, 0x1f, 0xff),
            bg_overlay: c(0x26, 0x29, 0x30, 0xff),
            bg_input: c(0x14, 0x16, 0x1a, 0xff),

            border: c(0x2b, 0x2e, 0x36, 0xff),
            border_strong: c(0x3b, 0x40, 0x4a, 0xff),
            border_focus: c(0x4f, 0x9b, 0xf5, 0xff),

            bg_hover: c(0xff, 0xff, 0xff, 0x0d),
            bg_active: c(0xff, 0xff, 0xff, 0x16),
            bg_selected: c(0x4f, 0x9b, 0xf5, 0x33),

            tab_active_bg: c(0x1e, 0x20, 0x25, 0xff),
            tab_inactive_bg: c(0x18, 0x1a, 0x1f, 0xff),
            tab_active_indicator: c(0x4f, 0x9b, 0xf5, 0xff),
            tab_modified: c(0xd1, 0x9a, 0x66, 0xff),

            scrollbar_track: c(0x00, 0x00, 0x00, 0x00),
            scrollbar_thumb: c(0xff, 0xff, 0xff, 0x22),
            scrollbar_thumb_hover: c(0xff, 0xff, 0xff, 0x3d),

            fg_text: c(0xd7, 0xda, 0xe0, 0xff),
            fg_muted: c(0x98, 0x9f, 0xab, 0xff),
            fg_faint: c(0x66, 0x6d, 0x7a, 0xff),
            fg_gutter: c(0x52, 0x58, 0x64, 0xff),
            fg_gutter_active: c(0xc3, 0xc8, 0xd1, 0xff),
            fg_status_text: c(0x98, 0x9f, 0xab, 0xff),

            cursor: c(0x4f, 0x9b, 0xf5, 0xff),
            selection: c(0x3d, 0x54, 0x75, 0xcc),
            line_highlight: c(0xff, 0xff, 0xff, 0x08),
            match_bg: c(0xe5, 0xc0, 0x7b, 0x40),
            match_current_bg: c(0xe5, 0xc0, 0x7b, 0x80),
            indent_guide: c(0xff, 0xff, 0xff, 0x0f),

            accent: c(0x4f, 0x9b, 0xf5, 0xff),
            accent_soft: c(0x4f, 0x9b, 0xf5, 0x2b),

            error: c(0xe0, 0x6c, 0x75, 0xff),
            warning: c(0xe5, 0xc0, 0x7b, 0xff),
            info: c(0x61, 0xaf, 0xef, 0xff),
            hint: c(0x8b, 0x92, 0x9e, 0xff),

            git_added: c(0x98, 0xc3, 0x79, 0xff),
            git_modified: c(0x61, 0xaf, 0xef, 0xff),
            git_deleted: c(0xe0, 0x6c, 0x75, 0xff),
            git_conflict: c(0xd1, 0x9a, 0x66, 0xff),
            git_ignored: c(0x5c, 0x63, 0x70, 0xff),

            bg_terminal: c(0x18, 0x1a, 0x1f, 0xff),
            fg_terminal: c(0xd7, 0xda, 0xe0, 0xff),
            terminal_cursor: c(0x4f, 0x9b, 0xf5, 0xff),

            bg_chat: c(0x18, 0x1a, 0x1f, 0xff),
            chat_user: c(0x61, 0xaf, 0xef, 0xff),
            chat_assistant: c(0xce, 0xd2, 0xd9, 0xff),
            chat_system: c(0x8b, 0x92, 0x9e, 0xff),
            bg_code_block: c(0x13, 0x15, 0x18, 0xff),
            fg_code_block: c(0x98, 0xc3, 0x79, 0xff),

            breakpoint: c(0xe0, 0x6c, 0x75, 0xff),
            debug_stopped: c(0xe5, 0xc0, 0x7b, 0xff),
            debug_stopped_line_bg: c(0xe5, 0xc0, 0x7b, 0x1f),

            shadow: c(0x00, 0x00, 0x00, 0x8c),

            syntax: SYNTAX_DARK,
        }
    }

    /// Warm-neutral light theme. Mirrors the dark theme's structure token for
    /// token so every surface stays covered.
    pub fn light() -> Theme {
        Theme {
            is_light: true,

            bg_editor: c(0xfc, 0xfc, 0xfd, 0xff),
            bg_title: c(0xf2, 0xf3, 0xf5, 0xff),
            bg_sidebar: c(0xf6, 0xf7, 0xf8, 0xff),
            bg_gutter: c(0xfc, 0xfc, 0xfd, 0xff),
            bg_status: c(0xf2, 0xf3, 0xf5, 0xff),
            bg_menu_bar: c(0xf2, 0xf3, 0xf5, 0xff),
            bg_overlay: c(0xff, 0xff, 0xff, 0xff),
            bg_input: c(0xff, 0xff, 0xff, 0xff),

            border: c(0xe1, 0xe4, 0xe8, 0xff),
            border_strong: c(0xc9, 0xce, 0xd6, 0xff),
            border_focus: c(0x2f, 0x7d, 0xd8, 0xff),

            bg_hover: c(0x00, 0x00, 0x00, 0x0a),
            bg_active: c(0x00, 0x00, 0x00, 0x14),
            bg_selected: c(0x2f, 0x7d, 0xd8, 0x26),

            tab_active_bg: c(0xfc, 0xfc, 0xfd, 0xff),
            tab_inactive_bg: c(0xf2, 0xf3, 0xf5, 0xff),
            tab_active_indicator: c(0x2f, 0x7d, 0xd8, 0xff),
            tab_modified: c(0xb9, 0x6a, 0x1a, 0xff),

            scrollbar_track: c(0x00, 0x00, 0x00, 0x00),
            scrollbar_thumb: c(0x00, 0x00, 0x00, 0x24),
            scrollbar_thumb_hover: c(0x00, 0x00, 0x00, 0x40),

            fg_text: c(0x24, 0x28, 0x2f, 0xff),
            fg_muted: c(0x5f, 0x66, 0x70, 0xff),
            fg_faint: c(0x8c, 0x93, 0x9d, 0xff),
            fg_gutter: c(0xb0, 0xb6, 0xbf, 0xff),
            fg_gutter_active: c(0x4a, 0x51, 0x5b, 0xff),
            fg_status_text: c(0x5f, 0x66, 0x70, 0xff),

            cursor: c(0x2f, 0x7d, 0xd8, 0xff),
            selection: c(0xb6, 0xd7, 0xfb, 0xcc),
            line_highlight: c(0x00, 0x00, 0x00, 0x07),
            match_bg: c(0xf5, 0xc2, 0x4a, 0x59),
            match_current_bg: c(0xf5, 0xc2, 0x4a, 0xa6),
            indent_guide: c(0x00, 0x00, 0x00, 0x12),

            accent: c(0x2f, 0x7d, 0xd8, 0xff),
            accent_soft: c(0x2f, 0x7d, 0xd8, 0x1f),

            error: c(0xd1, 0x35, 0x3d, 0xff),
            warning: c(0xb1, 0x74, 0x00, 0xff),
            info: c(0x1a, 0x6f, 0xc4, 0xff),
            hint: c(0x5f, 0x66, 0x70, 0xff),

            git_added: c(0x2d, 0x8a, 0x3e, 0xff),
            git_modified: c(0x1a, 0x6f, 0xc4, 0xff),
            git_deleted: c(0xd1, 0x35, 0x3d, 0xff),
            git_conflict: c(0xb9, 0x6a, 0x1a, 0xff),
            git_ignored: c(0x8c, 0x93, 0x9d, 0xff),

            bg_terminal: c(0xf6, 0xf7, 0xf8, 0xff),
            fg_terminal: c(0x24, 0x28, 0x2f, 0xff),
            terminal_cursor: c(0x2f, 0x7d, 0xd8, 0xff),

            bg_chat: c(0xf6, 0xf7, 0xf8, 0xff),
            chat_user: c(0x1a, 0x6f, 0xc4, 0xff),
            chat_assistant: c(0x24, 0x28, 0x2f, 0xff),
            chat_system: c(0x5f, 0x66, 0x70, 0xff),
            bg_code_block: c(0xf0, 0xf1, 0xf3, 0xff),
            fg_code_block: c(0x1d, 0x6b, 0x2c, 0xff),

            breakpoint: c(0xd1, 0x35, 0x3d, 0xff),
            debug_stopped: c(0xb1, 0x74, 0x00, 0xff),
            debug_stopped_line_bg: c(0xf5, 0xc2, 0x4a, 0x33),

            shadow: c(0x1b, 0x1f, 0x26, 0x2e),

            syntax: SYNTAX_LIGHT,
        }
    }
}

/// One Dark-derived palette. Chosen over VS Code "Dark+" because its lower
/// saturation reads more calmly against the cool-neutral surfaces.
const SYNTAX_DARK: [[f32; 4]; 28] = [
    c(0xd1, 0x9a, 0x66, 0xff), // 0  attribute
    c(0x6c, 0x73, 0x82, 0xff), // 1  comment
    c(0xd1, 0x9a, 0x66, 0xff), // 2  constant
    c(0xd1, 0x9a, 0x66, 0xff), // 3  constant.builtin
    c(0xe5, 0xc0, 0x7b, 0xff), // 4  constructor
    c(0x56, 0xb6, 0xc2, 0xff), // 5  escape
    c(0x61, 0xaf, 0xef, 0xff), // 6  function
    c(0x61, 0xaf, 0xef, 0xff), // 7  function.builtin
    c(0x61, 0xaf, 0xef, 0xff), // 8  function.macro
    c(0x61, 0xaf, 0xef, 0xff), // 9  function.method
    c(0xc6, 0x78, 0xdd, 0xff), // 10 keyword
    c(0xab, 0xb2, 0xbf, 0xff), // 11 label
    c(0xd1, 0x9a, 0x66, 0xff), // 12 number
    c(0x56, 0xb6, 0xc2, 0xff), // 13 operator
    c(0xe0, 0x6c, 0x75, 0xff), // 14 property
    c(0xab, 0xb2, 0xbf, 0xff), // 15 punctuation
    c(0xab, 0xb2, 0xbf, 0xff), // 16 punctuation.bracket
    c(0xab, 0xb2, 0xbf, 0xff), // 17 punctuation.delimiter
    c(0x56, 0xb6, 0xc2, 0xff), // 18 punctuation.special
    c(0x98, 0xc3, 0x79, 0xff), // 19 string
    c(0x56, 0xb6, 0xc2, 0xff), // 20 string.escape
    c(0x56, 0xb6, 0xc2, 0xff), // 21 string.special
    c(0xe0, 0x6c, 0x75, 0xff), // 22 tag
    c(0xe5, 0xc0, 0x7b, 0xff), // 23 type
    c(0xe5, 0xc0, 0x7b, 0xff), // 24 type.builtin
    c(0xd7, 0xda, 0xe0, 0xff), // 25 variable
    c(0xe0, 0x6c, 0x75, 0xff), // 26 variable.builtin
    c(0xd7, 0xda, 0xe0, 0xff), // 27 variable.parameter
];

/// One Light-derived palette, tuned for contrast on a near-white canvas.
const SYNTAX_LIGHT: [[f32; 4]; 28] = [
    c(0x98, 0x68, 0x01, 0xff), // 0  attribute
    c(0xa0, 0xa1, 0xa7, 0xff), // 1  comment
    c(0x98, 0x68, 0x01, 0xff), // 2  constant
    c(0x98, 0x68, 0x01, 0xff), // 3  constant.builtin
    c(0xc1, 0x84, 0x01, 0xff), // 4  constructor
    c(0x01, 0x84, 0xbc, 0xff), // 5  escape
    c(0x40, 0x78, 0xf2, 0xff), // 6  function
    c(0x40, 0x78, 0xf2, 0xff), // 7  function.builtin
    c(0x40, 0x78, 0xf2, 0xff), // 8  function.macro
    c(0x40, 0x78, 0xf2, 0xff), // 9  function.method
    c(0xa6, 0x26, 0xa4, 0xff), // 10 keyword
    c(0x38, 0x3a, 0x42, 0xff), // 11 label
    c(0x98, 0x68, 0x01, 0xff), // 12 number
    c(0x01, 0x84, 0xbc, 0xff), // 13 operator
    c(0xe4, 0x56, 0x49, 0xff), // 14 property
    c(0x38, 0x3a, 0x42, 0xff), // 15 punctuation
    c(0x38, 0x3a, 0x42, 0xff), // 16 punctuation.bracket
    c(0x38, 0x3a, 0x42, 0xff), // 17 punctuation.delimiter
    c(0x01, 0x84, 0xbc, 0xff), // 18 punctuation.special
    c(0x50, 0xa1, 0x4f, 0xff), // 19 string
    c(0x01, 0x84, 0xbc, 0xff), // 20 string.escape
    c(0x01, 0x84, 0xbc, 0xff), // 21 string.special
    c(0xe4, 0x56, 0x49, 0xff), // 22 tag
    c(0xc1, 0x84, 0x01, 0xff), // 23 type
    c(0xc1, 0x84, 0x01, 0xff), // 24 type.builtin
    c(0x38, 0x3a, 0x42, 0xff), // 25 variable
    c(0xe4, 0x56, 0x49, 0xff), // 26 variable.builtin
    c(0x38, 0x3a, 0x42, 0xff), // 27 variable.parameter
];
