//! Vim emulation layered on top of [`Editor`].
//!
//! Pure state machine: the app feeds [`VimKey`]s in, gets an [`Outcome`]
//! back, and supplies a [`VimHost`] for the few things that live outside the
//! buffer (clipboard, `:w`, `:q`, tabs, LSP jumps). Design follows Zed's
//! `vim` crate: modes, an operator stack, pre/post counts, motions with a
//! linewise/inclusive/exclusive kind and Vim's edge-case rules, text objects,
//! registers, `.` repeat by key replay, and a `:` command line.

use std::collections::HashMap;

use ide_buffer::selection::Selection;

use crate::editor::{is_word_char, Editor, ScrollTo};

mod more;
mod surround;

// ---------------------------------------------------------------- keys

/// A keystroke as the vim layer sees it. `Char` carries the typed character
/// (already shifted, e.g. `'A'`); control-modified letters arrive as
/// `Ctrl('a')`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VimKey {
    Char(char),
    Ctrl(char),
    Esc,
    Enter,
    Backspace,
    Delete,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

impl VimKey {
    fn digit(self) -> Option<usize> {
        match self {
            VimKey::Char(c) if c.is_ascii_digit() => Some(c as usize - '0' as usize),
            _ => None,
        }
    }
    fn label(self) -> String {
        match self {
            VimKey::Char(c) => c.to_string(),
            VimKey::Ctrl(c) => format!("^{}", c.to_ascii_uppercase()),
            VimKey::Esc => "<Esc>".into(),
            VimKey::Enter => "<CR>".into(),
            VimKey::Backspace => "<BS>".into(),
            VimKey::Delete => "<Del>".into(),
            VimKey::Tab => "<Tab>".into(),
            VimKey::Up => "<Up>".into(),
            VimKey::Down => "<Down>".into(),
            VimKey::Left => "<Left>".into(),
            VimKey::Right => "<Right>".into(),
            VimKey::Home => "<Home>".into(),
            VimKey::End => "<End>".into(),
            VimKey::PageUp => "<PgUp>".into(),
            VimKey::PageDown => "<PgDn>".into(),
        }
    }
}

/// What the app should do after handing a key to vim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Vim consumed the key; redraw.
    Handled,
    /// Vim didn't want it (insert-mode typing): run the normal editor path.
    PassThrough,
}

/// Requests the vim layer makes of the surrounding application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCommand {
    Save,
    SaveAll,
    /// Close the current tab; `force` discards unsaved changes.
    Quit { force: bool },
    QuitAll { force: bool },
    SaveAndQuit,
    /// `:e path`
    Edit(String),
    NextTab,
    PrevTab,
    GoToDefinition,
    Hover,
    References,
    Rename,
    CodeActions,
    Format,
    NavBack,
    NavForward,
    ToggleTerminal,
    CommandPalette,
    GoToSymbol,
    FileFinder,
    /// `:set` option changed.
    SetOption { name: String, on: bool },
    /// Something to show in the status bar.
    Message(String),
    Error(String),
    /// `:sp` / `:vs` / `:new` / `:vnew`, `ctrl-w s` / `v` / `n`: open the
    /// split and focus it. `file` is opened there (`:vs path`), `new_file`
    /// puts an empty buffer there (`:new`).
    Split { vertical: bool, file: Option<String>, new_file: bool },
    Shell(String),
    // ---- windows (editor groups)
    /// `ctrl-w h j k l w W p t b`: focus another editor group.
    FocusWindow(Window),
    /// `:clo[se]`, `ctrl-w c`: close the focused group; its tabs stay open
    /// in the other one.
    CloseWindow,
    /// `:on[ly]`, `ctrl-w o`: back to one group.
    OnlyWindow,
    /// `ctrl-w H J K L`: move the focused group to the far left / bottom /
    /// top / right, spanning that edge.
    MoveWindow(Window),
    /// `ctrl-w =`: make the groups the same size.
    EqualizeWindows,
    /// `ctrl-w _` / `ctrl-w |`: the focused group as large as it goes.
    MaximizeWindow,
    /// `:bd[!]`: close the tab (`:q` closes the group when split).
    CloseBuffer { force: bool },
    /// `:tabo[nly]`
    CloseOtherTabs,
    /// `:e` / `:e!`: reload the file from disk (`force` discards changes).
    Reload { force: bool },
    /// `{N}gt`: the N-th tab (1-based).
    GoToTab(usize),
    /// `:E[xplore]`: show and focus the file explorer.
    Explore,
    // ---- diagnostics, changes, language server
    /// `]d` / `[d`: next / previous diagnostic in the file.
    NextDiagnostic,
    PrevDiagnostic,
    /// `:cn` / `:cp`: next / previous row of the Problems list (any file).
    NextProblem,
    PrevProblem,
    /// `:cc [N]`: the current (or N-th, 1-based) Problems row.
    GotoProblem(Option<usize>),
    /// `:cl[ist]`, `:cope[n]`: show the Problems panel.
    ShowProblems,
    /// `]c` / `[c`: next / previous git change (gutter hunk).
    NextChange,
    PrevChange,
    /// `gD`, `gy`, `gI`.
    GoToDeclaration,
    GoToTypeDefinition,
    GoToImplementation,
    /// Insert mode `ctrl-n` / `ctrl-p` (`ctrl-x ctrl-o`): open the
    /// completion menu, or move its selection down / up when it is open.
    Completion { next: bool },
    /// `gx`: open a URL in the browser.
    OpenUrl(String),
    /// `gf`, a global mark in another file: open `path` at a position.
    OpenAt { path: String, line: usize, col: usize },
    /// Where the cursor was before a jump (`G`, `/`, `%`, `'a`, `:N`…):
    /// the app's back / forward history, which `ctrl-o` / `ctrl-i` walk.
    PushJump { line: usize, col: usize },
    /// `gz` (also after an operator: `dgz`, `cgz`, `ygz`…, and in visual
    /// mode): show jump labels (`s` is substitute and `gs` the symbol
    /// list here, so the jump takes `gz`); the host calls `finish_jump` with the
    /// chosen place or `cancel_jump`.
    JumpLabels,
}

/// Target of a `ctrl-w` focus command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    Left,
    Right,
    Up,
    Down,
    /// `ctrl-w w`
    Next,
    /// `ctrl-w W`
    Prev,
    /// `ctrl-w p`: the previously focused one.
    Previous,
    /// `ctrl-w t`
    First,
    /// `ctrl-w b`
    Last,
}

/// Syntax-tree node kinds for text objects and motions (`af` `ic` `ia`
/// `]m`). The host finds them with its parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxKind {
    /// Functions, methods, closures assigned to a name.
    Function,
    /// Classes, structs, enums, interfaces, impls.
    Class,
    /// Arguments, parameters, and list / tuple items.
    Argument,
}

/// One node from [`VimHost::syntax_nodes`], in char offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxNode {
    /// The whole node (`af`, `ac`, `ia`).
    pub start: usize,
    pub end: usize,
    /// Functions / classes: the body (with its braces, if any) — `if` /
    /// `ic` take what is inside the braces.
    pub body: Option<(usize, usize)>,
    /// Arguments: an id shared by the items of one list (siblings).
    pub list: usize,
}

/// The environment vim runs in.
pub trait VimHost {
    fn clipboard_get(&mut self) -> Option<String>;
    fn clipboard_set(&mut self, text: &str);
    /// Line-comment marker for the active language ("//", "#", …).
    fn line_comment_prefix(&self) -> String;
    /// One indent unit (e.g. four spaces).
    fn tab_string(&self) -> String;
    fn command(&mut self, cmd: HostCommand);
    /// Syntax nodes of `kind` in `text` (the buffer), char offsets, any
    /// order. Empty when the language has no grammar.
    fn syntax_nodes(&mut self, _text: &str, _kind: SyntaxKind) -> Vec<SyntaxNode> {
        Vec::new()
    }
    /// Line length `gq` / `gw` wrap to (`:set tw=N` overrides it).
    fn text_width(&self) -> usize {
        80
    }
    /// Path of the active file, for global marks (`mA` … `'A`).
    fn file_path(&self) -> Option<String> {
        None
    }
}

// ---------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Replace,
    Visual,
    VisualLine,
    VisualBlock,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Replace => "REPLACE",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "VISUAL LINE",
            Mode::VisualBlock => "VISUAL BLOCK",
        }
    }
    pub fn is_visual(self) -> bool {
        matches!(self, Mode::Visual | Mode::VisualLine | Mode::VisualBlock)
    }
}

/// How the cursor should be drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operator {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
    AutoIndent,
    Lower,
    Upper,
    ToggleCase,
    Comment,
    /// `gq` (cursor to the last line) / `gw` (cursor stays).
    Rewrap { stay: bool },
    /// `g?`
    Rot13,
    /// `zf`: fold the lines.
    Fold,
}

