//! VS Code colour themes → this editor's `Theme`.
//!
//! A theme file has two parts. `colors` names workbench surfaces
//! (`editor.background`, `sideBar.background`, …); each `Theme` token takes
//! the first of a short list of those keys the theme defines, and falls back
//! to something derived from the theme's own background and foreground —
//! never to a colour from a different theme, so a sparse theme still looks
//! like itself. `tokenColors` gives colours to TextMate scopes; the syntax
//! palette asks, for each highlight kind, what the theme would give the
//! scopes that kind corresponds to.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use super::manifest::resolve_inside;
use crate::syntax::HIGHLIGHT_NAMES;
use crate::theme::Theme;

type Rgba = [f32; 4];

/// A theme file with its `include`s merged in.
#[derive(Default, Debug)]
pub struct RawTheme {
    pub colors: HashMap<String, Rgba>,
    /// `(scope selector, colour)` in file order (later rules win ties).
    pub tokens: Vec<(String, Rgba)>,
    /// Colour of the rule without a scope (the default text colour).
    pub token_default: Option<Rgba>,
}

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
pub fn parse_color(s: &str) -> Option<Rgba> {
    let h = s.trim().strip_prefix('#')?;
    let hex = |i: usize, n: usize| u8::from_str_radix(h.get(i..i + n)?, 16).ok();
    let (r, g, b, a) = match h.len() {
        3 | 4 => {
            let one = |i: usize| hex(i, 1).map(|v| v * 17);
            (one(0)?, one(1)?, one(2)?, if h.len() == 4 { one(3)? } else { 255 })
        }
        6 | 8 => (hex(0, 2)?, hex(2, 2)?, hex(4, 2)?, if h.len() == 8 { hex(6, 2)? } else { 255 }),
        _ => return None,
    };
    Some([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0])
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]
}

fn with_alpha(c: Rgba, a: f32) -> Rgba {
    [c[0], c[1], c[2], a]
}

/// `top` painted over `bottom` (both straight alpha), as an opaque colour.
fn over(top: Rgba, bottom: Rgba) -> Rgba {
    let a = top[3];
    [top[0] * a + bottom[0] * (1.0 - a), top[1] * a + bottom[1] * (1.0 - a), top[2] * a + bottom[2] * (1.0 - a), 1.0]
}

fn luminance(c: Rgba) -> f32 {
    let lin = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

/// WCAG contrast ratio of two opaque colours.
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Read a theme file, following `include` (paths relative to the including
/// file, kept inside `root`). Included values come first; the including
/// file overrides them.
pub fn load_raw(root: &Path, file: &Path) -> Result<RawTheme, String> {
    let mut raw = RawTheme::default();
    load_into(root, file, &mut raw, 0)?;
    Ok(raw)
}

fn load_into(root: &Path, file: &Path, raw: &mut RawTheme, depth: u8) -> Result<(), String> {
    if depth > 6 {
        return Err("The theme's includes are nested too deeply.".into());
    }
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))?;
    let v: Value = serde_json::from_str(&crate::tasks::strip_jsonc(text.trim_start_matches('\u{feff}'))).map_err(|e| format!("The theme file is not valid JSON: {e}"))?;
    if let Some(inc) = v.get("include").and_then(Value::as_str) {
        if let Some(p) = resolve_inside(root, file.parent().unwrap_or(root), inc) {
            // A missing include is not fatal: the rest still applies.
            let _ = load_into(root, &p, raw, depth + 1);
        }
    }
    if let Some(colors) = v.get("colors").and_then(Value::as_object) {
        for (k, c) in colors {
            if let Some(c) = c.as_str().and_then(parse_color) {
                raw.colors.insert(k.clone(), c);
            }
        }
    }
    // `tokenColors` is a list of rules, or the path of another theme file.
    match v.get("tokenColors") {
        Some(Value::Array(rules)) => {
            for r in rules {
                let Some(fg) = r.get("settings").and_then(|s| s.get("foreground")).and_then(Value::as_str).and_then(parse_color) else { continue };
                let scopes: Vec<String> = match r.get("scope") {
                    Some(Value::String(s)) => s.split(',').map(|x| x.trim().to_string()).collect(),
                    Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).flat_map(|s| s.split(',')).map(|x| x.trim().to_string()).collect(),
                    _ => {
                        raw.token_default = Some(fg);
                        continue;
                    }
                };
                raw.tokens.extend(scopes.into_iter().filter(|s| !s.is_empty()).map(|s| (s, fg)));
            }
        }
        Some(Value::String(path)) if path.ends_with(".json") => {
            if let Some(p) = resolve_inside(root, file.parent().unwrap_or(root), path) {
                let _ = load_into(root, &p, raw, depth + 1);
            }
        }
        _ => {}
    }
    Ok(())
}

