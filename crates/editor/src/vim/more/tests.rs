//! Tests for `vim/more.rs` and `vim/surround.rs`.

use super::*;
use ide_buffer::{Buffer, BufferId};

#[derive(Default)]
struct Host {
    clip: Option<String>,
    cmds: Vec<HostCommand>,
    nodes: HashMap<SyntaxKind, Vec<SyntaxNode>>,
    path: Option<String>,
    comment: String,
    /// The indent unit (empty: four spaces).
    tab: String,
}
impl VimHost for Host {
    fn clipboard_get(&mut self) -> Option<String> {
        self.clip.clone()
    }
    fn clipboard_set(&mut self, text: &str) {
        self.clip = Some(text.to_string());
    }
    fn line_comment_prefix(&self) -> String {
        if self.comment.is_empty() { "//".into() } else { self.comment.clone() }
    }
    fn tab_string(&self) -> String {
        if self.tab.is_empty() { "    ".into() } else { self.tab.clone() }
    }
    fn command(&mut self, cmd: HostCommand) {
        self.cmds.push(cmd);
    }
    fn syntax_nodes(&mut self, _text: &str, kind: SyntaxKind) -> Vec<SyntaxNode> {
        self.nodes.get(&kind).cloned().unwrap_or_default()
    }
    fn text_width(&self) -> usize {
        30
    }
    fn file_path(&self) -> Option<String> {
        self.path.clone()
    }
}

struct T {
    ed: Editor,
    vim: Vim,
    host: Host,
}

fn t(text: &str) -> T {
    let mut ed = Editor::new(Buffer::from_text(BufferId(1), text));
    ed.viewport.resize(80, 20);
    T { ed, vim: Vim::new(), host: Host::default() }
}

/// `<Esc>`, `<CR>`, `<BS>`, `<Tab>`, `<C-x>` name special keys.
fn parse_keys(s: &str) -> Vec<VimKey> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let rest: String = chars.clone().collect();
        let special = c == '<' && (["Esc>", "CR>", "BS>", "Tab>"].iter().any(|n| rest.starts_with(n)) || (rest.starts_with("C-") && rest.chars().nth(3) == Some('>')));
        if special {
            let mut name = String::new();
            for d in chars.by_ref() {
                if d == '>' {
                    break;
                }
                name.push(d);
            }
            out.push(match name.as_str() {
                "Esc" => VimKey::Esc,
                "CR" => VimKey::Enter,
                "BS" => VimKey::Backspace,
                "Tab" => VimKey::Tab,
                n => VimKey::Ctrl(n.chars().nth(2).unwrap()),
            });
        } else {
            out.push(VimKey::Char(c));
        }
    }
    out
}

impl T {
    fn keys(&mut self, s: &str) -> &mut Self {
        for key in parse_keys(s) {
            let out = self.vim.handle_key(&mut self.ed, key, &mut self.host);
            if out == Outcome::PassThrough {
                match key {
                    VimKey::Char(ch) => {
                        self.ed.type_char_autopair(ch);
                        self.vim.observe_inserted_text(&ch.to_string());
                    }
                    VimKey::Enter => self.ed.insert_newline("    "),
                    VimKey::Backspace => self.ed.backspace_smart(),
                    _ => {}
                }
            }
        }
        self
    }
    fn text(&self) -> String {
        self.ed.buffer.text()
    }
    fn cursor(&self) -> usize {
        self.vim.cursor_offset(&self.ed)
    }
    fn lc(&self) -> (usize, usize) {
        self.ed.buffer.offset_to_line_col(self.cursor())
    }
    fn take(&mut self) -> Vec<HostCommand> {
        std::mem::take(&mut self.host.cmds).into_iter().filter(|c| !matches!(c, HostCommand::PushJump { .. })).collect()
    }
}

fn node(text: &str, whole: &str, body: Option<&str>) -> SyntaxNode {
    let to_char = |b: usize| text[..b].chars().count();
    let s = text.find(whole).unwrap();
    let body = body.map(|b| {
        let bs = s + whole.find(b).unwrap();
        (to_char(bs), to_char(bs + b.len()))
    });
    SyntaxNode { start: to_char(s), end: to_char(s + whole.len()), body, list: 0 }
}

// ------------------------------------------------------------ windows, ex

