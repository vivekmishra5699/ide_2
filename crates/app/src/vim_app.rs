//! The app side of vim mode: the host commands of the engine
//! (`ide_editor::vim`) that need more than the buffer — editor groups
//! (`ctrl-w`, `:sp` `:vs` `:only` `:close`), the Problems list and
//! diagnostics (`:cn` `:cp` `:cc` `:cl`, `]d`), git changes (`]c`),
//! language-server jumps (`gD` `gy` `gI`), the jump list, opening files and
//! URLs (`gf` `gx`, global marks) — the syntax nodes behind `af` `ic` `ia`
//! `]m` (a tree-sitter parse of the buffer, made only when such a key is
//! typed), and the Rewrap command.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ide_editor::vim::{HostCommand as H, SyntaxKind, SyntaxNode, Window};

use crate::panes::Dir;

use crate::{commands::Command as C, syntax, App, BottomTab, NavEntry, ToastKind};

impl App {
    fn vim_say(&mut self, m: impl Into<String>) {
        self.vim_message = Some((m.into(), Instant::now() + Duration::from_secs(4)));
    }

    /// Host commands not handled in `run_host_command`.
    pub(crate) fn vim_host_command(&mut self, cmd: H) {
        match cmd {
            H::Split { vertical, file, new_file } => self.vim_split(vertical, file, new_file),
            H::FocusWindow(w) => self.vim_focus_window(w),
            H::MoveWindow(w) => {
                let dir = match w {
                    Window::Left => Dir::Left,
                    Window::Right => Dir::Right,
                    Window::Up => Dir::Up,
                    _ => Dir::Down,
                };
                self.move_group_to_edge(dir);
            }
            H::EqualizeWindows => self.even_group_sizes(),
            H::MaximizeWindow => {
                if self.pane_zoom.is_none() {
                    self.toggle_maximize_group();
                }
            }
            H::CloseWindow => self.vim_close_window(),
            H::OnlyWindow => {
                if self.group_count > 1 {
                    self.merge_groups();
                }
            }
            H::CloseBuffer { force } => {
                if force {
                    self.active_file_mut().editor.buffer.mark_saved();
                }
                if self.active_file().editor.buffer.is_modified() {
                    self.vim_say("E37: No write since last change (add ! to override)");
                    return;
                }
                self.close_tab(self.active_idx);
            }
            H::CloseOtherTabs => self.run_command(C::CloseOtherTabs),
            H::Reload { force } => {
                if self.active_file().untitled {
                    self.vim_say("E32: No file name");
                } else if self.active_file().editor.buffer.is_modified() && !force {
                    self.vim_say("E37: No write since last change (add ! to override)");
                } else {
                    self.reload_active_file();
                }
            }
            H::GoToTab(n) => {
                let n = n.min(self.files.len());
                self.run_command(C::Tab(n));
            }
            H::Explore => self.run_command(C::FocusExplorer),
            H::NextDiagnostic => self.jump_diagnostic(true),
            H::PrevDiagnostic => self.jump_diagnostic(false),
            H::NextProblem => self.vim_problem(1, None),
            H::PrevProblem => self.vim_problem(-1, None),
            H::GotoProblem(n) => self.vim_problem(0, n),
            H::ShowProblems => {
                self.terminal_visible = true;
                self.bottom_tab = BottomTab::Problems;
                self.request_redraw();
            }
            // `]c` / `[c`: the git gutter's hunks (`git_ui::goto_change`).
            H::NextChange => {
                if self.goto_change(1) {
                    self.vim_say_change_index();
                }
            }
            H::PrevChange => {
                if self.goto_change(-1) {
                    self.vim_say_change_index();
                }
            }
            H::GoToDeclaration => self.vim_lsp_command(&["GoToDeclaration"], "Go to Declaration"),
            H::GoToTypeDefinition => self.vim_lsp_command(&["GoToTypeDefinition"], "Go to Type Definition"),
            H::GoToImplementation => self.vim_lsp_command(&["GoToImplementation", "GoToImplementations"], "Go to Implementation"),
            H::Completion { next } => match self.completion.as_mut() {
                Some(c) if !c.items.is_empty() => {
                    let n = c.items.len();
                    c.selected = if next { (c.selected + 1) % n } else { (c.selected + n - 1) % n };
                    self.resolve_selected_completion();
                }
                _ => self.request_completion(),
            },
            H::OpenUrl(url) => {
                self.vim_say(format!("Opening {url}"));
                crate::open_in_browser(&url);
            }
            H::OpenAt { path, line, col } => self.vim_open_at(&path, line, col),
            H::JumpLabels => self.start_jump(true),
            H::PushJump { line, col } => {
                if !self.active_file().untitled {
                    let path = self.active_file().path.clone();
                    self.nav.push(NavEntry { path, line, col });
                }
            }
            // The rest are handled in `run_host_command`.
            _ => {}
        }
    }