impl Operator {
    /// The key that, repeated after the operator, means "current line".
    fn line_key(self) -> char {
        match self {
            Operator::Delete => 'd',
            Operator::Change => 'c',
            Operator::Yank => 'y',
            Operator::Indent => '>',
            Operator::Outdent => '<',
            Operator::AutoIndent => '=',
            Operator::Lower => 'u',
            Operator::Upper => 'U',
            Operator::ToggleCase => '~',
            Operator::Comment => 'c',
            Operator::Rewrap { stay: false } => 'q',
            Operator::Rewrap { stay: true } => 'w',
            Operator::Rot13 => '?',
            // `zf` has no doubled form (`zff` is "fold to the next f").
            Operator::Fold => '\0',
        }
    }
    fn is_change(self) -> bool {
        !matches!(self, Operator::Yank | Operator::Fold)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MotionKind {
    Linewise,
    Exclusive,
    Inclusive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    /// `w`/`W`
    WordStart { big: bool },
    /// `e`/`E`
    WordEnd { big: bool },
    /// `b`/`B`
    WordBack { big: bool },
    /// `ge`/`gE`
    WordEndBack { big: bool },
    LineStart,
    FirstNonBlank,
    LineEnd,
    /// `_`
    FirstNonBlankDown,
    /// `g_`
    LastNonBlank,
    /// `+` / Enter
    NextLineStart,
    /// `-`
    PrevLineStart,
    /// `|`
    Column,
    /// `gg`
    DocStart,
    /// `G`
    DocEnd,
    /// `{`
    ParagraphBack,
    /// `}`
    ParagraphForward,
    /// `(` / `)`
    SentenceBack,
    SentenceForward,
    /// `%`
    Matching,
    /// `f`/`t`/`F`/`T`
    Find { ch: char, before: bool, back: bool },
    /// `;` / `,`
    RepeatFind { reverse: bool },
    /// `H` `M` `L`
    ScreenTop,
    ScreenMiddle,
    ScreenBottom,
    /// `n` / `N`
    SearchNext { reverse: bool },
    /// `` `x `` / `'x`
    Mark { ch: char, line: bool },
    /// `gz`: wherever the host's jump label says (`finish_jump`).
    JumpLabel,
}

impl Motion {
    fn kind(self) -> MotionKind {
        use Motion::*;
        match self {
            Up | Down | FirstNonBlankDown | NextLineStart | PrevLineStart | DocStart | DocEnd
            | ScreenTop | ScreenMiddle | ScreenBottom => MotionKind::Linewise,
            LineEnd | LastNonBlank | Matching | WordEnd { .. } | WordEndBack { .. } => MotionKind::Inclusive,
            Find { back: false, .. } => MotionKind::Inclusive,
            Mark { line: true, .. } => MotionKind::Linewise,
            RepeatFind { .. } => MotionKind::Inclusive, // resolved at run time
            _ => MotionKind::Exclusive,
        }
    }
    /// Motions that count as a "jump" for the jump list.
    fn is_jump(self) -> bool {
        matches!(
            self,
            Motion::DocStart
                | Motion::DocEnd
                | Motion::ParagraphBack
                | Motion::ParagraphForward
                | Motion::Matching
                | Motion::SearchNext { .. }
                | Motion::Mark { .. }
                | Motion::JumpLabel
                | Motion::ScreenTop
                | Motion::ScreenMiddle
                | Motion::ScreenBottom
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextObject {
    Word { big: bool },
    Sentence,
    Paragraph,
    Quote(char),
    Bracket(char, char),
    Tag,
    Entire,
    /// `if af ic ac ia aa` (from the host's syntax tree).
    Syntax(SyntaxKind),
    /// `ii` / `ai` (plus the line above) / `aI` (plus the lines above and
    /// below): lines indented at least as deep as the cursor line.
    Indent { below: bool },
    /// `gn` / `gN` after an operator: the next / previous search match.
    Match { forward: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Motion(Motion),
    Object { obj: TextObject, around: bool },
    /// `dd`, `yy`, `>>`…
    Line,
}

/// A fully parsed normal/visual-mode command.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cmd {
    Motion(Motion),
    Op { op: Operator, target: Target },
    /// Visual mode: operator applied to the selection.
    VisualOp(Operator),
    /// Visual mode: text object extends the selection.
    VisualObject { obj: TextObject, around: bool },
    Insert(InsertAt),
    /// `x` `X` `D` `C` `s` `S` `Y` `J` `gJ` `p` `P` `r` `~` `u` `^r` `.` etc.
    Simple(Simple),
    /// Handed to the app (`]d`, `ctrl-w l`, `gy`…), `count` times.
    Host(HostCommand),
    /// `ys` / `yss` / `ds` / `cs` / visual `S` (`vim/surround.rs`).
    Surround(Surround),
    /// Folds, method jumps, `gn`… (`vim/more.rs`).
    More(More),
}

/// A surround command; delimiters as typed (`(`, `b`, `t`, `<div>`…).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Surround {
    /// `ys{target}{delim}`; visual `S{delim}` has `target: None`.
    Add { target: Option<Target>, delim: String },
    /// `ds{delim}`
    Delete { delim: char },
    /// `cs{old}{new}`
    Change { old: char, new: String },
}

/// Engine commands added for folds, syntax motions and other extras.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum More {
    /// `za zA` toggle, `zo zO zv` open, `zc zC` close, `zR` open all, `zM`
    /// close all, `zd zE` delete, `zj` / `zk` next / previous fold, `zF`
    /// fold count lines.
    Fold(char),
    /// `]m` `[m` (start) `]M` `[M` (end) of the next / previous function.
    MethodJump { forward: bool, end: bool },
    /// `gn` / `gN`: select the next / previous search match.
    SelectMatch { forward: bool },
    /// `] space` / `[ space`: blank line(s) below / above.
    BlankLine { below: bool },
    /// `gx` (URL) / `gf` (file name) under the cursor.
    OpenUnderCursor { url: bool },
    /// `g;` / `g,`: older / newer position in the change list.
    ChangeList { older: bool },
    /// `ctrl-w ]` / `ctrl-w d`: the definition in a split.
    SplitDefinition,
    /// `&` (cursor line) / `g&` (every line, same flags).
    RepeatSubstitute { all: bool },
    /// `ctrl-^`: back to the file active before this one.
    AlternateFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InsertAt {
    Before,        // i
    After,         // a
    LineStart,     // I
    LineEnd,       // A
    LineBelow,     // o
    LineAbove,     // O
    ReplaceMode,   // R
    /// `gi`
    LastInsert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Simple {
    DeleteRight,      // x
    DeleteLeft,       // X
    DeleteToEol,      // D
    ChangeToEol,      // C
    Substitute,       // s
    SubstituteLine,   // S
    YankLine,         // Y
    Join,             // J
    JoinNoSpace,      // gJ
    Paste { before: bool },
    Replace(char),    // r<ch>
    ToggleCaseChar,   // ~
    Undo,
    Redo,
    Repeat,           // .
    VisualChar,       // v
    VisualLine,       // V
    VisualBlock,      // ^v
    RestoreVisual,    // gv
    OtherEnd,         // o (visual)
    Increment(i64),   // ^a / ^x
    SetMark(char),    // m<ch>
    ScrollCursor(ScrollTo),
    ScrollLines(i32),           // ^e ^y
    ScrollHalf(i32),            // ^d ^u
    ScrollPage(i32),            // ^f ^b
    SearchWord { forward: bool, whole: bool }, // * # g* g#
    StartCmdline(char),         // : / ?
    NavBack,                    // ^o
    NavForward,                 // ^i
    GoToDefinition,             // gd
    Hover,                      // K
    RecordMacro,                // q<ch> / q
    PlayMacro(char),            // @<ch>
    SaveQuit,                   // ZZ
    ForceQuit,                  // ZQ
    ShowLocation,               // ^g
    NextTab,                    // gt
    PrevTab,                    // gT
    Lower,                      // visual u
    Upper,                      // visual U
    InsertColumn { after: bool }, // visual block I / A
}

#[derive(Debug, Clone, Default)]
struct Register {
    text: String,
    linewise: bool,
}

#[derive(Debug, Clone)]
pub struct CmdLine {
    /// `':'`, `'/'` or `'?'`.
    pub kind: char,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct SearchState {
    pub pattern: String,
    pub backward: bool,
    /// Match ranges in the active buffer, document order.
    pub matches: Vec<(usize, usize)>,
}

enum Parsed {
    Incomplete,
    Invalid,
    Done { cmd: Cmd, count: Option<usize>, register: Option<char> },
}

/// Vim state for one editor session (the app keeps one instance and calls it
/// for the active file; per-buffer marks are keyed by the app if needed).
pub struct Vim {
    pub mode: Mode,
    /// Keys of the command being typed (shown in the status bar).
    pending: Vec<VimKey>,
    registers: HashMap<char, Register>,
    last_find: Option<Motion>,
    /// Anchor of the visual selection (a char offset; the head is the
    /// editor's cursor).
    vis_anchor: usize,
    vis_head: usize,
    stored_visual: Option<(Mode, usize, usize)>,
    pub cmdline: Option<CmdLine>,
    cmd_history: Vec<String>,
    pub search: Option<SearchState>,
    /// Keys of the last change, for `.`.
    dot: Vec<VimKey>,
    dot_recording: Option<Vec<VimKey>>,
    replaying: bool,
    macro_recording: Option<(char, Vec<VimKey>)>,
    macros: HashMap<char, Vec<VimKey>>,
    last_macro: Option<char>,
    marks: HashMap<char, (usize, usize)>,
    /// (line, col) where insert mode was last left — for `gi` and the `^`
    /// mark.
    last_insert: Option<(usize, usize)>,
    /// `ctrl-o` from insert: one normal-mode command then back to insert.
    temp_normal: bool,
    /// Insert count (`3ihi<Esc>` inserts three times).
    insert_count: usize,
    insert_start_version: u64,
    /// Chars overwritten in Replace mode, so Backspace can restore them.
    replace_stack: Vec<Option<char>>,
    /// Status-bar message (errors, `:reg` output, …). Cleared on next key.
    pub message: Option<String>,
    /// Buffer id + jump list of (line, col) for ctrl-o/ctrl-i within a file
    /// is delegated to the host; we keep only marks here.
    pub relative_numbers: bool,
    /// Whether the last motion had a "wants character" pending (f/t/r/m…).
    /// Used by the status bar to show that a char is awaited.
    pending_char_prompt: bool,
    /// Extras kept in `vim/more.rs`: per-buffer marks and change list,
    /// global marks, options, the jump to report.
    more: MoreState,
}

/// What `gz` does with the place the host's jump label picks.
#[derive(Debug, Clone, Copy)]
enum LabelJump {
    /// Move the cursor (normal mode).
    Move,
    /// Move the visual selection's head.
    Visual,
    /// Apply the operator from the cursor to the place (exclusive).
    Op(Operator, Option<char>),
}

/// State for the commands in `vim/more.rs`.
#[derive(Debug, Default)]
struct MoreState {
    /// Buffer the live `marks` / `changes` belong to.
    buffer: Option<u64>,
    /// Other buffers' marks and change lists, while they are not active.
    parked: HashMap<u64, (HashMap<char, (usize, usize)>, Vec<(usize, usize)>)>,
    /// `mA`…`mZ`: (file path, line, col).
    global_marks: HashMap<char, (String, usize, usize)>,
    /// Positions of changes in the active buffer, oldest first (`g;` `g,`).
    changes: Vec<(usize, usize)>,
    /// Where `g;` / `g,` are in `changes` (`None` = past the newest).
    change_idx: Option<usize>,
    /// Buffer version last seen (changes are noticed by it moving).
    seen_version: u64,
    /// Position before a jump, reported to the host once the key is done.
    jump: Option<(usize, usize)>,
    /// `gz` asked the host for jump labels: what to do with the place
    /// chosen (`finish_jump`).
    label_jump: Option<LabelJump>,
    /// `:set tw=N` (0: the host's width).
    text_width: usize,
    /// `:set ic`, `:set scs`
    ignore_case: bool,
    smart_case: bool,
    /// `:noh`: matches hidden until the next search command.
    search_hidden: bool,
    /// Path of the active file (from the host), for global marks.
    path: Option<String>,
    /// The file active before it and where the cursor was (`ctrl-^`).
    alternate: Option<(String, usize, usize)>,
    /// Cursor (line, col) after the last key.
    last_pos: (usize, usize),
    /// Last `:s` pattern, replacement and flags, for `:s`, `&`, `:&&`.
    last_sub: Option<(String, String, String)>,
    /// Insert mode `ctrl-v`: the next key goes in literally.
    literal: bool,
}

impl Default for Vim {
    fn default() -> Self {
        Self::new()
    }
}

impl Vim {
    pub fn new() -> Self {
        Self {
            mode: Mode::Normal,
            pending: Vec::new(),
            registers: HashMap::new(),
            last_find: None,
            vis_anchor: 0,
            vis_head: 0,
            stored_visual: None,
            cmdline: None,
            cmd_history: Vec::new(),
            search: None,
            dot: Vec::new(),
            dot_recording: None,
            replaying: false,
            macro_recording: None,
            macros: HashMap::new(),
            last_macro: None,
            marks: HashMap::new(),
            last_insert: None,
            temp_normal: false,
            insert_count: 1,
            insert_start_version: 0,
            replace_stack: Vec::new(),
            message: None,
            relative_numbers: false,
            pending_char_prompt: false,
            more: MoreState::default(),
        }
    }

    /// Text for the status bar: mode + pending keys, e.g. `-- NORMAL -- 2d`.
    pub fn status_text(&self) -> String {
        let mut s = format!("-- {} --", self.mode.label());
        if self.temp_normal {
            s = format!("-- (insert) {} --", self.mode.label());
        }
        if let Some((r, _)) = &self.macro_recording {
            s.push_str(&format!(" recording @{r}"));
        }
        if !self.pending.is_empty() {
            let keys: String = self.pending.iter().map(|k| k.label()).collect();
            s.push_str("  ");
            s.push_str(&keys);
        }
        s
    }

    pub fn cursor_shape(&self) -> CursorShape {
        match self.mode {
            Mode::Insert => CursorShape::Bar,
            Mode::Replace => CursorShape::Underline,
            Mode::Normal if self.operator_pending() => CursorShape::Underline,
            _ => CursorShape::Block,
        }
    }

    fn operator_pending(&self) -> bool {
        self.pending.iter().any(|k| matches!(k, VimKey::Char('d' | 'c' | 'y' | '<' | '>' | '=')))
    }

    /// The offset the block cursor should be drawn at (in visual mode the
    /// editor selection's head is one past it).
    pub fn cursor_offset(&self, editor: &Editor) -> usize {
        if self.mode.is_visual() {
            self.vis_head.min(editor.buffer.len_chars())
        } else {
            editor.buffer.selections.primary().head
        }
    }

    /// Reset to Normal mode (e.g. when vim mode is switched on, or the
    /// active file changes).
    pub fn reset(&mut self, editor: &mut Editor) {
        if matches!(self.mode, Mode::Insert | Mode::Replace) {
            editor.buffer.end_transaction();
        }
        self.mode = Mode::Normal;
        self.pending.clear();
        self.cmdline = None;
        self.temp_normal = false;
        editor.collapse_to_primary();
        clamp_normal(editor);
    }

    /// Called when a file becomes active so a stale visual state can't leak.
    pub fn on_buffer_switch(&mut self, editor: &mut Editor) {
        if self.mode.is_visual() {
            self.mode = Mode::Normal;
        }
        if matches!(self.mode, Mode::Insert | Mode::Replace) {
            // Keep insert mode across tabs; that's what people expect.
        } else {
            clamp_normal(editor);
        }
        self.pending.clear();
    }

    /// The vim layer wants text typed in insert mode routed through the
    /// editor normally; the app calls this so replays/dot can see it.
    pub fn observe_inserted_text(&mut self, text: &str) {
        if self.replaying {
            return;
        }
        for c in text.chars() {
            self.record(VimKey::Char(c));
        }
    }

    fn record(&mut self, key: VimKey) {
        if let Some(rec) = self.dot_recording.as_mut() {
            rec.push(key);
        }
        if let Some((_, rec)) = self.macro_recording.as_mut() {
            rec.push(key);
        }
    }

    // ------------------------------------------------------------ input

    /// Handle one keystroke.
    pub fn handle_key(&mut self, editor: &mut Editor, key: VimKey, host: &mut dyn VimHost) -> Outcome {
        self.before_key(editor, host);
        let out = self.handle_key_inner(editor, key, host);
        self.after_key(editor, host);
        out
    }

    fn handle_key_inner(&mut self, editor: &mut Editor, key: VimKey, host: &mut dyn VimHost) -> Outcome {
        self.message = None;
        if self.cmdline.is_some() {
            self.record(key);
            self.cmdline_key(editor, key, host);
            return Outcome::Handled;
        }
        // Macro recording captures every key except the terminating `q`
        // (handled in the parser). Dot recording only runs for changes.
        match self.mode {
            Mode::Insert | Mode::Replace => self.insert_key(editor, key, host),
            Mode::Normal => {
                self.record_pending(key);
                if self.normal_key(editor, key, host) {
                    Outcome::Handled
                } else {
                    Outcome::PassThrough
                }
            }
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => {
                self.record_pending(key);
                if self.visual_key(editor, key, host) {
                    Outcome::Handled
                } else {
                    Outcome::PassThrough
                }
            }
        }
    }

    fn record_pending(&mut self, key: VimKey) {
        if let Some((_, rec)) = self.macro_recording.as_mut() {
            rec.push(key);
        }
    }

    // ------------------------------------------------------------ insert

    fn insert_key(&mut self, editor: &mut Editor, key: VimKey, host: &mut dyn VimHost) -> Outcome {
        if let Some(out) = self.insert_key_more(editor, key, host) {
            return out;
        }
        match key {
            VimKey::Esc | VimKey::Ctrl('c') | VimKey::Ctrl('[') => {
                self.record(key);
                self.leave_insert(editor, host);
                Outcome::Handled
            }
            VimKey::Ctrl('w') => {
                self.record(key);
                editor.delete_word_left();
                Outcome::Handled
            }
            VimKey::Ctrl('u') => {
                self.record(key);
                editor.delete_to_line_start();
                Outcome::Handled
            }
            VimKey::Ctrl('h') => {
                self.record(key);
                editor.backspace_smart();
                Outcome::Handled
            }
            VimKey::Ctrl('t') => {
                self.record(key);
                let tab = host.tab_string();
                editor.indent_lines(&tab);
                Outcome::Handled
            }
            VimKey::Ctrl('d') => {
                self.record(key);
                let w = host.tab_string().chars().count().max(1);
                editor.dedent(w);
                Outcome::Handled
            }
            VimKey::Ctrl('o') => {
                self.record(key);
                self.temp_normal = true;
                self.mode = Mode::Normal;
                Outcome::Handled
            }
            VimKey::Ctrl('r') => {
                // Paste a register: next key names it.
                self.record(key);
                self.pending = vec![VimKey::Ctrl('r')];
                Outcome::Handled
            }
            VimKey::Char(c) if self.pending == [VimKey::Ctrl('r')] => {
                self.record(key);
                self.pending.clear();
                if let Some(reg) = self.read_register(Some(c), host) {
                    editor.type_text(&reg.text);
                }
                Outcome::Handled
            }
            VimKey::Char(c) if self.mode == Mode::Replace => {
                self.record(key);
                let head = editor.buffer.selections.primary().head;
                let cur = editor.buffer.rope().get_char(head).filter(|ch| *ch != '\n');
                self.replace_stack.push(cur);
                if cur.is_some() {
                    editor.buffer.replace(head, head + 1, &c.to_string());
                    editor.move_cursor_to(head + 1);
                } else {
                    editor.type_text(&c.to_string());
                }
                Outcome::Handled
            }
            VimKey::Backspace if self.mode == Mode::Replace => {
                self.record(key);
                let head = editor.buffer.selections.primary().head;
                match self.replace_stack.pop() {
                    Some(Some(orig)) if head > 0 => {
                        editor.buffer.replace(head - 1, head, &orig.to_string());
                        editor.move_cursor_to(head - 1);
                    }
                    Some(None) if head > 0 => {
                        editor.buffer.delete(head - 1, head);
                        editor.move_cursor_to(head - 1);
                    }
                    _ => {
                        if head > 0 {
                            editor.move_cursor_to(head - 1);
                        }
                    }
                }
                Outcome::Handled
            }
            // Everything else is ordinary typing: let the app's editor path
            // handle it (autopairs, completions, LSP sync…) but remember it
            // for `.`; when replaying we must apply it ourselves.
            _ => {
                if self.replaying {
                    self.apply_insert_key(editor, key, host);
                    Outcome::Handled
                } else {
                    // Text chars are reported via `observe_inserted_text`;
                    // special keys are recorded here.
                    if !matches!(key, VimKey::Char(_)) {
                        self.record(key);
                    }
                    Outcome::PassThrough
                }
            }
        }
    }

    fn apply_insert_key(&mut self, editor: &mut Editor, key: VimKey, host: &mut dyn VimHost) {
        match key {
            VimKey::Char(c) => editor.type_char_autopair(c),
            VimKey::Enter => {
                let tab = host.tab_string();
                editor.insert_newline(&tab);
            }
            VimKey::Backspace => editor.backspace_smart(),
            VimKey::Delete => editor.delete_forward(),
            VimKey::Tab => {
                let tab = host.tab_string();
                editor.indent(&tab);
            }
            VimKey::Left => editor.move_left(false),
            VimKey::Right => editor.move_right(false),
            VimKey::Up => editor.move_up(false),
            VimKey::Down => editor.move_down(false),
            VimKey::Home => editor.move_home(false),
            VimKey::End => editor.move_end(false),
            _ => {}
        }
    }

    fn enter_insert(&mut self, editor: &mut Editor, count: usize) {
        self.mode = Mode::Insert;
        self.insert_count = count.max(1);
        self.insert_start_version = editor.buffer.version();
        self.replace_stack.clear();
        editor.buffer.begin_transaction();
    }

    fn leave_insert(&mut self, editor: &mut Editor, host: &mut dyn VimHost) {
        // Repeat the insertion `count - 1` more times (`3ix<Esc>` → xxx).
        if self.insert_count > 1 && !self.replaying {
            if let Some(rec) = self.dot_recording.clone() {
                let extra = self.insert_count - 1;
                self.insert_count = 1;
                // The recorded keys start with the insert command; replay
                // only the typed part (after the first key(s) that entered
                // insert). We approximate by replaying keys after the entry
                // command: find the first key that entered insert mode.
                let typed: Vec<VimKey> = insert_payload(&rec);
                self.replaying = true;
                for _ in 0..extra {
                    for k in &typed {
                        if matches!(k, VimKey::Esc) {
                            continue;
                        }
                        self.apply_insert_key(editor, *k, host);
                    }
                }
                self.replaying = false;
            }
        }
        self.insert_count = 1;
        editor.buffer.end_transaction();
        editor.undo_boundary();
        let head = editor.buffer.selections.primary().head;
        let (line, col) = editor.buffer.offset_to_line_col(head);
        self.last_insert = Some((line, col));
        self.marks.insert('^', (line, col));
        // Cursor moves one left (never wrapping to the previous line).
        if col > 0 {
            editor.buffer.selections.clear_secondary();
            editor.move_cursor_to(head - 1);
        }
        self.mode = Mode::Normal;
        self.temp_normal = false;
        self.pending.clear();
        if let Some(rec) = self.dot_recording.take() {
            self.dot = rec;
        }
    }

    // ------------------------------------------------------------ registers

    fn write_register(&mut self, name: Option<char>, text: String, linewise: bool, is_yank: bool, host: &mut dyn VimHost) {
        let reg = Register { text: text.clone(), linewise };
        match name {
            Some('_') => return,
            Some(c) if c.is_ascii_uppercase() => {
                let lower = c.to_ascii_lowercase();
                let e = self.registers.entry(lower).or_default();
                e.text.push_str(&text);
                e.linewise = e.linewise || linewise;
                self.registers.insert('"', reg.clone());
                return;
            }
            Some('+') | Some('*') => {
                host.clipboard_set(&text);
                self.registers.insert('"', reg);
                return;
            }
            Some(c) => {
                self.registers.insert(c, reg.clone());
                self.registers.insert('"', reg);
                return;
            }
            None => {}
        }
        // Unnamed: mirror to the system clipboard (Zed's "always").
        host.clipboard_set(&text);
        self.registers.insert('"', reg.clone());
        if is_yank {
            self.registers.insert('0', reg);
        } else {
            if !text.contains('\n') {
                self.registers.insert('-', reg.clone());
            }
            if linewise || text.contains('\n') {
                for i in (1..9).rev() {
                    let from = char::from_digit(i, 10).unwrap();
                    let to = char::from_digit(i + 1, 10).unwrap();
                    if let Some(r) = self.registers.get(&from).cloned() {
                        self.registers.insert(to, r);
                    }
                }
                self.registers.insert('1', reg);
            }
        }
    }

    fn read_register(&mut self, name: Option<char>, host: &mut dyn VimHost) -> Option<Register> {
        match name {
            Some('_') => None,
            Some('+') | Some('*') => host.clipboard_get().map(|t| Register { linewise: t.ends_with('\n'), text: t }),
            Some(c) if c != '"' => {
                let c = c.to_ascii_lowercase();
                self.registers.get(&c).cloned()
            }
            _ => {
                // Unnamed follows the system clipboard when it changed
                // outside vim.
                let internal = self.registers.get(&'"').cloned();
                match host.clipboard_get() {
                    Some(t) if !t.is_empty() => {
                        if internal.as_ref().is_some_and(|r| r.text == t) {
                            internal
                        } else {
                            Some(Register { linewise: t.ends_with('\n'), text: t })
                        }
                    }
                    _ => internal,
                }
            }
        }
    }

    // ------------------------------------------------------------ parsing

    /// Returns false when the key meant nothing to vim *and* was a Ctrl
    /// combo typed with nothing pending — the app may bind it.
    fn normal_key(&mut self, editor: &mut Editor, key: VimKey, host: &mut dyn VimHost) -> bool {
        if key == VimKey::Esc {
            self.pending.clear();
            self.pending_char_prompt = false;
            editor.collapse_to_primary();
            if self.temp_normal {
                self.temp_normal = false;
                self.mode = Mode::Insert;
            }
            return true;
        }
        // Macro recording terminator.
        if key == VimKey::Char('q') && self.pending.is_empty() {
            if let Some((name, mut keys)) = self.macro_recording.take() {
                keys.pop(); // the `q` itself
                self.macros.insert(name, keys);
                self.message = Some(format!("recorded @{name}"));
                return true;
            }
        }
        let was_empty = self.pending.is_empty();
        self.pending.push(key);
        match parse_normal(&self.pending) {
            Parsed::Incomplete => {
                self.pending_char_prompt = wants_char(&self.pending);
                true
            }
            Parsed::Invalid => {
                self.pending.clear();
                self.pending_char_prompt = false;
                !(was_empty && matches!(key, VimKey::Ctrl(_)))
            }
            Parsed::Done { cmd, count, register } => {
                let keys = std::mem::take(&mut self.pending);
                self.pending_char_prompt = false;
                self.run_normal(editor, cmd, count, register, keys, host);
                if self.temp_normal && self.mode == Mode::Normal {
                    self.temp_normal = false;
                    self.mode = Mode::Insert;
                }
                true
            }
        }
    }

    fn visual_key(&mut self, editor: &mut Editor, key: VimKey, host: &mut dyn VimHost) -> bool {
        if key == VimKey::Esc {
            self.pending.clear();
            self.exit_visual(editor);
            return true;
        }
        let was_empty = self.pending.is_empty();
        self.pending.push(key);
        match parse_visual(&self.pending) {
            Parsed::Incomplete => {
                self.pending_char_prompt = wants_char(&self.pending);
                true
            }
            Parsed::Invalid => {
                self.pending.clear();
                !(was_empty && matches!(key, VimKey::Ctrl(_)))
            }
            Parsed::Done { cmd, count, register } => {
                let keys = std::mem::take(&mut self.pending);
                self.pending_char_prompt = false;
                self.run_visual(editor, cmd, count, register, keys, host);
                true
            }
        }
    }
}

/// True when the pending key sequence is waiting for a raw character
/// (`f`, `t`, `r`, `m`, `'`, `` ` ``, `"`, `q`, `@`).
fn wants_char(keys: &[VimKey]) -> bool {
    matches!(
        keys.last(),
        Some(VimKey::Char('f' | 't' | 'F' | 'T' | 'r' | 'm' | '\'' | '`' | '"' | 'q' | '@'))
    )
}

/// The keys typed while in insert mode within a recorded change: drops the
/// leading command that entered insert mode.
fn insert_payload(rec: &[VimKey]) -> Vec<VimKey> {
    // Entry commands: [count]["x][count](i|a|I|A|o|O|s|S|C|c<target>|gi|gI)
    let mut i = 0;
    while i < rec.len() {
        if let VimKey::Char(c) = rec[i] {
            if c.is_ascii_digit() || c == '"' {
                i += 1;
                continue;
            }
        }
        break;
    }
    // Skip the entering key(s).
    match rec.get(i) {
        Some(VimKey::Char('i' | 'a' | 'I' | 'A' | 'o' | 'O' | 's' | 'S' | 'C' | 'R')) => i += 1,
        Some(VimKey::Char('g')) => i += 2,
        Some(VimKey::Char('c')) => {
            // c + target: consume until the first non-target key... approximate
            // by consuming target = next key (or two for text objects / f).
            i += 1;
            match rec.get(i) {
                Some(VimKey::Char('i' | 'a' | 'f' | 't' | 'F' | 'T' | 'g')) => i += 2,
                _ => i += 1,
            }
        }
        _ => {}
    }
    rec[i.min(rec.len())..].to_vec()
}

fn parse_count(keys: &[VimKey], i: &mut usize) -> Option<usize> {
    let mut count: Option<usize> = None;
    while *i < keys.len() {
        match keys[*i].digit() {
            Some(d) if !(d == 0 && count.is_none()) => {
                count = Some(count.unwrap_or(0).saturating_mul(10).saturating_add(d));
                *i += 1;
            }
            _ => break,
        }
    }
    count
}

/// Parse a motion at `keys[i..]`. Returns the motion, the count typed
/// *inside* it (e.g. the 2 in `d2w`), and how many keys were consumed.
fn parse_motion(keys: &[VimKey], start: usize) -> Result<Option<(Motion, Option<usize>, usize)>, ()> {
    let mut i = start;
    let count = parse_count(keys, &mut i);
    let Some(&k) = keys.get(i) else { return Ok(None) };
    let (m, used) = match k {
        VimKey::Char('h') | VimKey::Left | VimKey::Backspace | VimKey::Ctrl('h') => (Motion::Left, 1),
        VimKey::Char('l') | VimKey::Right | VimKey::Char(' ') => (Motion::Right, 1),
        VimKey::Char('j') | VimKey::Down | VimKey::Ctrl('j') | VimKey::Ctrl('n') => (Motion::Down, 1),
        VimKey::Char('k') | VimKey::Up | VimKey::Ctrl('p') => (Motion::Up, 1),
        VimKey::Char('w') => (Motion::WordStart { big: false }, 1),
        VimKey::Char('W') => (Motion::WordStart { big: true }, 1),
        VimKey::Char('e') => (Motion::WordEnd { big: false }, 1),
        VimKey::Char('E') => (Motion::WordEnd { big: true }, 1),
        VimKey::Char('b') => (Motion::WordBack { big: false }, 1),
        VimKey::Char('B') => (Motion::WordBack { big: true }, 1),
        VimKey::Char('0') | VimKey::Home => (Motion::LineStart, 1),
        VimKey::Char('^') => (Motion::FirstNonBlank, 1),
        VimKey::Char('$') | VimKey::End => (Motion::LineEnd, 1),
        VimKey::Char('_') => (Motion::FirstNonBlankDown, 1),
        VimKey::Char('+') | VimKey::Enter | VimKey::Ctrl('m') => (Motion::NextLineStart, 1),
        VimKey::Char('-') => (Motion::PrevLineStart, 1),
        VimKey::Char('|') => (Motion::Column, 1),
        VimKey::Char('G') => (Motion::DocEnd, 1),
        VimKey::Char('{') => (Motion::ParagraphBack, 1),
        VimKey::Char('}') => (Motion::ParagraphForward, 1),
        VimKey::Char('(') => (Motion::SentenceBack, 1),
        VimKey::Char(')') => (Motion::SentenceForward, 1),
        VimKey::Char('%') => (Motion::Matching, 1),
        VimKey::Char(';') => (Motion::RepeatFind { reverse: false }, 1),
        VimKey::Char(',') => (Motion::RepeatFind { reverse: true }, 1),
        VimKey::Char('H') => (Motion::ScreenTop, 1),
        VimKey::Char('M') => (Motion::ScreenMiddle, 1),
        VimKey::Char('L') => (Motion::ScreenBottom, 1),
        VimKey::Char('n') => (Motion::SearchNext { reverse: false }, 1),
        VimKey::Char('N') => (Motion::SearchNext { reverse: true }, 1),
        VimKey::Char(c @ ('f' | 't' | 'F' | 'T')) => match keys.get(i + 1) {
            None => return Ok(None),
            Some(VimKey::Char(ch)) => (
                Motion::Find { ch: *ch, before: matches!(c, 't' | 'T'), back: matches!(c, 'F' | 'T') },
                2,
            ),
            Some(_) => return Err(()),
        },
        VimKey::Char(c @ ('\'' | '`')) => match keys.get(i + 1) {
            None => return Ok(None),
            Some(VimKey::Char(ch)) => (Motion::Mark { ch: *ch, line: c == '\'' }, 2),
            Some(_) => return Err(()),
        },
        VimKey::Char('g') => match keys.get(i + 1) {
            None => return Ok(None),
            Some(VimKey::Char('g')) => (Motion::DocStart, 2),
            Some(VimKey::Char('e')) => (Motion::WordEndBack { big: false }, 2),
            Some(VimKey::Char('E')) => (Motion::WordEndBack { big: true }, 2),
            Some(VimKey::Char('j')) | Some(VimKey::Down) => (Motion::Down, 2),
            Some(VimKey::Char('k')) | Some(VimKey::Up) => (Motion::Up, 2),
            Some(VimKey::Char('_')) => (Motion::LastNonBlank, 2),
            Some(VimKey::Char('0')) => (Motion::LineStart, 2),
            Some(VimKey::Char('$')) => (Motion::LineEnd, 2),
            Some(VimKey::Char('^')) => (Motion::FirstNonBlank, 2),
            Some(VimKey::Char('z')) => (Motion::JumpLabel, 2),
            Some(_) => return Err(()),
        },
        _ => return Err(()),
    };
    Ok(Some((m, count, i + used - start)))
}

fn parse_object(keys: &[VimKey], i: usize) -> Result<Option<(TextObject, bool, usize)>, ()> {
    let Some(&VimKey::Char(ia)) = keys.get(i) else { return Err(()) };
    let around = match ia {
        'i' => false,
        'a' => true,
        _ => return Err(()),
    };
    let Some(&k) = keys.get(i + 1) else { return Ok(None) };
    let obj = match k {
        VimKey::Char('w') => TextObject::Word { big: false },
        VimKey::Char('W') => TextObject::Word { big: true },
        VimKey::Char('s') => TextObject::Sentence,
        VimKey::Char('p') => TextObject::Paragraph,
        VimKey::Char(q @ ('"' | '\'' | '`')) => TextObject::Quote(q),
        VimKey::Char('(' | ')' | 'b') => TextObject::Bracket('(', ')'),
        VimKey::Char('[' | ']') => TextObject::Bracket('[', ']'),
        VimKey::Char('{' | '}' | 'B') => TextObject::Bracket('{', '}'),
        VimKey::Char('<' | '>') => TextObject::Bracket('<', '>'),
        VimKey::Char('t') => TextObject::Tag,
        VimKey::Char('e') => TextObject::Entire,
        VimKey::Char('f') => TextObject::Syntax(SyntaxKind::Function),
        VimKey::Char('c') => TextObject::Syntax(SyntaxKind::Class),
        VimKey::Char('a') => TextObject::Syntax(SyntaxKind::Argument),
        VimKey::Char('i') => TextObject::Indent { below: false },
        VimKey::Char('I') => TextObject::Indent { below: true },
        _ => return Err(()),
    };
    Ok(Some((obj, around, 2)))
}

fn parse_operator(keys: &[VimKey], i: usize) -> Option<(Operator, usize)> {
    match keys.get(i)? {
        VimKey::Char('d') => Some((Operator::Delete, 1)),
        VimKey::Char('c') => Some((Operator::Change, 1)),
        VimKey::Char('y') => Some((Operator::Yank, 1)),
        VimKey::Char('>') => Some((Operator::Indent, 1)),
        VimKey::Char('<') => Some((Operator::Outdent, 1)),
        VimKey::Char('=') => Some((Operator::AutoIndent, 1)),
        VimKey::Char('g') => match keys.get(i + 1)? {
            VimKey::Char('u') => Some((Operator::Lower, 2)),
            VimKey::Char('U') => Some((Operator::Upper, 2)),
            VimKey::Char('~') => Some((Operator::ToggleCase, 2)),
            VimKey::Char('c') => Some((Operator::Comment, 2)),
            VimKey::Char('q') => Some((Operator::Rewrap { stay: false }, 2)),
            VimKey::Char('w') => Some((Operator::Rewrap { stay: true }, 2)),
            VimKey::Char('?') => Some((Operator::Rot13, 2)),
            _ => None,
        },
        VimKey::Char('z') => match keys.get(i + 1)? {
            VimKey::Char('f') => Some((Operator::Fold, 2)),
            _ => None,
        },
        _ => None,
    }
}

fn parse_normal(keys: &[VimKey]) -> Parsed {
    let mut i = 0;
    let mut register = None;
    // Optional register prefix.
    if keys.get(i) == Some(&VimKey::Char('"')) {
        match keys.get(i + 1) {
            None => return Parsed::Incomplete,
            Some(VimKey::Char(c)) => {
                register = Some(*c);
                i += 2;
            }
            Some(_) => return Parsed::Invalid,
        }
    }
    let count = parse_count(keys, &mut i);
    if keys.get(i) == Some(&VimKey::Char('"')) && register.is_none() {
        match keys.get(i + 1) {
            None => return Parsed::Incomplete,
            Some(VimKey::Char(c)) => {
                register = Some(*c);
                i += 2;
            }
            Some(_) => return Parsed::Invalid,
        }
    }
    let Some(&k) = keys.get(i) else { return Parsed::Incomplete };
    let done = |cmd: Cmd, count: Option<usize>| Parsed::Done { cmd, count, register };

    // Surround, window, bracket, fold and language-server keys
    // (`vim/more.rs`).
    if let Some(p) = more::parse_normal_more(keys, i, count, register) {
        return p;
    }

    // Operators.
    if let Some((op, used)) = parse_operator(keys, i) {
        // `g` alone might still become gg/ge/gv…; parse_operator only
        // returns for gu/gU/g~/gc, so a bare `g` falls to the simple table.
        let j = i + used;
        let mut jj = j;
        let post = parse_count(keys, &mut jj);
        let Some(&next) = keys.get(jj) else { return Parsed::Incomplete };
        let total = mul_counts(count, post);
        // Doubled operator = line.
        if next == VimKey::Char(op.line_key()) {
            // `gugu` / `guu`, `gUgU`/`gUU`, `g~~`/`g~g~`, `gcgc`/`gcc`.
            let _ = jj;
            return done(Cmd::Op { op, target: Target::Line }, total);
        }
        if used == 2 && keys.get(jj) == Some(&VimKey::Char('g')) {
            // second half of gugu etc.
            match keys.get(jj + 1) {
                None => return Parsed::Incomplete,
                Some(VimKey::Char(c)) if *c == op.line_key() => {
                    return done(Cmd::Op { op, target: Target::Line }, total)
                }
                _ => {}
            }
        }
        // Text object.
        if matches!(next, VimKey::Char('i' | 'a')) {
            return match parse_object(keys, jj) {
                Ok(None) => Parsed::Incomplete,
                Ok(Some((obj, around, _))) => done(Cmd::Op { op, target: Target::Object { obj, around } }, total),
                Err(()) => Parsed::Invalid,
            };
        }
        // Motion.
        return match parse_motion(keys, jj) {
            Ok(None) => Parsed::Incomplete,
            Ok(Some((m, mcount, _))) => done(Cmd::Op { op, target: Target::Motion(m) }, mul_counts(total, mcount)),
            Err(()) => Parsed::Invalid,
        };
    }

    // Simple commands and inserts.
    let simple = |s: Simple| done(Cmd::Simple(s), count);
    let ins = |a: InsertAt| done(Cmd::Insert(a), count);
    match k {
        VimKey::Char('i') => return ins(InsertAt::Before),
        VimKey::Char('a') => return ins(InsertAt::After),
        VimKey::Char('I') => return ins(InsertAt::LineStart),
        VimKey::Char('A') => return ins(InsertAt::LineEnd),
        VimKey::Char('o') => return ins(InsertAt::LineBelow),
        VimKey::Char('O') => return ins(InsertAt::LineAbove),
        VimKey::Char('R') => return ins(InsertAt::ReplaceMode),
        VimKey::Char('x') | VimKey::Delete => return simple(Simple::DeleteRight),
        VimKey::Char('X') => return simple(Simple::DeleteLeft),
        VimKey::Char('D') => return simple(Simple::DeleteToEol),
        VimKey::Char('C') => return simple(Simple::ChangeToEol),
        VimKey::Char('s') => return simple(Simple::Substitute),
        VimKey::Char('S') => return simple(Simple::SubstituteLine),
        VimKey::Char('Y') => return simple(Simple::YankLine),
        VimKey::Char('J') => return simple(Simple::Join),
        VimKey::Char('p') => return simple(Simple::Paste { before: false }),
        VimKey::Char('P') => return simple(Simple::Paste { before: true }),
        VimKey::Char('~') => return simple(Simple::ToggleCaseChar),
        VimKey::Char('u') => return simple(Simple::Undo),
        VimKey::Ctrl('r') => return simple(Simple::Redo),
        VimKey::Char('.') => return simple(Simple::Repeat),
        VimKey::Char('v') => return simple(Simple::VisualChar),
        VimKey::Char('V') => return simple(Simple::VisualLine),
        VimKey::Ctrl('v') | VimKey::Ctrl('q') => return simple(Simple::VisualBlock),
        VimKey::Ctrl('a') => return simple(Simple::Increment(1)),
        VimKey::Ctrl('x') => return simple(Simple::Increment(-1)),
        VimKey::Ctrl('e') => return simple(Simple::ScrollLines(1)),
        VimKey::Ctrl('y') => return simple(Simple::ScrollLines(-1)),
        VimKey::Ctrl('d') => return simple(Simple::ScrollHalf(1)),
        VimKey::Ctrl('u') => return simple(Simple::ScrollHalf(-1)),
        VimKey::Ctrl('f') | VimKey::PageDown => return simple(Simple::ScrollPage(1)),
        VimKey::Ctrl('b') | VimKey::PageUp => return simple(Simple::ScrollPage(-1)),
        VimKey::Char('*') => return simple(Simple::SearchWord { forward: true, whole: true }),
        VimKey::Char('#') => return simple(Simple::SearchWord { forward: false, whole: true }),
        VimKey::Char(':') => return simple(Simple::StartCmdline(':')),
        VimKey::Char('/') => return simple(Simple::StartCmdline('/')),
        VimKey::Char('?') => return simple(Simple::StartCmdline('?')),
        VimKey::Ctrl('o') => return simple(Simple::NavBack),
        VimKey::Ctrl('i') | VimKey::Tab => return simple(Simple::NavForward),
        VimKey::Char('K') => return simple(Simple::Hover),
        VimKey::Ctrl('g') => return simple(Simple::ShowLocation),
        VimKey::Char('r') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char(c)) => simple(Simple::Replace(*c)),
                Some(VimKey::Enter) => simple(Simple::Replace('\n')),
                Some(_) => Parsed::Invalid,
            }
        }
        VimKey::Char('m') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char(c)) => simple(Simple::SetMark(*c)),
                Some(_) => Parsed::Invalid,
            }
        }
        VimKey::Char('q') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char(_)) => simple(Simple::RecordMacro),
                Some(_) => Parsed::Invalid,
            }
        }
        VimKey::Char('@') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char(c)) => simple(Simple::PlayMacro(*c)),
                Some(_) => Parsed::Invalid,
            }
        }
        VimKey::Char('Z') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char('Z')) => simple(Simple::SaveQuit),
                Some(VimKey::Char('Q')) => simple(Simple::ForceQuit),
                Some(_) => Parsed::Invalid,
            }
        }
        VimKey::Char('z') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char('z' | '.')) => simple(Simple::ScrollCursor(ScrollTo::Center)),
                Some(VimKey::Char('t')) | Some(VimKey::Enter) => simple(Simple::ScrollCursor(ScrollTo::Top)),
                Some(VimKey::Char('b' | '-')) => simple(Simple::ScrollCursor(ScrollTo::Bottom)),
                Some(_) => Parsed::Invalid,
            }
        }
        VimKey::Char('g') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char('J')) => simple(Simple::JoinNoSpace),
                Some(VimKey::Char('v')) => simple(Simple::RestoreVisual),
                Some(VimKey::Char('i')) => ins(InsertAt::LastInsert),
                Some(VimKey::Char('I')) => ins(InsertAt::LineStart),
                Some(VimKey::Char('d')) => simple(Simple::GoToDefinition),
                Some(VimKey::Char('t')) => simple(Simple::NextTab),
                Some(VimKey::Char('T')) => simple(Simple::PrevTab),
                Some(VimKey::Char('*')) => simple(Simple::SearchWord { forward: true, whole: false }),
                Some(VimKey::Char('#')) => simple(Simple::SearchWord { forward: false, whole: false }),
                Some(VimKey::Char('h')) => simple(Simple::Hover),
                _ => match parse_motion(keys, i) {
                    Ok(None) => Parsed::Incomplete,
                    Ok(Some((m, mcount, _))) => done(Cmd::Motion(m), mul_counts(count, mcount)),
                    Err(()) => Parsed::Invalid,
                },
            }
        }
        _ => {}
    }
    match parse_motion(keys, i) {
        Ok(None) => Parsed::Incomplete,
        Ok(Some((m, mcount, _))) => done(Cmd::Motion(m), mul_counts(count, mcount)),
        Err(()) => Parsed::Invalid,
    }
}