#[test]
fn ctrl_w_window_keys() {
    let mut s = t("a\n");
    s.keys("<C-w>v<C-w>l<C-w>h<C-w>w<C-w>p<C-w>s<C-w>c<C-w>q<C-w>o<C-w><C-w>");
    assert_eq!(
        s.take(),
        vec![
            HostCommand::Split { vertical: true, file: None, new_file: false },
            HostCommand::FocusWindow(Window::Right),
            HostCommand::FocusWindow(Window::Left),
            HostCommand::FocusWindow(Window::Next),
            HostCommand::FocusWindow(Window::Previous),
            HostCommand::Split { vertical: false, file: None, new_file: false },
            HostCommand::CloseWindow,
            HostCommand::Quit { force: false },
            HostCommand::OnlyWindow,
            HostCommand::FocusWindow(Window::Next),
        ]
    );
    s.keys("<C-w>]");
    assert_eq!(s.take(), vec![HostCommand::Split { vertical: true, file: None, new_file: false }, HostCommand::GoToDefinition]);
    s.keys("<C-w>H<C-w>J<C-w>K<C-w>L<C-w>=<C-w>_<C-w>|<C-w>j<C-w>k");
    assert_eq!(
        s.take(),
        vec![
            HostCommand::MoveWindow(Window::Left),
            HostCommand::MoveWindow(Window::Down),
            HostCommand::MoveWindow(Window::Up),
            HostCommand::MoveWindow(Window::Right),
            HostCommand::EqualizeWindows,
            HostCommand::MaximizeWindow,
            HostCommand::MaximizeWindow,
            HostCommand::FocusWindow(Window::Down),
            HostCommand::FocusWindow(Window::Up),
        ]
    );
    assert_eq!(s.text(), "a\n", "no edits");
}

#[test]
fn ex_window_and_buffer_commands() {
    let mut s = t("a\n");
    s.keys(":sp<CR>:vs src/x.rs<CR>:new<CR>:vnew<CR>:only<CR>:close<CR>:q<CR>:bd!<CR>:e foo.rs<CR>:e!<CR>:bn<CR>:bp<CR>:tabo<CR>:E<CR>");
    assert_eq!(
        s.take(),
        vec![
            HostCommand::Split { vertical: false, file: None, new_file: false },
            HostCommand::Split { vertical: true, file: Some("src/x.rs".into()), new_file: false },
            HostCommand::Split { vertical: false, file: None, new_file: true },
            HostCommand::Split { vertical: true, file: None, new_file: true },
            HostCommand::OnlyWindow,
            HostCommand::CloseWindow,
            HostCommand::Quit { force: false },
            HostCommand::CloseBuffer { force: true },
            HostCommand::Edit("foo.rs".into()),
            HostCommand::Reload { force: true },
            HostCommand::NextTab,
            HostCommand::PrevTab,
            HostCommand::CloseOtherTabs,
            HostCommand::Explore,
        ]
    );
}

#[test]
fn quickfix_commands_go_to_problems_not_code_actions() {
    let mut s = t("a\n");
    s.keys(":cn<CR>:cp<CR>:cn 2<CR>:cc 3<CR>:cc<CR>:cl<CR>:lnext<CR>");
    assert_eq!(
        s.take(),
        vec![
            HostCommand::NextProblem,
            HostCommand::PrevProblem,
            HostCommand::NextProblem,
            HostCommand::NextProblem,
            HostCommand::GotoProblem(Some(3)),
            HostCommand::GotoProblem(None),
            HostCommand::ShowProblems,
            HostCommand::NextDiagnostic,
        ]
    );
}

#[test]
fn bracket_and_lsp_keys() {
    let mut s = t("abc def\n");
    s.keys("]d[d3]d]c[cgdgDgygIgrgAKg.gs<C-]><C-t><C-o><C-i>cd");
    assert_eq!(
        s.take(),
        vec![
            HostCommand::NextDiagnostic,
            HostCommand::PrevDiagnostic,
            HostCommand::NextDiagnostic,
            HostCommand::NextDiagnostic,
            HostCommand::NextDiagnostic,
            HostCommand::NextChange,
            HostCommand::PrevChange,
            HostCommand::GoToDefinition,
            HostCommand::GoToDeclaration,
            HostCommand::GoToTypeDefinition,
            HostCommand::GoToImplementation,
            HostCommand::References,
            HostCommand::References,
            HostCommand::Hover,
            HostCommand::CodeActions,
            HostCommand::GoToSymbol,
            HostCommand::GoToDefinition,
            HostCommand::NavBack,
            HostCommand::NavBack,
            HostCommand::NavForward,
            HostCommand::Rename,
        ]
    );
    assert_eq!(s.text(), "abc def\n");
    s.keys("3gt");
    assert_eq!(s.take(), vec![HostCommand::GoToTab(3)]);
}