    /// `:set [no]number`, `:set [no]wrap`.
    pub(crate) fn vim_set_option(&mut self, name: &str, on: bool) {
        match name {
            "wrap" => {
                self.user_settings.word_wrap = if on { "on" } else { "off" }.to_string();
                self.persist_settings();
                self.sync_viewport();
                self.active_file_mut().editor.reveal_cursor();
            }
            "number" if !on => self.vim_say("Line numbers are always shown (:set rnu for relative ones)"),
            _ => {}
        }
    }

    /// A path typed in vim (`:vs x`, `gf`): absolute, or relative to the
    /// active file's folder, then the workspace.
    fn vim_resolve(&self, p: &str) -> PathBuf {
        let p = p.strip_prefix("~/").map(|rest| dirs::home_dir().unwrap_or_default().join(rest)).unwrap_or_else(|| PathBuf::from(p));
        if p.is_absolute() {
            return p;
        }
        if let Some(dir) = self.active_file().path.parent() {
            let c = dir.join(&p);
            if c.exists() {
                return c;
            }
        }
        self.workspace_root.join(p)
    }

    /// `:sp` / `:vs` / `:new`, `ctrl-w s` / `v` / `n`: a pane below
    /// (`:sp`) or to the right (`:vs`), focused.
    fn vim_split(&mut self, vertical: bool, file: Option<String>, new_file: bool) {
        let path = match &file {
            Some(f) => {
                let p = self.vim_resolve(f);
                if !p.is_file() {
                    self.vim_say(format!("E484: Can't open file {f}"));
                    return;
                }
                Some(p)
            }
            None => None,
        };
        let dir = if vertical { Dir::Right } else { Dir::Down };
        if path.is_none() && !new_file {
            // The same file in the new pane.
            self.split_dir(dir);
            return;
        }
        // A view of the active file there first, then the file (or a new
        // buffer) in its place.
        let before = self.files.len();
        self.split_dir(dir);
        if self.files.len() == before {
            return;
        }
        let view = self.active_file().editor.buffer.id.0;
        let target = self.focused_group();
        match path {
            Some(p) => {
                if let Some(src) = self.files.iter().position(|f| f.path == p && f.is_doc() && f.editor.buffer.id.0 != view) {
                    let v = self.make_view_of(src, target);
                    self.files.push(v);
                    self.active_idx = self.files.len() - 1;
                    self.on_active_file_changed();
                } else {
                    self.open_file(p);
                    let i = self.active_idx;
                    self.files[i].group = target;
                }
            }
            None => {
                self.new_untitled_file();
                let i = self.files.len() - 1;
                self.files[i].group = target;
                self.active_idx = i;
                self.on_active_file_changed();
            }
        }
        if self.active_file().editor.buffer.id.0 != view {
            if let Some(i) = self.files.iter().position(|f| f.editor.buffer.id.0 == view) {
                self.close_tabs(vec![self.files[i].editor.buffer.id.0]);
            }
        }
        self.normalize_groups();
        self.sync_viewport();
        self.save_session();
        self.request_redraw();
    }

    fn vim_focus_window(&mut self, w: Window) {
        if self.group_count < 2 {
            return;
        }
        match w {
            Window::Left => _ = self.focus_group_dir(Dir::Left),
            Window::Right => _ = self.focus_group_dir(Dir::Right),
            Window::Up => _ = self.focus_group_dir(Dir::Up),
            Window::Down => _ = self.focus_group_dir(Dir::Down),
            Window::First => self.focus_group_nth(1),
            Window::Last => self.focus_group_nth(self.group_count),
            Window::Next => self.focus_group_step(1),
            Window::Prev => self.focus_group_step(-1),
            Window::Previous => match self.pane_prev_focus.filter(|&g| g < self.group_count) {
                Some(g) => self.focus_group(g),
                None => self.focus_group_step(-1),
            },
        }
    }