fn parse_visual(keys: &[VimKey]) -> Parsed {
    let mut i = 0;
    let mut register = None;
    if keys.get(i) == Some(&VimKey::Char('"')) {
        match keys.get(i + 1) {
            None => return Parsed::Incomplete,
            Some(VimKey::Char(c)) => {
                register = Some(*c);
                i += 2;
            }
            Some(_) => return Parsed::Invalid,
        }
    }
    let count = parse_count(keys, &mut i);
    let Some(&k) = keys.get(i) else { return Parsed::Incomplete };
    let done = |cmd: Cmd, count: Option<usize>| Parsed::Done { cmd, count, register };
    let simple = |s: Simple| done(Cmd::Simple(s), count);
    let vop = |o: Operator| done(Cmd::VisualOp(o), count);
    // `S` surround, `gq` `gw` `g?` `zf`, method jumps (`vim/more.rs`).
    if let Some(p) = more::parse_visual_more(keys, i, count, register) {
        return p;
    }
    match k {
        VimKey::Char('d') | VimKey::Char('x') | VimKey::Delete => return vop(Operator::Delete),
        VimKey::Char('X') | VimKey::Char('D') => return simple(Simple::DeleteToEol),
        VimKey::Char('c') | VimKey::Char('s') => return vop(Operator::Change),
        VimKey::Char('C') | VimKey::Char('S') | VimKey::Char('R') => return simple(Simple::ChangeToEol),
        VimKey::Char('y') => return vop(Operator::Yank),
        VimKey::Char('Y') => return simple(Simple::YankLine),
        VimKey::Char('>') => return vop(Operator::Indent),
        VimKey::Char('<') => return vop(Operator::Outdent),
        VimKey::Char('=') => return vop(Operator::AutoIndent),
        VimKey::Char('u') => return simple(Simple::Lower),
        VimKey::Char('U') => return simple(Simple::Upper),
        VimKey::Char('~') => return vop(Operator::ToggleCase),
        VimKey::Char('J') => return simple(Simple::Join),
        VimKey::Char('p') => return simple(Simple::Paste { before: false }),
        VimKey::Char('P') => return simple(Simple::Paste { before: true }),
        VimKey::Char('o') | VimKey::Char('O') => return simple(Simple::OtherEnd),
        VimKey::Char('v') => return simple(Simple::VisualChar),
        VimKey::Char('V') => return simple(Simple::VisualLine),
        VimKey::Ctrl('v') | VimKey::Ctrl('q') => return simple(Simple::VisualBlock),
        VimKey::Char('I') => return simple(Simple::InsertColumn { after: false }),
        VimKey::Char('A') => return simple(Simple::InsertColumn { after: true }),
        VimKey::Char(':') => return simple(Simple::StartCmdline(':')),
        VimKey::Char('/') => return simple(Simple::StartCmdline('/')),
        VimKey::Char('?') => return simple(Simple::StartCmdline('?')),
        VimKey::Ctrl('a') => return simple(Simple::Increment(1)),
        VimKey::Ctrl('x') => return simple(Simple::Increment(-1)),
        VimKey::Char('*') => return simple(Simple::SearchWord { forward: true, whole: true }),
        VimKey::Char('#') => return simple(Simple::SearchWord { forward: false, whole: true }),
        VimKey::Ctrl('e') => return simple(Simple::ScrollLines(1)),
        VimKey::Ctrl('y') => return simple(Simple::ScrollLines(-1)),
        VimKey::Ctrl('d') => return simple(Simple::ScrollHalf(1)),
        VimKey::Ctrl('u') => return simple(Simple::ScrollHalf(-1)),
        VimKey::Ctrl('f') => return simple(Simple::ScrollPage(1)),
        VimKey::Ctrl('b') => return simple(Simple::ScrollPage(-1)),
        VimKey::Char('r') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char(c)) => simple(Simple::Replace(*c)),
                Some(_) => Parsed::Invalid,
            }
        }
        VimKey::Char('m') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char(c)) => simple(Simple::SetMark(*c)),
                Some(_) => Parsed::Invalid,
            }
        }
        VimKey::Char('i') | VimKey::Char('a') => {
            return match parse_object(keys, i) {
                Ok(None) => Parsed::Incomplete,
                Ok(Some((obj, around, _))) => done(Cmd::VisualObject { obj, around }, count),
                Err(()) => Parsed::Invalid,
            }
        }
        VimKey::Char('g') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char('u')) => simple(Simple::Lower),
                Some(VimKey::Char('U')) => simple(Simple::Upper),
                Some(VimKey::Char('~')) => vop(Operator::ToggleCase),
                Some(VimKey::Char('c')) => vop(Operator::Comment),
                Some(VimKey::Char('J')) => simple(Simple::JoinNoSpace),
                Some(VimKey::Char('v')) => simple(Simple::RestoreVisual),
                _ => match parse_motion(keys, i) {
                    Ok(None) => Parsed::Incomplete,
                    Ok(Some((m, mcount, _))) => done(Cmd::Motion(m), mul_counts(count, mcount)),
                    Err(()) => Parsed::Invalid,
                },
            }
        }
        VimKey::Char('z') => {
            return match keys.get(i + 1) {
                None => Parsed::Incomplete,
                Some(VimKey::Char('z')) => simple(Simple::ScrollCursor(ScrollTo::Center)),
                Some(VimKey::Char('t')) => simple(Simple::ScrollCursor(ScrollTo::Top)),
                Some(VimKey::Char('b')) => simple(Simple::ScrollCursor(ScrollTo::Bottom)),
                Some(_) => Parsed::Invalid,
            }
        }
        _ => {}
    }
    match parse_motion(keys, i) {
        Ok(None) => Parsed::Incomplete,
        Ok(Some((m, mcount, _))) => done(Cmd::Motion(m), mul_counts(count, mcount)),
        Err(()) => Parsed::Invalid,
    }
}

fn mul_counts(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (None, None) => None,
        (Some(x), None) | (None, Some(x)) => Some(x),
        (Some(x), Some(y)) => Some(x.saturating_mul(y)),
    }
}

// ---------------------------------------------------------------- text helpers

fn char_at(ed: &Editor, i: usize) -> Option<char> {
    ed.buffer.rope().get_char(i)
}

fn line_len(ed: &Editor, line: usize) -> usize {
    ed.buffer
        .line(line)
        .map(|s| s.trim_end_matches(['\n', '\r']).chars().count())
        .unwrap_or(0)
}

fn line_text(ed: &Editor, line: usize) -> String {
    ed.buffer
        .line(line)
        .map(|s| s.trim_end_matches(['\n', '\r']).to_string())
        .unwrap_or_default()
}

fn line_range(ed: &Editor, line: usize) -> (usize, usize) {
    let start = ed.buffer.line_col_to_offset(line, 0).unwrap_or(0);
    let end = ed
        .buffer
        .line_col_to_offset(line + 1, 0)
        .unwrap_or_else(|| ed.buffer.len_chars());
    (start, end)
}

fn offset_at(ed: &Editor, line: usize, col: usize) -> usize {
    let line = line.min(ed.buffer.line_count().saturating_sub(1));
    let col = col.min(line_len(ed, line));
    ed.buffer.line_col_to_offset(line, col).unwrap_or_else(|| ed.buffer.len_chars())
}

/// The last line that isn't the empty phantom line after a trailing newline.
fn last_content_line(ed: &Editor) -> usize {
    let n = ed.buffer.line_count();
    if n >= 2 && line_len(ed, n - 1) == 0 {
        n - 2
    } else {
        n.saturating_sub(1)
    }
}

fn first_non_blank(ed: &Editor, line: usize) -> usize {
    let t = line_text(ed, line);
    let n = t.chars().take_while(|c| c.is_whitespace()).count();
    offset_at(ed, line, n)
}

/// In Normal mode the cursor sits *on* a character, never past the end of a
/// non-empty line.
fn clamp_normal(ed: &mut Editor) {
    let head = ed.buffer.selections.primary().head;
    let (line, col) = ed.buffer.offset_to_line_col(head);
    let len = line_len(ed, line);
    if len > 0 && col >= len {
        ed.buffer.selections.clear_secondary();
        // On the last character: the start of the last cluster.
        let last = crate::cells::snap_to_boundary(ed.buffer.rope(), offset_at(ed, line, len - 1));
        ed.buffer.selections.set_primary(Selection::cursor(last));
    } else if !ed.buffer.selections.primary().is_empty() {
        ed.buffer.selections.set_primary(Selection::cursor(head));
    }
}

/// `j` / `k`: the place on line `to` under column `col` of `line`, by
/// screen cell (a CJK character or a tab is wider than one), never inside
/// a cluster.
fn vertical_offset(ed: &Editor, line: usize, col: usize, to: usize) -> usize {
    let (from_text, to_text) = (line_text(ed, line), line_text(ed, to));
    if from_text.is_ascii() && to_text.is_ascii() && !from_text.contains('\t') && !to_text.contains('\t') {
        return offset_at(ed, to, col);
    }
    let tab = ed.tab_size();
    let cell = crate::cells::cell_of_col(&from_text, col, tab);
    let mut c = crate::cells::col_at_cells(&to_text, cell as f32, tab);
    // A wide character covering the cell: the one under it, not the next.
    if c > 0 && crate::cells::cell_of_col(&to_text, c, tab) > cell {
        c = crate::cells::prev_col(&to_text, c);
    }
    offset_at(ed, to, c)
}

/// A character that belongs to the cluster before it (a combining accent,
/// a zero-width joiner, a variation selector, a skin tone): motions never
/// stop on one, and it takes the class of the character it is attached to.
fn is_extender(c: char) -> bool {
    if c.is_ascii() {
        return false;
    }
    use unicode_segmentation::UnicodeSegmentation;
    let mut s = String::with_capacity(8);
    s.push('a');
    s.push(c);
    s.graphemes(true).count() == 1
}

/// The offset of the character (not an extender) that `i` belongs to.
fn cluster_base(ed: &Editor, mut i: usize) -> usize {
    while i > 0 && char_at(ed, i).is_some_and(is_extender) && char_at(ed, i - 1) != Some('\n') {
        i -= 1;
    }
    i
}

/// The offset `n` clusters right of `from`, not past `end` (the end of the
/// line), and how many clusters that was.
fn clusters_right(ed: &Editor, from: usize, end: usize, n: usize) -> (usize, usize) {
    let (mut p, mut k) = (from, 0);
    while k < n && p < end {
        p = crate::cells::next_boundary(ed.buffer.rope(), p).min(end);
        k += 1;
    }
    (p, k)
}