#[test]
fn jumps_reach_the_host_jump_list() {
    let mut s = t("one\ntwo\nthree\n");
    s.keys("jlG");
    assert!(s.host.cmds.contains(&HostCommand::PushJump { line: 1, col: 1 }));
    s.host.cmds.clear();
    s.keys("k");
    assert!(s.host.cmds.is_empty(), "plain motions are not jumps");
    s.keys("/one<CR>");
    assert_eq!(s.host.cmds, vec![HostCommand::PushJump { line: 1, col: 0 }]);
}

// ------------------------------------------------------------ folds

#[test]
fn fold_keys() {
    let src = "fn a() {\n    one\n    two\n}\nfn b() {\n    three\n}\n";
    let mut s = t(src);
    s.keys("jzc");
    assert_eq!(s.ed.folds.ranges(), &[(0, 2)]);
    assert_eq!(s.lc().0, 0, "cursor moves to the fold's header");
    s.keys("j");
    assert_eq!(s.lc().0, 3, "j steps over the closed fold");
    s.keys("k");
    assert_eq!(s.lc().0, 0, "k lands on the fold header");
    s.keys("zo");
    assert!(s.ed.folds.is_empty());
    s.keys("za");
    assert_eq!(s.ed.folds.ranges(), &[(0, 2)]);
    s.keys("za");
    assert!(s.ed.folds.is_empty());
    s.keys("zM");
    assert_eq!(s.ed.folds.ranges(), &[(0, 2), (4, 5)]);
    s.keys("zR");
    assert!(s.ed.folds.is_empty());
    s.keys("ggzfj");
    assert_eq!(s.ed.folds.ranges(), &[(0, 1)]);
    s.keys("zE");
    s.keys("gg3zF");
    assert_eq!(s.ed.folds.ranges(), &[(0, 2)]);
    s.keys("zd");
    assert!(s.ed.folds.is_empty());
    s.keys("ggzj");
    assert_eq!(s.lc().0, 4, "zj: start of the next fold");
    s.keys("Gzk");
    assert_eq!(s.lc().0, 5, "zk: end of the previous fold");
    s.keys(":1,3fold<CR>");
    assert_eq!(s.ed.folds.ranges(), &[(0, 2)]);
    s.keys(":1foldopen<CR>");
    assert!(s.ed.folds.is_empty());
    s.keys("ggVjzf");
    assert_eq!(s.ed.folds.ranges(), &[(0, 1)]);
    assert_eq!(s.text(), src, "fold keys never edit");
}

// ------------------------------------------------------------ surround

#[test]
fn surround_add() {
    let mut s = t("hello world\n");
    s.keys("ysiw)");
    assert_eq!(s.text(), "(hello) world\n");
    s.keys("Wysiw(");
    assert_eq!(s.text(), "(hello) ( world )\n");
    let mut s = t("  say hi\n");
    s.keys("yss\"");
    assert_eq!(s.text(), "  \"say hi\"\n");
    let mut s = t("one two three\n");
    s.keys("ys2w]");
    assert_eq!(s.text(), "[one two] three\n");
    let mut s = t("x\n");
    s.keys("ysiw<em>");
    assert_eq!(s.text(), "<em>x</em>\n");
    s.keys("u");
    s.keys("ysiwtdiv class=\"a\"<CR>");
    assert_eq!(s.text(), "<div class=\"a\">x</div>\n");
    let mut s = t("a b\n");
    s.keys("ysawb");
    assert_eq!(s.text(), "(a) b\n", "aw's trailing blank stays outside");
}

#[test]
fn surround_delete_and_change() {
    let mut s = t("f(\"abc\")\n");
    s.keys("fbds\"");
    assert_eq!(s.text(), "f(abc)\n");
    s.keys("u");
    s.keys("cs\"'");
    assert_eq!(s.text(), "f('abc')\n");
    s.keys("cs)]");
    assert_eq!(s.text(), "f['abc']\n");
    s.keys("ds]");
    assert_eq!(s.text(), "f'abc'\n");
    let mut s = t("x = ( 1 + 2 )\n");
    s.keys("f1ds(");
    assert_eq!(s.text(), "x = 1 + 2\n", "an opening bracket takes the inner spaces");
    let mut s = t("<p>hi <b>there</b></p>\n");
    s.keys("fhdst");
    assert_eq!(s.text(), "hi <b>there</b>\n");
    s.keys("u");
    s.keys("ftcst<span>");
    assert_eq!(s.text(), "<p>hi <span>there</span></p>\n");
    let mut s = t("no pairs\n");
    s.keys("ds(");
    assert_eq!(s.text(), "no pairs\n");
}