impl RawTheme {
    fn get(&self, keys: &[&str]) -> Option<Rgba> {
        keys.iter().find_map(|k| self.colors.get(*k).copied())
    }

    /// The colour the theme gives TextMate scope `scope`: the rule whose
    /// selector is the longest dotted prefix of it. Selectors that depend on
    /// a parent scope (`a b`) or exclude one (`a - b`) are skipped — what
    /// surrounds the token is not known here.
    pub fn token_color(&self, scope: &str) -> Option<Rgba> {
        let mut best: Option<(usize, Rgba)> = None;
        for (sel, color) in &self.tokens {
            if sel.contains(' ') {
                continue;
            }
            let matches = scope == sel || (scope.starts_with(sel.as_str()) && scope.as_bytes().get(sel.len()) == Some(&b'.'));
            // `>=`: of two equally specific rules the later one wins.
            if matches && best.is_none_or(|(n, _)| sel.len() >= n) {
                best = Some((sel.len(), *color));
            }
        }
        best.map(|b| b.1)
    }

    /// First of `scopes` the theme has a colour for.
    fn first_token(&self, scopes: &[&str]) -> Option<Rgba> {
        scopes.iter().find_map(|s| self.token_color(s))
    }
}

/// TextMate scopes each highlight kind stands for, most specific first. The
/// order within `HIGHLIGHT_NAMES` is what `Theme::syntax` is indexed by.
pub fn scopes_for_kind(kind: &str) -> &'static [&'static str] {
    match kind {
        "attribute" => &["entity.other.attribute-name", "meta.decorator", "entity.name.function.decorator", "meta.attribute"],
        "comment" => &["comment"],
        "constant" => &["variable.other.constant", "constant.other", "constant"],
        "constant.builtin" => &["constant.language", "constant"],
        "constructor" => &["entity.name.type.class", "entity.name.class", "entity.name.type", "support.class"],
        "escape" | "string.escape" => &["constant.character.escape", "constant.character"],
        "function" => &["entity.name.function", "support.function", "meta.function-call"],
        "function.builtin" => &["support.function", "entity.name.function"],
        "function.macro" => &["entity.name.function.macro", "entity.name.function.preprocessor", "support.function", "entity.name.function"],
        "function.method" => &["entity.name.function.member", "entity.name.function", "support.function"],
        "keyword" => &["keyword.control", "keyword", "storage.type", "storage"],
        "label" => &["entity.name.label", "entity.name.section"],
        "number" => &["constant.numeric", "constant"],
        "operator" => &["keyword.operator"],
        "property" => &["variable.other.property", "variable.other.member", "variable.other.object.property", "meta.object-literal.key", "support.type.property-name"],
        "punctuation" | "punctuation.bracket" | "punctuation.delimiter" => &["punctuation", "meta.brace"],
        "punctuation.special" => &["punctuation.definition.template-expression", "punctuation.section.embedded", "keyword.operator"],
        "string" => &["string.quoted", "string"],
        "string.special" => &["string.regexp", "constant.other.symbol", "string.other", "string"],
        "tag" => &["entity.name.tag"],
        "type" => &["entity.name.type", "entity.name.class", "support.type", "support.class", "storage.type"],
        "type.builtin" => &["support.type.primitive", "support.type.builtin", "support.type", "storage.type", "entity.name.type"],
        "variable" => &["variable.other.readwrite", "variable.other", "variable"],
        "variable.builtin" => &["variable.language"],
        "variable.parameter" => &["variable.parameter"],
        _ => &[],
    }
}