/// The offset `n` clusters left of `from`, not before `start`.
fn clusters_left(ed: &Editor, from: usize, start: usize, n: usize) -> usize {
    let mut p = from;
    for _ in 0..n {
        if p <= start {
            break;
        }
        p = crate::cells::prev_boundary(ed.buffer.rope(), p).max(start);
    }
    p
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Blank,
    Word,
    Punct,
}

fn class_of(c: char, big: bool) -> CharClass {
    if c.is_whitespace() {
        CharClass::Blank
    } else if big || is_word_char(c) {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

/// `w`: start of the next word. Empty lines count as words.
fn next_word_start(ed: &Editor, from: usize, big: bool) -> usize {
    let len = ed.buffer.len_chars();
    if from >= len {
        return len;
    }
    let mut i = from;
    let c0 = char_at(ed, i).unwrap_or(' ');
    if c0 == '\n' {
        i += 1;
    } else {
        let cls = class_of(c0, big);
        while i < len && char_at(ed, i).is_some_and(|c| c != '\n' && (class_of(c, big) == cls || is_extender(c))) {
            i += 1;
        }
    }
    // Skip blanks; an empty line stops us.
    while i < len {
        let c = char_at(ed, i).unwrap();
        if c == '\n' {
            // Empty line (previous char also newline) is a word.
            if i > 0 && char_at(ed, i - 1) == Some('\n') {
                return i;
            }
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        break;
    }
    // Ran off the end: like Vim, stop on the last real character rather
    // than the phantom line after a trailing newline.
    if i >= len && len > 0 && char_at(ed, len - 1) == Some('\n') && from < len - 1 {
        return len - 1;
    }
    i
}

/// `e`: end of the current/next word.
fn next_word_end(ed: &Editor, from: usize, big: bool) -> usize {
    let len = ed.buffer.len_chars();
    if len == 0 {
        return 0;
    }
    let mut i = (from + 1).min(len);
    while i < len && char_at(ed, i).is_some_and(|c| c.is_whitespace() || is_extender(c)) {
        i += 1;
    }
    if i >= len {
        return cluster_base(ed, len - 1);
    }
    let cls = class_of(char_at(ed, i).unwrap(), big);
    while i + 1 < len && char_at(ed, i + 1).is_some_and(|c| !c.is_whitespace() && (class_of(c, big) == cls || is_extender(c))) {
        i += 1;
    }
    // On the last cluster, not inside it.
    cluster_base(ed, i)
}

/// `b`: start of the previous word.
fn prev_word_start(ed: &Editor, from: usize, big: bool) -> usize {
    if from == 0 {
        return 0;
    }
    let mut i = cluster_base(ed, from - 1);
    // Skip blanks (empty lines stop).
    while i > 0 && char_at(ed, i).is_some_and(|c| c.is_whitespace()) {
        if char_at(ed, i) == Some('\n') && char_at(ed, i - 1) == Some('\n') {
            return i;
        }
        i = cluster_base(ed, i - 1);
    }
    let cls = class_of(char_at(ed, i).unwrap_or(' '), big);
    // Back a cluster at a time while the character it is built on is of
    // the same class.
    while i > 0 {
        let j = cluster_base(ed, i - 1);
        if char_at(ed, j).is_some_and(|c| !c.is_whitespace() && class_of(c, big) == cls) {
            i = j;
        } else {
            break;
        }
    }
    i
}

/// `ge`: end of the previous word.
fn prev_word_end(ed: &Editor, from: usize, big: bool) -> usize {
    if from == 0 {
        return 0;
    }
    let mut i = cluster_base(ed, from);
    let cls0 = char_at(ed, i).map(|c| class_of(c, big));
    // Leave the current word (a cluster at a time).
    while i > 0 && char_at(ed, i).map(|c| class_of(c, big)) == cls0 && cls0 != Some(CharClass::Blank) {
        i = cluster_base(ed, i - 1);
    }
    while i > 0 && char_at(ed, i).is_some_and(|c| c.is_whitespace()) {
        i = cluster_base(ed, i - 1);
    }
    i
}

/// Bounds `[start, end)` of the word (or blank run) at `pos`.
fn word_at(ed: &Editor, pos: usize, big: bool) -> (usize, usize) {
    let len = ed.buffer.len_chars();
    if len == 0 {
        return (0, 0);
    }
    let pos = cluster_base(ed, pos.min(len - 1));
    let cls = class_of(char_at(ed, pos).unwrap(), big);
    let mut s = pos;
    while s > 0 {
        let j = cluster_base(ed, s - 1);
        if char_at(ed, j).is_some_and(|c| c != '\n' && class_of(c, big) == cls) {
            s = j;
        } else {
            break;
        }
    }
    let mut e = pos + 1;
    while e < len && char_at(ed, e).is_some_and(|c| c != '\n' && (class_of(c, big) == cls || is_extender(c))) {
        e += 1;
    }
    (s, e)
}

fn paragraph_forward(ed: &Editor, from: usize) -> usize {
    let (line, _) = ed.buffer.offset_to_line_col(from);
    let total = ed.buffer.line_count();
    let blank = |l: usize| line_text(ed, l).trim().is_empty();
    let mut l = line;
    while l + 1 < total && blank(l) {
        l += 1;
    }
    while l + 1 < total && !blank(l) {
        l += 1;
    }
    if l + 1 >= total && !blank(l) {
        return ed.buffer.len_chars();
    }
    offset_at(ed, l, 0)
}

fn paragraph_back(ed: &Editor, from: usize) -> usize {
    let (line, _) = ed.buffer.offset_to_line_col(from);
    let blank = |l: usize| line_text(ed, l).trim().is_empty();
    let mut l = line;
    while l > 0 && blank(l) {
        l -= 1;
    }
    while l > 0 && !blank(l) {
        l -= 1;
    }
    offset_at(ed, l, 0)
}

fn sentence_forward(ed: &Editor, from: usize) -> usize {
    let len = ed.buffer.len_chars();
    let mut i = from;
    while i < len {
        let c = char_at(ed, i).unwrap();
        if matches!(c, '.' | '!' | '?') {
            let mut j = i + 1;
            while j < len && matches!(char_at(ed, j), Some(')' | ']' | '"' | '\'')) {
                j += 1;
            }
            if j >= len || char_at(ed, j).is_some_and(|c| c.is_whitespace()) {
                while j < len && char_at(ed, j).is_some_and(|c| c.is_whitespace()) {
                    j += 1;
                }
                if j > from {
                    return j.min(len);
                }
            }
        }
        if c == '\n' && char_at(ed, i + 1) == Some('\n') && i + 1 > from {
            return i + 1;
        }
        i += 1;
    }
    len
}

fn sentence_back(ed: &Editor, from: usize) -> usize {
    if from == 0 {
        return 0;
    }
    let mut i = from - 1;
    // Skip whitespace before us.
    while i > 0 && char_at(ed, i).is_some_and(|c| c.is_whitespace()) {
        i -= 1;
    }
    while i > 0 {
        let c = char_at(ed, i - 1).unwrap();
        if matches!(c, '.' | '!' | '?') && char_at(ed, i).is_some_and(|c| c.is_whitespace()) {
            let mut j = i;
            while j < from && char_at(ed, j).is_some_and(|c| c.is_whitespace()) {
                j += 1;
            }
            if j < from {
                return j;
            }
        }
        if c == '\n' && char_at(ed, i) == Some('\n') {
            let mut j = i + 1;
            while j < from && char_at(ed, j).is_some_and(|c| c.is_whitespace()) {
                j += 1;
            }
            if j < from {
                return j;
            }
        }
        i -= 1;
    }
    0
}

fn find_char(ed: &Editor, from: usize, ch: char, before: bool, back: bool, count: usize) -> Option<usize> {
    let (line, col) = ed.buffer.offset_to_line_col(from);
    let text: Vec<char> = line_text(ed, line).chars().collect();
    let mut found = 0;
    if !back {
        let mut i = col + 1;
        // For `t`, skip a char we're already right before.
        if before && i < text.len() && text[i] == ch && count == 1 {
            // Vim: `t` doesn't move if already before it, unless repeated via ;
        }
        while i < text.len() {
            if text[i] == ch {
                found += 1;
                if found == count {
                    let target = if before { i - 1 } else { i };
                    return Some(offset_at(ed, line, target));
                }
            }
            i += 1;
        }
        None
    } else {
        if col == 0 {
            return None;
        }
        let mut i = col as isize - 1;
        while i >= 0 {
            if text[i as usize] == ch {
                found += 1;
                if found == count {
                    let target = if before { i as usize + 1 } else { i as usize };
                    return Some(offset_at(ed, line, target));
                }
            }
            i -= 1;
        }
        None
    }
}

/// Bracket pair enclosing `pos` for `open`/`close` (nesting-aware).
fn enclosing(ed: &Editor, pos: usize, open: char, close: char) -> Option<(usize, usize)> {
    let len = ed.buffer.len_chars();
    // If on a bracket, use it directly.
    if char_at(ed, pos) == Some(open) {
        return ed.matching_bracket_pair(pos, open, close).map(|c| (pos, c));
    }
    if char_at(ed, pos) == Some(close) {
        return ed.matching_bracket_pair(pos, open, close).map(|o| (o, pos));
    }
    let mut depth = 0i32;
    let mut i = pos as isize;
    let mut o = None;
    while i >= 0 {
        let c = char_at(ed, i as usize).unwrap();
        if c == close {
            depth += 1;
        } else if c == open {
            if depth == 0 {
                o = Some(i as usize);
                break;
            }
            depth -= 1;
        }
        i -= 1;
    }
    let o = o?;
    let mut depth = 0i32;
    let mut j = o;
    while j < len {
        let c = char_at(ed, j).unwrap();
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some((o, j));
            }
        }
        j += 1;
    }
    None
}

impl Editor {
    /// Match for an arbitrary pair (used by `%` for `<>` etc.).
    fn matching_bracket_pair(&self, pos: usize, open: char, close: char) -> Option<usize> {
        let c = char_at(self, pos)?;
        let len = self.buffer.len_chars();
        let mut depth = 0i32;
        if c == open {
            let mut i = pos;
            while i < len {
                let ch = char_at(self, i)?;
                if ch == open {
                    depth += 1;
                } else if ch == close {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                i += 1;
            }
        } else if c == close {
            let mut i = pos as isize;
            while i >= 0 {
                let ch = char_at(self, i as usize)?;
                if ch == close {
                    depth += 1;
                } else if ch == open {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i as usize);
                    }
                }
                i -= 1;
            }
        }
        None
    }
}

/// Quote pair on the cursor's line surrounding (or after) `pos`.
fn quote_range(ed: &Editor, pos: usize, q: char) -> Option<(usize, usize)> {
    let (line, col) = ed.buffer.offset_to_line_col(pos);
    let (ls, _) = line_range(ed, line);
    let text: Vec<char> = line_text(ed, line).chars().collect();
    let mut quotes = Vec::new();
    for (i, c) in text.iter().enumerate() {
        if *c == q && (i == 0 || text[i - 1] != '\\') {
            quotes.push(i);
        }
    }
    // Pairs are (0,1),(2,3)…; find one containing col, else the first after.
    let mut k = 0;
    while k + 1 < quotes.len() {
        let (a, b) = (quotes[k], quotes[k + 1]);
        if col >= a && col <= b {
            return Some((ls + a, ls + b));
        }
        k += 2;
    }
    let mut k = 0;
    while k + 1 < quotes.len() {
        let (a, b) = (quotes[k], quotes[k + 1]);
        if a > col {
            return Some((ls + a, ls + b));
        }
        k += 2;
    }
    None
}

/// Simple HTML/XML tag object: innermost `<x …>…</x>` around `pos`.
fn tag_range(ed: &Editor, pos: usize) -> Option<((usize, usize), (usize, usize))> {
    let text: Vec<char> = ed.buffer.rope().chars().collect();
    let len = text.len();
    // Scan backwards for opening tags and check whether their closer is
    // past pos.
    let mut i = pos.min(len.saturating_sub(1)) as isize;
    while i >= 0 {
        if text[i as usize] == '<' && i as usize + 1 < len && text[i as usize + 1] != '/' {
            let start = i as usize;
            let mut j = start + 1;
            let mut name = String::new();
            while j < len && (text[j].is_alphanumeric() || text[j] == '-' || text[j] == '_') {
                name.push(text[j]);
                j += 1;
            }
            if !name.is_empty() {
                // Find end of the opening tag.
                let mut k = j;
                while k < len && text[k] != '>' {
                    k += 1;
                }
                if k < len && text[k - 1] != '/' {
                    let open_end = k + 1;
                    // Find matching close tag with nesting.
                    let close_pat: Vec<char> = format!("</{name}").chars().collect();
                    let open_pat: Vec<char> = format!("<{name}").chars().collect();
                    let mut depth = 1;
                    let mut p = open_end;
                    while p < len {
                        if text[p..].starts_with(&open_pat)
                            && text.get(p + open_pat.len()).is_some_and(|c| !c.is_alphanumeric())
                        {
                            depth += 1;
                        } else if text[p..].starts_with(&close_pat) {
                            depth -= 1;
                            if depth == 0 {
                                let mut q = p;
                                while q < len && text[q] != '>' {
                                    q += 1;
                                }
                                let close_end = (q + 1).min(len);
                                if close_end > pos {
                                    return Some(((start, open_end), (p, close_end)));
                                }
                                break;
                            }
                        }
                        p += 1;
                    }
                }
            }
        }
        i -= 1;
    }
    None
}

// ---------------------------------------------------------------- motion application

impl Vim {
    /// Where `motion` takes the cursor from `from`. `None` if it can't move
    /// (which aborts a pending operator, like Vim).
    fn apply_motion(&mut self, ed: &Editor, from: usize, motion: Motion, count: Option<usize>) -> Option<usize> {
        let n = count.unwrap_or(1).max(1);
        let len = ed.buffer.len_chars();
        let (line, col) = ed.buffer.offset_to_line_col(from);
        let total = ed.buffer.line_count();
        let last_line = total.saturating_sub(1);
        Some(match motion {
            // Resolved by the host's jump label (`finish_jump`).
            Motion::JumpLabel => return None,
            // By grapheme cluster (an emoji sequence or an accented letter
            // is one step), within the line.
            Motion::Left => {
                if col == 0 {
                    return None;
                }
                let start = from - col;
                let mut p = from;
                for _ in 0..n {
                    if p <= start {
                        break;
                    }
                    p = crate::cells::prev_boundary(ed.buffer.rope(), p).max(start);
                }
                p
            }
            Motion::Right => {
                let ll = line_len(ed, line);
                let max = if self.mode.is_visual() || self.mode == Mode::Insert { ll } else { ll.saturating_sub(1) };
                if col >= max {
                    return None;
                }
                let (start, end) = (from - col, from - col + max);
                let mut p = from;
                for _ in 0..n {
                    if p >= end {
                        break;
                    }
                    p = crate::cells::next_boundary(ed.buffer.rope(), p);
                }
                // Normal mode rests on the last character: the start of the
                // last cluster.
                crate::cells::snap_to_boundary(ed.buffer.rope(), p.min(end).max(start))
            }
            Motion::Up => {
                if line == 0 {
                    return None;
                }
                if !ed.folds.is_empty() {
                    // A closed fold counts as one line.
                    return more::fold_vertical(ed, line, col, n, false);
                }
                vertical_offset(ed, line, col, line.saturating_sub(n))
            }
            Motion::Down => {
                if line >= last_line {
                    return None;
                }
                if !ed.folds.is_empty() {
                    return more::fold_vertical(ed, line, col, n, true);
                }
                vertical_offset(ed, line, col, (line + n).min(last_line))
            }
            Motion::WordStart { big } => {
                let mut p = from;
                for _ in 0..n {
                    p = next_word_start(ed, p, big);
                }
                p
            }
            Motion::WordEnd { big } => {
                let mut p = from;
                for _ in 0..n {
                    p = next_word_end(ed, p, big);
                }
                p
            }
            Motion::WordBack { big } => {
                let mut p = from;
                for _ in 0..n {
                    p = prev_word_start(ed, p, big);
                }
                p
            }
            Motion::WordEndBack { big } => {
                let mut p = from;
                for _ in 0..n {
                    p = prev_word_end(ed, p, big);
                }
                p
            }
            Motion::LineStart => offset_at(ed, line, 0),
            Motion::FirstNonBlank => first_non_blank(ed, line),
            Motion::LineEnd => {
                let l = (line + n - 1).min(last_line);
                let ll = line_len(ed, l);
                if self.mode.is_visual() || self.mode == Mode::Insert {
                    offset_at(ed, l, ll)
                } else {
                    crate::cells::snap_to_boundary(ed.buffer.rope(), offset_at(ed, l, ll.saturating_sub(1))).max(offset_at(ed, l, 0))
                }
            }
            Motion::LastNonBlank => {
                let l = (line + n - 1).min(last_line);
                let t = line_text(ed, l);
                let trimmed = t.trim_end().chars().count();
                offset_at(ed, l, trimmed.saturating_sub(1))
            }
            Motion::FirstNonBlankDown => first_non_blank(ed, (line + n - 1).min(last_line)),
            Motion::NextLineStart => {
                if line >= last_line {
                    return None;
                }
                first_non_blank(ed, (line + n).min(last_line))
            }
            Motion::PrevLineStart => {
                if line == 0 {
                    return None;
                }
                first_non_blank(ed, line.saturating_sub(n))
            }
            Motion::Column => offset_at(ed, line, n.saturating_sub(1)),
            Motion::DocStart => {
                let l = count.map(|c| c.saturating_sub(1).min(last_line)).unwrap_or(0);
                first_non_blank(ed, l)
            }
            Motion::DocEnd => {
                let l = count.map(|c| c.saturating_sub(1).min(last_line)).unwrap_or(last_content_line(ed));
                first_non_blank(ed, l)
            }
            Motion::ParagraphForward => {
                let mut p = from;
                for _ in 0..n {
                    p = paragraph_forward(ed, p);
                }
                p
            }
            Motion::ParagraphBack => {
                let mut p = from;
                for _ in 0..n {
                    p = paragraph_back(ed, p);
                }
                p
            }
            Motion::SentenceForward => {
                let mut p = from;
                for _ in 0..n {
                    p = sentence_forward(ed, p);
                }
                p
            }
            Motion::SentenceBack => {
                let mut p = from;
                for _ in 0..n {
                    p = sentence_back(ed, p);
                }
                p
            }
            Motion::Matching => {
                if let Some(c) = count {
                    // N% → line at N percent.
                    let l = ((c.min(100) * total).div_ceil(100)).saturating_sub(1);
                    return Some(first_non_blank(ed, l));
                }
                // On or after a bracket on this line, jump to its match.
                let ll = line_len(ed, line);
                let (ls, _) = line_range(ed, line);
                let mut p = None;
                for c in col..ll {
                    let off = ls + c;
                    if let Some(ch) = char_at(ed, off) {
                        let pair = match ch {
                            '(' | ')' => Some(('(', ')')),
                            '[' | ']' => Some(('[', ']')),
                            '{' | '}' => Some(('{', '}')),
                            _ => None,
                        };
                        if let Some((o, cl)) = pair {
                            if let Some(m) = ed.matching_bracket_pair(off, o, cl) {
                                p = Some(m);
                                break;
                            }
                        }
                    }
                }
                p?
            }
            Motion::Find { ch, before, back } => {
                self.last_find = Some(motion);
                find_char(ed, from, ch, before, back, n)?
            }
            Motion::RepeatFind { reverse } => {
                let Some(Motion::Find { ch, before, back }) = self.last_find else { return None };
                let back = if reverse { !back } else { back };
                // `;` after `t` must actually move: skip an adjacent match.
                let mut p = find_char(ed, from, ch, before, back, n)?;
                if before && p == from {
                    p = find_char(ed, from, ch, before, back, n + 1)?;
                }
                p
            }
            Motion::ScreenTop => {
                let top = ed.viewport.top_line as usize;
                first_non_blank(ed, (top + n - 1).min(last_line))
            }
            Motion::ScreenMiddle => {
                let top = ed.viewport.top_line as usize;
                let rows = (ed.viewport.height_rows as usize).max(1);
                let bottom = (top + rows - 1).min(last_line);
                first_non_blank(ed, (top + bottom) / 2)
            }
            Motion::ScreenBottom => {
                let top = ed.viewport.top_line as usize;
                let rows = (ed.viewport.height_rows as usize).max(1);
                let bottom = (top + rows - 1).min(last_line);
                first_non_blank(ed, bottom.saturating_sub(n - 1))
            }
            Motion::SearchNext { reverse } => {
                // `n` after `:noh` shows the matches again.
                self.more.search_hidden = false;
                let s = self.search.as_ref()?;
                if s.matches.is_empty() {
                    return None;
                }
                let forward = s.backward == reverse;
                let mut p = from;
                for _ in 0..n {
                    p = if forward {
                        s.matches.iter().find(|(a, _)| *a > p).or(s.matches.first()).map(|m| m.0)?
                    } else {
                        s.matches.iter().rev().find(|(a, _)| *a < p).or(s.matches.last()).map(|m| m.0)?
                    };
                }
                p
            }
            Motion::Mark { ch, line: linewise } => {
                let (l, c) = self.mark_position(ed, ch)?;
                if linewise {
                    first_non_blank(ed, l)
                } else {
                    offset_at(ed, l, c)
                }
            }
        })
        .map(|p| p.min(len))
    }

    fn mark_position(&self, ed: &Editor, ch: char) -> Option<(usize, usize)> {
        match ch {
            '<' | '>' => {
                let (_, a, h) = self.stored_visual?;
                let (s, e) = (a.min(h), a.max(h));
                let off = if ch == '<' { s } else { e };
                Some(ed.buffer.offset_to_line_col(off))
            }
            '^' => self.last_insert,
            // A global mark set in this file.
            c if c.is_ascii_uppercase() => self.more.global_mark_here(c),
            _ => self.marks.get(&ch).copied(),
        }
    }