#[test]
fn surround_visual_and_dot() {
    let mut s = t("abc def\n");
    s.keys("vlS\"");
    assert_eq!(s.text(), "\"ab\"c def\n");
    let mut s = t("  a\n  b\n");
    s.keys("VjS{");
    assert_eq!(s.text(), "  {\n  a\n  b\n  }\n", "linewise: delimiters on lines of their own");
    let mut s = t("one two three\n");
    s.keys("ysiw'W.W.");
    assert_eq!(s.text(), "'one' 'two' 'three'\n");
}

// ------------------------------------------------------------ syntax objects

#[test]
fn function_and_class_objects() {
    let src = "class A {\n    m(x) {\n        return x;\n    }\n}\nfunction f(a, b) { return a; }\n";
    let mut s = t(src);
    let m = node(src, "m(x) {\n        return x;\n    }", Some("{\n        return x;\n    }"));
    let f = node(src, "function f(a, b) { return a; }", Some("{ return a; }"));
    let a = node(src, "class A {\n    m(x) {\n        return x;\n    }\n}", Some("{\n    m(x) {\n        return x;\n    }\n}"));
    s.host.nodes.insert(SyntaxKind::Function, vec![m, f]);
    s.host.nodes.insert(SyntaxKind::Class, vec![a]);
    s.keys("jjdif");
    assert_eq!(s.text(), "class A {\n    m(x) {\n    }\n}\nfunction f(a, b) { return a; }\n", "if: the body's lines");
    s.keys("u");
    s.keys("ggjjdaf");
    assert_eq!(s.text(), "class A {\n}\nfunction f(a, b) { return a; }\n", "af: the whole method, linewise");
    s.keys("u");
    s.keys("Gkfrcifreturn b;<Esc>");
    assert_eq!(s.text(), "class A {\n    m(x) {\n        return x;\n    }\n}\nfunction f(a, b) { return b; }\n", "if on one line: inside the braces");
    s.keys("u");
    s.keys("ggjjvic");
    assert_eq!(s.vim.mode, Mode::VisualLine, "ic selects the class body's lines");
    s.keys("d");
    assert_eq!(s.text(), "class A {\n}\nfunction f(a, b) { return a; }\n");
    s.keys("u");
    s.keys("ggdac");
    assert_eq!(s.text(), "function f(a, b) { return a; }\n");
}

#[test]
fn argument_objects() {
    let src = "call(a, bb, c)\n";
    let mut s = t(src);
    let args = ["a", "bb", "c"].map(|x| {
        let i = src.find(&format!("{x},")).or_else(|| src.find(&format!("{x})"))).unwrap();
        SyntaxNode { start: i, end: i + x.len(), body: None, list: 7 }
    });
    s.host.nodes.insert(SyntaxKind::Argument, args.to_vec());
    s.keys("fbdaa");
    assert_eq!(s.text(), "call(a, c)\n", "aa: the argument and the separator after it");
    s.keys("u");
    s.keys("0fcdaa");
    assert_eq!(s.text(), "call(a, bb)\n", "aa on the last: the separator before it");
    s.keys("u");
    s.keys("0fbciaz<Esc>");
    assert_eq!(s.text(), "call(a, z, c)\n");
    s.keys("u");
    s.keys("0f,dia");
    assert_eq!(s.text(), "call(a, , c)\n", "on a comma: the next argument");
}

#[test]
fn method_jumps() {
    let src = "a\nfunction x() {\n}\nb\nfunction y() {\n}\n";
    let mut s = t(src);
    s.host.nodes.insert(SyntaxKind::Function, vec![node(src, "function x() {\n}", None), node(src, "function y() {\n}", None)]);
    s.keys("]m");
    assert_eq!(s.lc(), (1, 0));
    s.keys("]m");
    assert_eq!(s.lc(), (4, 0));
    s.keys("[m");
    assert_eq!(s.lc(), (1, 0));
    s.keys("]M");
    assert_eq!(s.lc(), (2, 0));
    s.keys("gg2]m");
    assert_eq!(s.lc(), (4, 0));
}