    /// `:close`, `ctrl-w c`, and `:q` while split: close the focused pane;
    /// its tabs move to a neighbour.
    pub(crate) fn vim_close_window(&mut self) {
        if self.group_count < 2 {
            self.vim_say("E444: Cannot close last window");
            return;
        }
        self.close_group_keep_tabs();
        self.save_session();
    }

    /// `:cn` (`step` 1), `:cp` (-1), `:cc [n]` (0): the Problems rows in
    /// their order, which spans files.
    fn vim_problem(&mut self, step: isize, nth: Option<usize>) {
        let rows = self.problem_rows();
        let len = rows.len();
        if len == 0 {
            self.vim_say("E42: No Errors");
            return;
        }
        let path = self.active_file().path.clone();
        let (cl, cc) = self.cursor_lc();
        let here = |r: &crate::renderer::ProblemRow| r.path == path && r.line == cl && r.col == cc;
        let on_line = |r: &crate::renderer::ProblemRow| r.path == path && r.line == cl;
        let idx = match (nth, step) {
            (Some(n), _) => n.saturating_sub(1).min(len - 1),
            (None, 0) => self.vim_problem.min(len - 1),
            (None, s) => {
                let current = if rows.get(self.vim_problem).is_some_and(here) {
                    Some(self.vim_problem)
                } else {
                    rows.iter().position(here).or_else(|| rows.iter().position(on_line))
                };
                match current {
                    Some(i) => {
                        let j = i as isize + s;
                        if j < 0 || j >= len as isize {
                            self.vim_say("E553: No more items");
                            return;
                        }
                        j as usize
                    }
                    // Not on a problem: start at the first (`:cp`: the last).
                    None => {
                        if s > 0 {
                            0
                        } else {
                            len - 1
                        }
                    }
                }
            }
        };
        self.vim_problem = idx;
        let r = rows[idx].clone();
        self.record_nav();
        if r.path != path {
            self.open_file(r.path.clone());
        }
        self.goto_line_col(r.line, r.col);
        self.active_file_mut().editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
        self.vim_say(format!("({} of {len}) {}", idx + 1, r.message));
    }

    /// A language-server command another part of the app may provide,
    /// found by name; "not available" until it exists.
    /// After `]c` / `[c`: "Change k of n" (the hunk the caret landed on).
    fn vim_say_change_index(&mut self) {
        let (line, _) = self.cursor_lc();
        let f = self.active_file();
        let last = f.editor.buffer.line_count().saturating_sub(1) as u32;
        let n = f.git_diff.hunks.len();
        if let Some(k) = f.git_diff.hunks.iter().position(|g| g.hunk.new_start.min(last) == line) {
            self.vim_say(format!("Change {} of {n}", k + 1));
        }
    }

    fn vim_lsp_command(&mut self, names: &[&str], label: &str) {
        let found = C::all().into_iter().find(|c| names.contains(&format!("{c:?}").as_str()));
        match found {
            Some(c) => self.run_command(c),
            None => self.vim_say(format!("{label}: not available yet")),
        }
    }

    /// `gf` / a global mark / `ctrl-^`: open `path` at (line, col).
    fn vim_open_at(&mut self, path: &str, line: usize, col: usize) {
        let p = self.vim_resolve(path);
        if !p.is_file() {
            self.vim_say(format!("E447: Can't find file \"{path}\""));
            return;
        }
        if self.active_file().path != p {
            self.open_file(p);
        }
        let f = self.active_file_mut();
        let last = f.editor.buffer.line_count().saturating_sub(1);
        let l = line.min(last);
        let len = f.editor.buffer.line(l).map(|t| t.trim_end_matches(['\n', '\r']).chars().count()).unwrap_or(0);
        self.goto_line_col(l as u32, col.min(len) as u32);
    }

    /// The Rewrap command (⌥Q): the comment / paragraph at the cursor, or
    /// the selected lines — only comments in code, anything in prose.
    pub(crate) fn rewrap_active(&mut self) {
        let width = self.active_settings().preferred_line_length.max(10) as usize;
        let comment = self.comment_prefix();
        let ext = self.active_file().path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let prose = self.active_file().untitled || matches!(ext.as_str(), "md" | "markdown" | "mdx" | "txt" | "text" | "rst" | "adoc" | "org" | "tex");
        let mut changed = false;
        self.edit_op(|e| changed = e.rewrap(width, &comment, prose));
        if !changed {
            self.toast(ToastKind::Info, "Nothing to rewrap here");
        }
    }