    /// The `[start, end)` range an operator applies to for `motion`, plus
    /// its final kind, applying Vim's special cases.
    fn motion_range(&mut self, ed: &Editor, from: usize, motion: Motion, count: Option<usize>, op: Operator) -> Option<(usize, usize, MotionKind)> {
        let mut kind = motion.kind();
        if let Motion::RepeatFind { .. } = motion {
            if let Some(Motion::Find { back, .. }) = self.last_find {
                kind = if back { MotionKind::Exclusive } else { MotionKind::Inclusive };
            }
        }
        // `cw` on a word behaves like `ce`.
        let motion = match (op, motion) {
            (Operator::Change, Motion::WordStart { big }) if char_at(ed, from).is_some_and(|c| !c.is_whitespace()) => {
                kind = MotionKind::Inclusive;
                Motion::WordEnd { big }
            }
            _ => motion,
        };
        let to = match motion {
            // `cw`→`ce` with count 1 on a single-char word must stay put.
            Motion::WordEnd { big } if kind == MotionKind::Inclusive && op == Operator::Change => {
                let (_, e) = word_at(ed, from, big);
                let n = count.unwrap_or(1);
                if n <= 1 {
                    e - 1
                } else {
                    let mut p = e - 1;
                    for _ in 1..n {
                        p = next_word_end(ed, p, big);
                    }
                    p
                }
            }
            _ => self.apply_motion(ed, from, motion, count)?,
        };
        let (mut start, mut end) = if to >= from { (from, to) } else { (to, from) };
        let len = ed.buffer.len_chars();
        match kind {
            MotionKind::Linewise => {
                let (sl, _) = ed.buffer.offset_to_line_col(start);
                let (el, _) = ed.buffer.offset_to_line_col(end);
                start = line_range(ed, sl).0;
                end = line_range(ed, el).1;
            }
            MotionKind::Inclusive => {
                // The whole cluster under the end.
                end = crate::cells::next_boundary(ed.buffer.rope(), end).min(len);
            }
            MotionKind::Exclusive => {
                // `w` special case: crossing to the next line stops at the
                // end of the current one; on a blank line it's linewise.
                if let Motion::WordStart { .. } = motion {
                    let (sl, _) = ed.buffer.offset_to_line_col(start);
                    let (el, ec) = ed.buffer.offset_to_line_col(end);
                    if el > sl {
                        if line_len(ed, sl) == 0 && start == end {
                            kind = MotionKind::Linewise;
                        } else {
                            end = line_range(ed, sl).1.saturating_sub(1).max(start);
                            let _ = ec;
                            // If we now end at the newline of the start line
                            // and start is at/before first non-blank, it's
                            // still exclusive (Vim: dw on last word deletes
                            // to EOL, no join).
                        }
                    }
                }
                if kind == MotionKind::Exclusive {
                    let (sl, sc) = ed.buffer.offset_to_line_col(start);
                    let (el, ec) = ed.buffer.offset_to_line_col(end);
                    if ec == 0 && el > sl && end > start {
                        // Exclusive motion ending in column 0: end moves back
                        // to the end of the previous line, motion becomes
                        // inclusive; and linewise if start was at/before
                        // the first non-blank.
                        end = line_range(ed, el - 1).1.saturating_sub(1).max(start);
                        let fnb = first_non_blank(ed, sl) - line_range(ed, sl).0;
                        if sc <= fnb {
                            kind = MotionKind::Linewise;
                            start = line_range(ed, sl).0;
                            end = line_range(ed, el - 1).1;
                        } else {
                            kind = MotionKind::Inclusive;
                            end = (end + 1).min(len);
                        }
                    }
                }
            }
        }
        Some((start, end.min(len), kind))
    }

    /// Range covered by a text object at `pos`.
    fn object_range(&self, ed: &Editor, pos: usize, obj: TextObject, around: bool, count: usize) -> Option<(usize, usize, MotionKind)> {
        let len = ed.buffer.len_chars();
        match obj {
            TextObject::Word { big } => {
                let (mut s, mut e) = word_at(ed, pos, big);
                for _ in 1..count {
                    if e < len {
                        let (_, e2) = word_at(ed, e, big);
                        e = e2;
                    }
                }
                if around {
                    let on_blank = char_at(ed, pos).is_some_and(|c| c.is_whitespace() && c != '\n');
                    if on_blank {
                        // Blank + following word.
                        if e < len && char_at(ed, e) != Some('\n') {
                            let (_, e2) = word_at(ed, e, big);
                            e = e2;
                        }
                    } else {
                        // Word + trailing blanks (or leading if none trail).
                        let mut e2 = e;
                        while e2 < len && char_at(ed, e2).is_some_and(|c| c == ' ' || c == '\t') {
                            e2 += 1;
                        }
                        if e2 > e {
                            e = e2;
                        } else {
                            while s > 0 && char_at(ed, s - 1).is_some_and(|c| c == ' ' || c == '\t') {
                                s -= 1;
                            }
                        }
                    }
                }
                Some((s, e, MotionKind::Exclusive))
            }
            TextObject::Sentence => {
                let s = sentence_back(ed, (pos + 1).min(len));
                let mut e = sentence_forward(ed, pos);
                if !around {
                    while e > s && char_at(ed, e - 1).is_some_and(|c| c.is_whitespace()) {
                        e -= 1;
                    }
                }
                Some((s, e, MotionKind::Exclusive))
            }
            TextObject::Paragraph => {
                let (line, _) = ed.buffer.offset_to_line_col(pos);
                let total = ed.buffer.line_count();
                let blank = |l: usize| line_text(ed, l).trim().is_empty();
                let is_blank = blank(line);
                let mut sl = line;
                while sl > 0 && blank(sl - 1) == is_blank {
                    sl -= 1;
                }
                let mut el = line;
                while el + 1 < total && blank(el + 1) == is_blank {
                    el += 1;
                }
                if around {
                    // Include following blank lines (or preceding if none).
                    let mut e2 = el;
                    while e2 + 1 < total && blank(e2 + 1) != is_blank {
                        e2 += 1;
                    }
                    if e2 > el {
                        el = e2;
                    } else {
                        while sl > 0 && blank(sl - 1) != is_blank {
                            sl -= 1;
                        }
                    }
                }
                Some((line_range(ed, sl).0, line_range(ed, el).1, MotionKind::Linewise))
            }
            TextObject::Quote(q) => {
                let (a, b) = quote_range(ed, pos, q)?;
                if around {
                    let mut e = b + 1;
                    while e < len && char_at(ed, e).is_some_and(|c| c == ' ') {
                        e += 1;
                    }
                    Some((a, e, MotionKind::Exclusive))
                } else {
                    Some((a + 1, b, MotionKind::Exclusive))
                }
            }
            TextObject::Bracket(o, c) => {
                let (mut a, mut b) = enclosing(ed, pos, o, c)?;
                for _ in 1..count {
                    if a == 0 {
                        break;
                    }
                    let (a2, b2) = enclosing(ed, a - 1, o, c)?;
                    a = a2;
                    b = b2;
                }
                if around {
                    Some((a, b + 1, MotionKind::Exclusive))
                } else {
                    // Inner: if the contents span whole lines, be linewise-ish
                    // (Vim excludes the newline right after the opener).
                    let mut s = a + 1;
                    let mut e = b;
                    if char_at(ed, s) == Some('\n') {
                        s += 1;
                        // Drop the indentation before the closer.
                        let (cl, _) = ed.buffer.offset_to_line_col(b);
                        let (cls, _) = line_range(ed, cl);
                        if line_text(ed, cl).trim_start().starts_with(c) {
                            e = cls;
                        }
                    }
                    Some((s, e.max(s), MotionKind::Exclusive))
                }
            }
            TextObject::Tag => {
                let ((os, oe), (cs, ce)) = tag_range(ed, pos)?;
                if around {
                    Some((os, ce, MotionKind::Exclusive))
                } else {
                    Some((oe, cs, MotionKind::Exclusive))
                }
            }
            TextObject::Entire => Some((0, len, MotionKind::Linewise)),
            // Needs the host's syntax tree: `object_range_more`.
            TextObject::Syntax(_) => None,
            TextObject::Indent { below } => more::indent_object(ed, pos, around, below),
            TextObject::Match { forward } => self.match_object(ed, pos, forward),
        }
    }
}

// ---------------------------------------------------------------- running commands

impl Vim {
    fn count_n(count: Option<usize>) -> usize {
        count.unwrap_or(1).max(1)
    }

    fn start_dot(&mut self, keys: &[VimKey]) {
        if !self.replaying {
            self.dot_recording = Some(keys.to_vec());
        }
    }

    fn finish_dot(&mut self) {
        if let Some(rec) = self.dot_recording.take() {
            self.dot = rec;
        }
    }

    fn run_normal(&mut self, ed: &mut Editor, cmd: Cmd, count: Option<usize>, register: Option<char>, keys: Vec<VimKey>, host: &mut dyn VimHost) {
        let head = ed.buffer.selections.primary().head;
        match cmd {
            Cmd::Motion(m) if self.global_mark_elsewhere(ed, m, host) => {}
            Cmd::Motion(Motion::JumpLabel) => {
                self.more.label_jump = Some(LabelJump::Move);
                host.command(HostCommand::JumpLabels);
            }
            Cmd::Op { op, target: Target::Motion(Motion::JumpLabel) } => {
                self.more.label_jump = Some(LabelJump::Op(op, register));
                host.command(HostCommand::JumpLabels);
            }
            Cmd::Motion(m) => {
                if m.is_jump() {
                    self.push_jump(ed);
                }
                if let Some(to) = self.apply_motion(ed, head, m, count) {
                    ed.move_cursor_to(to);
                    if !matches!(m, Motion::Up | Motion::Down) {
                        clamp_normal(ed);
                    } else {
                        clamp_normal(ed);
                    }
                    ed.reveal_cursor();
                }
            }
            Cmd::Op { op, target } => {
                self.start_dot(&keys);
                let ok = self.run_operator(ed, op, target, count, register, host);
                if !ok {
                    self.dot_recording = None;
                } else if self.mode != Mode::Insert {
                    self.finish_dot();
                }
                if !op.is_change() {
                    self.dot_recording = None;
                }
            }
            Cmd::Insert(at) => {
                self.start_dot(&keys);
                self.begin_insert_at(ed, at, count, host);
            }
            Cmd::Simple(s) => self.run_simple(ed, s, count, register, keys, host),
            Cmd::VisualOp(_) | Cmd::VisualObject { .. } => {}
            Cmd::Host(c) => self.run_host_cmd(ed, c, count, host),
            Cmd::Surround(s) => self.run_surround(ed, s, count, register, keys, host),
            Cmd::More(m) => self.run_more(ed, m, count, keys, host),
        }
        if self.mode == Mode::Normal {
            clamp_normal(ed);
        }
        ed.reveal_cursor();
    }

    fn push_jump(&mut self, ed: &Editor) {
        let head = ed.buffer.selections.primary().head;
        let lc = ed.buffer.offset_to_line_col(head);
        self.marks.insert('\'', lc);
        // The app's jump list (`ctrl-o` / `ctrl-i`), told once the key is done.
        self.more.jump = Some(lc);
    }

    fn begin_insert_at(&mut self, ed: &mut Editor, at: InsertAt, count: Option<usize>, host: &mut dyn VimHost) {
        let head = ed.buffer.selections.primary().head;
        let (line, col) = ed.buffer.offset_to_line_col(head);
        let n = Self::count_n(count);
        match at {
            InsertAt::Before => {}
            InsertAt::After => {
                let ll = line_len(ed, line);
                if col < ll {
                    // After the whole character (cluster) under the cursor.
                    ed.move_cursor_to(clusters_right(ed, head, offset_at(ed, line, ll), 1).0);
                }
            }
            InsertAt::LineStart => ed.move_cursor_to(first_non_blank(ed, line)),
            InsertAt::LineEnd => ed.move_cursor_to(offset_at(ed, line, usize::MAX)),
            InsertAt::LineBelow => {
                ed.buffer.begin_transaction();
                let tab = host.tab_string();
                ed.newline_below(&tab);
                self.enter_insert(ed, n);
                ed.buffer.end_transaction();
                return;
            }
            InsertAt::LineAbove => {
                ed.buffer.begin_transaction();
                let tab = host.tab_string();
                ed.newline_above(&tab);
                self.enter_insert(ed, n);
                ed.buffer.end_transaction();
                return;
            }
            InsertAt::ReplaceMode => {
                self.enter_insert(ed, n);
                self.mode = Mode::Replace;
                return;
            }
            InsertAt::LastInsert => {
                if let Some((l, c)) = self.last_insert {
                    ed.move_cursor_to(offset_at(ed, l, c));
                }
            }
        }
        self.enter_insert(ed, n);
    }