#[test]
fn no_syntax_tree_says_so() {
    let mut s = t("a b\n");
    s.keys("daf");
    assert_eq!(s.text(), "a b\n");
    assert!(s.vim.message.as_deref().unwrap_or("").contains("syntax"));
}

#[test]
fn indent_objects() {
    let src = "if x:\n    a\n\n    b\nc\n";
    let mut s = t(src);
    s.keys("jdii");
    assert_eq!(s.text(), "if x:\nc\n");
    let mut s = t(src);
    s.keys("jdai");
    assert_eq!(s.text(), "c\n");
}

// ------------------------------------------------------------ operators

#[test]
fn rewrap_gq_gw() {
    let mut s = t("// one two three four five six seven eight nine ten\nx\n");
    s.keys("gqq");
    assert_eq!(s.text(), "// one two three four five six\n// seven eight nine ten\nx\n");
    assert_eq!(s.lc().0, 1, "gq: cursor on the last line");
    s.keys("u");
    s.keys("gg5lgww");
    assert_eq!(s.lc(), (0, 5), "gw: cursor stays");
    s.keys("u");
    s.keys(":set tw=20<CR>gqq");
    assert_eq!(s.text(), "// one two three\n// four five six\n// seven eight nine\n// ten\nx\n");
    s.keys("u");
    s.keys(":reflow 40<CR>");
    assert_eq!(s.text(), "// one two three four five six seven\n// eight nine ten\nx\n");
    let mut s = t("a\nb\nc\n\nd\n");
    s.keys("gqip");
    assert_eq!(s.text(), "a b c\n\nd\n");
    s.keys("u");
    s.keys("Vjjgq");
    assert_eq!(s.text(), "a b c\n\nd\n");
}

#[test]
fn rot13_and_comment_operator() {
    let mut s = t("Hello\n");
    s.keys("g?iw");
    assert_eq!(s.text(), "Uryyb\n");
    s.keys("g??");
    assert_eq!(s.text(), "Hello\n");
    let mut s = t("a\nb\nc\n");
    s.keys("gcj");
    assert_eq!(s.text(), "// a\n// b\nc\n");
    s.keys("Gvgc");
    assert_eq!(s.text(), "// a\n// b\n// c\n");
    s.keys("ggVGgc");
    assert_eq!(s.text(), "a\nb\nc\n");
    s.host.comment = "#".into();
    s.keys("gcc");
    assert_eq!(s.text(), "# a\nb\nc\n");
}

#[test]
fn gn_and_cgn_with_dot() {
    let mut s = t("foo x foo y foo\n");
    s.keys("/foo<CR>");
    assert_eq!(s.cursor(), 6);
    s.keys("cgnbar<Esc>");
    assert_eq!(s.text(), "foo x bar y foo\n");
    s.keys(".");
    assert_eq!(s.text(), "foo x bar y bar\n");
    s.keys(".");
    assert_eq!(s.text(), "bar x bar y bar\n");
    let mut s = t("ab ab\n");
    s.keys("/ab<CR>gn");
    assert_eq!(s.vim.mode, Mode::Visual);
    s.keys("d");
    assert_eq!(s.text(), "ab \n");
}

// ------------------------------------------------------------ marks, changes

#[test]
fn marks_are_per_buffer_and_uppercase_are_global() {
    let mut s = t("a\nb\nc\n");
    s.host.path = Some("/p/one.rs".into());
    s.keys("jmajmA");
    // Another buffer.
    let mut other = Editor::new(Buffer::from_text(BufferId(2), "x\ny\nz\nw\n"));
    std::mem::swap(&mut s.ed, &mut other);
    s.host.path = Some("/p/two.rs".into());
    s.keys("G'a");
    assert_eq!(s.lc().0, 3, "'a from the other buffer does not exist here");
    s.keys("'A");
    assert!(s.host.cmds.contains(&HostCommand::OpenAt { path: "/p/one.rs".into(), line: 2, col: 0 }));
    // Back to the first buffer: its marks are there again.
    std::mem::swap(&mut s.ed, &mut other);
    s.host.path = Some("/p/one.rs".into());
    s.keys("gg'a");
    assert_eq!(s.lc().0, 1);
    s.keys("gg'A");
    assert_eq!(s.lc().0, 2, "a global mark in this file is a plain jump");
    s.host.cmds.clear();
    s.keys("<C-^>");
    assert_eq!(s.take(), vec![HostCommand::OpenAt { path: "/p/two.rs".into(), line: 3, col: 0 }], "ctrl-^: the other file where the cursor was");
}