    /// `STATE vim: …` for scripted tests.
    pub(crate) fn vim_state_line(&self) -> Option<String> {
        let v = self.vim.as_ref()?;
        let f = self.active_file();
        Some(format!(
            "STATE vim: mode={:?} status={:?} message={:?} folds={:?} highlights={} cmdline={:?} jumps={}",
            v.mode,
            v.status_text(),
            self.vim_message.as_ref().map(|m| m.0.as_str()),
            f.editor.folds.ranges(),
            v.search_highlights().len(),
            v.cmdline.as_ref().map(|c| format!("{}{}", c.kind, c.text)),
            self.nav.entries.len(),
        ))
    }
}

/// Vim's clipboard in a background test run (the system one is the
/// owner's): `Some(text)` sets it, `None` reads it.
pub(crate) fn test_clipboard(set: Option<&str>) -> Option<String> {
    static CLIP: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut c = CLIP.lock().ok()?;
    if let Some(t) = set {
        *c = Some(t.to_string());
    }
    c.clone()
}

// ---------------------------------------------------------------- syntax nodes

/// Definition kinds for `af` / `ac`, per grammar.
fn is_function(lang: syntax::Lang, k: &str) -> bool {
    use syntax::Lang::*;
    match lang {
        Rust => matches!(k, "function_item" | "closure_expression"),
        Js | Ts | Tsx => matches!(
            k,
            "function_declaration" | "generator_function_declaration" | "function_expression" | "function" | "generator_function" | "arrow_function" | "method_definition"
        ),
        Python => matches!(k, "function_definition" | "lambda"),
        Go => matches!(k, "function_declaration" | "method_declaration" | "func_literal"),
        C | Cpp => matches!(k, "function_definition" | "lambda_expression"),
        Bash => k == "function_definition",
        _ => false,
    }
}

fn is_class(lang: syntax::Lang, k: &str) -> bool {
    use syntax::Lang::*;
    match lang {
        Rust => matches!(k, "struct_item" | "enum_item" | "union_item" | "trait_item" | "impl_item" | "mod_item"),
        Js | Ts | Tsx => matches!(k, "class_declaration" | "class" | "abstract_class_declaration" | "interface_declaration" | "enum_declaration"),
        Python => k == "class_definition",
        Go => k == "type_declaration",
        C | Cpp => matches!(k, "struct_specifier" | "class_specifier" | "enum_specifier" | "union_specifier"),
        _ => false,
    }
}

/// Nodes whose named children are arguments / parameters / list items.
fn is_list(lang: syntax::Lang, k: &str) -> bool {
    use syntax::Lang::*;
    match lang {
        Rust => matches!(k, "arguments" | "parameters" | "type_arguments" | "type_parameters" | "tuple_expression" | "array_expression" | "tuple_pattern" | "closure_parameters" | "tuple_type"),
        Js | Ts | Tsx => matches!(k, "arguments" | "formal_parameters" | "type_arguments" | "type_parameters" | "array" | "object" | "array_pattern" | "object_pattern" | "tuple_type"),
        Python => matches!(k, "argument_list" | "parameters" | "lambda_parameters" | "list" | "tuple" | "set" | "dictionary" | "type_parameter"),
        Go => matches!(k, "argument_list" | "parameter_list" | "literal_value" | "type_arguments"),
        C | Cpp => matches!(k, "argument_list" | "parameter_list" | "initializer_list" | "template_argument_list" | "template_parameter_list"),
        _ => false,
    }
}

/// The body of a definition: its `body` field, else a block-like child.
fn body_of<'a>(n: tree_sitter::Node<'a>) -> Option<tree_sitter::Node<'a>> {
    if let Some(b) = n.child_by_field_name("body") {
        return Some(b);
    }
    // Go `type X struct { … }`: the field list, a couple of levels down.
    let mut stack = vec![(n, 0)];
    while let Some((x, depth)) = stack.pop() {
        let mut c = x.walk();
        for ch in x.named_children(&mut c) {
            if matches!(ch.kind(), "field_declaration_list" | "declaration_list" | "class_body" | "block" | "compound_statement" | "statement_block" | "method_spec_list" | "enum_body") {
                return Some(ch);
            }
            if depth < 2 {
                stack.push((ch, depth + 1));
            }
        }
    }
    None
}