    /// Returns false when the operator couldn't apply (motion failed).
    fn run_operator(&mut self, ed: &mut Editor, op: Operator, target: Target, count: Option<usize>, register: Option<char>, host: &mut dyn VimHost) -> bool {
        let head = ed.buffer.selections.primary().head;
        let n = Self::count_n(count);
        let range = match target {
            Target::Line => {
                let (line, _) = ed.buffer.offset_to_line_col(head);
                let last = ed.buffer.line_count().saturating_sub(1);
                if line + n - 1 > last && n > 1 && line > last {
                    return false;
                }
                let el = (line + n - 1).min(last);
                Some((line_range(ed, line).0, line_range(ed, el).1, MotionKind::Linewise))
            }
            Target::Motion(m) => self.motion_range(ed, head, m, count, op),
            Target::Object { obj, around } => self.object_range_more(ed, head, obj, around, n, host),
        };
        let Some((start, end, kind)) = range else { return false };
        self.apply_operator(ed, op, start, end, kind, register, host, n);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_operator(&mut self, ed: &mut Editor, op: Operator, start: usize, end: usize, kind: MotionKind, register: Option<char>, host: &mut dyn VimHost, count: usize) {
        let linewise = kind == MotionKind::Linewise;
        let text = ed.buffer.rope().slice(start..end).to_string();
        let (sl, sc) = ed.buffer.offset_to_line_col(start);
        match op {
            Operator::Yank => {
                self.write_register(register, text, linewise, true, host);
                // Cursor to start of range (for linewise, keep column).
                if linewise {
                    let (cl, cc) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
                    ed.move_cursor_to(offset_at(ed, cl.min(sl), cc));
                } else {
                    ed.move_cursor_to(start);
                }
            }
            Operator::Delete => {
                self.write_register(register, text.clone(), linewise, false, host);
                ed.buffer.begin_transaction();
                if linewise {
                    let (mut s, e) = (start, end);
                    // Deleting the last line (no terminator): also eat the
                    // preceding newline so no blank line is left behind.
                    if e == ed.buffer.len_chars() && s > 0 && !text.ends_with('\n') {
                        s -= 1;
                    }
                    ed.buffer.delete(s, e);
                    let last = ed.buffer.line_count().saturating_sub(1);
                    ed.move_cursor_to(first_non_blank(ed, sl.min(last)));
                } else {
                    ed.buffer.delete(start, end);
                    ed.move_cursor_to(start);
                }
                ed.buffer.end_transaction();
                ed.undo_boundary();
            }
            Operator::Change => {
                self.write_register(register, text.clone(), linewise, false, host);
                ed.buffer.begin_transaction();
                if linewise {
                    // Keep the first line's indentation, remove the rest.
                    let indent: String = line_text(ed, sl).chars().take_while(|c| c.is_whitespace()).collect();
                    let (ls, _) = line_range(ed, sl);
                    let (el, _) = ed.buffer.offset_to_line_col(end.saturating_sub(1).max(start));
                    let le = offset_at(ed, el, usize::MAX);
                    let del_end = if end > le { le } else { end.saturating_sub(1).max(ls) };
                    ed.buffer.replace(ls, del_end.max(ls), &indent);
                    ed.move_cursor_to(ls + indent.chars().count());
                } else {
                    ed.buffer.delete(start, end);
                    ed.move_cursor_to(start);
                }
                self.enter_insert(ed, 1);
                ed.buffer.end_transaction();
                let _ = sc;
            }
            Operator::Indent | Operator::Outdent => {
                let (el, ec) = ed.buffer.offset_to_line_col(end);
                let el = if ec == 0 && el > sl { el - 1 } else { el };
                ed.set_selection(Selection::new(line_range(ed, sl).0, line_range(ed, el).1.saturating_sub(1).max(line_range(ed, sl).0)));
                let tab = host.tab_string();
                ed.buffer.begin_transaction();
                let reps = if self.mode.is_visual() { count } else { 1 };
                for _ in 0..reps {
                    if op == Operator::Indent {
                        ed.indent_lines(&tab);
                    } else {
                        ed.dedent(tab.chars().count().max(1));
                    }
                }
                ed.buffer.end_transaction();
                ed.move_cursor_to(first_non_blank(ed, sl));
            }
            Operator::AutoIndent => {
                // Approximation: re-indent each line by the bracket depth of
                // the nearest non-blank line above, measured in screen cells
                // and written with the file's indent (tabs in a tab file).
                let (el, ec) = ed.buffer.offset_to_line_col(end);
                let el = if ec == 0 && el > sl { el - 1 } else { el };
                let tab = host.tab_string();
                let tsz = (ed.tab_size() as usize).max(1);
                let hard = tab == "\t";
                let tw = if hard { tsz } else { tab.chars().count().max(1) };
                let width = |s: &str| -> usize {
                    let mut w = 0;
                    for c in s.chars() {
                        match c {
                            '\t' => w = (w / tsz + 1) * tsz,
                            ' ' => w += 1,
                            _ => break,
                        }
                    }
                    w
                };
                let render = |w: usize| -> String { if hard { "\t".repeat(w / tsz) + &" ".repeat(w % tsz) } else { " ".repeat(w) } };
                ed.buffer.begin_transaction();
                for l in sl..=el {
                    let text = line_text(ed, l);
                    let trimmed = text.trim_start();
                    let above = (0..l).rev().map(|p| line_text(ed, p)).find(|t| !t.trim().is_empty());
                    let want = match above {
                        None => 0,
                        Some(prev) => {
                            let opens = prev.trim_end().ends_with(['{', '(', '[']);
                            let closes = trimmed.starts_with(['}', ')', ']']);
                            let mut w = width(&prev);
                            if opens {
                                w += tw;
                            }
                            if closes {
                                w = w.saturating_sub(tw);
                            }
                            w
                        }
                    };
                    let cur = text.chars().count() - trimmed.chars().count();
                    let ws = render(want);
                    if text.chars().take(cur).collect::<String>() != ws && !trimmed.is_empty() {
                        let (ls, _) = line_range(ed, l);
                        ed.buffer.replace(ls, ls + cur, &ws);
                    }
                }
                ed.buffer.end_transaction();
                ed.move_cursor_to(first_non_blank(ed, sl));
            }
            Operator::Lower | Operator::Upper | Operator::ToggleCase => {
                let out: String = match op {
                    Operator::Lower => text.to_lowercase(),
                    Operator::Upper => text.to_uppercase(),
                    _ => toggle_case(&text),
                };
                if out != text {
                    ed.buffer.replace(start, end, &out);
                }
                ed.move_cursor_to(if linewise { first_non_blank(ed, sl) } else { start });
            }
            Operator::Comment => {
                let (el, ec) = ed.buffer.offset_to_line_col(end);
                let el = if ec == 0 && el > sl { el - 1 } else { el };
                ed.set_selection(Selection::new(line_range(ed, sl).0, line_range(ed, el).1.saturating_sub(1).max(line_range(ed, sl).0)));
                let prefix = host.line_comment_prefix();
                ed.toggle_line_comment(&prefix);
                ed.move_cursor_to(first_non_blank(ed, sl));
            }
            Operator::Rewrap { .. } | Operator::Rot13 | Operator::Fold => self.apply_operator_more(ed, op, start, end, kind, host),
        }
    }

    fn run_simple(&mut self, ed: &mut Editor, s: Simple, count: Option<usize>, register: Option<char>, keys: Vec<VimKey>, host: &mut dyn VimHost) {
        let n = Self::count_n(count);
        let head = ed.buffer.selections.primary().head;
        let (line, col) = ed.buffer.offset_to_line_col(head);
        let visual = self.mode.is_visual();
        match s {
            Simple::DeleteRight => {
                self.start_dot(&keys);
                let ll = line_len(ed, line);
                if ll == 0 {
                    self.dot_recording = None;
                    return;
                }
                // `n` characters as seen: whole clusters.
                let end = clusters_right(ed, head, offset_at(ed, line, ll), n).0;
                self.apply_operator(ed, Operator::Delete, head, end, MotionKind::Exclusive, register, host, n);
                self.finish_dot();
            }
            Simple::DeleteLeft => {
                self.start_dot(&keys);
                if col == 0 {
                    self.dot_recording = None;
                    return;
                }
                let start = clusters_left(ed, head, offset_at(ed, line, 0), n);
                self.apply_operator(ed, Operator::Delete, start, head, MotionKind::Exclusive, register, host, n);
                self.finish_dot();
            }
            Simple::DeleteToEol | Simple::ChangeToEol => {
                self.start_dot(&keys);
                let op = if s == Simple::DeleteToEol { Operator::Delete } else { Operator::Change };
                if visual {
                    // Linewise over the selection.
                    let (a, b) = self.visual_bounds(ed);
                    let (sl, _) = ed.buffer.offset_to_line_col(a);
                    let (el, _) = ed.buffer.offset_to_line_col(b.saturating_sub(1).max(a));
                    self.exit_visual(ed);
                    self.apply_operator(ed, op, line_range(ed, sl).0, line_range(ed, el).1, MotionKind::Linewise, register, host, 1);
                } else {
                    let el = (line + n - 1).min(ed.buffer.line_count().saturating_sub(1));
                    let end = offset_at(ed, el, usize::MAX);
                    self.apply_operator(ed, op, head, end.max(head), MotionKind::Exclusive, register, host, n);
                }
                if self.mode != Mode::Insert {
                    self.finish_dot();
                }
            }
            Simple::Substitute => {
                self.start_dot(&keys);
                let ll = line_len(ed, line);
                let end = clusters_right(ed, head, offset_at(ed, line, ll), n).0;
                self.apply_operator(ed, Operator::Change, head, end, MotionKind::Exclusive, register, host, n);
            }
            Simple::SubstituteLine => {
                self.start_dot(&keys);
                let el = (line + n - 1).min(ed.buffer.line_count().saturating_sub(1));
                self.apply_operator(ed, Operator::Change, line_range(ed, line).0, line_range(ed, el).1, MotionKind::Linewise, register, host, n);
            }
            Simple::YankLine => {
                if visual {
                    let (a, b) = self.visual_bounds(ed);
                    let (sl, _) = ed.buffer.offset_to_line_col(a);
                    let (el, _) = ed.buffer.offset_to_line_col(b.saturating_sub(1).max(a));
                    self.exit_visual(ed);
                    self.apply_operator(ed, Operator::Yank, line_range(ed, sl).0, line_range(ed, el).1, MotionKind::Linewise, register, host, 1);
                } else {
                    let el = (line + n - 1).min(ed.buffer.line_count().saturating_sub(1));
                    let text = ed.buffer.rope().slice(line_range(ed, line).0..line_range(ed, el).1).to_string();
                    self.write_register(register, text, true, true, host);
                }
            }
            Simple::Join | Simple::JoinNoSpace => {
                self.start_dot(&keys);
                let (sl, el) = if visual {
                    let (a, b) = self.visual_bounds(ed);
                    let (sl, _) = ed.buffer.offset_to_line_col(a);
                    let (el, _) = ed.buffer.offset_to_line_col(b.saturating_sub(1).max(a));
                    self.exit_visual(ed);
                    (sl, el.max(sl + 1))
                } else {
                    (line, line + n.max(2) - 1)
                };
                let last = ed.buffer.line_count().saturating_sub(1);
                if sl >= last {
                    self.dot_recording = None;
                    return;
                }
                let el = el.min(last);
                ed.buffer.begin_transaction();
                if s == Simple::Join {
                    ed.set_selection(Selection::new(line_range(ed, sl).0, line_range(ed, el).0));
                    ed.join_lines();
                } else {
                    let (a, _) = line_range(ed, sl);
                    let (_, b) = line_range(ed, el);
                    let block = ed.buffer.rope().slice(a..b).to_string();
                    let had_nl = block.ends_with('\n');
                    let mut joined = block.trim_end_matches('\n').replace('\n', "");
                    if had_nl {
                        joined.push('\n');
                    }
                    ed.buffer.replace(a, b, &joined);
                    ed.move_cursor_to(a);
                }
                ed.buffer.end_transaction();
                self.finish_dot();
            }
            Simple::Paste { before } => {
                self.start_dot(&keys);
                self.paste(ed, before, n, register, host);
                self.finish_dot();
            }
            Simple::Replace(ch) => {
                self.start_dot(&keys);
                if visual {
                    let (a, b) = self.visual_bounds(ed);
                    let text = ed.buffer.rope().slice(a..b).to_string();
                    // One replacement per character as seen (cluster).
                    use unicode_segmentation::UnicodeSegmentation;
                    let out: String = text.graphemes(true).map(|g| if g == "\n" { '\n' } else { ch }).collect();
                    ed.buffer.replace(a, b, &out);
                    self.exit_visual(ed);
                    ed.move_cursor_to(a);
                } else {
                    let ll = line_len(ed, line);
                    let (end, k) = clusters_right(ed, head, offset_at(ed, line, ll), n);
                    if col >= ll || k < n {
                        self.dot_recording = None;
                        return;
                    }
                    if ch == '\n' {
                        ed.buffer.replace(head, end, "\n");
                        ed.move_cursor_to(head + 1);
                    } else {
                        ed.buffer.replace(head, end, &ch.to_string().repeat(n));
                        ed.move_cursor_to(head + n - 1);
                    }
                }
                self.finish_dot();
            }
            Simple::ToggleCaseChar => {
                self.start_dot(&keys);
                let ll = line_len(ed, line);
                if ll == 0 {
                    return;
                }
                let end = clusters_right(ed, head, offset_at(ed, line, ll), n).0;
                let text = ed.buffer.rope().slice(head..end).to_string();
                ed.buffer.replace(head, end, &toggle_case(&text));
                ed.move_cursor_to(end);
                clamp_normal(ed);
                self.finish_dot();
            }
            Simple::Undo => {
                for _ in 0..n {
                    if !ed.undo() {
                        break;
                    }
                }
                ed.collapse_to_primary();
            }
            Simple::Redo => {
                for _ in 0..n {
                    if !ed.redo() {
                        break;
                    }
                }
                ed.collapse_to_primary();
            }
            Simple::Repeat => {
                if self.dot.is_empty() || self.replaying {
                    return;
                }
                let mut seq = self.dot.clone();
                if let Some(c) = count {
                    // Replace the recorded count with the new one.
                    let mut i = 0;
                    while i < seq.len() && seq[i].digit().is_some() && !(i == 0 && seq[i] == VimKey::Char('0')) {
                        i += 1;
                    }
                    let mut new: Vec<VimKey> = c.to_string().chars().map(VimKey::Char).collect();
                    new.extend_from_slice(&seq[i..]);
                    seq = new;
                }
                self.replay(ed, &seq, host);
            }
            Simple::VisualChar => self.toggle_visual(ed, Mode::Visual),
            Simple::VisualLine => self.toggle_visual(ed, Mode::VisualLine),
            Simple::VisualBlock => self.toggle_visual(ed, Mode::VisualBlock),
            Simple::RestoreVisual => {
                if let Some((mode, a, h)) = self.stored_visual {
                    let len = ed.buffer.len_chars();
                    self.mode = mode;
                    self.vis_anchor = a.min(len);
                    self.vis_head = h.min(len);
                    self.sync_visual(ed);
                }
            }
            Simple::OtherEnd => {
                if visual {
                    std::mem::swap(&mut self.vis_anchor, &mut self.vis_head);
                    self.sync_visual(ed);
                }
            }
            Simple::Increment(delta) => {
                self.start_dot(&keys);
                let d = delta * n as i64;
                if visual {
                    let (a, b) = self.visual_bounds(ed);
                    let (sl, _) = ed.buffer.offset_to_line_col(a);
                    let (el, _) = ed.buffer.offset_to_line_col(b.saturating_sub(1).max(a));
                    self.exit_visual(ed);
                    ed.buffer.begin_transaction();
                    for l in sl..=el {
                        increment_on_line(ed, l, 0, d);
                    }
                    ed.buffer.end_transaction();
                    ed.move_cursor_to(a);
                } else {
                    increment_on_line(ed, line, col, d);
                }
                self.finish_dot();
            }
            Simple::SetMark(c) => {
                self.marks.insert(c, (line, col));
                if c.is_ascii_uppercase() {
                    if let Some(path) = host.file_path() {
                        self.more.global_marks.insert(c, (path, line, col));
                    }
                }
            }
            Simple::ScrollCursor(w) => ed.scroll_cursor(w),
            Simple::ScrollLines(dir) => {
                let total = ed.buffer.line_count() as i64;
                let top = (ed.viewport.top_line as i64 + dir as i64 * n as i64).clamp(0, (total - 1).max(0));
                ed.viewport.top_line = top as u32;
                // Keep the cursor inside the viewport.
                let rows = ed.viewport.height_rows.max(1) as usize;
                let (l, c) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
                let t = top as usize;
                if l < t {
                    ed.move_cursor_to(offset_at(ed, t, c));
                } else if l >= t + rows {
                    ed.move_cursor_to(offset_at(ed, t + rows - 1, c));
                }
            }
            Simple::ScrollHalf(dir) => {
                let rows = (ed.viewport.height_rows.max(2) / 2) as isize * dir as isize;
                self.scroll_and_move(ed, rows);
            }
            Simple::ScrollPage(dir) => {
                let rows = ed.viewport.height_rows.max(2).saturating_sub(2) as isize * dir as isize;
                self.scroll_and_move(ed, rows);
            }
            Simple::SearchWord { forward, whole } => {
                let (a, b) = ed.word_bounds(if visual { self.vis_head } else { head });
                if a >= b {
                    return;
                }
                let word = ed.buffer.rope().slice(a..b).to_string();
                let pat = if whole && word.chars().all(is_word_char) {
                    format!(r"\b{}\b", regex::escape(&word))
                } else {
                    regex::escape(&word)
                };
                if visual {
                    self.exit_visual(ed);
                }
                self.set_search(ed, pat, !forward);
                if let Some(to) = self.apply_motion(ed, head, Motion::SearchNext { reverse: false }, count) {
                    self.push_jump(ed);
                    ed.move_cursor_to(to);
                }
            }
            Simple::StartCmdline(kind) => {
                let text = if kind == ':' && visual {
                    "'<,'>".to_string()
                } else if kind == ':' && count.is_some() {
                    format!(".,.+{}", n - 1)
                } else {
                    String::new()
                };
                self.cmdline = Some(CmdLine { kind, text });
            }
            Simple::NavBack => host.command(HostCommand::NavBack),
            Simple::NavForward => host.command(HostCommand::NavForward),
            Simple::GoToDefinition => host.command(HostCommand::GoToDefinition),
            Simple::Hover => host.command(HostCommand::Hover),
            Simple::RecordMacro => {
                if let Some(VimKey::Char(name)) = keys.last() {
                    self.macro_recording = Some((*name, Vec::new()));
                }
            }
            Simple::PlayMacro(name) => {
                let name = if name == '@' { self.last_macro.unwrap_or('@') } else { name };
                if let Some(seq) = self.macros.get(&name).cloned() {
                    self.last_macro = Some(name);
                    for _ in 0..n {
                        self.replay(ed, &seq, host);
                    }
                }
            }
            Simple::SaveQuit => host.command(HostCommand::SaveAndQuit),
            Simple::ForceQuit => host.command(HostCommand::Quit { force: true }),
            Simple::ShowLocation => {
                let total = ed.buffer.line_count();
                let pct = if total > 0 { (line + 1) * 100 / total } else { 0 };
                let m = format!("{} lines --{}%-- line {}", total, pct, line + 1);
                self.message = Some(m.clone());
                host.command(HostCommand::Message(m));
            }
            Simple::NextTab => host.command(HostCommand::NextTab),
            Simple::PrevTab => host.command(HostCommand::PrevTab),
            Simple::Lower | Simple::Upper => {
                if visual {
                    self.start_dot(&keys);
                    let (a, b) = self.visual_bounds(ed);
                    let op = if s == Simple::Lower { Operator::Lower } else { Operator::Upper };
                    self.exit_visual(ed);
                    self.apply_operator(ed, op, a, b, MotionKind::Exclusive, register, host, 1);
                    self.finish_dot();
                }
            }
            Simple::InsertColumn { after } => {
                if self.mode == Mode::VisualBlock {
                    self.start_dot(&keys);
                    let (al, ac) = ed.buffer.offset_to_line_col(self.vis_anchor);
                    let (hl, hc) = ed.buffer.offset_to_line_col(self.vis_head);
                    let (sl, el) = (al.min(hl), al.max(hl));
                    let (c0, c1) = (ac.min(hc), ac.max(hc));
                    let col = if after { c1 + 1 } else { c0 };
                    let sels: Vec<Selection> = (sl..=el)
                        .filter(|l| after || line_len(ed, *l) >= col || col == 0)
                        .map(|l| {
                            let ll = line_len(ed, l);
                            if after && ll < col {
                                // Pad short lines so the column exists.
                                Selection::cursor(offset_at(ed, l, ll))
                            } else {
                                Selection::cursor(offset_at(ed, l, col))
                            }
                        })
                        .collect();
                    self.mode = Mode::Normal;
                    if after {
                        // Pad lines shorter than the column with spaces.
                        ed.buffer.begin_transaction();
                        for l in sl..=el {
                            let ll = line_len(ed, l);
                            if ll < col {
                                let e = offset_at(ed, l, ll);
                                ed.buffer.insert(e, &" ".repeat(col - ll));
                            }
                        }
                        ed.buffer.end_transaction();
                        let sels: Vec<Selection> = (sl..=el).map(|l| Selection::cursor(offset_at(ed, l, col))).collect();
                        ed.set_selections(sels);
                    } else {
                        ed.set_selections(sels);
                    }
                    self.enter_insert(ed, 1);
                } else if visual {
                    // In char/line visual, I/A behave like normal I/A.
                    self.exit_visual(ed);
                    self.start_dot(&keys);
                    self.begin_insert_at(ed, if after { InsertAt::LineEnd } else { InsertAt::LineStart }, None, host);
                }
            }
        }
    }

    fn scroll_and_move(&mut self, ed: &mut Editor, rows: isize) {
        let total = ed.buffer.line_count() as isize;
        let (l, c) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
        let nl = (l as isize + rows).clamp(0, (total - 1).max(0)) as usize;
        let top = (ed.viewport.top_line as isize + rows).clamp(0, (total - 1).max(0));
        ed.viewport.top_line = top as u32;
        ed.move_cursor_to(offset_at(ed, nl, c));
        clamp_normal(ed);
    }

    fn replay(&mut self, ed: &mut Editor, seq: &[VimKey], host: &mut dyn VimHost) {
        let was = self.replaying;
        self.replaying = true;
        let saved_dot = self.dot.clone();
        for &k in seq {
            self.handle_key(ed, k, host);
        }
        // A replayed sequence that ended in insert mode must be closed.
        if matches!(self.mode, Mode::Insert | Mode::Replace) && !seq.iter().any(|k| *k == VimKey::Esc) {
            self.leave_insert(ed, host);
        }
        self.dot = saved_dot;
        self.replaying = was;
    }

    fn paste(&mut self, ed: &mut Editor, before: bool, n: usize, register: Option<char>, host: &mut dyn VimHost) {
        let Some(reg) = self.read_register(register, host) else { return };
        if reg.text.is_empty() {
            return;
        }
        let visual = self.mode.is_visual();
        ed.buffer.begin_transaction();
        let (mut at, mut linewise_target) = (ed.buffer.selections.primary().head, false);
        if visual {
            let (a, b) = self.visual_bounds(ed);
            let was_line = self.mode == Mode::VisualLine;
            let replaced = ed.buffer.rope().slice(a..b).to_string();
            self.exit_visual(ed);
            ed.buffer.delete(a, b);
            at = a;
            linewise_target = was_line;
            // The replaced text goes to the unnamed register (unless it came
            // from there).
            if register.is_none() {
                self.registers.insert('-', Register { text: replaced.clone(), linewise: was_line });
            }
        }
        let text = reg.text.repeat(n);
        let (line, col) = ed.buffer.offset_to_line_col(at);
        if reg.linewise || linewise_target {
            let mut t = text.clone();
            if !t.ends_with('\n') {
                t.push('\n');
            }
            let insert_at = if before || linewise_target || visual {
                line_range(ed, line).0
            } else {
                line_range(ed, line).1
            };
            let insert_at = if insert_at == ed.buffer.len_chars() && !before && !visual && char_at(ed, insert_at.saturating_sub(1)) != Some('\n') && ed.buffer.len_chars() > 0 {
                // No trailing newline on the last line: add one first.
                ed.buffer.insert(insert_at, "\n");
                insert_at + 1
            } else {
                insert_at
            };
            let t = if insert_at == ed.buffer.len_chars() && t.ends_with('\n') && !visual && !before && char_at(ed, insert_at.saturating_sub(1)) == Some('\n') && line_range(ed, line).1 == insert_at {
                t
            } else {
                t
            };
            ed.buffer.insert(insert_at, &t);
            let (nl, _) = ed.buffer.offset_to_line_col(insert_at);
            ed.move_cursor_to(first_non_blank(ed, nl));
        } else {
            let ll = line_len(ed, line);
            // After the whole character (cluster) under the cursor.
            let insert_at = if before || visual || ll == 0 || col >= ll { at } else { clusters_right(ed, at, offset_at(ed, line, ll), 1).0 };
            let insert_at = insert_at.min(ed.buffer.len_chars());
            ed.buffer.insert(insert_at, &text);
            let n_chars = text.chars().count();
            if text.contains('\n') {
                ed.move_cursor_to(insert_at);
            } else {
                // On the last character pasted (the start of its cluster).
                let last = crate::cells::snap_to_boundary(ed.buffer.rope(), insert_at + n_chars - 1);
                ed.move_cursor_to(last.max(insert_at));
            }
        }
        ed.buffer.end_transaction();
        ed.undo_boundary();
    }
}

fn toggle_case(t: &str) -> String {
    t.chars()
        .map(|c| {
            if c.is_uppercase() {
                c.to_lowercase().next().unwrap_or(c)
            } else if c.is_lowercase() {
                c.to_uppercase().next().unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

/// `ctrl-a`/`ctrl-x`: find the number at or after `col` on `line` and add
/// `delta`. Handles decimal (with sign), hex `0x`, binary `0b`.
fn increment_on_line(ed: &mut Editor, line: usize, col: usize, delta: i64) -> bool {
    let text: Vec<char> = line_text(ed, line).chars().collect();
    let (ls, _) = line_range(ed, line);
    // Find a number covering or after col.
    let mut i = col.min(text.len());
    // Back up to the start of a number we're inside of.
    while i > 0 && (text[i.min(text.len() - 1)].is_ascii_alphanumeric()) && text[i - 1].is_ascii_alphanumeric() {
        i -= 1;
    }
    let mut start = None;
    let mut j = i;
    while j < text.len() {
        if text[j].is_ascii_digit() {
            start = Some(j);
            break;
        }
        j += 1;
    }
    let Some(s) = start else { return false };
    let mut e = s;
    let hex = s + 1 < text.len() && text[s] == '0' && (text[s + 1] == 'x' || text[s + 1] == 'X');
    let bin = s + 1 < text.len() && text[s] == '0' && (text[s + 1] == 'b' || text[s + 1] == 'B');
    let (radix, digits_start) = if hex { (16, s + 2) } else if bin { (2, s + 2) } else { (10, s) };
    e = e.max(digits_start);
    while e < text.len() && text[e].is_digit(radix) {
        e += 1;
    }
    if e == digits_start {
        return false;
    }
    let digits: String = text[digits_start..e].iter().collect();
    let width = digits.len();
    let negative = radix == 10 && s > 0 && text[s - 1] == '-';
    let s_full = if negative { s - 1 } else { s };
    let value = i128::from_str_radix(&digits, radix).unwrap_or(0);
    let value = if negative { -value } else { value };
    let new = value + delta as i128;
    let out = if radix == 10 {
        let sign = if new < 0 { "-" } else { "" };
        let abs = new.abs().to_string();
        let leading_zero = digits.starts_with('0') && digits.len() > 1;
        if leading_zero {
            format!("{sign}{:0>width$}", abs, width = width)
        } else {
            format!("{sign}{abs}")
        }
    } else if radix == 16 {
        let upper = digits.chars().any(|c| c.is_ascii_uppercase());
        let v = if new < 0 { (new as u64) as u128 } else { new as u128 };
        let body = if upper { format!("{:0>width$X}", v, width = width) } else { format!("{:0>width$x}", v, width = width) };
        format!("0{}{}", text[s + 1], body)
    } else {
        let v = if new < 0 { (new as u64) as u128 } else { new as u128 };
        format!("0{}{:0>width$b}", text[s + 1], v, width = width)
    };
    let a = ls + s_full;
    let b = ls + e;
    ed.buffer.replace(a, b, &out);
    ed.move_cursor_to(a + out.chars().count() - 1);
    true
}

// ---------------------------------------------------------------- visual mode

impl Vim {
    fn toggle_visual(&mut self, ed: &mut Editor, mode: Mode) {
        if self.mode == mode {
            self.exit_visual(ed);
            return;
        }
        if !self.mode.is_visual() {
            let head = ed.buffer.selections.primary().head;
            self.vis_anchor = head;
            self.vis_head = head;
        }
        self.mode = mode;
        self.sync_visual(ed);
    }

    /// `[start, end)` covered by the visual selection.
    fn visual_bounds(&self, ed: &Editor) -> (usize, usize) {
        let len = ed.buffer.len_chars();
        let (a, h) = (self.vis_anchor.min(len), self.vis_head.min(len));
        match self.mode {
            Mode::VisualLine => {
                let (al, _) = ed.buffer.offset_to_line_col(a);
                let (hl, _) = ed.buffer.offset_to_line_col(h);
                (line_range(ed, al.min(hl)).0, line_range(ed, al.max(hl)).1)
            }
            _ => {
                // The character under the far end is in, all of its cluster.
                let (s, e) = (a.min(h), a.max(h));
                (s, crate::cells::next_boundary(ed.buffer.rope(), e).min(len))
            }
        }
    }

    /// Push the visual selection into the editor's selection set so it
    /// renders and so editor ops see it.
    fn sync_visual(&mut self, ed: &mut Editor) {
        let len = ed.buffer.len_chars();
        self.vis_anchor = self.vis_anchor.min(len);
        self.vis_head = self.vis_head.min(len);
        match self.mode {
            Mode::VisualBlock => {
                // The block is a range of screen cells (tabs, CJK and
                // emoji are wider than one), from the left edge of the
                // leftmost corner character to the right edge of the
                // rightmost; each line takes the characters that overlap
                // it, whole clusters.
                let (al, ac) = ed.buffer.offset_to_line_col(self.vis_anchor);
                let (hl, hc) = ed.buffer.offset_to_line_col(self.vis_head);
                let tab = ed.tab_size();
                let mut lay = Vec::new();
                // `lay[i]` is where char `i` starts; a cluster's first char
                // is the one whose next entry differs (`cells::layout`).
                let mut edges = |l: usize, c: usize| -> (u32, u32) {
                    crate::cells::layout(&line_text(ed, l), tab, &mut lay);
                    let n = lay.len() - 1;
                    if c >= n {
                        (lay[n], lay[n] + 1)
                    } else {
                        (lay[c], lay[c + 1])
                    }
                };
                let (a0, a1) = edges(al, ac);
                let (h0, h1) = edges(hl, hc);
                let (x0, x1) = (a0.min(h0), a1.max(h1));
                let mut sels = Vec::new();
                for l in al.min(hl)..=al.max(hl) {
                    crate::cells::layout(&line_text(ed, l), tab, &mut lay);
                    let ll = lay.len() - 1;
                    if (lay[ll] < x0 && ll > 0) || (ll == 0 && x0 > 0) {
                        continue;
                    }
                    let starts = (0..ll).filter(|&i| lay[i + 1] != lay[i]);
                    // The first cluster that ends past x0, up to the first
                    // that starts at or past x1.
                    let c0 = starts.clone().find(|&i| lay[i + 1] > x0).unwrap_or(ll);
                    let c1 = starts.filter(|&i| i >= c0).find(|&i| lay[i] >= x1).unwrap_or(ll);
                    let a = offset_at(ed, l, c0);
                    let b = offset_at(ed, l, c1.max(c0));
                    sels.push(Selection::new(a, b.max(a)));
                }
                // Primary = the head's line.
                if let Some(i) = sels.iter().position(|s| ed.buffer.offset_to_line_col(s.start()).0 == hl) {
                    let p = sels.remove(i);
                    sels.push(p);
                }
                if sels.is_empty() {
                    sels.push(Selection::cursor(self.vis_head));
                }
                ed.set_selections(sels);
            }
            Mode::VisualLine => {
                let (a, b) = self.visual_bounds(ed);
                let sel = if self.vis_head >= self.vis_anchor { Selection::new(a, b) } else { Selection::new(b, a) };
                ed.set_selection(sel);
            }
            _ => {
                let (a, h) = (self.vis_anchor, self.vis_head);
                let past = |o: usize| crate::cells::next_boundary(ed.buffer.rope(), o).min(len);
                let sel = if h >= a { Selection::new(a, past(h)) } else { Selection::new(past(a), h) };
                ed.set_selection(sel);
            }
        }
    }

    fn exit_visual(&mut self, ed: &mut Editor) {
        if self.mode.is_visual() {
            self.stored_visual = Some((self.mode, self.vis_anchor, self.vis_head));
        }
        self.mode = Mode::Normal;
        let len = ed.buffer.len_chars();
        ed.set_selection(Selection::cursor(self.vis_head.min(len)));
        clamp_normal(ed);
    }

    /// Enter visual mode around an existing (mouse-made) editor selection.
    pub fn adopt_selection(&mut self, ed: &Editor) {
        let sel = *ed.buffer.selections.primary();
        if sel.is_empty() {
            if self.mode.is_visual() {
                self.mode = Mode::Normal;
            }
            return;
        }
        if !self.mode.is_visual() {
            self.mode = Mode::Visual;
        }
        if sel.head >= sel.anchor {
            self.vis_anchor = sel.anchor;
            self.vis_head = sel.head.saturating_sub(1);
        } else {
            self.vis_anchor = sel.anchor.saturating_sub(1);
            self.vis_head = sel.head;
        }
    }

    fn run_visual(&mut self, ed: &mut Editor, cmd: Cmd, count: Option<usize>, register: Option<char>, keys: Vec<VimKey>, host: &mut dyn VimHost) {
        let n = Self::count_n(count);
        match cmd {
            Cmd::Motion(Motion::JumpLabel) => {
                self.more.label_jump = Some(LabelJump::Visual);
                host.command(HostCommand::JumpLabels);
            }
            Cmd::Motion(m) => {
                if let Some(to) = self.apply_motion(ed, self.vis_head, m, count) {
                    self.vis_head = to;
                    // `$` in visual selects through end of line.
                    self.sync_visual(ed);
                }
            }
            Cmd::VisualObject { obj, around } => {
                if let Some((s, e, kind)) = self.object_range_more(ed, self.vis_head, obj, around, n, host) {
                    if e > s {
                        if self.vis_anchor <= self.vis_head {
                            self.vis_anchor = self.vis_anchor.min(s);
                            self.vis_head = e - 1;
                        } else {
                            self.vis_anchor = self.vis_anchor.max(e - 1);
                            self.vis_head = s;
                        }
                        // Whole-line objects (`ip`, `af` on a whole method…)
                        // select lines.
                        if matches!(obj, TextObject::Paragraph | TextObject::Entire) || kind == MotionKind::Linewise {
                            self.mode = Mode::VisualLine;
                        }
                        self.sync_visual(ed);
                    }
                }
            }
            Cmd::VisualOp(op) => {
                self.start_dot(&keys);
                if self.mode == Mode::VisualBlock && matches!(op, Operator::Delete | Operator::Change | Operator::Yank) {
                    self.visual_block_op(ed, op, register, host);
                } else {
                    let (a, b) = self.visual_bounds(ed);
                    let kind = if self.mode == Mode::VisualLine { MotionKind::Linewise } else { MotionKind::Exclusive };
                    let was_line = self.mode == Mode::VisualLine;
                    self.exit_visual(ed);
                    // Char-visual change/delete spanning whole lines stays
                    // charwise, like Vim.
                    let (a, b) = if was_line { (a, b) } else { (a, b) };
                    self.apply_operator(ed, op, a, b, kind, register, host, n);
                }
                if op.is_change() {
                    if self.mode != Mode::Insert {
                        self.finish_dot();
                    }
                } else {
                    self.dot_recording = None;
                }
            }
            Cmd::Simple(s) => self.run_simple(ed, s, count, register, keys, host),
            Cmd::Op { .. } | Cmd::Insert(_) => {}
            Cmd::Host(c) => self.run_host_cmd(ed, c, count, host),
            Cmd::Surround(s) => self.run_surround(ed, s, count, register, keys, host),
            Cmd::More(m) => self.run_more(ed, m, count, keys, host),
        }
        if self.mode == Mode::Normal {
            clamp_normal(ed);
        }
        ed.reveal_cursor();
    }

    fn visual_block_op(&mut self, ed: &mut Editor, op: Operator, register: Option<char>, host: &mut dyn VimHost) {
        // The editor selection set already holds one range per line.
        let sels: Vec<Selection> = {
            let mut v = ed.buffer.selections.all().to_vec();
            v.sort_by_key(|s| s.start());
            v
        };
        let text: Vec<String> = sels.iter().map(|s| ed.buffer.rope().slice(s.start()..s.end()).to_string()).collect();
        let joined = text.join("\n");
        let top = sels.first().map(|s| s.start()).unwrap_or(0);
        match op {
            Operator::Yank => {
                self.write_register(register, joined, false, true, host);
                self.exit_visual(ed);
                ed.move_cursor_to(top);
            }
            Operator::Delete => {
                self.write_register(register, joined, false, false, host);
                self.mode = Mode::Normal;
                ed.buffer.begin_transaction();
                for s in sels.iter().rev() {
                    ed.buffer.delete(s.start(), s.end());
                }
                ed.buffer.end_transaction();
                ed.move_cursor_to(top);
                clamp_normal(ed);
            }
            Operator::Change => {
                self.write_register(register, joined, false, false, host);
                self.mode = Mode::Normal;
                ed.buffer.begin_transaction();
                let mut cursors = Vec::new();
                let mut delta = 0usize;
                for s in sels.iter() {
                    let a = s.start() - delta;
                    let b = s.end() - delta;
                    ed.buffer.delete(a, b);
                    delta += b - a;
                    cursors.push(Selection::cursor(a));
                }
                ed.buffer.end_transaction();
                ed.set_selections(cursors);
                self.enter_insert(ed, 1);
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- command line & search

impl Vim {
    fn cmdline_key(&mut self, ed: &mut Editor, key: VimKey, host: &mut dyn VimHost) {
        let Some(cl) = self.cmdline.as_mut() else { return };
        match key {
            VimKey::Esc | VimKey::Ctrl('c') | VimKey::Ctrl('[') => {
                self.cmdline = None;
                if self.mode.is_visual() {
                    // Stay in visual after cancelling `:'<,'>`.
                }
            }
            VimKey::Backspace | VimKey::Ctrl('h') => {
                if cl.text.pop().is_none() {
                    self.cmdline = None;
                }
            }
            VimKey::Ctrl('u') => cl.text.clear(),
            VimKey::Ctrl('w') => {
                let t = cl.text.trim_end().to_string();
                let cut = t.rfind(|c: char| !c.is_alphanumeric() && c != '_').map(|i| i + 1).unwrap_or(0);
                cl.text.truncate(cut);
            }
            VimKey::Up => {
                if let Some(prev) = self.cmd_history.last() {
                    cl.text = prev.clone();
                }
            }
            VimKey::Enter => {
                let cl = self.cmdline.take().unwrap();
                match cl.kind {
                    ':' => {
                        if !cl.text.trim().is_empty() {
                            self.cmd_history.push(cl.text.clone());
                        }
                        self.execute_command(ed, &cl.text, host);
                    }
                    kind => {
                        let backward = kind == '?';
                        if cl.text.is_empty() {
                            // Empty pattern repeats the last search.
                            if let Some(s) = self.search.as_mut() {
                                s.backward = backward;
                            }
                        } else {
                            self.set_search(ed, cl.text.clone(), backward);
                        }
                        let from = if self.mode.is_visual() { self.vis_head } else { ed.buffer.selections.primary().head };
                        if let Some(to) = self.apply_motion(ed, from, Motion::SearchNext { reverse: false }, None) {
                            self.push_jump(ed);
                            if self.mode.is_visual() {
                                self.vis_head = to;
                                self.sync_visual(ed);
                            } else {
                                ed.move_cursor_to(to);
                            }
                            ed.reveal_cursor();
                        } else {
                            let m = format!("Pattern not found: {}", cl.text);
                            self.message = Some(m.clone());
                            host.command(HostCommand::Error(m));
                        }
                    }
                }
            }
            VimKey::Char(c) => cl.text.push(c),
            VimKey::Tab => cl.text.push(' '),
            _ => {}
        }
    }

    /// Set the active search pattern and recompute matches. Invalid regexes
    /// fall back to a literal search.
    pub fn set_search(&mut self, ed: &Editor, pattern: String, backward: bool) {
        self.more.search_hidden = false;
        // `:set ic` (with `:set scs`, only for an all-lowercase pattern).
        let smart_skip = self.more.smart_case && pattern.chars().any(|c| c.is_uppercase());
        let pattern = if self.more.ignore_case && !smart_skip && !pattern.starts_with("(?i)") { format!("(?i){pattern}") } else { pattern };
        let matches = search_matches(ed, &pattern);
        self.search = Some(SearchState { pattern, backward, matches });
    }

    /// Recompute search matches after the buffer changed.
    pub fn refresh_search(&mut self, ed: &Editor) {
        if let Some(s) = self.search.as_mut() {
            s.matches = search_matches(ed, &s.pattern);
        }
    }

    pub fn clear_search(&mut self) {
        self.search = None;
    }

    fn execute_command(&mut self, ed: &mut Editor, raw: &str, host: &mut dyn VimHost) {
        let cmd = raw.trim_start_matches(':').trim();
        if cmd.is_empty() {
            return;
        }
        // Range prefix.
        let (range, rest) = parse_range(self, ed, cmd);
        let rest = rest.trim();
        let (name, arg) = split_cmd(rest);
        let bang = name.ends_with('!');
        let name = name.trim_end_matches('!');
        // Bare range → go to line.
        if name.is_empty() {
            if let Some((_, end)) = range {
                self.push_jump(ed);
                ed.move_cursor_to(first_non_blank(ed, end));
                if self.mode.is_visual() {
                    self.exit_visual(ed);
                }
            }
            return;
        }
        // Substitute.
        if name.starts_with('s') && rest.len() > 1 && !rest.starts_with("se") && !rest.starts_with("sor") && !rest.starts_with("sp") && !name.chars().all(|c| c.is_alphabetic()) || name == "s" && !arg.is_empty() {
            self.substitute(ed, range, rest, host);
            return;
        }
        // `:s` alone, `:&`, `:&&`, windows, Problems, folds, `:reflow`…
        // (`vim/more.rs`).
        if self.execute_more(ed, name, arg, bang, range, host) {
            if self.mode == Mode::Normal {
                clamp_normal(ed);
            }
            ed.reveal_cursor();
            return;
        }
        let total = ed.buffer.line_count().saturating_sub(1);
        let (rs, re) = range.unwrap_or_else(|| {
            let (l, _) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
            (l, l)
        });
        match name {
            "w" | "write" | "up" | "update" => host.command(HostCommand::Save),
            "wa" | "wall" => host.command(HostCommand::SaveAll),
            "q" | "quit" => host.command(HostCommand::Quit { force: bang }),
            "qa" | "qall" | "quita" | "quitall" => host.command(HostCommand::QuitAll { force: bang }),
            "wq" | "x" | "xit" | "exi" | "exit" => host.command(HostCommand::SaveAndQuit),
            "wqa" | "wqall" | "xa" | "xall" => {
                host.command(HostCommand::SaveAll);
                host.command(HostCommand::QuitAll { force: false });
            }
            "e" | "edit" => {
                if arg.is_empty() {
                    // `:e` re-reads the file (`:e!` discarding changes).
                    host.command(HostCommand::Reload { force: bang });
                } else {
                    host.command(HostCommand::Edit(arg.to_string()));
                }
            }
            "bn" | "bnext" | "tabn" | "tabnext" => host.command(HostCommand::NextTab),
            "bp" | "bprevious" | "bN" | "tabp" | "tabprevious" | "tabN" => host.command(HostCommand::PrevTab),
            "noh" | "nohlsearch" => self.hide_search(),
            "d" | "delete" => {
                let (a, _) = line_range(ed, rs);
                let (_, b) = line_range(ed, re.min(total));
                let text = ed.buffer.rope().slice(a..b).to_string();
                self.write_register(None, text, true, false, host);
                ed.buffer.delete(a, b);
                let last = ed.buffer.line_count().saturating_sub(1);
                ed.move_cursor_to(first_non_blank(ed, rs.min(last)));
                if self.mode.is_visual() {
                    self.mode = Mode::Normal;
                }
            }
            "y" | "yank" => {
                let (a, _) = line_range(ed, rs);
                let (_, b) = line_range(ed, re.min(total));
                let text = ed.buffer.rope().slice(a..b).to_string();
                self.write_register(None, text, true, true, host);
                if self.mode.is_visual() {
                    self.exit_visual(ed);
                }
            }
            "j" | "join" => {
                let re = if range.is_none() { rs + 1 } else { re }.min(total);
                ed.set_selection(Selection::new(line_range(ed, rs).0, line_range(ed, re).0));
                ed.join_lines();
                if self.mode.is_visual() {
                    self.mode = Mode::Normal;
                }
            }
            "sor" | "sort" => {
                let (rs, re) = range.unwrap_or((0, total));
                ed.set_selection(Selection::new(line_range(ed, rs).0, line_range(ed, re).1));
                if arg.contains('i') {
                    ed.transform_selections(|t| t.to_string()); // no-op keeps API simple
                    // Case-insensitive sort:
                    let sel = *ed.buffer.selections.primary();
                    let text = ed.buffer.rope().slice(sel.start()..sel.end()).to_string();
                    let had_nl = text.ends_with('\n');
                    let mut lines: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
                    lines.sort_by_key(|l| l.to_lowercase());
                    let mut out = lines.join("\n");
                    if had_nl {
                        out.push('\n');
                    }
                    ed.buffer.replace(sel.start(), sel.end(), &out);
                } else {
                    ed.sort_lines(bang);
                }
                ed.move_cursor_to(line_range(ed, rs).0);
                if self.mode.is_visual() {
                    self.mode = Mode::Normal;
                }
            }
            "se" | "set" => {
                for opt in arg.split_whitespace() {
                    // `tw=N`, `ic`, `hls` (`vim/more.rs`).
                    if self.set_option_more(opt) {
                        continue;
                    }
                    let (on, key) = if let Some(k) = opt.strip_prefix("no") { (false, k) } else { (true, opt) };
                    let key = key.trim_end_matches('!');
                    let canonical = match key {
                        "nu" | "number" => "number",
                        "rnu" | "relativenumber" => "relativenumber",
                        "wrap" => "wrap",
                        "ic" | "ignorecase" => "ignorecase",
                        "hls" | "hlsearch" => "hlsearch",
                        "list" => "list",
                        _ => key,
                    };
                    if canonical == "relativenumber" {
                        self.relative_numbers = on;
                    }
                    host.command(HostCommand::SetOption { name: canonical.to_string(), on });
                }
            }
            "reg" | "registers" | "di" | "display" => {
                let mut names: Vec<&char> = self.registers.keys().collect();
                names.sort();
                let lines: Vec<String> = names
                    .iter()
                    .map(|k| format!("\"{}   {}", k, self.registers[k].text.replace('\n', "^J").chars().take(60).collect::<String>()))
                    .collect();
                self.message = Some(lines.join("  |  "));
            }
            "marks" => {
                let mut names: Vec<&char> = self.marks.keys().collect();
                names.sort();
                let lines: Vec<String> = names.iter().map(|k| format!("{} {}:{}", k, self.marks[k].0 + 1, self.marks[k].1 + 1)).collect();
                self.message = Some(lines.join("  "));
            }
            "delm" | "delmarks" => {
                if bang {
                    self.marks.retain(|k, _| !k.is_ascii_lowercase());
                } else {
                    for c in arg.chars() {
                        self.marks.remove(&c);
                    }
                }
            }
            "norm" | "normal" => {
                let keys: Vec<VimKey> = arg.chars().map(VimKey::Char).collect();
                let (rs, re) = range.unwrap_or((rs, rs));
                if self.mode.is_visual() {
                    self.exit_visual(ed);
                }
                for l in rs..=re.min(total) {
                    ed.move_cursor_to(offset_at(ed, l, 0));
                    self.replay(ed, &keys, host);
                    if matches!(self.mode, Mode::Insert | Mode::Replace) {
                        self.leave_insert(ed, host);
                    }
                    self.mode = Mode::Normal;
                }
            }
            "g" | "global" | "v" | "vglobal" => {
                // :g/pat/d and :g/pat/normal … (only d and normal supported)
                let invert = name.starts_with('v') || bang;
                let body = arg;
                let Some(delim) = body.chars().next() else { return };
                let mut parts = body[delim.len_utf8()..].splitn(2, delim);
                let pat = parts.next().unwrap_or("");
                let sub = parts.next().unwrap_or("d").trim();
                let Ok(re_) = regex::Regex::new(pat) else {
                    host.command(HostCommand::Error(format!("E486: bad pattern {pat}")));
                    return;
                };
                let (rs, re) = range.unwrap_or((0, total));
                let matched: Vec<usize> = (rs..=re.min(total)).filter(|l| re_.is_match(&line_text(ed, *l)) != invert).collect();
                ed.buffer.begin_transaction();
                if sub == "d" || sub == "delete" {
                    for l in matched.iter().rev() {
                        let (a, b) = line_range(ed, *l);
                        ed.buffer.delete(a, b);
                    }
                } else if let Some(keys) = sub.strip_prefix("norm").map(|r| r.trim_start_matches("al").trim()) {
                    let keys: Vec<VimKey> = keys.chars().map(VimKey::Char).collect();
                    for l in matched.iter().rev() {
                        ed.move_cursor_to(offset_at(ed, *l, 0));
                        self.replay(ed, &keys, host);
                        if matches!(self.mode, Mode::Insert | Mode::Replace) {
                            self.leave_insert(ed, host);
                        }
                    }
                } else if sub.starts_with('s') {
                    for l in matched.iter().rev() {
                        self.substitute(ed, Some((*l, *l)), sub, host);
                    }
                }
                ed.buffer.end_transaction();
                let last = ed.buffer.line_count().saturating_sub(1);
                ed.move_cursor_to(first_non_blank(ed, rs.min(last)));
            }
            "$" | "%" => ed.move_cursor_to(first_non_blank(ed, last_content_line(ed))),
            "0" => ed.move_cursor_to(0),
            "E" | "Ex" | "Explore" => host.command(HostCommand::Explore),
            "te" | "term" | "terminal" => host.command(HostCommand::ToggleTerminal),
            "h" | "help" => host.command(HostCommand::CommandPalette),
            "!" => host.command(HostCommand::Shell(arg.to_string())),
            _ => {
                if let Some(rest) = cmd.strip_prefix('!') {
                    host.command(HostCommand::Shell(rest.to_string()));
                } else if let Ok(n) = name.parse::<usize>() {
                    ed.move_cursor_to(first_non_blank(ed, n.saturating_sub(1).min(total)));
                } else {
                    let m = format!("E492: Not an editor command: {cmd}");
                    self.message = Some(m.clone());
                    host.command(HostCommand::Error(m));
                }
            }
        }
        if self.mode == Mode::Normal {
            clamp_normal(ed);
        }
        ed.reveal_cursor();
    }

    /// `:[range]s/pat/rep/[flags]`
    fn substitute(&mut self, ed: &mut Editor, range: Option<(usize, usize)>, spec: &str, host: &mut dyn VimHost) {
        // Strip the command name (s / substitute).
        let body = spec.trim_start_matches(|c: char| c.is_alphabetic());
        let Some(delim) = body.chars().next() else { return };
        if delim.is_alphanumeric() || delim == '\\' || delim == '"' || delim == '|' {
            return;
        }
        let mut parts: Vec<String> = Vec::new();
        let mut cur = String::new();
        let mut esc = false;
        for c in body[delim.len_utf8()..].chars() {
            if esc {
                if c == delim {
                    cur.push(c);
                } else {
                    cur.push('\\');
                    cur.push(c);
                }
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == delim && parts.len() < 2 {
                parts.push(std::mem::take(&mut cur));
            } else {
                cur.push(c);
            }
        }
        if esc {
            cur.push('\\');
        }
        parts.push(cur);
        let mut pat = parts.first().cloned().unwrap_or_default();
        let mut rep = parts.get(1).cloned().unwrap_or_default();
        let flags = parts.get(2).cloned().unwrap_or_default();
        if pat.is_empty() {
            // `:s//X/` uses the last search pattern.
            pat = self.search.as_ref().map(|s| s.pattern.clone()).unwrap_or_default();
        }
        if pat.is_empty() {
            return;
        }
        self.more.last_sub = Some((pat.clone(), rep.clone(), flags.clone()));
        let count_only = flags.contains('n');
        // Vim → Rust regex translations.
        let pat = pat.replace("\\(", "(").replace("\\)", ")").replace("\\<", "\\b").replace("\\>", "\\b");
        rep = rep.replace('$', "$$");
        for i in 0..10 {
            rep = rep.replace(&format!("\\{i}"), &format!("${{{i}}}"));
        }
        rep = rep.replace('&', "${0}").replace("\\&", "&");
        let global = flags.contains('g');
        let icase = flags.contains('i') || (self.more.ignore_case && !flags.contains('I'));
        let full = if icase { format!("(?i){pat}") } else { pat.clone() };
        let re = match regex::Regex::new(&full) {
            Ok(r) => r,
            Err(e) => {
                let m = format!("E486: {e}");
                self.message = Some(m.clone());
                host.command(HostCommand::Error(m));
                return;
            }
        };
        let total = ed.buffer.line_count().saturating_sub(1);
        let (rs, re_) = range.unwrap_or_else(|| {
            let (l, _) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
            (l, l)
        });
        let re_ = re_.min(total);
        let mut count = 0;
        let mut last_line = rs;
        ed.buffer.begin_transaction();
        for l in (rs..=re_).rev() {
            let text = line_text(ed, l);
            let out = if global {
                let n = re.find_iter(&text).count();
                if n == 0 {
                    continue;
                }
                count += n;
                re.replace_all(&text, rep.as_str()).to_string()
            } else {
                if !re.is_match(&text) {
                    continue;
                }
                count += 1;
                re.replace(&text, rep.as_str()).to_string()
            };
            last_line = l;
            if out != text && !count_only {
                let (a, _) = line_range(ed, l);
                ed.buffer.replace(a, a + text.chars().count(), &out);
            }
        }
        ed.buffer.end_transaction();
        if count == 0 {
            let m = format!("E486: Pattern not found: {pat}");
            self.message = Some(m.clone());
            host.command(HostCommand::Error(m));
        } else if count_only {
            self.message = Some(format!("{count} match{}", if count == 1 { "" } else { "es" }));
        } else {
            let last = ed.buffer.line_count().saturating_sub(1);
            ed.move_cursor_to(first_non_blank(ed, last_line.min(last)));
            if count > 2 {
                self.message = Some(format!("{count} substitutions"));
            }
        }
        if self.mode.is_visual() {
            self.mode = Mode::Normal;
        }
    }
}

fn search_matches(ed: &Editor, pattern: &str) -> Vec<(usize, usize)> {
    let text = ed.buffer.text();
    let re = match regex::Regex::new(pattern) {
        Ok(r) => r,
        Err(_) => match regex::Regex::new(&regex::escape(pattern)) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        },
    };
    // Byte → char offsets.
    let mut byte_to_char: Vec<usize> = Vec::with_capacity(text.len() + 1);
    let mut ci = 0;
    for (bi, c) in text.char_indices() {
        while byte_to_char.len() < bi {
            byte_to_char.push(ci);
        }
        byte_to_char.push(ci);
        let _ = c;
        ci += 1;
    }
    while byte_to_char.len() <= text.len() {
        byte_to_char.push(ci);
    }
    re.find_iter(&text)
        .filter(|m| m.end() > m.start())
        .map(|m| (byte_to_char[m.start()], byte_to_char[m.end()]))
        .collect()
}

/// Split `"w foo"` into `("w", "foo")`; command names are alphabetic runs
/// (plus a trailing `!`), or a single punctuation char.
fn split_cmd(s: &str) -> (&str, &str) {
    let mut end = 0;
    for (i, c) in s.char_indices() {
        if c.is_alphabetic() {
            end = i + c.len_utf8();
        } else if c == '!' && end > 0 {
            end = i + 1;
            break;
        } else if i == 0 {
            end = c.len_utf8();
            break;
        } else {
            break;
        }
    }
    let (name, rest) = s.split_at(end);
    (name, rest.trim())
}

/// Parse a leading `:` range: `%`, `N`, `N,M`, `.`, `$`, `'<,'>`, `'a`, `.+3`.
/// Returns 0-based inclusive (start, end) lines and the remainder.
fn parse_range<'a>(vim: &Vim, ed: &Editor, s: &'a str) -> (Option<(usize, usize)>, &'a str) {
    let total = ed.buffer.line_count().saturating_sub(1);
    let (cur, _) = ed.buffer.offset_to_line_col(ed.buffer.selections.primary().head);
    if let Some(rest) = s.strip_prefix('%') {
        return (Some((0, total)), rest);
    }
    let mut i = 0;
    let b = s.as_bytes();
    let parse_pos = |i: &mut usize| -> Option<usize> {
        let mut base: Option<usize> = None;
        if *i < b.len() {
            match b[*i] {
                b'.' => {
                    base = Some(cur);
                    *i += 1;
                }
                b'$' => {
                    base = Some(total);
                    *i += 1;
                }
                b'\'' => {
                    if *i + 1 < b.len() {
                        let m = b[*i + 1] as char;
                        *i += 2;
                        base = vim.mark_position(ed, m).map(|(l, _)| l);
                        if base.is_none() {
                            return None;
                        }
                    }
                }
                c if c.is_ascii_digit() => {
                    let st = *i;
                    while *i < b.len() && b[*i].is_ascii_digit() {
                        *i += 1;
                    }
                    base = s[st..*i].parse::<usize>().ok().map(|n| n.saturating_sub(1));
                }
                _ => {}
            }
        }
        // Offsets.
        while *i < b.len() && (b[*i] == b'+' || b[*i] == b'-') {
            let sign = b[*i];
            *i += 1;
            let st = *i;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
            let n: usize = if st == *i { 1 } else { s[st..*i].parse().unwrap_or(1) };
            let bb = base.unwrap_or(cur);
            base = Some(if sign == b'+' { bb + n } else { bb.saturating_sub(n) });
        }
        base
    };
    let start = parse_pos(&mut i);
    if start.is_none() {
        return (None, s);
    }
    let mut end = start;
    if i < b.len() && (b[i] == b',' || b[i] == b';') {
        i += 1;
        end = parse_pos(&mut i).or(start);
    }
    let (a, bnd) = (start.unwrap().min(total), end.unwrap().min(total));
    (Some((a.min(bnd), a.max(bnd))), &s[i..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ide_buffer::{Buffer, BufferId};

    struct Host {
        clip: Option<String>,
        cmds: Vec<HostCommand>,
    }
    impl VimHost for Host {
        fn clipboard_get(&mut self) -> Option<String> {
            self.clip.clone()
        }
        fn clipboard_set(&mut self, text: &str) {
            self.clip = Some(text.to_string());
        }
        fn line_comment_prefix(&self) -> String {
            "//".into()
        }
        fn tab_string(&self) -> String {
            "    ".into()
        }
        fn command(&mut self, cmd: HostCommand) {
            self.cmds.push(cmd);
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
        T { ed, vim: Vim::new(), host: Host { clip: None, cmds: Vec::new() } }
    }
    impl T {
        fn keys(&mut self, s: &str) -> &mut Self {
            let mut chars = s.chars().peekable();
            while let Some(c) = chars.next() {
                let rest: String = chars.clone().collect();
                let special = c == '<'
                    && ["Esc>", "CR>", "BS>", "Tab>"].iter().any(|n| rest.starts_with(n))
                    || (c == '<' && rest.starts_with("C-") && rest.chars().nth(3) == Some('>'));
                let key = if special {
                    let mut name = String::new();
                    for d in chars.by_ref() {
                        if d == '>' {
                            break;
                        }
                        name.push(d);
                    }
                    match name.as_str() {
                        "Esc" => VimKey::Esc,
                        "CR" => VimKey::Enter,
                        "BS" => VimKey::Backspace,
                        "Tab" => VimKey::Tab,
                        n if n.starts_with("C-") => VimKey::Ctrl(n.chars().nth(2).unwrap()),
                        _ => panic!("unknown key {name}"),
                    }
                } else {
                    VimKey::Char(c)
                };
                let out = self.vim.handle_key(&mut self.ed, key, &mut self.host);
                if out == Outcome::PassThrough {
                    // Emulate the app's insert-mode path.
                    match key {
                        VimKey::Char(ch) => {
                            self.ed.type_char_autopair(ch);
                            self.vim.observe_inserted_text(&ch.to_string());
                        }
                        VimKey::Enter => self.ed.insert_newline("    "),
                        VimKey::Backspace => self.ed.backspace_smart(),
                        VimKey::Tab => self.ed.indent("    "),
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
    }

    #[test]
    fn gz_asks_for_jump_labels_and_works_with_operators() {
        // `gz` alone: the host shows labels, the cursor moves to the one picked.
        let mut s = t("alpha beta gamma\n");
        s.keys("gz");
        assert!(s.vim.jump_pending());
        assert!(matches!(s.host.cmds.last(), Some(HostCommand::JumpLabels)));
        s.vim.finish_jump(&mut s.ed, 11, &mut s.host);
        assert_eq!(s.cursor(), 11);
        assert!(!s.vim.jump_pending());
        // `dgz` + label: deletes up to the label (exclusive).
        let mut s = t("alpha beta gamma\n");
        s.keys("dgz");
        assert!(s.vim.jump_pending());
        s.vim.finish_jump(&mut s.ed, 6, &mut s.host);
        assert_eq!(s.text(), "beta gamma\n");
        // Backwards too, and `u` undoes it.
        s.keys("$");
        s.keys("dgz");
        s.vim.finish_jump(&mut s.ed, 5, &mut s.host);
        assert_eq!(s.text(), "beta a\n");
        // `cgz`: change, then insert mode.
        let mut s = t("one two three\n");
        s.keys("cgz");
        s.vim.finish_jump(&mut s.ed, 4, &mut s.host);
        assert_eq!(s.vim.mode, Mode::Insert);
        s.keys("1 <Esc>");
        assert_eq!(s.text(), "1 two three\n");
        // Esc instead of a label: nothing happens.
        let mut s = t("one two\n");
        s.keys("dgz");
        s.vim.cancel_jump();
        s.vim.finish_jump(&mut s.ed, 4, &mut s.host);
        assert_eq!(s.text(), "one two\n");
    }

    #[test]
    fn basic_motions_and_clamp() {
        let mut s = t("hello world\nfoo\n");
        s.keys("llll");
        assert_eq!(s.cursor(), 4);
        s.keys("$");
        assert_eq!(s.cursor(), 10, "$ lands on the last char, not past it");
        s.keys("j");
        assert_eq!(s.cursor(), 14, "clamped to 'foo' last char");
        s.keys("0w");
        assert_eq!(s.cursor(), 14, "w on the last word stops on the last char");
        s.keys("gg");
        assert_eq!(s.cursor(), 0);
        s.keys("G");
        assert_eq!(s.cursor(), 12);
        s.keys("2w");
        s.keys("b");
        assert_eq!(s.cursor(), 12);
    }

    #[test]
    fn insert_and_escape_moves_left() {
        let mut s = t("ab\n");
        s.keys("ihi<Esc>");
        assert_eq!(s.text(), "hiab\n");
        assert_eq!(s.cursor(), 1);
        assert_eq!(s.vim.mode, Mode::Normal);
        s.keys("A!<Esc>");
        assert_eq!(s.text(), "hiab!\n");
        s.keys("o-<Esc>");
        assert_eq!(s.text(), "hiab!\n-\n");
        s.keys("kOx<Esc>");
        assert_eq!(s.text(), "x\nhiab!\n-\n");
    }

    #[test]
    fn dd_dw_and_undo() {
        let mut s = t("one two three\nfour\n");
        s.keys("dw");
        assert_eq!(s.text(), "two three\nfour\n");
        s.keys("dd");
        assert_eq!(s.text(), "four\n");
        s.keys("u");
        assert_eq!(s.text(), "two three\nfour\n");
        s.keys("u");
        assert_eq!(s.text(), "one two three\nfour\n");
        s.keys("<C-r>");
        assert_eq!(s.text(), "two three\nfour\n");
    }

    #[test]
    fn dw_on_last_word_does_not_join() {
        let mut s = t("foo bar\nbaz\n");
        s.keys("wdw");
        assert_eq!(s.text(), "foo \nbaz\n");
    }

    #[test]
    fn cw_acts_like_ce_and_dot_repeats() {
        let mut s = t("foo bar baz\n");
        s.keys("cwqux<Esc>");
        assert_eq!(s.text(), "qux bar baz\n");
        s.keys("w.");
        assert_eq!(s.text(), "qux qux baz\n");
        s.keys("w.");
        assert_eq!(s.text(), "qux qux qux\n");
    }

    #[test]
    fn counts_multiply() {
        let mut s = t("a\nb\nc\nd\ne\nf\n");
        s.keys("2d2j");
        // 2*2 = 4 → 5 lines deleted (current + 4)
        assert_eq!(s.text(), "f\n");
    }

    #[test]
    fn text_objects() {
        let mut s = t("call(foo, \"bar baz\")\n");
        s.keys("fbdi\"");
        assert_eq!(s.text(), "call(foo, \"\")\n");
        s.keys("u");
        s.keys("0fodiw");
        assert_eq!(s.text(), "call(, \"bar baz\")\n");
        s.keys("u0fbci(x<Esc>");
        assert_eq!(s.text(), "call(x)\n");
        s.keys("u0fbda(");
        assert_eq!(s.text(), "call\n");
    }

    #[test]
    fn yank_paste_linewise_and_charwise() {
        let mut s = t("one\ntwo\n");
        s.keys("yyp");
        assert_eq!(s.text(), "one\none\ntwo\n");
        assert_eq!(s.cursor(), 4);
        s.keys("Gyiwp");
        assert_eq!(s.text(), "one\none\nttwowo\n");
        s.keys("P");
        assert_eq!(s.text(), "one\none\nttwtwoowo\n");
    }

    #[test]
    fn x_and_X_and_registers() {
        let mut s = t("abc\n");
        s.keys("lx");
        assert_eq!(s.text(), "ac\n");
        s.keys("p");
        assert_eq!(s.text(), "acb\n");
        s.keys("\"ayy\"ap");
        assert_eq!(s.text(), "acb\nacb\n");
    }

    #[test]
    fn visual_mode_ops() {
        let mut s = t("hello world\n");
        s.keys("vlld");
        assert_eq!(s.text(), "lo world\n");
        s.keys("veU");
        assert_eq!(s.text(), "LO world\n");
        s.keys("Vy");
        assert_eq!(s.host.clip.as_deref(), Some("LO world\n"));
        s.keys("wviwc!<Esc>");
        assert_eq!(s.text(), "LO !\n");
    }

    #[test]
    fn visual_line_delete_and_gv() {
        let mut s = t("a\nb\nc\n");
        s.keys("Vjd");
        assert_eq!(s.text(), "c\n");
        s.keys("u");
        s.keys("gvd");
        assert_eq!(s.text(), "c\n");
    }

    #[test]
    fn join_replace_tilde() {
        let mut s = t("foo\n  bar\n");
        s.keys("J");
        assert_eq!(s.text(), "foo bar\n");
        s.keys("0rF");
        assert_eq!(s.text(), "Foo bar\n");
        s.keys("l3~");
        assert_eq!(s.text(), "FOO bar\n");
    }

    #[test]
    fn indent_and_comment_operators() {
        let mut s = t("a\nb\n");
        s.keys(">j");
        assert_eq!(s.text(), "    a\n    b\n");
        s.keys("<<");
        assert_eq!(s.text(), "a\n    b\n");
        s.keys("gcc");
        assert_eq!(s.text(), "// a\n    b\n");
        s.keys("gcc");
        assert_eq!(s.text(), "a\n    b\n");
    }

    #[test]
    fn search_and_star() {
        let mut s = t("foo bar\nbaz foo\n");
        s.keys("/foo<CR>");
        assert_eq!(s.cursor(), 12);
        s.keys("n");
        assert_eq!(s.cursor(), 0, "wraps");
        s.keys("N");
        assert_eq!(s.cursor(), 12);
        s.keys("w*");
        assert_eq!(s.cursor(), 0, "star from the second foo wraps to the first");
        s.keys("gg*");
        assert_eq!(s.cursor(), 12);
    }

    #[test]
    fn ex_commands() {
        let mut s = t("a\nb\nc\nd\n");
        s.keys(":3<CR>");
        assert_eq!(s.cursor(), 4);
        s.keys(":%s/b/X/<CR>");
        assert_eq!(s.text(), "a\nX\nc\nd\n");
        s.keys(":2,3d<CR>");
        assert_eq!(s.text(), "a\nd\n");
        s.keys(":w<CR>");
        assert_eq!(s.host.cmds.last(), Some(&HostCommand::Save));
        s.keys(":q!<CR>");
        assert_eq!(s.host.cmds.last(), Some(&HostCommand::Quit { force: true }));
        s.keys(":set rnu<CR>");
        assert!(s.vim.relative_numbers);
    }

    #[test]
    fn substitute_with_groups_and_global() {
        let mut s = t("a1 a2 a3\n");
        s.keys(":s/a\\(\\d\\)/<\\1>/g<CR>");
        assert_eq!(s.text(), "<1> <2> <3>\n");
    }

    #[test]
    fn increment_decrement() {
        let mut s = t("x = 41;\n");
        s.keys("<C-a>");
        assert_eq!(s.text(), "x = 42;\n");
        s.keys("5<C-x>");
        assert_eq!(s.text(), "x = 37;\n");
        let mut s = t("v 0x0f\n");
        s.keys("<C-a>");
        assert_eq!(s.text(), "v 0x10\n");
    }

    #[test]
    fn find_and_repeat() {
        let mut s = t("a,b,c,d\n");
        s.keys("f,");
        assert_eq!(s.cursor(), 1);
        s.keys(";");
        assert_eq!(s.cursor(), 3);
        s.keys(",");
        assert_eq!(s.cursor(), 1);
        s.keys("dt,");
        assert_eq!(s.text(), "a,c,d\n");
    }

    #[test]
    fn macros_record_and_play() {
        let mut s = t("1\n2\n3\n");
        s.keys("qaA;<Esc>jq");
        assert_eq!(s.text(), "1;\n2\n3\n");
        s.keys("2@a");
        assert_eq!(s.text(), "1;\n2;\n3;\n");
    }

    #[test]
    fn insert_count_repeats() {
        let mut s = t("\n");
        s.keys("3ia<Esc>");
        assert_eq!(s.text(), "aaa\n");
    }

    #[test]
    fn percent_matching() {
        let mut s = t("f(a[1]) x\n");
        s.keys("%");
        assert_eq!(s.cursor(), 6);
        s.keys("%");
        assert_eq!(s.cursor(), 1);
        s.keys("d%");
        assert_eq!(s.text(), "f x\n");
    }

    #[test]
    fn paragraph_and_ip() {
        let mut s = t("a\nb\n\nc\nd\n");
        s.keys("}");
        assert_eq!(s.cursor(), 4);
        s.keys("jdip");
        assert_eq!(s.text(), "a\nb\n\n");
    }

    #[test]
    fn visual_block_insert() {
        let mut s = t("ab\ncd\nef\n");
        s.keys("<C-v>jjI# <Esc>");
        assert_eq!(s.text(), "# ab\n# cd\n# ef\n");
        s.keys("gg<C-v>jjlld");
        assert_eq!(s.text(), "b\nd\nf\n");
    }

    #[test]
    fn ctrl_o_temporary_normal() {
        let mut s = t("abc\n");
        s.keys("A<C-o>0X<Esc>");
        assert_eq!(s.text(), "Xabc\n");
    }

    #[test]
    fn dot_repeats_paste_and_x() {
        let mut s = t("abcd\n");
        s.keys("x..");
        assert_eq!(s.text(), "d\n");
    }
}

impl Vim {
    /// Called after a mouse click/drag changed the editor selection: a
    /// non-empty selection enters Visual mode, an empty one returns to
    /// Normal with the cursor clamped onto a character.
    pub fn on_mouse(&mut self, ed: &mut Editor) {
        if matches!(self.mode, Mode::Insert | Mode::Replace) {
            return;
        }
        let sel = *ed.buffer.selections.primary();
        if sel.is_empty() {
            if self.mode.is_visual() {
                self.stored_visual = Some((self.mode, self.vis_anchor, self.vis_head));
            }
            self.mode = Mode::Normal;
            self.pending.clear();
            clamp_normal(ed);
        } else {
            self.adopt_selection(ed);
        }
    }

    /// True while a `:`/`/` prompt is open (the app should not treat keys
    /// as editor input).
    /// `gz` is waiting for the host's jump label.
    pub fn jump_pending(&self) -> bool {
        self.more.label_jump.is_some()
    }

    /// The jump label was not used (Esc).
    pub fn cancel_jump(&mut self) {
        self.more.label_jump = None;
    }

    /// The jump label for char offset `to` was typed: move there, extend
    /// the visual selection, or apply the operator typed before `gz`
    /// (charwise, exclusive: `dgz` + label deletes up to the label).
    pub fn finish_jump(&mut self, ed: &mut Editor, to: usize, host: &mut dyn VimHost) {
        let Some(what) = self.more.label_jump.take() else { return };
        let to = to.min(ed.buffer.len_chars());
        let head = ed.buffer.selections.primary().head;
        match what {
            LabelJump::Move => {
                self.push_jump(ed);
                ed.move_cursor_to(to);
                clamp_normal(ed);
            }
            LabelJump::Visual => {
                self.vis_head = to;
                self.sync_visual(ed);
            }
            LabelJump::Op(op, register) => {
                let (start, end) = if to >= head { (head, to) } else { (to, head) };
                if end > start {
                    self.apply_operator(ed, op, start, end, MotionKind::Exclusive, register, host, 1);
                }
            }
        }
        if self.mode == Mode::Normal {
            clamp_normal(ed);
        }
        ed.reveal_cursor();
    }

    pub fn cmdline_active(&self) -> bool {
        self.cmdline.is_some()
    }
}