/// Build a `Theme` from a parsed theme file. `light` is the base the
/// extension declared (`uiTheme`).
pub fn convert(raw: &RawTheme, light: bool) -> Theme {
    let base = if light { Theme::light() } else { Theme::dark() };
    let c = |keys: &[&str]| raw.get(keys);

    // Anchors every fallback hangs off.
    let bg = c(&["editor.background"]).map(|x| over(x, base.bg_editor)).unwrap_or(base.bg_editor);
    // A theme may declare a base that disagrees with its colours; go by
    // what the editor will actually look like.
    let light = luminance(bg) > 0.4;
    let base = if light { Theme::light() } else { Theme::dark() };
    let fg = c(&["editor.foreground", "foreground"]).or(raw.token_default).unwrap_or(base.fg_text);
    let ui_fg = c(&["foreground", "sideBar.foreground", "editor.foreground"]).unwrap_or(fg);
    let solid = |keys: &[&str], under: Rgba| c(keys).map(|x| over(x, under));
    let side = solid(&["sideBar.background", "activityBar.background"], bg).unwrap_or(bg);
    // The accent is the first candidate that stands out from the background
    // *and* has some colour to it: many themes paint buttons a quiet grey,
    // which would leave every highlight in this UI grey too. A grey one is
    // only used when the theme offers nothing chromatic.
    let accent = {
        let candidates: Vec<Rgba> = [
            "button.background",
            "focusBorder",
            "activityBarBadge.background",
            "textLink.foreground",
            "progressBar.background",
            "tab.activeBorderTop",
            "activityBar.activeBorder",
            "editorCursor.foreground",
        ]
        .iter()
        .filter_map(|k| raw.colors.get(*k))
        .map(|x| with_alpha(*x, 1.0))
        .filter(|x| contrast(*x, bg) >= 1.6)
        .collect();
        let chroma = |x: &Rgba| x[0].max(x[1]).max(x[2]) - x[0].min(x[1]).min(x[2]);
        candidates.iter().copied().find(|x| chroma(x) >= 0.15).or(candidates.first().copied()).unwrap_or(base.accent)
    };
    let muted = c(&["descriptionForeground", "tab.inactiveForeground", "sideBar.foreground"]).map(|x| over(x, side)).filter(|x| contrast(*x, side) >= 2.5).unwrap_or(mix(side, ui_fg, 0.68));
    let faint = c(&["disabledForeground", "editorLineNumber.foreground"]).map(|x| over(x, bg)).filter(|x| contrast(*x, bg) >= 1.8).unwrap_or(mix(bg, ui_fg, 0.45));
    // One colour separates every panel here, so take the theme's quietest
    // structural border first (a loud `panel.border` is meant for one edge).
    // A border equal to the surface (a common "borderless" choice) would
    // erase the panel edges this UI relies on, so it must differ a little.
    let border = ["sideBar.border", "editorGroupHeader.tabsBorder", "tab.border", "editorGroup.border", "panel.border", "contrastBorder"]
        .iter()
        .filter_map(|k| raw.colors.get(*k))
        .map(|x| over(*x, bg))
        .find(|x| contrast(*x, bg) >= 1.08 || contrast(*x, side) >= 1.08)
        .unwrap_or(mix(bg, ui_fg, if light { 0.14 } else { 0.10 }));
    let overlay = solid(&["editorWidget.background", "quickInput.background", "menu.background", "dropdown.background", "editorSuggestWidget.background"], bg).unwrap_or(mix(bg, ui_fg, 0.06));
    let border_strong = c(&["editorWidget.border", "widget.border", "menu.border", "input.border", "dropdown.border"]).map(|x| over(x, overlay)).filter(|x| contrast(*x, overlay) >= 1.15).unwrap_or(mix(overlay, ui_fg, 0.18));
    let title = solid(&["titleBar.activeBackground", "editorGroupHeader.tabsBackground", "sideBar.background"], bg).unwrap_or(side);
    let status = solid(&["statusBar.background"], bg).unwrap_or(title);
    let status_fg = c(&["statusBar.foreground"]).map(|x| over(x, status)).filter(|x| contrast(*x, status) >= 2.5).unwrap_or(mix(status, if luminance(status) > 0.4 { [0.0, 0.0, 0.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] }, 0.72));
    let tab_inactive = solid(&["tab.inactiveBackground", "editorGroupHeader.tabsBackground"], bg).unwrap_or(title);
    let selection = c(&["editor.selectionBackground"]).unwrap_or(with_alpha(accent, 0.30));
    // Selected rows keep the normal text colour here, so a selection fill
    // that text can't be read on is swapped for a wash of the accent.
    let selected = c(&["list.activeSelectionBackground", "list.inactiveSelectionBackground", "list.focusBackground"])
        .filter(|x| contrast(ui_fg, over(*x, side)) >= 3.0)
        .unwrap_or(with_alpha(accent, if light { 0.16 } else { 0.22 }));
    let string_color = raw.first_token(scopes_for_kind("string")).unwrap_or(base.fg_code_block);
    let pick = |keys: &[&str], fallback: Rgba| c(keys).unwrap_or(fallback);
    let err = pick(&["editorError.foreground", "errorForeground", "list.errorForeground"], base.error);
    let warn = pick(&["editorWarning.foreground", "list.warningForeground"], base.warning);

    let mut syntax = [fg; 28];
    for (i, name) in HIGHLIGHT_NAMES.iter().enumerate().take(28) {
        syntax[i] = match raw.first_token(scopes_for_kind(name)) {
            Some(col) => over(col, bg),
            // Kinds a theme says nothing about are plain text in VS Code
            // too — except comments, which must not look like code.
            None if *name == "comment" => mix(bg, fg, 0.5),
            None => fg,
        };
    }

    Theme {
        is_light: light,
        bg_editor: bg,
        bg_title: title,
        bg_sidebar: side,
        bg_gutter: solid(&["editorGutter.background"], bg).unwrap_or(bg),
        bg_status: status,
        bg_menu_bar: title,
        bg_overlay: overlay,
        bg_input: solid(&["input.background", "dropdown.background"], bg).unwrap_or(mix(bg, ui_fg, 0.05)),
        border,
        border_strong,
        border_focus: c(&["focusBorder", "inputOption.activeBorder"]).map(|x| with_alpha(x, 1.0)).filter(|x| contrast(*x, bg) >= 1.5).unwrap_or(accent),
        bg_hover: c(&["list.hoverBackground", "toolbar.hoverBackground"]).filter(|x| x[3] > 0.02).unwrap_or(with_alpha(ui_fg, if light { 0.05 } else { 0.06 })),
        bg_active: c(&["list.inactiveSelectionBackground", "toolbar.activeBackground"]).filter(|x| x[3] > 0.02).unwrap_or(with_alpha(ui_fg, if light { 0.09 } else { 0.10 })),
        bg_selected: selected,
        tab_active_bg: solid(&["tab.activeBackground"], bg).unwrap_or(bg),
        tab_inactive_bg: tab_inactive,
        tab_active_indicator: c(&["tab.activeBorderTop", "tab.activeBorder", "tab.selectedBorderTop"]).filter(|x| x[3] > 0.3 && contrast(over(*x, bg), bg) >= 1.3).unwrap_or(accent),
        tab_modified: c(&["tab.activeModifiedBorder", "gitDecoration.modifiedResourceForeground"]).unwrap_or(base.tab_modified),
        scrollbar_track: [0.0; 4],
        scrollbar_thumb: c(&["scrollbarSlider.background"]).unwrap_or(with_alpha(ui_fg, 0.14)),
        scrollbar_thumb_hover: c(&["scrollbarSlider.hoverBackground", "scrollbarSlider.activeBackground"]).unwrap_or(with_alpha(ui_fg, 0.26)),
        fg_text: fg,
        fg_muted: muted,
        fg_faint: faint,
        fg_gutter: c(&["editorLineNumber.foreground"]).map(|x| over(x, bg)).unwrap_or(mix(bg, fg, 0.35)),
        fg_gutter_active: c(&["editorLineNumber.activeForeground"]).map(|x| over(x, bg)).unwrap_or(mix(bg, fg, 0.85)),
        fg_status_text: status_fg,
        cursor: c(&["editorCursor.foreground"]).unwrap_or(fg),
        selection,
        line_highlight: c(&["editor.lineHighlightBackground"]).unwrap_or(with_alpha(fg, if light { 0.04 } else { 0.045 })),
        match_bg: c(&["editor.findMatchHighlightBackground"]).unwrap_or(with_alpha(warn, 0.28)),
        match_current_bg: c(&["editor.findMatchBackground"]).filter(|x| x[3] > 0.1).unwrap_or(with_alpha(warn, 0.55)),
        indent_guide: c(&["editorIndentGuide.background1", "editorIndentGuide.background"]).unwrap_or(with_alpha(fg, 0.08)),
        accent,
        accent_soft: with_alpha(accent, if light { 0.14 } else { 0.18 }),
        error: err,
        warning: warn,
        info: pick(&["editorInfo.foreground"], base.info),
        hint: pick(&["editorHint.foreground"], muted),
        git_added: pick(&["gitDecoration.addedResourceForeground", "gitDecoration.untrackedResourceForeground", "editorGutter.addedBackground"], base.git_added),
        git_modified: pick(&["gitDecoration.modifiedResourceForeground", "editorGutter.modifiedBackground"], base.git_modified),
        git_deleted: pick(&["gitDecoration.deletedResourceForeground", "editorGutter.deletedBackground"], base.git_deleted),
        git_conflict: pick(&["gitDecoration.conflictingResourceForeground"], base.git_conflict),
        git_ignored: pick(&["gitDecoration.ignoredResourceForeground"], faint),
        bg_terminal: solid(&["terminal.background", "panel.background"], bg).unwrap_or(bg),
        fg_terminal: pick(&["terminal.foreground"], fg),
        terminal_cursor: pick(&["terminalCursor.foreground", "editorCursor.foreground"], fg),
        bg_chat: side,
        chat_user: accent,
        chat_assistant: ui_fg,
        chat_system: muted,
        bg_code_block: solid(&["textCodeBlock.background"], side).filter(|x| contrast(*x, side) >= 1.03).unwrap_or(mix(side, if light { [0.0, 0.0, 0.0, 1.0] } else { ui_fg }, 0.06)),
        fg_code_block: string_color,
        breakpoint: pick(&["debugIcon.breakpointForeground"], err),
        debug_stopped: pick(&["debugIcon.breakpointCurrentStackframeForeground"], warn),
        debug_stopped_line_bg: c(&["editor.stackFrameHighlightBackground"]).unwrap_or(with_alpha(warn, 0.14)),
        shadow: c(&["widget.shadow", "scrollbar.shadow"]).filter(|x| x[3] > 0.05).unwrap_or(base.shadow),
        syntax,
    }
}