/// Syntax nodes of `kind` in `text`, char offsets (`VimHost::syntax_nodes`).
pub(crate) fn syntax_nodes(lang: syntax::Lang, text: &str, kind: SyntaxKind) -> Vec<SyntaxNode> {
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&syntax::language(lang)).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(text, None) else { return Vec::new() };
    // byte → char offset.
    let mut to_char: Vec<u32> = vec![0; text.len() + 1];
    let mut ci = 0u32;
    for (bi, ch) in text.char_indices() {
        for b in 0..ch.len_utf8() {
            to_char[bi + b] = ci;
        }
        ci += 1;
    }
    to_char[text.len()] = ci;
    let ch = |b: usize| to_char[b.min(text.len())] as usize;
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let n = cursor.node();
        let k = n.kind();
        match kind {
            SyntaxKind::Function | SyntaxKind::Class => {
                // (Named: the `class` / `function` keywords share the kind.)
                let hit = n.is_named() && if kind == SyntaxKind::Function { is_function(lang, k) } else { is_class(lang, k) };
                if hit {
                    // Decorators and `export` belong to the definition.
                    let outer = match n.parent() {
                        Some(p) if matches!(p.kind(), "decorated_definition" | "export_statement") => p,
                        _ => n,
                    };
                    let body = body_of(n).map(|b| (ch(b.start_byte()), ch(b.end_byte())));
                    out.push(SyntaxNode { start: ch(outer.start_byte()), end: ch(outer.end_byte()), body, list: 0 });
                }
            }
            SyntaxKind::Argument => {
                if is_list(lang, k) {
                    let mut c = n.walk();
                    for item in n.named_children(&mut c) {
                        if item.kind().contains("comment") {
                            continue;
                        }
                        out.push(SyntaxNode { start: ch(item.start_byte()), end: ch(item.end_byte()), body: None, list: n.id() });
                    }
                }
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                continue 'walk;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice(text: &str, s: usize, e: usize) -> String {
        text.chars().skip(s).take(e - s).collect()
    }

    #[test]
    fn typescript_functions_classes_arguments() {
        let src = "export class Box {\n  get(a: number, b = 2) {\n    return a + b;\n  }\n}\nconst f = (x) => x * 2;\nf(1, [2, 3]);\n";
        let lang = syntax::Lang::Ts;
        let fns = syntax_nodes(lang, src, SyntaxKind::Function);
        let texts: Vec<String> = fns.iter().map(|n| slice(src, n.start, n.end)).collect();
        assert!(texts.iter().any(|t| t.starts_with("get(a: number")), "{texts:?}");
        assert!(texts.contains(&"(x) => x * 2".to_string()), "{texts:?}");
        let m = fns.iter().find(|n| slice(src, n.start, n.end).starts_with("get")).unwrap();
        let (bs, be) = m.body.unwrap();
        assert!(slice(src, bs, be).starts_with('{') && slice(src, bs, be).ends_with('}'));
        let classes = syntax_nodes(lang, src, SyntaxKind::Class);
        assert_eq!(classes.len(), 1);
        assert!(slice(src, classes[0].start, classes[0].end).starts_with("export class Box"), "export belongs to the class");
        let args = syntax_nodes(lang, src, SyntaxKind::Argument);
        let texts: Vec<String> = args.iter().map(|n| slice(src, n.start, n.end)).collect();
        for want in ["a: number", "b = 2", "x", "1", "[2, 3]", "2", "3"] {
            assert!(texts.contains(&want.to_string()), "{want} in {texts:?}");
        }
    }

    #[test]
    fn python_decorated_function_and_block_body() {
        let src = "class A:\n    @staticmethod\n    def f(x, y):\n        return x\n";
        let fns = syntax_nodes(syntax::Lang::Python, src, SyntaxKind::Function);
        assert_eq!(fns.len(), 1);
        assert!(slice(src, fns[0].start, fns[0].end).starts_with("@staticmethod"));
        let (bs, be) = fns[0].body.unwrap();
        assert_eq!(slice(src, bs, be), "return x");
        let args = syntax_nodes(syntax::Lang::Python, src, SyntaxKind::Argument);
        assert_eq!(args.iter().map(|n| slice(src, n.start, n.end)).collect::<Vec<_>>(), vec!["x", "y"]);
    }

    #[test]
    fn char_offsets_past_non_ascii() {
        let src = "// héllo ✓\nfn f(a: u8) {}\n";
        let fns = syntax_nodes(syntax::Lang::Rust, src, SyntaxKind::Function);
        assert_eq!(slice(src, fns[0].start, fns[0].end), "fn f(a: u8) {}");
    }
}