#[test]
fn change_list_and_dot_mark() {
    let mut s = t("a\nb\nc\nd\n");
    s.keys("x");
    s.keys("jjx");
    s.keys("G");
    s.keys("g;");
    assert_eq!(s.lc().0, 2);
    s.keys("g;");
    assert_eq!(s.lc().0, 0);
    s.keys("g,");
    assert_eq!(s.lc().0, 2);
    s.keys("gg`.");
    assert_eq!(s.lc().0, 2);
    let mut s = t("a\nb\n");
    s.keys("jAxy<Esc>gg`.");
    assert_eq!(s.lc().0, 1, "insert-mode typing is a change");
}

// ------------------------------------------------------------ ex extras

#[test]
fn substitute_repeat_and_flags() {
    let mut s = t("a a\na a\na a\n");
    s.keys(":s/a/b/<CR>");
    assert_eq!(s.text(), "b a\na a\na a\n");
    s.keys("j&");
    assert_eq!(s.text(), "b a\nb a\na a\n");
    s.keys("j:&&<CR>");
    assert_eq!(s.text(), "b a\nb a\nb a\n");
    s.keys(":%s/a/c/g<CR>");
    assert_eq!(s.text(), "b c\nb c\nb c\n");
    s.keys(":%s/c/d/<CR>u");
    s.keys("g&");
    assert_eq!(s.text(), "b d\nb d\nb d\n");
    s.keys(":%s/b//n<CR>");
    assert_eq!(s.text(), "b d\nb d\nb d\n", "n: count only");
    assert_eq!(s.vim.message.as_deref(), Some("3 matches"));
    let mut s = t("x\n");
    s.keys(":s<CR>");
    assert!(s.host.cmds.iter().any(|c| matches!(c, HostCommand::Error(m) if m.starts_with("E35"))));
}

#[test]
fn set_ignorecase_and_noh() {
    let mut s = t("Foo foo\n");
    s.keys(":set ic<CR>/foo<CR>");
    assert_eq!(s.vim.search.as_ref().unwrap().matches.len(), 2);
    s.keys(":noh<CR>");
    assert!(s.vim.search_highlights().is_empty());
    s.keys("n");
    assert_eq!(s.vim.search_highlights().len(), 2, "n shows them again");
    s.keys("/FOO<CR>");
    assert_eq!(s.vim.search.as_ref().unwrap().matches.len(), 2, "ic alone ignores case in any pattern");
    s.keys(":set scs<CR>/FOO<CR>");
    assert!(s.vim.search.as_ref().unwrap().matches.is_empty(), "smartcase: an uppercase letter makes it exact");
    s.keys(":set noic<CR>/foo<CR>");
    assert_eq!(s.vim.search.as_ref().unwrap().matches.len(), 1);
}

// ------------------------------------------------------------ insert, misc

#[test]
fn insert_literal_and_completion_keys() {
    let mut s = t("\n");
    s.keys("i<C-v><Tab>x<C-v>(<Esc>");
    assert_eq!(s.text(), "\tx(\n", "ctrl-v inserts the next key as typed (no autopair)");
    s.keys("a<C-n><C-p><C-x><C-o><Esc>");
    assert_eq!(s.take(), vec![HostCommand::Completion { next: true }, HostCommand::Completion { next: false }, HostCommand::Completion { next: true }]);
}

#[test]
fn blank_lines_and_open_under_cursor() {
    let mut s = t("a\nb\n");
    s.keys("] [ ");
    assert_eq!(s.text(), "\na\n\nb\n");
    assert_eq!(s.lc(), (1, 0), "cursor stays on its line");
    let mut s = t("see https://example.com/x, ok\n");
    s.keys("fhgx");
    assert_eq!(s.take(), vec![HostCommand::OpenUrl("https://example.com/x".into())]);
    let mut s = t("open src/main.rs:12 now\n");
    s.keys("fsgf");
    assert_eq!(s.take(), vec![HostCommand::OpenAt { path: "src/main.rs".into(), line: 11, col: 0 }]);
}