/// Load `file` (inside extension folder `root`) as a `Theme`.
pub fn load(root: &Path, file: &Path, light: bool) -> Result<Theme, String> {
    let raw = load_raw(root, file)?;
    if raw.colors.is_empty() && raw.tokens.is_empty() {
        return Err("The theme file defines no colours.".into());
    }
    Ok(convert(&raw, light))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(json: &str) -> RawTheme {
        // Tests run in parallel: each call gets a folder of its own.
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("ide2-vstheme-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.json");
        std::fs::write(&f, json).unwrap();
        let r = load_raw(&dir, &f).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    fn hex(c: Rgba) -> String {
        format!("#{:02x}{:02x}{:02x}", (c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8)
    }

    #[test]
    fn colours_parse_in_every_length() {
        assert_eq!(parse_color("#fff"), Some([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(parse_color("#0008").map(|c| (c[3] * 255.0).round() as u8), Some(0x88));
        assert_eq!(parse_color("#282a36").map(hex).as_deref(), Some("#282a36"));
        assert_eq!(parse_color("#282a3680").map(|c| (c[3] * 255.0).round() as u8), Some(0x80));
        assert_eq!(parse_color("red"), None);
        assert_eq!(parse_color("#12"), None);
    }

    const DRACULA: &str = r##"{
        // comments and trailing commas are allowed in theme files
        "name": "Dracula",
        "colors": {
            "editor.background": "#282A36", "editor.foreground": "#F8F8F2",
            "sideBar.background": "#21222C", "statusBar.background": "#191A21",
            "editorCursor.foreground": "#AEAFAD", "editor.selectionBackground": "#44475A",
            "focusBorder": "#6272A4", "button.background": "#44475A",
            "list.activeSelectionBackground": "#44475A", "editorLineNumber.foreground": "#6272A4",
            "editorError.foreground": "#FF5555",
        },
        "tokenColors": [
            { "settings": { "foreground": "#F8F8F2" } },
            { "scope": ["comment", "punctuation.definition.comment"], "settings": { "foreground": "#6272A4" } },
            { "scope": "string", "settings": { "foreground": "#F1FA8C" } },
            { "scope": "constant.numeric, constant.language", "settings": { "foreground": "#BD93F9" } },
            { "scope": "keyword", "settings": { "foreground": "#FF79C6" } },
            { "scope": "keyword.operator", "settings": { "foreground": "#FF79C6" } },
            { "scope": "entity.name.function", "settings": { "foreground": "#50FA7B" } },
            { "scope": ["entity.name.type", "entity.name.class"], "settings": { "foreground": "#8BE9FD", "fontStyle": "italic" } },
            { "scope": "variable.parameter", "settings": { "foreground": "#FFB86C" } },
            { "scope": "entity.name.tag", "settings": { "foreground": "#FF79C6" } },
            { "scope": "meta.embedded string", "settings": { "foreground": "#000000" } },
        ],
    }"##;

    #[test]
    fn a_dark_theme_converts_surface_by_surface() {
        let t = convert(&raw(DRACULA), false);
        assert!(!t.is_light);
        assert_eq!(hex(t.bg_editor), "#282a36");
        assert_eq!(hex(t.fg_text), "#f8f8f2");
        assert_eq!(hex(t.bg_sidebar), "#21222c");
        assert_eq!(hex(t.bg_status), "#191a21");
        assert_eq!(hex(t.selection), "#44475a");
        assert_eq!(hex(t.error), "#ff5555");
        assert_eq!(hex(t.fg_gutter), "#6272a4");
        // Syntax: looked up by the scope each kind stands for.
        let kind = |name: &str| hex(t.syntax[HIGHLIGHT_NAMES.iter().position(|n| *n == name).unwrap()]);
        assert_eq!(kind("comment"), "#6272a4");
        assert_eq!(kind("string"), "#f1fa8c");
        assert_eq!(kind("number"), "#bd93f9");
        assert_eq!(kind("keyword"), "#ff79c6");
        assert_eq!(kind("function"), "#50fa7b");
        assert_eq!(kind("type"), "#8be9fd");
        assert_eq!(kind("variable.parameter"), "#ffb86c");
        assert_eq!(kind("tag"), "#ff79c6");
        // Nothing says what a plain variable is: it is the text colour.
        assert_eq!(kind("variable"), "#f8f8f2");
    }

    #[test]
    fn unreadable_choices_are_replaced_not_copied() {
        let t = convert(&raw(DRACULA), false);
        // `button.background` (#44475A) barely differs from the editor
        // background, so it is not used as the accent…
        assert!(contrast(t.accent, t.bg_editor) >= 1.6, "{}", hex(t.accent));
        // …and text stays readable on a selected row and in the status bar.
        assert!(contrast(t.fg_text, over(t.bg_selected, t.bg_sidebar)) >= 3.0);
        assert!(contrast(t.fg_status_text, t.bg_status) >= 2.5);
        // Borders are derived when the theme gives none.
        assert!(contrast(t.border, t.bg_editor) > 1.05);
    }

    #[test]
    fn the_most_specific_scope_rule_wins_and_parent_selectors_are_skipped() {
        let r = raw(DRACULA);
        assert_eq!(r.token_color("string.quoted.double.js").map(hex).as_deref(), Some("#f1fa8c"));
        assert_eq!(r.token_color("keyword.operator.assignment").map(hex).as_deref(), Some("#ff79c6"));
        assert_eq!(r.token_color("keywordish"), None);
        assert_eq!(r.token_color("support.function"), None);
        assert_eq!(r.token_default.map(hex).as_deref(), Some("#f8f8f2"));
    }

    #[test]
    fn a_light_theme_is_recognized_by_its_background_even_if_mislabelled() {
        let t = convert(&raw(r##"{ "colors": { "editor.background": "#fafafa", "editor.foreground": "#383a42" }, "tokenColors": [] }"##), false);
        assert!(t.is_light);
        // Sparse theme: everything else derives from those two colours.
        assert!(contrast(t.fg_muted, t.bg_sidebar) >= 2.5);
        assert!(luminance(t.bg_overlay) > 0.6);
        let comment = t.syntax[HIGHLIGHT_NAMES.iter().position(|n| *n == "comment").unwrap()];
        assert!(contrast(comment, t.bg_editor) > 1.5 && contrast(comment, t.bg_editor) < contrast(t.fg_text, t.bg_editor));
    }

    #[test]
    fn includes_are_merged_under_the_including_file() {
        let dir = std::env::temp_dir().join(format!("ide2-vstheme-inc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::write(dir.join("base.json"), r##"{ "colors": { "editor.background": "#000000", "editor.foreground": "#111111" }, "tokenColors": [{ "scope": "comment", "settings": { "foreground": "#333333" } }] }"##).unwrap();
        std::fs::write(dir.join("themes/top.json"), r##"{ "include": "../base.json", "colors": { "editor.foreground": "#eeeeee" } }"##).unwrap();
        // An include pointing outside the extension is ignored.
        std::fs::write(dir.join("themes/evil.json"), r##"{ "include": "../../../../etc/hosts", "colors": { "editor.background": "#123456" } }"##).unwrap();
        let r = load_raw(&dir, &dir.join("themes/top.json")).unwrap();
        assert_eq!(r.colors["editor.background"], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(hex(r.colors["editor.foreground"]), "#eeeeee");
        assert_eq!(r.tokens.len(), 1);
        assert!(load_raw(&dir, &dir.join("themes/evil.json")).is_ok());
        assert!(load(&dir, &dir.join("missing.json"), false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