#[test]
fn rewrap_undo_restores_each_time() {
    let src = "// one two three four five six seven eight nine ten eleven twelve\nlet x = 1;\n";
    let mut s = t(src);
    s.keys("gggqq");
    assert_ne!(s.text(), src);
    s.keys("u");
    assert_eq!(s.text(), src);
    s.keys(":set tw=20<CR>gggqqu");
    assert_eq!(s.text(), src);
    s.keys(":reflow 40<CR>");
    assert_ne!(s.text(), src);
    s.keys("u");
    assert_eq!(s.text(), src);
}

#[test]
fn edits_and_motions_never_split_a_cluster() {
    let thumb = "\u{1F44D}\u{1F3FD}"; // 👍🏽: two code points, one character
    let e_acute = "e\u{301}"; // e + combining acute
    // x / 3x / X take whole clusters.
    let mut s = t(&format!("{thumb} ok\n"));
    s.keys("x");
    assert_eq!(s.text(), " ok\n");
    let mut s = t(&format!("{thumb} ok\n"));
    s.keys("3x");
    assert_eq!(s.text(), "k\n");
    let mut s = t(&format!("a{thumb}b\n"));
    s.keys("$X");
    assert_eq!(s.text(), "ab\n");
    // r and ~ act on one cluster each.
    let mut s = t(&format!("{e_acute}t{e_acute}\n"));
    s.keys("rX");
    assert_eq!(s.text(), format!("Xt{e_acute}\n"));
    let mut s = t(&format!("{e_acute}t{e_acute}\n"));
    s.keys("~~~");
    assert_eq!(s.text(), "E\u{301}TE\u{301}\n");
    // yl / p / a go after the whole cluster.
    let mut s = t(&format!("{thumb}x\n"));
    s.keys("ylp");
    assert_eq!(s.text(), format!("{thumb}{thumb}x\n"));
    let mut s = t(&format!("{thumb}x\n"));
    s.keys("aZ<Esc>");
    assert_eq!(s.text(), format!("{thumb}Zx\n"));
    // Words: an accent belongs to its letter (w / e / b / de / diw).
    let line = format!("{e_acute}t{e_acute} caf{e_acute} x\n");
    let mut s = t(&line);
    s.keys("w");
    assert_eq!(s.lc(), (0, 6), "w skips the whole word with its accents");
    let mut s = t(&line);
    s.keys("e");
    assert_eq!(s.lc(), (0, 3), "e rests on the last cluster, not its accent");
    let mut s = t(&line);
    s.keys("$b");
    assert_eq!(s.lc(), (0, 6));
    let mut s = t(&line);
    s.keys("de");
    assert_eq!(s.text(), format!(" caf{e_acute} x\n"));
    let mut s = t(&line);
    s.keys("wdiw");
    assert_eq!(s.text(), format!("{e_acute}t{e_acute}  x\n"));
    // Visual: the far end's whole cluster is in.
    let mut s = t(&format!("{thumb}x\n"));
    s.keys("vd");
    assert_eq!(s.text(), "x\n");
}

#[test]
fn vertical_moves_and_blocks_follow_screen_cells() {
    // 日本語 are two cells each: column 2 (語) sits over cells 4–5.
    let mut s = t("日本語 x\nabcdefgh\n");
    s.keys("f語j");
    assert_eq!(s.lc(), (1, 4), "j keeps the screen column");
    s.keys("hk");
    assert_eq!(s.lc(), (0, 1), "cell 3 is inside 本: the cursor rests on it");
    // A block from 本 down: cells 2–3 on both lines.
    let mut s = t("日本語 x\nabcdefgh\n");
    s.keys("l<C-v>jd");
    assert_eq!(s.text(), "日語 x\nabefgh\n");
}

#[test]
fn reindent_writes_tabs_in_a_tab_file() {
    let mut s = t("func main() {\n\tfor {\n  x()\n\n}\n\t}\n");
    s.host.tab = "\t".into();
    s.keys("3G==");
    assert_eq!(s.text(), "func main() {\n\tfor {\n\t\tx()\n\n}\n\t}\n", "one level under `for {{`, as tabs");
    s.keys("ggVG=");
    assert_eq!(s.text(), "func main() {\n\tfor {\n\t\tx()\n\n\t}\n}\n", "blank lines skipped when looking up");
    // Spaces files keep spaces.
    let mut s = t("if (a) {\nb();\n}\n");
    s.keys("2G==");
    assert_eq!(s.text(), "if (a) {\n    b();\n}\n");
}
