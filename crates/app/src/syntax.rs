//! Tree-sitter syntax highlighting.
//!
//! The highlighter keeps one parse tree for the document being shown and
//! updates it *incrementally*: each new buffer version is diffed against the
//! previous text (common prefix / suffix), the edit is applied to the old tree
//! and tree-sitter re-parses only what changed. Highlight queries then run
//! over just the requested line window (the viewport plus the minimap strip),
//! so the cost of a keystroke no longer grows with the size of the file.
//!
//! The document is held as a clone of the buffer's rope (shared with it, so
//! no copy of the text is made) and tree-sitter reads it chunk by chunk; the
//! diff compares the two ropes' chunks in place.
//!
//! Injections are supported one level deep: Rust macro bodies are highlighted
//! as Rust, and HTML `<script>` / `<style>` blocks as JavaScript / CSS.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;

use ide_buffer::rope as rp;
use ide_buffer::ropey::Rope;
use tree_sitter::{InputEdit, Language, Node, ParseOptions, Parser, Point, Query, QueryCursor, StreamingIterator, Tree};

/// How long a re-parse may run on the UI thread. Most edits re-parse in
/// well under a millisecond; text the grammar can't make sense of (half a
/// declaration typed at the top level) can send error recovery into
/// seconds of work, which then finishes on a worker thread while the old
/// tree — shifted by the edit — keeps the colours roughly right.
const SYNC_PARSE_BUDGET: std::time::Duration = std::time::Duration::from_micros(1500);

/// The first parse of a document shown on screen may take this long on the
/// UI thread; a longer one (a file of thousands of lines) finishes on a
/// worker while the text shows uncoloured for a frame or two.
const FIRST_PARSE_BUDGET: std::time::Duration = std::time::Duration::from_millis(8);

/// Embedded code (macro bodies, `<script>`…) larger than this is not
/// highlighted as its own language.
const MAX_INJECTION_BYTES: usize = 64 * 1024;

/// A re-parse that ran over budget, finished in the background.
struct BgDone {
    key: String,
    lang: Lang,
    source: Rope,
    tree: Option<Tree>,
    /// A document's first parse (there was no tree to show meanwhile):
    /// what `Doc` it becomes.
    first: Option<FirstParse>,
}

struct FirstParse {
    version: u64,
    frontmatter: Option<(usize, usize)>,
    odd_breaks: bool,
}

/// Capture names recognized across all grammars. The *index* of a name in this
/// slice is stored in `Span.kind`; the renderer's theme maps that index to a
/// color. Keep this in sync with `theme::highlight_color`.
pub const HIGHLIGHT_NAMES: &[&str] = &[
    "attribute",              // 0
    "comment",                // 1
    "constant",               // 2
    "constant.builtin",       // 3
    "constructor",            // 4
    "escape",                 // 5
    "function",               // 6
    "function.builtin",       // 7
    "function.macro",         // 8
    "function.method",        // 9
    "keyword",                // 10
    "label",                  // 11
    "number",                 // 12
    "operator",               // 13
    "property",               // 14
    "punctuation",            // 15
    "punctuation.bracket",    // 16
    "punctuation.delimiter",  // 17
    "punctuation.special",    // 18
    "string",                 // 19
    "string.escape",          // 20
    "string.special",         // 21
    "tag",                    // 22
    "type",                   // 23
    "type.builtin",           // 24
    "variable",               // 25
    "variable.builtin",       // 26
    "variable.parameter",     // 27
];

/// Documents larger than this are shown without highlighting: parsing a
/// multi-megabyte minified bundle costs far more memory than it is worth.
const MAX_HIGHLIGHT_BYTES: usize = 4 << 20;

/// An edit this large leaves the shifted old tree unfit to query
/// (`tree_unreliable`).
const LARGE_EDIT_BYTES: usize = 32 * 1024;

fn edit_span(e: &InputEdit) -> usize {
    (e.old_end_byte - e.start_byte).max(e.new_end_byte - e.start_byte)
}

/// Of a longer line only this many bytes get colours (see `highlight_range`).
const MAX_HL_LINE_BYTES: usize = 20_000;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Lang {
    Rust,
    Js,
    Ts,
    Tsx,
    Python,
    Json,
    Go,
    C,
    Cpp,
    Dart,
    Css,
    Scss,
    Less,
    Html,
    Vue,
    Svelte,
    /// Astro components: HTML with a TypeScript `---` frontmatter block.
    Astro,
    Bash,
    Markdown,
    /// Paragraph text inside Markdown (emphasis, code spans, links);
    /// only ever an injection.
    MarkdownInline,
    Yaml,
    Toml,
}

impl Lang {
    pub fn from_path(path: &Path) -> Option<Lang> {
        // A language chosen by hand (or from a `#!` line) wins.
        if ide_lsp_client::registry::language_override(path).is_some() {
            return Self::from_path(&ide_lsp_client::registry::path_for_language(path));
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "rs" => Lang::Rust,
            "js" | "mjs" | "cjs" | "jsx" => Lang::Js,
            "ts" | "mts" | "cts" => Lang::Ts,
            "tsx" => Lang::Tsx,
            "py" | "pyi" => Lang::Python,
            "json" | "jsonc" => Lang::Json,
            "go" => Lang::Go,
            "c" | "h" => Lang::C,
            "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "tpp" | "inl" | "ino" | "cu" | "cuh" => Lang::Cpp,
            "dart" => Lang::Dart,
            "css" => Lang::Css,
            "scss" | "sass" => Lang::Scss,
            "less" => Lang::Less,
            "html" | "htm" | "xhtml" | "svg" | "xml" => Lang::Html,
            "vue" => Lang::Vue,
            "svelte" => Lang::Svelte,
            "astro" => Lang::Astro,
            "json5" | "webmanifest" => Lang::Json,
            "env" => Lang::Bash,
            "sh" | "bash" | "zsh" => Lang::Bash,
            "md" | "markdown" | "mdx" => Lang::Markdown,
            "yml" | "yaml" => Lang::Yaml,
            "toml" => Lang::Toml,
            _ => {
                // Extension-less files with a known format.
                let name = path.file_name()?.to_str()?;
                return match name {
                    "Cargo.lock" | "Pipfile" | "poetry.lock" | "uv.lock" => Some(Lang::Toml),
                    ".zshrc" | ".bashrc" | ".bash_profile" | ".profile" | ".zprofile" => Some(Lang::Bash),
                    // Web tooling config files without an extension.
                    ".babelrc" | ".eslintrc" | ".prettierrc" | ".swcrc" | ".stylelintrc" | ".lintstagedrc" | ".jshintrc" => Some(Lang::Json),
                    ".npmrc" | ".nvmrc" | ".yarnrc" => Some(Lang::Bash),
                    n if n == ".env" || n.starts_with(".env.") => Some(Lang::Bash),
                    _ => None,
                };
            }
        })
    }

    /// Language named by an injection query (`#set! injection.language`).
    fn from_injection_name(name: &str) -> Option<Lang> {
        // Also the info string of a Markdown code fence (```py).
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Lang::Rust,
            "javascript" | "js" | "jsx" | "mjs" | "node" => Lang::Js,
            "typescript" | "ts" => Lang::Ts,
            "tsx" => Lang::Tsx,
            "css" | "postcss" => Lang::Css,
            "scss" | "sass" => Lang::Scss,
            "less" => Lang::Less,
            "html" | "xml" | "svg" => Lang::Html,
            "vue" => Lang::Vue,
            "svelte" => Lang::Svelte,
            "astro" => Lang::Astro,
            "json" | "jsonc" | "json5" => Lang::Json,
            "python" | "py" | "python3" => Lang::Python,
            "bash" | "sh" | "shell" | "zsh" | "console" | "shellsession" => Lang::Bash,
            "go" | "golang" => Lang::Go,
            "c" | "h" => Lang::C,
            "cpp" | "c++" | "cxx" | "cc" | "hpp" | "cuda" => Lang::Cpp,
            "dart" | "flutter" => Lang::Dart,
            "markdown" | "md" => Lang::Markdown,
            "markdown_inline" => Lang::MarkdownInline,
            "yaml" | "yml" => Lang::Yaml,
            "toml" => Lang::Toml,
            _ => return None,
        })
    }
}

/// The grammar for a language name (a Markdown fence's info string,
/// `#set! injection.language`).
pub fn lang_for_name(name: &str) -> Option<Lang> {
    Lang::from_injection_name(name)
}

/// A styled run on one line, in **character** columns into the line (newline
/// excluded). `kind` indexes `HIGHLIGHT_NAMES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub kind: u16,
}

/// A definition (function, class, impl, …) spanning several lines. Used for
/// sticky-scroll headers and the breadcrumb symbol path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub start_line: usize,
    pub end_line: usize,
    /// Short label for breadcrumbs: `fn render`, `impl App`, `class Foo`.
    pub label: String,
}

/// Compiled queries for one grammar.
struct LangConfig {
    language: Language,
    highlights: Query,
    /// Capture index → `HIGHLIGHT_NAMES` index (`None` = not styled).
    kinds: Vec<Option<u16>>,
    injections: Option<Query>,
}

/// The one parsed document (the active editor).
struct Doc {
    key: String,
    lang: Lang,
    version: u64,
    /// The text, shared with the buffer it came from.
    source: Rope,
    tree: Tree,
    /// The text may have line breaks the rope counts but tree-sitter does
    /// not (a lone `\r`, form feed, U+2028…): tree-sitter's rows are then
    /// counted from `\n`s by hand (see `point_at`).
    odd_breaks: bool,
    /// Astro: byte range of the `---` frontmatter's content (TypeScript),
    /// which the HTML parse skips.
    frontmatter: Option<(usize, usize)>,
    /// `tree` was edited to match `source` but not re-parsed yet (a
    /// background parse is running or due).
    stale: bool,
    /// While stale: the largest edit (bytes) applied to the tree since its
    /// last parse. After one spanning much of the file the edited tree is
    /// a poor guide (see `tree_unreliable`).
    stale_span: usize,
}

/// An Astro file's frontmatter: the byte range of the TypeScript between
/// a leading `---` line and the next `---` line.
pub fn astro_frontmatter(src: &str) -> Option<(usize, usize)> {
    let trimmed = src.trim_start_matches(['\u{feff}']);
    let lead = src.len() - trimmed.len();
    let lead_ws = trimmed.len() - trimmed.trim_start().len();
    let rest = &trimmed[lead_ws..];
    if !rest.starts_with("---") {
        return None;
    }
    let after_open = lead + lead_ws + rest.find('\n')? + 1;
    let mut pos = after_open;
    for line in src[after_open..].split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some((after_open, pos));
        }
        pos += line.len();
    }
    None
}

/// A capture before painting: node range, pattern priority, style.
#[derive(Clone, Copy)]
struct Cap {
    start: usize,
    end: usize,
    pattern: u32,
    kind: u16,
}

const NO_KIND: u16 = u16::MAX;

pub struct SyntaxHighlighter {
    configs: HashMap<Lang, Option<LangConfig>>,
    parser: Parser,
    inj_parser: Parser,
    cursor: QueryCursor,
    doc: Option<Doc>,
    bg_tx: std::sync::mpsc::Sender<BgDone>,
    bg_rx: std::sync::mpsc::Receiver<BgDone>,
    /// A background parse is running (at most one at a time).
    bg_busy: bool,
    /// Called from the worker when a background parse finishes, so the
    /// app draws a frame (which picks the tree up in `sync`).
    waker: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    generation: u64,
    /// Embedded code's captures by (language, content hash), relative to
    /// the start of the embedded range: macro bodies rarely change between
    /// keystrokes, so most frames re-parse none of them.
    inj_cache: HashMap<(Lang, u64), Vec<Cap>>,
    /// Key of the document whose first parse is running on a worker.
    first_pending: Option<String>,
    /// The last `sync_rope` found the document's text unchanged under
    /// another version (a second view of the file): that version.
    rebased: Option<u64>,
    /// Bumped whenever the document's text changes (not when another view
    /// of the same text syncs under its own version): colours made at one
    /// value hold for every view while it stays.
    text_gen: u64,
}

impl Default for SyntaxHighlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl SyntaxHighlighter {
    pub fn new() -> Self {
        let (bg_tx, bg_rx) = std::sync::mpsc::channel();
        Self {
            configs: HashMap::new(),
            parser: Parser::new(),
            inj_parser: Parser::new(),
            cursor: QueryCursor::new(),
            doc: None,
            bg_tx,
            bg_rx,
            bg_busy: false,
            waker: None,
            generation: 0,
            inj_cache: HashMap::new(),
            first_pending: None,
            rebased: None,
            text_gen: 0,
        }
    }

    /// Key of the document currently parsed, if any.
    pub fn doc_key(&self) -> Option<&str> {
        self.doc.as_ref().map(|d| d.key.as_str())
    }

    /// The document this highlighter holds or is parsing for the first
    /// time (in the background): the one it belongs to.
    pub fn owner_key(&self) -> Option<&str> {
        self.doc_key().or(if self.bg_busy { self.first_pending.as_deref() } else { None })
    }

    /// See `waker`.
    pub fn set_waker(&mut self, waker: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.waker = Some(waker);
    }

    /// Whether a background parse is still running (tests, `dump`).
    pub fn parsing_in_background(&self) -> bool {
        self.bg_busy
    }

    /// Document `key`'s first parse is running on a worker.
    pub fn first_parse_pending(&self, key: &str) -> bool {
        self.bg_busy && self.first_pending.as_deref() == Some(key)
    }

    /// The tree of document `key` at `version`, when this highlighter holds
    /// it up to date (whole text, no edit waiting for a parse). A clone
    /// shares every node with this one (tree-sitter counts references), so
    /// another reader — the outline worker — costs no second parse and no
    /// second copy of a tree that is ~50 bytes per source byte.
    pub fn tree_of(&self, key: &str, version: u64) -> Option<Tree> {
        let d = self.doc.as_ref()?;
        (d.key == key && d.version == version && !d.stale && d.frontmatter.is_none() && !self.bg_busy).then(|| d.tree.clone())
    }

    /// The document's tree is an old one stretched over an edit of much of
    /// the file (select all + indent, undo of a large paste) while the new
    /// parse runs on a worker. Querying it can walk the whole tree (~50 ms
    /// for 20,000 lines), so the renderer keeps the colours it had until
    /// the parse lands (a few tens of milliseconds).
    pub fn tree_unreliable(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.stale && d.stale_span > LARGE_EDIT_BYTES)
    }

    /// The last sync found the text unchanged under version `v` (another
    /// view of the document): colours made for the other view still hold.
    #[cfg(test)]
    pub fn rebased(&self) -> Option<u64> {
        self.rebased
    }

    /// See `text_gen` (the field).
    pub fn text_gen(&self) -> u64 {
        self.text_gen
    }

    /// Bumped whenever the document's tree is replaced (see
    /// `HighlightCache::generation` in the renderer).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Take a finished background parse: shift it by whatever was typed
    /// since it started and make it the document's tree.
    pub fn poll_background(&mut self) {
        while let Ok(done) = self.bg_rx.try_recv() {
            self.bg_busy = false;
            if let Some(first) = done.first {
                // A first parse: it becomes the document, unless another
                // document was shown meanwhile.
                let wanted = self.first_pending.as_deref() == Some(done.key.as_str());
                self.first_pending = None;
                if let (true, Some(tree)) = (wanted, done.tree) {
                    if self.doc.as_ref().is_none_or(|d| d.key != done.key) {
                        self.doc = Some(Doc { key: done.key, lang: done.lang, version: first.version, source: done.source, tree, odd_breaks: first.odd_breaks, frontmatter: first.frontmatter, stale: false, stale_span: 0 });
                        self.text_gen += 1;
                        self.generation += 1;
                    }
                }
                continue;
            }
            let Some(mut tree) = done.tree else { continue };
            let Some(doc) = self.doc.as_mut().filter(|d| d.key == done.key && d.lang == done.lang) else { continue };
            doc.stale_span = 0;
            if done.source != doc.source {
                if let Some(e) = edit_between(&done.source, &doc.source, &mut doc.odd_breaks) {
                    tree.edit(&e);
                    doc.stale_span = edit_span(&e);
                }
                doc.stale = true;
            } else {
                doc.stale = false;
            }
            doc.tree = tree;
            self.generation += 1;
        }
    }

    /// Parse `source` against `old` within `budget`; `None` when it ran
    /// over (the parser is reset, ready for the next document).
    fn parse_budgeted(&mut self, source: &Rope, old: Option<&Tree>, budget: std::time::Duration) -> Option<Tree> {
        let deadline = std::time::Instant::now() + budget;
        let mut input = |at: usize, _: Point| -> &[u8] { rp::bytes_at(source, at) };
        let mut over = |_: &tree_sitter::ParseState| std::time::Instant::now() >= deadline;
        let tree = self.parser.parse_with_options(&mut input, old, Some(ParseOptions::new().progress_callback(&mut over)));
        if tree.is_none() {
            self.parser.reset();
        }
        tree
    }

    /// Finish parsing the current document on a worker thread (or, with
    /// `first`, parse a new one there from scratch).
    fn parse_in_background(&mut self, ranges: Vec<tree_sitter::Range>, first: Option<(String, Lang, Rope, FirstParse)>) {
        let (key, lang, source, old, first) = match first {
            Some((key, lang, source, f)) => (key, lang, source, None, Some(f)),
            None => {
                let Some(doc) = self.doc.as_ref() else { return };
                (doc.key.clone(), doc.lang, doc.source.clone(), Some(doc.tree.clone()), None)
            }
        };
        let Some(language) = self.configs.get(&lang).and_then(|c| c.as_ref()).map(|c| c.language.clone()) else { return };
        let tx = self.bg_tx.clone();
        let waker = self.waker.clone();
        self.bg_busy = true;
        let spawned = std::thread::Builder::new().name("ide2-parse".into()).spawn(move || {
            let mut parser = Parser::new();
            let tree = if parser.set_language(&language).is_ok() && parser.set_included_ranges(&ranges).is_ok() {
                parser.parse_with_options(&mut |at: usize, _: Point| rp::bytes_at(&source, at), old.as_ref(), None)
            } else {
                None
            };
            let _ = tx.send(BgDone { key, lang, source, tree, first });
            if let Some(w) = waker {
                w();
            }
        });
        if spawned.is_err() {
            self.bg_busy = false;
        }
    }

    fn ensure_config(&mut self, lang: Lang) -> bool {
        self.configs.entry(lang).or_insert_with(|| build_config(lang)).is_some()
    }

    /// Free the parse tree and source copy (nothing highlightable is shown).
    pub fn clear(&mut self) {
        self.doc = None;
    }

    /// `sync_rope` for callers that have the text as a string.
    pub fn sync(&mut self, key: &str, lang: Lang, version: u64, text: impl FnOnce() -> String) -> bool {
        self.sync_rope(key, lang, version, || Rope::from_str(&text()))
    }

    /// Bring the parse tree for document `key` up to `version`. `rope` is
    /// only called when the version (or document) changed; a clone of the
    /// buffer's rope costs nothing. Returns false when the document can't be
    /// highlighted (no grammar, too large, parse error) or isn't parsed yet
    /// (a large file's first parse runs on a worker; the waker asks for a
    /// frame when it is done).
    pub fn sync_rope(&mut self, key: &str, lang: Lang, version: u64, rope: impl FnOnce() -> Rope) -> bool {
        self.rebased = None;
        self.poll_background();
        if let Some(d) = &self.doc {
            if d.key == key && d.lang == lang && d.version == version && (!d.stale || self.bg_busy) {
                return true;
            }
        }
        // Its first parse is still running.
        if self.bg_busy && self.first_pending.as_deref() == Some(key) {
            return false;
        }
        if !self.ensure_config(lang) {
            self.doc = None;
            return false;
        }
        // Same version but stale: the background parse that just landed
        // was overtaken by typing; parse the current text again.
        let same = self.doc.as_ref().is_some_and(|d| d.key == key && d.lang == lang && d.version == version);
        let new = if same { self.doc.as_ref().map(|d| d.source.clone()).unwrap_or_default() } else { rope() };
        if new.len_bytes() > MAX_HIGHLIGHT_BYTES {
            self.doc = None;
            return false;
        }
        let language = self.configs[&lang].as_ref().map(|c| c.language.clone());
        let Some(language) = language else { return false };
        if self.parser.set_language(&language).is_err() {
            self.doc = None;
            return false;
        }
        let len = new.len_bytes();
        // Astro: the HTML grammar parses only what follows the frontmatter
        // (Astro components are small: the text is copied to find it).
        let (frontmatter, fm_end_line) = if lang == Lang::Astro {
            let text = new.to_string();
            let fm = astro_frontmatter(&text);
            (fm, fm.map(|(_, e)| text[e..].find('\n').map(|i| e + i + 1).unwrap_or(len)))
        } else {
            (None, None)
        };
        let odd_known = self.doc.as_ref().filter(|d| d.key == key).map(|d| d.odd_breaks);
        let mut odd = odd_known.unwrap_or_else(|| has_odd_breaks(&new, 0..len));
        let ranges: Vec<tree_sitter::Range> = match fm_end_line {
            Some(start) if start < len => vec![tree_sitter::Range { start_byte: start, end_byte: len, start_point: point_at(&new, start, odd), end_point: point_at(&new, len, odd) }],
            _ => Vec::new(),
        };
        let _ = self.parser.set_included_ranges(&ranges);
        let reusable = self.doc.as_ref().is_some_and(|d| d.key == key && d.lang == lang && d.frontmatter.map(|f| f.1) == frontmatter.map(|f| f.1));
        if !reusable {
            // A document seen for the first time is parsed in full: there
            // is no older tree to show meanwhile. Where someone redraws when
            // a worker finishes (the editor), a long first parse goes there.
            let tree = if self.waker.is_some() && !self.bg_busy {
                match self.parse_budgeted(&new, None, FIRST_PARSE_BUDGET) {
                    Some(t) => Some(t),
                    None => {
                        self.doc = None;
                        self.first_pending = Some(key.to_string());
                        self.parse_in_background(ranges, Some((key.to_string(), lang, new, FirstParse { version, frontmatter, odd_breaks: odd })));
                        let _ = self.parser.set_included_ranges(&[]);
                        return false;
                    }
                }
            } else {
                self.parser.parse_with_options(&mut |at: usize, _: Point| rp::bytes_at(&new, at), None, None)
            };
            let _ = self.parser.set_included_ranges(&[]);
            self.doc = tree.map(|tree| Doc { key: key.to_string(), lang, version, source: new, tree, odd_breaks: odd, frontmatter, stale: false, stale_span: 0 });
            self.text_gen += 1;
            return self.doc.is_some();
        }
        let doc = self.doc.as_mut().expect("reusable implies a doc");
        if !same {
            if let Some(e) = edit_between(&doc.source, &new, &mut odd) {
                doc.tree.edit(&e);
                doc.stale_span = if doc.stale { doc.stale_span.max(edit_span(&e)) } else { edit_span(&e) };
            } else if !doc.stale {
                // The same text under another version: a second view of the
                // file (another pane) has a buffer and version of its own.
                // Parsing again would land a background parse whose redraw
                // has the other view sync its version, and so on: frames
                // forever while both are on screen.
                doc.version = version;
                self.rebased = Some(version);
                let _ = self.parser.set_included_ranges(&[]);
                return true;
            }
        }
        doc.source = new;
        self.text_gen += 1;
        doc.odd_breaks = odd;
        doc.version = version;
        doc.frontmatter = frontmatter;
        doc.stale = true;
        if self.bg_busy {
            // The running background parse is out of date already; when it
            // lands, the next sync parses again from it.
            let _ = self.parser.set_included_ranges(&[]);
            return true;
        }
        let (source, old) = {
            let d = self.doc.as_ref().expect("doc");
            (d.source.clone(), d.tree.clone())
        };
        match self.parse_budgeted(&source, Some(&old), SYNC_PARSE_BUDGET) {
            Some(tree) => {
                let d = self.doc.as_mut().expect("doc");
                d.tree = tree;
                d.stale = false;
                d.stale_span = 0;
            }
            None => self.parse_in_background(ranges, None),
        }
        let _ = self.parser.set_included_ranges(&[]);
        true
    }

    /// Styled spans for document lines `lines` of the synced document. Entry
    /// 0 of the result is line `lines.start`. Of a very long line (minified
    /// code) only the first `MAX_HL_LINE_BYTES` are coloured, as editors
    /// commonly do: querying a megabyte for one screen cost 130 ms a frame.
    pub fn highlight_range(&mut self, lines: Range<usize>) -> Vec<Vec<Span>> {
        let Some(doc) = self.doc.as_ref() else { return Vec::new() };
        let src = doc.source.clone();
        let n_lines = src.len_lines();
        let lines = lines.start.min(n_lines)..lines.end.min(n_lines);
        if lines.is_empty() {
            return Vec::new();
        }
        let len = src.len_bytes();
        let line_start = |l: usize| if l < n_lines { src.line_to_byte(l) } else { len };
        let b0 = line_start(lines.start);
        let b1 = line_start(lines.end);
        // Byte windows to query, each with its paint: one for the lines
        // as a whole, or one per line (capped) when long lines make that
        // whole too big.
        let mut windows: Vec<(Range<usize>, Vec<u16>)> = Vec::new();
        if b1 - b0 > 4 * MAX_HL_LINE_BYTES && lines.clone().any(|l| line_start(l + 1) - line_start(l) > MAX_HL_LINE_BYTES) {
            for l in lines.clone() {
                let (ls, le) = (line_start(l), line_start(l + 1));
                let w = ls..le.min(ls + MAX_HL_LINE_BYTES);
                let paint = self.paint_window(w.clone());
                windows.push((w, paint));
            }
        } else {
            let paint = self.paint_window(b0..b1);
            windows.push((b0..b1, paint));
        }
        let mut out = Vec::with_capacity(lines.len());
        let mut wi = 0;
        for li in lines {
            let ls = line_start(li);
            let mut le = line_start(li + 1);
            while le > ls && matches!(src.byte(le - 1), b'\n' | b'\r') {
                le -= 1;
            }
            while wi + 1 < windows.len() && windows[wi].0.end <= ls {
                wi += 1;
            }
            let (window, paint) = (&windows[wi].0, &windows[wi].1);
            let le_painted = le.min(window.end);
            let mut spans = Vec::new();
            if ls < le_painted {
                let (mut col, mut at) = (0u32, ls);
                // The painted part ends on a char boundary at or before it.
                let stop = src.char_to_byte(src.byte_to_char(le_painted));
                for chunk in src.byte_slice(ls..stop.max(ls)).chunks() {
                    for (bi, _) in chunk.char_indices() {
                        let k = paint[at + bi - window.start];
                        if k != NO_KIND {
                            push_char(&mut spans, col, k);
                        }
                        col += 1;
                    }
                    at += chunk.len();
                }
            }
            out.push(spans);
        }
        out
    }

    /// The style of each byte of `window` (`NO_KIND` = unstyled): the
    /// document's captures, then embedded code's over them.
    fn paint_window(&mut self, window: Range<usize>) -> Vec<u16> {
        let Self { configs, inj_parser, cursor, doc, inj_cache, .. } = self;
        let Some(doc) = doc.as_ref() else { return Vec::new() };
        let src = &doc.source;
        let len = src.len_bytes();
        let mut paint = vec![NO_KIND; window.len()];
        // Grammars needed by injections in this window are built up front so
        // the borrow of `self.configs` below can stay shared.
        let mut injected: Vec<(Lang, usize, usize)> = Vec::new();
        if let Some(cfg) = configs.get(&doc.lang).and_then(|c| c.as_ref()) {
            let mut caps = Vec::new();
            collect_captures(cfg, cursor, doc.tree.root_node(), src, window.clone(), &mut caps);
            paint_caps(&mut caps, &mut paint, &window);
            if let Some(inj) = cfg.injections.as_ref() {
                collect_injections(inj, cursor, doc.tree.root_node(), src, window.clone(), &mut injected);
            }
        }
        if let Some((a, b)) = doc.frontmatter {
            if a < window.end && b > window.start && b > a {
                injected.insert(0, (Lang::Ts, a, b));
            }
            // The `---` fences.
            let fence_kind = HIGHLIGHT_NAMES.iter().position(|n| *n == "punctuation.delimiter").map(|i| i as u16).unwrap_or(NO_KIND);
            let back = a.saturating_sub(64);
            let before = rp::byte_string(src, back..a);
            let open = before.as_bytes().iter().rposition(|&c| c == b'-').map(|e| back + e + 1 - 3).unwrap_or(0);
            let close_end = {
                let mut at = b;
                let mut found = None;
                for c in rp::byte_chunks(src, b..len) {
                    if let Some(i) = c.iter().position(|&x| x == b'\n') {
                        found = Some(at + i);
                        break;
                    }
                    at += c.len();
                }
                found.unwrap_or(len)
            };
            for (s0, e0) in [(open, open + 3), (b, close_end)] {
                for i in s0.max(window.start)..e0.min(window.end) {
                    paint[i - window.start] = fence_kind;
                }
            }
        }
        if !injected.is_empty() {
            for &(l, _, _) in &injected {
                configs.entry(l).or_insert_with(|| build_config(l));
            }
            for (lang, s, e) in injected {
                // Broken code can make one macro swallow half the file;
                // re-parsing that every frame froze typing for seconds. Such
                // a range keeps the outer colours. (A rule on size, not a time
                // budget: what gets coloured must not change frame to frame,
                // or colours blink while typing.)
                if e - s > MAX_INJECTION_BYTES {
                    continue;
                }
                let Some(cfg) = configs.get(&lang).and_then(|c| c.as_ref()) else { continue };
                let key = {
                    use std::hash::Hasher;
                    // SipHash's `write` is streaming: the hash doesn't depend
                    // on where the rope's chunks happen to split.
                    let mut h = std::hash::DefaultHasher::new();
                    for c in rp::byte_chunks(src, s..e) {
                        h.write(c);
                    }
                    (lang, h.finish())
                };
                if !inj_cache.contains_key(&key) {
                    if inj_parser.set_language(&cfg.language).is_err() {
                        continue;
                    }
                    let range = tree_sitter::Range {
                        start_byte: s,
                        end_byte: e,
                        start_point: point_at(src, s, doc.odd_breaks),
                        end_point: point_at(src, e, doc.odd_breaks),
                    };
                    if inj_parser.set_included_ranges(&[range]).is_err() {
                        continue;
                    }
                    let Some(tree) = inj_parser.parse_with_options(&mut |at: usize, _: Point| rp::bytes_at(src, at), None, None) else { continue };
                    let mut caps = Vec::new();
                    collect_captures(cfg, cursor, tree.root_node(), src, s..e, &mut caps);
                    for c in &mut caps {
                        c.start = c.start.saturating_sub(s);
                        c.end = c.end.saturating_sub(s);
                    }
                    if inj_cache.len() > 4096 {
                        inj_cache.clear();
                    }
                    inj_cache.insert(key, caps);
                }
                let w = s.max(window.start)..e.min(window.end);
                let mut caps: Vec<Cap> = inj_cache[&key]
                    .iter()
                    .map(|c| Cap { start: c.start + s, end: c.end + s, ..*c })
                    .filter(|c| c.start < w.end && c.end > w.start)
                    .collect();
                paint_caps(&mut caps, &mut paint, &window);
            }
            let _ = inj_parser.set_included_ranges(&[]);
        }

        paint
    }

    /// Multi-line definitions enclosing document line `line` of the synced
    /// document, outermost first. The line's first non-blank character is
    /// the probe, so a definition's own header line counts as inside it.
    pub fn scopes_at(&self, line: usize) -> Vec<Scope> {
        let Some(doc) = self.doc.as_ref() else { return Vec::new() };
        let src = &doc.source;
        if line >= src.len_lines() {
            return Vec::new();
        }
        let ls = src.line_to_byte(line);
        let le = if line + 1 < src.len_lines() { src.line_to_byte(line + 1) } else { src.len_bytes() };
        let mut col = 0;
        'find: for (at, chunk) in src.byte_slice(ls..le).chunks().scan(0usize, |pos, c| {
            let at = *pos;
            *pos += c.len();
            Some((at, c))
        }) {
            for (bi, ch) in chunk.char_indices() {
                if !ch.is_whitespace() {
                    col = at + bi;
                    break 'find;
                }
            }
        }
        let byte = (ls + col).min(src.len_bytes());
        let mut node = doc.tree.root_node().descendant_for_byte_range(byte, byte);
        let mut out = Vec::new();
        while let Some(n) = node {
            // On an `export …` / `@decorator` line the definition is the
            // wrapper's child, not an ancestor of the probe.
            let n_def = if matches!(n.kind(), "export_statement" | "decorated_definition") { n.child_by_field_name("declaration").or_else(|| n.child_by_field_name("definition")).filter(|d| is_scope_kind(doc.lang, *d, src)) } else { None };
            for n in n_def.into_iter().chain(std::iter::once(n)) {
                if is_scope_kind(doc.lang, n, src) {
                    let (s, e) = (n.start_position().row, n.end_position().row);
                    if e > s && out.last().map(|l: &Scope| l.start_line) != Some(s) {
                        out.push(Scope { start_line: s, end_line: e, label: scope_label(doc.lang, n, src) });
                    }
                }
            }
            node = n.parent();
        }
        out.reverse();
        out
    }

    /// Text of one line of the synced document (newline excluded).
    pub fn line_text(&self, line: usize) -> Option<String> {
        let doc = self.doc.as_ref()?;
        let src = &doc.source;
        if line >= src.len_lines() {
            return None;
        }
        Some(src.line(line).to_string().trim_end_matches(['\n', '\r']).to_string())
    }

    /// Highlight a whole standalone `source` (tests and one-off callers).
    pub fn highlight_lines(&mut self, lang: Lang, source: &str) -> Vec<Vec<Span>> {
        // A fresh key forces a full parse and never disturbs the editor's doc
        // beyond replacing it, which the renderer re-syncs on the next frame.
        if !self.sync_rope("\u{0}standalone", lang, 0, || Rope::from_str(source)) {
            return Vec::new();
        }
        let n = self.doc.as_ref().map(|d| d.source.len_lines()).unwrap_or(0);
        let out = self.highlight_range(0..n);
        self.doc = None;
        out
    }

    /// A whole standalone file at once (the code canvas, on a worker): its
    /// spans per line and its outline — top-level definitions and the ones
    /// directly inside them, with that depth (0 or 1).
    pub fn analyze(&mut self, lang: Lang, source: &str) -> (Vec<Vec<Span>>, Vec<(u8, Scope)>) {
        if !self.sync_rope("\u{0}canvas", lang, 0, || Rope::from_str(source)) {
            return (Vec::new(), Vec::new());
        }
        let n = self.doc.as_ref().map(|d| d.source.len_lines()).unwrap_or(0);
        let spans = self.highlight_range(0..n);
        let mut outline = Vec::new();
        // Markup's "scopes" are every element: no outline there.
        let code = !matches!(lang, Lang::Html | Lang::Vue | Lang::Svelte | Lang::Astro | Lang::Json | Lang::Yaml | Lang::Css | Lang::Scss | Lang::Less | Lang::MarkdownInline);
        if let (true, Some(doc)) = (code, self.doc.as_ref()) {
            collect_outline(doc.lang, doc.tree.root_node(), &doc.source, 0, 0, &mut outline);
        }
        self.doc = None;
        (spans, outline)
    }
}

/// Definitions under `node` for `analyze`: scope nodes at `depth` 0 and
/// 1, found through at most a few wrapper nodes (`export`, decorators,
/// `impl` bodies).
fn collect_outline(lang: Lang, node: Node, src: &Rope, depth: u8, level: u32, out: &mut Vec<(u8, Scope)>) {
    if level > 5 || out.len() >= 600 {
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if is_scope_kind(lang, child, src) {
            let (s, e) = (child.start_position().row, child.end_position().row);
            out.push((depth, Scope { start_line: s, end_line: e, label: scope_label(lang, child, src) }));
            if depth == 0 {
                collect_outline(lang, child, src, 1, level + 1, out);
            }
        } else if child.child_count() > 0 && child.end_position().row > child.start_position().row || matches!(child.kind(), "export_statement" | "decorated_definition") {
            collect_outline(lang, child, src, depth, level + 1, out);
        }
    }
}

/// Run `cfg.highlights` over `window` of the tree rooted at `root`.
fn collect_captures(cfg: &LangConfig, cursor: &mut QueryCursor, root: Node, src: &Rope, window: Range<usize>, out: &mut Vec<Cap>) {
    cursor.set_byte_range(window);
    let mut it = cursor.captures(&cfg.highlights, root, |n: Node| rp::byte_chunks(src, n.byte_range()));
    while let Some((m, idx)) = it.next() {
        let cap = m.captures[*idx];
        let Some(kind) = cfg.kinds.get(cap.index as usize).copied().flatten() else { continue };
        out.push(Cap {
            start: cap.node.start_byte(),
            end: cap.node.end_byte(),
            pattern: m.pattern_index as u32,
            kind,
        });
    }
}

/// Paint captures into `paint` (indexed from `window.start`). Outer nodes are
/// painted before the nodes nested in them so the innermost style wins; when
/// several patterns capture the very same node, the earliest pattern wins
/// (tree-sitter-highlight's precedence rule).
fn paint_caps(caps: &mut Vec<Cap>, paint: &mut [u16], window: &Range<usize>) {
    caps.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)).then(a.pattern.cmp(&b.pattern)));
    caps.dedup_by(|b, a| a.start == b.start && a.end == b.end);
    for c in caps.iter() {
        let s = c.start.max(window.start);
        let e = c.end.min(window.end);
        if s < e {
            paint[s - window.start..e - window.start].fill(c.kind);
        }
    }
}

/// Find `@injection.content` nodes intersecting `window` whose language we
/// have a grammar for.
fn collect_injections(q: &Query, cursor: &mut QueryCursor, root: Node, src: &Rope, window: Range<usize>, out: &mut Vec<(Lang, usize, usize)>) {
    let Some(content_ix) = q.capture_index_for_name("injection.content") else { return };
    let lang_ix = q.capture_index_for_name("injection.language");
    cursor.set_byte_range(window);
    let mut it = cursor.matches(q, root, |n: Node| rp::byte_chunks(src, n.byte_range()));
    while let Some(m) = it.next() {
        let lang = q
            .property_settings(m.pattern_index)
            .iter()
            .find(|p| &*p.key == "injection.language")
            .and_then(|p| p.value.as_deref())
            .and_then(Lang::from_injection_name)
            // Or named by the text itself (a Markdown fence's info string).
            .or_else(|| {
                let li = lang_ix?;
                let c = m.captures.iter().find(|c| c.index == li)?;
                let name = rp::byte_string(src, c.node.byte_range());
                Lang::from_injection_name(&name)
            });
        let Some(lang) = lang else { continue };
        for c in m.captures.iter().filter(|c| c.index == content_ix) {
            if out.len() < 256 {
                out.push((lang, c.node.start_byte(), c.node.end_byte()));
            }
        }
    }
}

fn is_scope_kind(lang: Lang, n: Node, src: &Rope) -> bool {
    let k = n.kind();
    match lang {
        Lang::Rust => matches!(
            k,
            "function_item" | "impl_item" | "trait_item" | "mod_item" | "struct_item" | "enum_item" | "union_item" | "macro_definition"
        ),
        Lang::Js | Lang::Ts | Lang::Tsx => {
            matches!(
                k,
                "function_declaration"
                    | "generator_function_declaration"
                    | "class_declaration"
                    | "abstract_class_declaration"
                    | "method_definition"
                    | "interface_declaration"
                    | "enum_declaration"
                    | "internal_module"
            ) || (matches!(k, "arrow_function" | "function_expression")
                && n.parent().is_some_and(|p| p.kind() == "variable_declarator"))
        }
        Lang::Python => matches!(k, "function_definition" | "class_definition"),
        Lang::Go => matches!(k, "function_declaration" | "method_declaration" | "type_declaration"),
        Lang::C => matches!(k, "function_definition" | "struct_specifier" | "enum_specifier"),
        Lang::Cpp => matches!(
            k,
            "function_definition" | "struct_specifier" | "class_specifier" | "enum_specifier" | "union_specifier" | "namespace_definition"
        ) && n.child_by_field_name("body").is_some(),
        Lang::Dart => matches!(
            k,
            "class_declaration" | "mixin_declaration" | "extension_declaration" | "enum_declaration" | "function_body"
        ),
        Lang::Css | Lang::Scss | Lang::Less => matches!(k, "rule_set" | "media_statement" | "mixin_statement" | "include_statement" | "keyframes_statement"),
        Lang::Vue | Lang::Svelte | Lang::Astro => matches!(k, "element" | "template_element" | "script_element" | "style_element") && src.len_bytes() > 0,
        Lang::Json => k == "pair" && n.child_by_field_name("value").is_some_and(|v| matches!(v.kind(), "object" | "array")),
        Lang::Html => k == "element" && src.len_bytes() > 0,
        Lang::Bash => k == "function_definition",
        // Headings: the section under each one.
        Lang::Markdown => k == "section",
        Lang::Toml => matches!(k, "table" | "table_array_element"),
        Lang::Yaml => {
            k == "block_mapping_pair" && n.child_by_field_name("value").is_some_and(|v| v.start_position().row > n.start_position().row)
        }
        Lang::MarkdownInline => false,
    }
}

fn node_str<'a>(n: Node, src: &'a str) -> &'a str {
    src.get(n.byte_range()).unwrap_or("")
}

/// A node's text (names, short labels).
fn node_text(n: Node, src: &Rope) -> String {
    rp::byte_string(src, n.byte_range())
}

/// The start of a node's text, enough for its first line in a label (a
/// whole function body is never copied for that).
fn node_head(n: Node, src: &Rope) -> String {
    let r = n.byte_range();
    rp::byte_string(src, r.start..r.end.min(r.start + 1024))
}

/// Short breadcrumb label for a scope node.
fn scope_label(lang: Lang, n: Node, src: &Rope) -> String {
    let field = |f: &str| n.child_by_field_name(f).map(|c| node_text(c, src));
    let one_line = |t: &str| -> String {
        let t = t.lines().next().unwrap_or("").trim();
        if t.chars().count() > 48 { format!("{}…", t.chars().take(47).collect::<String>()) } else { t.to_string() }
    };
    let k = n.kind();
    let label = match (lang, k) {
        (Lang::Rust, "function_item") => format!("fn {}", field("name").unwrap_or_default()),
        (Lang::Rust, "impl_item") => match (field("trait"), field("type")) {
            (Some(t), Some(ty)) => format!("impl {t} for {ty}"),
            (None, Some(ty)) => format!("impl {ty}"),
            _ => "impl".into(),
        },
        (Lang::Rust, "trait_item") => format!("trait {}", field("name").unwrap_or_default()),
        (Lang::Rust, "mod_item") => format!("mod {}", field("name").unwrap_or_default()),
        (Lang::Rust, "struct_item") => format!("struct {}", field("name").unwrap_or_default()),
        (Lang::Rust, "enum_item") => format!("enum {}", field("name").unwrap_or_default()),
        (Lang::Rust, "union_item") => format!("union {}", field("name").unwrap_or_default()),
        (Lang::Rust, "macro_definition") => format!("macro_rules! {}", field("name").unwrap_or_default()),
        (_, "class_declaration" | "abstract_class_declaration" | "class_definition") => {
            format!("class {}", field("name").unwrap_or_default())
        }
        (_, "interface_declaration") => format!("interface {}", field("name").unwrap_or_default()),
        (_, "enum_declaration") => format!("enum {}", field("name").unwrap_or_default()),
        (Lang::Python, "function_definition") => format!("def {}", field("name").unwrap_or_default()),
        (Lang::Go, "function_declaration" | "method_declaration") => format!("func {}", field("name").unwrap_or_default()),
        (Lang::Bash, "function_definition") => format!("{}()", field("name").unwrap_or_default()),
        (_, "arrow_function" | "function_expression") => n
            .parent()
            .and_then(|p| p.child_by_field_name("name"))
            .map(|c| node_text(c, src))
            .unwrap_or_else(|| "λ".into()),
        (Lang::Cpp, "class_specifier") => format!("class {}", field("name").unwrap_or_default()),
        (Lang::Cpp, "struct_specifier") => format!("struct {}", field("name").unwrap_or_default()),
        (Lang::Cpp, "union_specifier") => format!("union {}", field("name").unwrap_or_default()),
        (Lang::Cpp, "enum_specifier") => format!("enum {}", field("name").unwrap_or_default()),
        (Lang::Cpp, "namespace_definition") => format!("namespace {}", field("name").unwrap_or_default()),
        (Lang::Dart, "class_declaration") => format!("class {}", field("name").unwrap_or_default()),
        (Lang::Dart, "mixin_declaration" | "extension_declaration") => {
            n.named_child(0).map(|c| format!("{} {}", if k == "mixin_declaration" { "mixin" } else { "extension" }, node_text(c, src))).unwrap_or_default()
        }
        (Lang::Dart, "enum_declaration") => format!("enum {}", field("name").unwrap_or_default()),
        // A Dart function body: label it with the signature before it
        // (`build`, `main`), which is its previous sibling.
        (Lang::Dart, "function_body") => {
            let sig = n.prev_named_sibling();
            let sig = sig.map(|s| if s.kind() == "method_signature" { s.named_child(0).unwrap_or(s) } else { s });
            sig.and_then(|s| s.child_by_field_name("name").or_else(|| {
                let mut c = s.walk();
                let found = s.named_children(&mut c).find(|x| x.kind() == "identifier");
                found
            }))
            .map(|x| node_text(x, src))
            .unwrap_or_else(|| "λ".into())
        }
        (Lang::C | Lang::Cpp, "function_definition") => {
            // `int main(void)` → `main`: the identifier inside the declarator.
            let mut d = n.child_by_field_name("declarator");
            while let Some(x) = d {
                if matches!(x.kind(), "identifier" | "field_identifier" | "qualified_identifier" | "destructor_name" | "operator_name") {
                    break;
                }
                d = x.child_by_field_name("declarator");
            }
            d.map(|x| node_text(x, src)).unwrap_or_else(|| one_line(&node_head(n, src)))
        }
        (Lang::Html | Lang::Vue | Lang::Svelte | Lang::Astro, "element" | "template_element" | "script_element" | "style_element") => {
            let tag = n.child(0).and_then(|st| st.named_child(0)).map(|t| node_text(t, src)).unwrap_or_default();
            format!("<{tag}>")
        }
        (Lang::Json, "pair") => field("key").unwrap_or_default().trim_matches('"').to_string(),
        (Lang::Markdown, "section") => n
            .child(0)
            .map(|h| one_line(&node_head(h, src)).trim_start_matches('#').trim().to_string())
            .unwrap_or_default(),
        (Lang::Toml, _) => one_line(&node_head(n, src)),
        (Lang::Yaml, "block_mapping_pair") => field("key").unwrap_or_default(),
        (Lang::Css | Lang::Scss | Lang::Less, "rule_set") => n.child(0).map(|c| one_line(&node_head(c, src))).unwrap_or_default(),
        _ => field("name").unwrap_or_else(|| one_line(&node_head(n, src))),
    };
    one_line(&label)
}

/// Map a query capture name to the best `HIGHLIGHT_NAMES` entry: the
/// recognized name with the most dot-separated parts that all appear in the
/// capture name (`function.method.call` → `function.method`).
fn kind_for_capture(name: &str) -> Option<u16> {
    // Prose grammars (Markdown) use `text.*` / `markup.*` names; give them
    // the closest code style.
    let alias = match name {
        "text.title" | "markup.heading" => Some("keyword"),
        "text.literal" | "markup.raw" => Some("string"),
        "text.uri" | "markup.link.url" => Some("string.special"),
        "text.reference" | "markup.link.label" | "markup.link.text" => Some("function"),
        "text.emphasis" | "markup.italic" => Some("variable.parameter"),
        "text.strong" | "markup.bold" => Some("constant"),
        "markup.quote" => Some("comment"),
        "markup.list" => Some("punctuation.special"),
        "boolean" => Some("constant.builtin"),
        "none" => return None,
        _ => None,
    };
    let name = alias.unwrap_or(name);
    let parts: Vec<&str> = name.split('.').collect();
    let mut best: Option<(usize, usize)> = None;
    for (i, rec) in HIGHLIGHT_NAMES.iter().enumerate() {
        let mut len = 0;
        let mut ok = true;
        for p in rec.split('.') {
            len += 1;
            if !parts.contains(&p) {
                ok = false;
                break;
            }
        }
        if ok && len > best.map(|b| b.1).unwrap_or(0) {
            best = Some((i, len));
        }
    }
    best.map(|b| b.0 as u16)
}

/// The single edit that turns `old` into `new` (common prefix and suffix
/// kept), as tree-sitter wants it; `None` when they are equal. Notes in
/// `odd` whether the changed text brought line breaks tree-sitter doesn't
/// count (so later points are counted by hand).
pub(crate) fn edit_between(old: &Rope, new: &Rope, odd: &mut bool) -> Option<InputEdit> {
    let (pre, oe, ne) = rp::diff_bytes(old, new)?;
    if !*odd {
        // A few bytes either side: a lone `\r` left by deleting the `\n`
        // after it, or a multi-byte break whose last byte changed.
        *odd = has_odd_breaks(new, pre.saturating_sub(3)..(ne + 3).min(new.len_bytes()));
    }
    Some(InputEdit {
        start_byte: pre,
        old_end_byte: oe,
        new_end_byte: ne,
        start_position: point_at(old, pre, *odd),
        old_end_position: point_at(old, oe, *odd),
        new_end_position: point_at(new, ne, *odd),
    })
}

/// Whether bytes `range` of `src` hold a line break the rope counts but
/// tree-sitter (which counts `\n` only) does not: a `\r` not followed by
/// `\n`, VT, FF, NEL, U+2028, U+2029.
pub(crate) fn has_odd_breaks(src: &Rope, range: Range<usize>) -> bool {
    let end = range.end;
    let mut prev = [0u8; 2];
    for c in rp::byte_chunks(src, range) {
        for &b in c {
            let odd = match b {
                0x0B | 0x0C => true,
                0x85 => prev[1] == 0xC2,
                0xA8 | 0xA9 => prev == [0xE2, 0x80],
                _ => false,
            };
            if odd || (prev[1] == b'\r' && b != b'\n') {
                return true;
            }
            prev = [prev[1], b];
        }
    }
    // A `\r` at the end of the range: lone unless a `\n` follows it.
    prev[1] == b'\r' && (end >= src.len_bytes() || src.byte(end) != b'\n')
}

/// Tree-sitter's point (row = `\n`s before it, column = bytes since the
/// last) for byte `byte` of `src`. The rope's own line index gives it,
/// unless the text has breaks only the rope counts: then the `\n`s are
/// counted.
fn point_at(src: &Rope, byte: usize, odd_breaks: bool) -> Point {
    let byte = byte.min(src.len_bytes());
    if !odd_breaks {
        let row = src.byte_to_line(byte);
        return Point { row, column: byte - src.line_to_byte(row) };
    }
    let (mut row, mut line_start, mut at) = (0usize, 0usize, 0usize);
    for c in rp::byte_chunks(src, 0..byte) {
        for (i, &b) in c.iter().enumerate() {
            if b == b'\n' {
                row += 1;
                line_start = at + i + 1;
            }
        }
        at += c.len();
    }
    Point { row, column: byte - line_start }
}

/// Append a single character of style `kind` at column `col`, merging into the
/// previous span when contiguous and the same kind.
fn push_char(spans: &mut Vec<Span>, col: u32, kind: u16) {
    if let Some(last) = spans.last_mut() {
        if last.kind == kind && last.end == col {
            last.end = col + 1;
            return;
        }
    }
    spans.push(Span { start: col, end: col + 1, kind });
}

/// Remove top-level patterns that style *every* identifier as a variable.
fn strip_catch_all_variables(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for line in q.lines() {
        let t = line.trim();
        if matches!(t, "(identifier) @variable" | "(identifier) @variable.other" | "(field_identifier) @variable") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// HTML: `<script>` (JSON for `importmap` / `application/json`, else
/// JavaScript) and `<style>`, plus `style="…"` attributes.
const HTML_INJECTIONS: &str = r##"
((script_element (start_tag) @_tag (raw_text) @injection.content)
 (#not-match? @_tag "type\s*=\s*[\"']?(importmap|application/(ld\+)?json|text/(x-)?template|text/html)")
 (#set! injection.language "javascript"))
((script_element (start_tag) @_tag (raw_text) @injection.content)
 (#match? @_tag "type\s*=\s*[\"']?(importmap|application/(ld\+)?json)")
 (#set! injection.language "json"))
((style_element (raw_text) @injection.content) (#set! injection.language "css"))
((attribute (attribute_name) @_a (quoted_attribute_value (attribute_value) @injection.content))
 (#eq? @_a "style")
 (#set! injection.language "css"))
"##;

/// Vue single-file components: script and style blocks in the language
/// their `lang` names (JavaScript / CSS without one), template
/// interpolations and directive values as TypeScript.
const VUE_INJECTIONS: &str = r##"
((script_element (start_tag) @_tag (raw_text) @injection.content)
 (#not-match? @_tag "\slang\s*=")
 (#set! injection.language "javascript"))
(script_element
  (start_tag (attribute (attribute_name) @_a (quoted_attribute_value (attribute_value) @injection.language)))
  (raw_text) @injection.content
  (#eq? @_a "lang"))
((style_element (start_tag) @_tag (raw_text) @injection.content)
 (#not-match? @_tag "\slang\s*=")
 (#set! injection.language "css"))
(style_element
  (start_tag (attribute (attribute_name) @_a (quoted_attribute_value (attribute_value) @injection.language)))
  (raw_text) @injection.content
  (#eq? @_a "lang"))
((interpolation (raw_text) @injection.content) (#set! injection.language "typescript"))
((directive_attribute (quoted_attribute_value (attribute_value) @injection.content)) (#set! injection.language "typescript"))
"##;

/// Svelte: script/style blocks by `lang`, `{expressions}` as TypeScript.
const SVELTE_INJECTIONS: &str = r##"
((script_element (start_tag) @_tag (raw_text) @injection.content)
 (#not-match? @_tag "\slang\s*=")
 (#set! injection.language "javascript"))
(script_element
  (start_tag (attribute (attribute_name) @_a (quoted_attribute_value (attribute_value) @injection.language)))
  (raw_text) @injection.content
  (#eq? @_a "lang"))
((style_element (start_tag) @_tag (raw_text) @injection.content)
 (#not-match? @_tag "\slang\s*=")
 (#set! injection.language "css"))
(style_element
  (start_tag (attribute (attribute_name) @_a (quoted_attribute_value (attribute_value) @injection.language)))
  (raw_text) @injection.content
  (#eq? @_a "lang"))
((expression (svelte_raw_text) @injection.content) (#set! injection.language "typescript"))
"##;

/// Tag / attribute colours shared by the HTML-like grammars (the Vue
/// grammar's node names; nvim-treesitter's `html_tags` minus the parts
/// that need its custom predicates).
const VUE_HTML_HIGHLIGHTS: &str = r##"
(tag_name) @tag
(erroneous_end_tag_name) @tag
(comment) @comment
(attribute_name) @attribute
(attribute (quoted_attribute_value) @string)
(attribute_value) @string
(entity) @string.escape
["<" ">" "</" "/>"] @punctuation.bracket
"=" @operator
"##;

const VUE_HIGHLIGHTS: &str = r##"
(interpolation ["{{" "}}"] @punctuation.special)
(directive_name) @keyword
(directive_value) @attribute
(dynamic_directive_inner_value) @variable.parameter
(directive_modifier) @function.method
(directive_attribute (quoted_attribute_value) @punctuation.special)
"##;

const SVELTE_HIGHLIGHTS: &str = r##"
["as" "key" "html" "snippet" "render" "const" "if" "else" "then" "each" "await" "catch" "debug"] @keyword
["{" "}"] @punctuation.bracket
["#" ":" "/" "@"] @punctuation.delimiter
"##;

fn build_config(lang: Lang) -> Option<LangConfig> {
    let (highlights, injections): (String, &str) = match lang {
        Lang::Rust => (tree_sitter_rust::HIGHLIGHTS_QUERY.to_string(), tree_sitter_rust::INJECTIONS_QUERY),
        Lang::Js => (
            format!("{}\n{}", tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_javascript::JSX_HIGHLIGHT_QUERY),
            "",
        ),
        Lang::Ts => (
            format!("{}\n{}", tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_typescript::HIGHLIGHTS_QUERY),
            "",
        ),
        Lang::Tsx => (
            format!(
                "{}\n{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY
            ),
            "",
        ),
        Lang::Python => (tree_sitter_python::HIGHLIGHTS_QUERY.to_string(), ""),
        Lang::Json => (tree_sitter_json::HIGHLIGHTS_QUERY.to_string(), ""),
        Lang::Go => (tree_sitter_go::HIGHLIGHTS_QUERY.to_string(), ""),
        Lang::C => (tree_sitter_c::HIGHLIGHT_QUERY.to_string(), ""),
        // The C++ query only adds to C's (like nvim-treesitter's `inherits: c`);
        // C++ patterns come last so they win where both match.
        Lang::Cpp => (format!("{}\n{}", tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_cpp::HIGHLIGHT_QUERY), ""),
        Lang::Dart => (tree_sitter_dart::HIGHLIGHTS_QUERY.to_string(), ""),
        Lang::Css => (tree_sitter_css::HIGHLIGHTS_QUERY.to_string(), ""),
        Lang::Scss => (tree_sitter_scss::HIGHLIGHTS_QUERY.to_string(), ""),
        Lang::Less => (tree_sitter_less::HIGHLIGHTS_QUERY.to_string(), ""),
        Lang::Html | Lang::Astro => (tree_sitter_html::HIGHLIGHTS_QUERY.to_string(), HTML_INJECTIONS),
        Lang::Vue => (format!("{}\n{}", VUE_HTML_HIGHLIGHTS, VUE_HIGHLIGHTS), VUE_INJECTIONS),
        Lang::Svelte => (format!("{}\n{}", tree_sitter_html::HIGHLIGHTS_QUERY, SVELTE_HIGHLIGHTS), SVELTE_INJECTIONS),
        Lang::Bash => (tree_sitter_bash::HIGHLIGHT_QUERY.to_string(), ""),
        Lang::Markdown => (tree_sitter_md::HIGHLIGHT_QUERY_BLOCK.to_string(), tree_sitter_md::INJECTION_QUERY_BLOCK),
        Lang::MarkdownInline => (tree_sitter_md::HIGHLIGHT_QUERY_INLINE.to_string(), ""),
        Lang::Yaml => (tree_sitter_yaml::HIGHLIGHTS_QUERY.to_string(), ""),
        Lang::Toml => (tree_sitter_toml_ng::HIGHLIGHTS_QUERY.to_string(), ""),
    };
    let language = language_for(lang);
    // A bare `(identifier) @variable` catch-all at the top of a query
    // (Python, C — written for highlighters where later patterns win) would
    // paint over every function, class and constant here, where the
    // earliest pattern for a node wins. Plain variables are drawn in the
    // default colour anyway.
    let highlights = strip_catch_all_variables(&highlights);
    let highlights = match Query::new(&language, &highlights) {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!("syntax: failed to build {lang:?} highlight query: {e}");
            return None;
        }
    };
    let kinds = highlights.capture_names().iter().map(|n| kind_for_capture(n)).collect();
    let injections = if injections.is_empty() { None } else { Query::new(&language, injections).ok() };
    Some(LangConfig { language, highlights, kinds, injections })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every grammar's query must build and produce at least one styled span
    /// on representative source.
    #[test]
    fn all_grammars_build_and_highlight() {
        let cases = [
            (Lang::Rust, "fn main() { let x = 1; }"),
            (Lang::Js, "const x = () => 42;"),
            (Lang::Ts, "const x: number = 42;"),
            (Lang::Tsx, "const a = <div>{x}</div>;"),
            (Lang::Python, "def f(x):\n    return x"),
            (Lang::Json, "{\"a\": 1}"),
            (Lang::Go, "func main() { x := 1 }"),
            (Lang::C, "int main() { return 0; }"),
            (Lang::Cpp, "namespace a { class B { public: int f() const { return 1; } }; }"),
            (Lang::Dart, "void main() { final x = 1; print('$x'); }"),
            (Lang::Css, "a { color: red; }"),
            (Lang::Html, "<h1>hi</h1>"),
            (Lang::Bash, "echo $HOME"),
            (Lang::Markdown, "# Title\n\nSome text.\n"),
            (Lang::MarkdownInline, "some **bold** and `code`"),
            (Lang::Yaml, "name: ci\non: [push]\n"),
            (Lang::Toml, "[package]\nname = \"x\"\n"),
        ];
        let mut hl = SyntaxHighlighter::new();
        for (lang, src) in cases {
            assert!(build_config(lang).is_some(), "{lang:?} config failed to build");
            let lines = hl.highlight_lines(lang, src);
            let total: usize = lines.iter().map(|l| l.len()).sum();
            assert!(total > 0, "{lang:?} produced no spans for {src:?}");
        }
    }

    #[test]
    fn web_queries_compile() {
        for (lang, q, inj) in [
            (Lang::Vue, format!("{}\n{}", VUE_HTML_HIGHLIGHTS, VUE_HIGHLIGHTS), VUE_INJECTIONS),
            (Lang::Svelte, format!("{}\n{}", tree_sitter_html::HIGHLIGHTS_QUERY, SVELTE_HIGHLIGHTS), SVELTE_INJECTIONS),
            (Lang::Html, tree_sitter_html::HIGHLIGHTS_QUERY.to_string(), HTML_INJECTIONS),
            (Lang::Scss, tree_sitter_scss::HIGHLIGHTS_QUERY.to_string(), ""),
            (Lang::Less, tree_sitter_less::HIGHLIGHTS_QUERY.to_string(), ""),
        ] {
            let l = language_for(lang);
            if let Err(e) = Query::new(&l, &strip_catch_all_variables(&q)) {
                panic!("{lang:?} highlights: {e}");
            }
            if !inj.is_empty() {
                if let Err(e) = Query::new(&l, inj) {
                    panic!("{lang:?} injections: {e}");
                }
            }
        }
    }

    #[test]
    fn web_grammars_build_and_highlight() {
        let cases = [
            (Lang::Scss, "$c: red;\n.a { &:hover { color: $c; } @include m; }"),
            (Lang::Less, "@c: red;\n.a { .b; color: @c; }"),
            (Lang::Vue, "<template><div :id=\"x\">{{ msg }}</div></template>\n<script setup lang=\"ts\">\nconst msg: string = 'hi'\n</script>\n<style scoped>\n.a { color: red; }\n</style>\n"),
            (Lang::Svelte, "<script lang=\"ts\">\nlet n: number = 1;\n</script>\n{#if n > 0}<p>{n}</p>{/if}\n<style>p { color: red; }</style>\n"),
            (Lang::Astro, "---\nconst title: string = 'x';\n---\n<h1 class=\"t\">{title}</h1>\n"),
        ];
        let mut hl = SyntaxHighlighter::new();
        for (lang, src) in cases {
            assert!(build_config(lang).is_some(), "{lang:?} config failed to build");
            let lines = hl.highlight_lines(lang, src);
            let total: usize = lines.iter().map(|l| l.len()).sum();
            assert!(total > 0, "{lang:?} produced no spans");
        }
    }

    #[test]
    fn vue_and_svelte_blocks_use_their_lang() {
        let src = "<template>\n  <p>{{ count }}</p>\n</template>\n<script setup lang=\"ts\">\nconst count: number = 1\n</script>\n";
        let mut hl = SyntaxHighlighter::new();
        let lines = hl.highlight_lines(Lang::Vue, src);
        assert_eq!(kind_at(&lines, 1, 3), Some("tag"), "template tag: {:?}", lines[1]);
        assert_eq!(kind_at(&lines, 4, 0), Some("keyword"), "`const` in the TS block: {:?}", lines[4]);
        assert!(kind_at(&lines, 4, 15).is_some_and(|k| k.starts_with("type")), "`number` type: {:?}", lines[4]);
        let sv = "<script lang=\"ts\">\nlet n: number = 1;\n</script>\n<p>{n}</p>\n";
        let lines = hl.highlight_lines(Lang::Svelte, sv);
        assert_eq!(kind_at(&lines, 1, 0), Some("keyword"), "svelte script: {:?}", lines[1]);
        assert!(kind_at(&lines, 1, 7).is_some_and(|k| k.starts_with("type")), "svelte TS type: {:?}", lines[1]);
    }

    #[test]
    fn astro_frontmatter_is_typescript() {
        let src = "---\nimport Layout from '../layouts/Layout.astro';\nconst n: number = 1;\n---\n<Layout><p>hi</p></Layout>\n";
        assert!(astro_frontmatter(src).is_some());
        let mut hl = SyntaxHighlighter::new();
        let lines = hl.highlight_lines(Lang::Astro, src);
        assert_eq!(kind_at(&lines, 1, 0), Some("keyword"), "import: {:?}", lines[1]);
        assert_eq!(kind_at(&lines, 2, 0), Some("keyword"), "const: {:?}", lines[2]);
        assert_eq!(kind_at(&lines, 4, 1), Some("tag"), "template tag: {:?}", lines[4]);
        assert_eq!(embedded_at(Lang::Astro, src, 10), Lang::Ts);
    }

    #[test]
    fn python_and_c_definitions_are_not_plain_variables() {
        let mut hl = SyntaxHighlighter::new();
        let lines = hl.highlight_lines(Lang::Python, "def compute(x):\n    return helper(x)\nclass Widget:\n    pass\n");
        assert!(kind_at(&lines, 0, 4).is_some_and(|k| k.starts_with("function")), "def name: {:?}", lines[0]);
        assert!(kind_at(&lines, 1, 11).is_some_and(|k| k.starts_with("function")), "call: {:?}", lines[1]);
        assert!(kind_at(&lines, 2, 6).is_some_and(|k| k == "type" || k == "constructor"), "class: {:?}", lines[2]);
        let lines = hl.highlight_lines(Lang::C, "int compute(int x) { return helper(x); }\n");
        assert!(kind_at(&lines, 0, 4).is_some_and(|k| k.starts_with("function")), "C fn: {:?}", lines[0]);
        let lines = hl.highlight_lines(Lang::Cpp, "int Foo::compute() { return std::helper(1); }\n");
        assert!(lines[0].iter().any(|s| HIGHLIGHT_NAMES[s.kind as usize].starts_with("function")), "C++ fn: {:?}", lines[0]);
    }

    #[test]
    fn comment_style_follows_the_embedded_language() {
        let vue = "<template>\n  <p>x</p>\n</template>\n<script>\nconst a = 1\n</script>\n<style>\n.a {}\n</style>\n";
        let at = |line: usize| vue.lines().take(line).map(|l| l.chars().count() + 1).sum::<usize>() + 2;
        assert_eq!(comment_style_at(Lang::Vue, vue, at(1)).unwrap().block.0, "<!-- ");
        assert_eq!(comment_style_at(Lang::Vue, vue, at(4)).unwrap().line, Some("//"));
        let css = comment_style_at(Lang::Vue, vue, at(7)).unwrap();
        assert_eq!((css.line, css.block.0), (None, "/* "));
        let jsx = "const A = () => (\n  <div>\n    <p>hi</p>\n  </div>\n);\n";
        let off = jsx.find("<p>").unwrap();
        assert_eq!(comment_style_at(Lang::Tsx, jsx, off).unwrap().block.0, "{/* ");
        assert_eq!(comment_style_at(Lang::Tsx, jsx, 2).unwrap().line, Some("//"));
        assert_eq!(comment_style_at(Lang::Css, "a{}", 0).unwrap().line, None);
    }

    #[test]
    fn jsx_tags_close_but_comparisons_do_not() {
        let close = |src: &str| jsx_close_tag(Lang::Tsx, src, src.chars().count());
        assert_eq!(close("const a = () => <div className=\"x\">").as_deref(), Some("div"));
        assert_eq!(close("function A() {\n  return (\n    <section>").as_deref(), Some("section"));
        assert_eq!(close("const a = <>").as_deref(), Some(""));
        assert_eq!(close("if (a < b && c >"), None);
        assert_eq!(close("const a = <br />"), None);
        assert_eq!(close("let x: Array<string>"), None);
    }

    #[test]
    fn markdown_injects_inline_and_fenced_code() {
        let src = "# Head\n\nA **bold** word and `code`.\n\n```rust\nfn main() {}\n```\n";
        let mut hl = SyntaxHighlighter::new();
        let lines = hl.highlight_lines(Lang::Markdown, src);
        assert_eq!(kind_at(&lines, 0, 2), Some("keyword"), "heading");
        assert_eq!(kind_at(&lines, 2, 4), Some("constant"), "bold via inline injection: {:?}", lines[2]);
        assert_eq!(kind_at(&lines, 5, 0), Some("keyword"), "rust `fn` inside the fence: {:?}", lines[5]);
    }

    #[test]
    fn rust_keyword_is_styled_on_correct_line() {
        let mut hl = SyntaxHighlighter::new();
        let lines = hl.highlight_lines(Lang::Rust, "let y = 2;\nfn g() {}");
        assert!(lines.len() >= 2);
        assert!(
            lines[1].iter().any(|s| s.start == 0 && s.end == 2),
            "expected a span covering `fn` on line 1, got {:?}",
            lines[1].iter().map(|s| (s.start, s.end, s.kind)).collect::<Vec<_>>()
        );
    }

    fn kind_at(lines: &[Vec<Span>], line: usize, col: u32) -> Option<&'static str> {
        lines[line].iter().find(|s| s.start <= col && col < s.end).map(|s| HIGHLIGHT_NAMES[s.kind as usize])
    }

    #[test]
    fn incremental_edits_match_a_fresh_parse() {
        let v1 = "fn a() {}\nfn b() { let s = \"x\"; }\n";
        let v2 = "fn a() {}\n// note\nfn b() { let s = \"x\"; }\n";
        let v3 = "fn a() {}\n// note\nfn b() { let s = 42; }\n";
        let mut inc = SyntaxHighlighter::new();
        for (ver, src) in [v1, v2, v3].iter().enumerate() {
            assert!(inc.sync("doc", Lang::Rust, ver as u64, || src.to_string()));
            let got = inc.highlight_range(0..10);
            let mut fresh = SyntaxHighlighter::new();
            let want = fresh.highlight_lines(Lang::Rust, src);
            let fmt = |v: &[Vec<Span>]| v.iter().map(|l| l.iter().map(|s| (s.start, s.end, s.kind)).collect::<Vec<_>>()).collect::<Vec<_>>();
            assert_eq!(fmt(&got), fmt(&want[..got.len()]), "version {ver}");
        }
        let lines = inc.highlight_range(0..3);
        assert_eq!(kind_at(&lines, 1, 0), Some("comment"));
        assert!(matches!(kind_at(&lines, 2, 17), Some("number") | Some("constant.builtin")));
    }

    #[test]
    fn over_budget_parse_finishes_in_background_and_matches_fresh_parse() {
        let base: String = (0..1500).map(|i| format!("pub fn f{i}(a: &str) -> usize {{ let n = a.len() + {i}; match n {{ 0 => 1, _ => n }} }}\n\n")).collect();
        let mut hl = SyntaxHighlighter::new();
        assert!(hl.sync("doc", Lang::Rust, 1, || base.clone()));
        // Top-level garbage in the middle: error recovery is expensive.
        let mid = base.len() / 2;
        let mid = base[..mid].rfind('\n').unwrap() + 1;
        let mut cur = base.clone();
        let mut v = 1;
        let mut went_bg = false;
        for ch in "impl xx for <<yy where {{".chars() {
            cur.insert(mid + (cur.len() - base.len()), ch);
            v += 1;
            let c = cur.clone();
            assert!(hl.sync("doc", Lang::Rust, v, move || c));
            went_bg |= hl.bg_busy;
        }
        assert!(went_bg, "expected at least one parse over the UI-thread budget");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while hl.doc.as_ref().unwrap().stale || hl.bg_busy {
            assert!(std::time::Instant::now() < deadline, "background parse never finished");
            std::thread::sleep(std::time::Duration::from_millis(5));
            let c = cur.clone();
            hl.sync("doc", Lang::Rust, v, move || c);
        }
        let lines = cur.lines().count();
        let got = hl.highlight_range(0..lines);
        let mut fresh = SyntaxHighlighter::new();
        fresh.sync("doc", Lang::Rust, 1, || cur.clone());
        assert_eq!(got, fresh.highlight_range(0..lines));
    }

    /// Random edits fed incrementally from a rope (as the editor does) must
    /// give the same colours, tree and scopes as parsing each version afresh:
    /// multi-byte text, CRLF, lone CR / form feed / U+2028 (rows counted by
    /// hand), block comments opened and closed above code.
    #[test]
    fn rope_incremental_edits_match_fresh_parse_randomized() {
        let pieces = ["/* ", " */", "\n", "\r\n", "\r", "\u{c}", "\u{2028}", "é", "日本", "fn x() {}\n", "{", "}", "\"", "let a = 1;", " ", "//", "impl A {\n    fn b(&self) {}\n}\n"];
        for (lang, base) in [
            (Lang::Rust, (0..40).map(|i| format!("/// doc {i} ü\npub fn f{i}(a: &str) -> usize {{\n    let s = \"é{i}\"; // c\n    a.len() + {i}\n}}\n\n")).collect::<String>()),
            (Lang::Ts, (0..40).map(|i| format!("export function g{i}(x: string): number {{\n  return x.length + {i}; // 日本\n}}\n")).collect::<String>()),
        ] {
            let mut seed: u64 = 99 + base.len() as u64;
            let mut rnd = |m: usize| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as usize % m.max(1)
            };
            let mut text = base.clone();
            let mut rope = Rope::from_str(&text);
            let mut inc = SyntaxHighlighter::new();
            let fmt = |v: &[Vec<Span>]| v.iter().map(|l| l.iter().map(|s| (s.start, s.end, s.kind)).collect::<Vec<_>>()).collect::<Vec<_>>();
            for v in 0..120u64 {
                // One or two edits per version (a keystroke, a paste, a cut).
                for _ in 0..1 + rnd(2) {
                    let n = rope.len_chars();
                    let a = rnd(n + 1);
                    let b = (a + rnd(4)).min(n);
                    rope.remove(a..b);
                    if rnd(3) > 0 {
                        rope.insert(a, pieces[rnd(pieces.len())]);
                    }
                }
                text = rope.to_string();
                let r = rope.clone();
                assert!(inc.sync_rope("doc", lang, v + 1, move || r));
                // Wait out any background parse, as the editor would.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
                while inc.bg_busy || inc.doc.as_ref().is_some_and(|d| d.stale) {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    let r = rope.clone();
                    inc.sync_rope("doc", lang, v + 1, move || r);
                }
                let mut fresh = SyntaxHighlighter::new();
                let t = text.clone();
                assert!(fresh.sync("doc", lang, 1, move || t));
                {
                    let (ia, fa) = (inc.doc.as_ref().unwrap(), fresh.doc.as_ref().unwrap());
                    assert_eq!(ia.tree.root_node().to_sexp(), fa.tree.root_node().to_sexp(), "tree differs at version {v}: {text:?}");
                }
                let lines = rope.len_lines();
                assert_eq!(fmt(&inc.highlight_range(0..lines)), fmt(&fresh.highlight_range(0..lines)), "colours differ at version {v}");
                // Rows (scopes) agree with a fresh parse, odd breaks or not.
                for l in [0, lines / 3, lines / 2, lines.saturating_sub(2)] {
                    assert_eq!(inc.scopes_at(l), fresh.scopes_at(l), "scopes differ at version {v} line {l}");
                }
                let (ia, fa) = (inc.doc.as_ref().unwrap(), fresh.doc.as_ref().unwrap());
                let mut stack = vec![ia.tree.root_node()];
                let mut fstack = vec![fa.tree.root_node()];
                while let (Some(x), Some(y)) = (stack.pop(), fstack.pop()) {
                    assert_eq!((x.start_position(), x.end_position()), (y.start_position(), y.end_position()), "points differ at version {v}");
                    let mut c = x.walk();
                    stack.extend(x.children(&mut c));
                    let mut c = y.walk();
                    fstack.extend(y.children(&mut c));
                }
            }
        }
    }

    #[test]
    fn first_parse_of_a_large_file_runs_in_the_background() {
        let src: String = (0..20000).map(|i| format!("pub fn f{i}(a: &str) -> usize {{ a.len() + {i} }}\n")).collect();
        let mut hl = SyntaxHighlighter::new();
        let woke = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let w = woke.clone();
        hl.set_waker(std::sync::Arc::new(move || w.store(true, std::sync::atomic::Ordering::SeqCst)));
        let rope = Rope::from_str(&src);
        let r = rope.clone();
        assert!(!hl.sync_rope("big", Lang::Rust, 1, move || r), "a 20,000-line first parse should not fit the frame budget");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let r = rope.clone();
            if hl.sync_rope("big", Lang::Rust, 1, move || r) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "first parse never landed");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(woke.load(std::sync::atomic::Ordering::SeqCst));
        let lines = hl.highlight_range(19990..19992);
        assert_eq!(kind_at(&lines, 0, 0), Some("keyword"));
    }

    #[test]
    fn the_same_text_under_another_version_is_not_parsed_again() {
        // Two views of one file (panes) sync their own buffer versions in
        // turn: the same text must not start a parse (and its redraw) each time.
        let src: String = (0..20000).map(|i| format!("pub fn f{i}(a: &str) -> usize {{ a.len() + {i} }}\n")).collect();
        let rope = Rope::from_str(&src);
        let mut hl = SyntaxHighlighter::new();
        let r = rope.clone();
        assert!(hl.sync_rope("twin", Lang::Rust, 7, move || r));
        let generation = hl.generation();
        for v in [3, 7, 3, 7] {
            let r = rope.clone();
            assert!(hl.sync_rope("twin", Lang::Rust, v, move || r));
            assert!(!hl.bg_busy, "no background parse for version {v}");
            assert_eq!(hl.generation(), generation);
            assert_eq!(hl.rebased(), Some(v), "the colours made for the other version hold");
        }
        assert_eq!(kind_at(&hl.highlight_range(19998..19999), 0, 0), Some("keyword"));
    }

    #[test]
    fn very_long_lines_are_coloured_only_at_their_start() {
        let long: String = (0..12_000).map(|i| format!("f{i}(1);")).collect();
        let src = format!("let a = 1;\n{long}\nlet b = 2;\n{long}\nlet c = 3;\n");
        let mut hl = SyntaxHighlighter::new();
        assert!(hl.sync("doc", Lang::Js, 1, || src.clone()));
        let lines = hl.highlight_range(0..5);
        assert_eq!(lines.len(), 5);
        for l in [0, 2, 4] {
            assert_eq!(kind_at(&lines, l, 0), Some("keyword"), "line {l}");
        }
        assert!(!lines[1].is_empty());
        assert!(lines[1].iter().all(|s| s.end as usize <= MAX_HL_LINE_BYTES), "colours past the cap");
        // The capped start is coloured as it would be on its own.
        assert_eq!(kind_at(&lines, 1, 0), kind_at(&lines, 3, 0));
        // A window of normal lines next to it is unaffected.
        assert_eq!(hl.highlight_range(2..3)[0], lines[2]);
    }

    #[test]
    fn window_is_relative_to_requested_start() {
        let src: String = (0..200).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let mut hl = SyntaxHighlighter::new();
        assert!(hl.sync("doc", Lang::Rust, 1, || src.clone()));
        let lines = hl.highlight_range(150..153);
        assert_eq!(lines.len(), 3);
        assert_eq!(kind_at(&lines, 0, 0), Some("keyword"));
    }

    #[test]
    fn rust_macro_bodies_are_injected() {
        let mut hl = SyntaxHighlighter::new();
        let lines = hl.highlight_lines(Lang::Rust, "fn m() { println!(\"{}\", foo.bar()); }");
        // `bar` inside the macro is a method call only via the injection.
        let col = "fn m() { println!(\"{}\", foo.".len() as u32;
        assert!(matches!(kind_at(&lines, 0, col), Some("function.method") | Some("property") | Some("function")), "{:?}", kind_at(&lines, 0, col));
    }

    #[test]
    fn rust_scopes_nest_outermost_first() {
        let src = "mod m {\n    impl Foo {\n        fn bar(&self) {\n            let x = 1;\n        }\n    }\n}\n";
        let mut hl = SyntaxHighlighter::new();
        assert!(hl.sync("d", Lang::Rust, 1, || src.to_string()));
        let labels: Vec<String> = hl.scopes_at(3).into_iter().map(|s| s.label).collect();
        assert_eq!(labels, vec!["mod m", "impl Foo", "fn bar"]);
        // A header line counts as inside its own definition.
        assert_eq!(hl.scopes_at(2).last().map(|s| s.label.clone()), Some("fn bar".into()));
        assert_eq!(hl.line_text(2).as_deref(), Some("        fn bar(&self) {"));
    }

    #[test]
    fn python_and_ts_scope_labels() {
        let mut hl = SyntaxHighlighter::new();
        assert!(hl.sync("p", Lang::Python, 1, || "class A:\n    def f(self):\n        return 1\n".to_string()));
        let l: Vec<String> = hl.scopes_at(2).into_iter().map(|s| s.label).collect();
        assert_eq!(l, vec!["class A", "def f"]);
        assert!(hl.sync("t", Lang::Ts, 1, || "const go = () => {\n  return 1;\n};\n".to_string()));
        let l: Vec<String> = hl.scopes_at(1).into_iter().map(|s| s.label).collect();
        assert_eq!(l, vec!["go"]);
        // The header line of an exported / decorated definition.
        assert!(hl.sync("e", Lang::Ts, 1, || "export class K {\n  m() {\n    return 1;\n  }\n}\n".to_string()));
        let l: Vec<String> = hl.scopes_at(0).into_iter().map(|s| s.label).collect();
        assert_eq!(l, vec!["class K"]);
        assert!(hl.sync("d", Lang::Python, 1, || "@dec\ndef f():\n    return 1\n".to_string()));
        let l: Vec<String> = hl.scopes_at(0).into_iter().map(|s| s.label).collect();
        assert_eq!(l, vec!["def f"]);
    }

    #[test]
    fn cpp_and_dart_scope_labels() {
        let mut hl = SyntaxHighlighter::new();
        let cpp = "namespace app {\nclass Widget {\n  int size() const {\n    return 1;\n  }\n};\n}\n";
        assert!(hl.sync("c", Lang::Cpp, 1, || cpp.to_string()));
        let l: Vec<String> = hl.scopes_at(3).into_iter().map(|s| s.label).collect();
        assert_eq!(l, vec!["namespace app", "class Widget", "size"]);
        let dart = "class Counter {\n  int next() {\n    return 1;\n  }\n}\n";
        assert!(hl.sync("d", Lang::Dart, 1, || dart.to_string()));
        let l: Vec<String> = hl.scopes_at(2).into_iter().map(|s| s.label).collect();
        assert_eq!(l, vec!["class Counter", "next"]);
    }

    #[test]
    fn html_script_is_injected() {
        let mut hl = SyntaxHighlighter::new();
        let lines = hl.highlight_lines(Lang::Html, "<script>\nconst x = 1;\n</script>");
        assert_eq!(kind_at(&lines, 1, 0), Some("keyword"));
    }
}

/// The grammar for `lang`, for one-off parses elsewhere (vim text objects).
pub(crate) fn language(lang: Lang) -> Language {
    language_for(lang)
}

/// The `tree_sitter::Language` for `lang`.
fn language_for(lang: Lang) -> Language {
    match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Js => tree_sitter_javascript::LANGUAGE.into(),
        Lang::Ts => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::Json => tree_sitter_json::LANGUAGE.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::C => tree_sitter_c::LANGUAGE.into(),
        Lang::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        Lang::Dart => tree_sitter_dart::LANGUAGE.into(),
        Lang::Css => tree_sitter_css::LANGUAGE.into(),
        Lang::Scss => tree_sitter_scss::language(),
        Lang::Less => tree_sitter_less::language(),
        Lang::Html | Lang::Astro => tree_sitter_html::LANGUAGE.into(),
        Lang::Vue => tree_sitter_vue_next::LANGUAGE.into(),
        Lang::Svelte => tree_sitter_svelte_ng::LANGUAGE.into(),
        Lang::Bash => tree_sitter_bash::LANGUAGE.into(),
        Lang::Markdown => tree_sitter_md::LANGUAGE.into(),
        Lang::MarkdownInline => tree_sitter_md::INLINE_LANGUAGE.into(),
        Lang::Yaml => tree_sitter_yaml::LANGUAGE.into(),
        Lang::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
    }
}

fn char_to_byte(source: &str, at: usize) -> usize {
    source.char_indices().nth(at).map(|(b, _)| b).unwrap_or(source.len())
}

/// `lang="ts"` / `lang='scss'` in a start tag's text.
fn lang_attr(tag: &str) -> Option<String> {
    let i = tag.find("lang")?;
    let rest = tag[i + 4..].trim_start().strip_prefix('=')?.trim_start();
    let q = rest.chars().next()?;
    let v = if q == '"' || q == '\'' { rest[1..].split(q).next()? } else { rest.split(|c: char| c.is_whitespace() || c == '>').next()? };
    Some(v.to_ascii_lowercase())
}

/// The language at char offset `at` of a document in `lang`: the language
/// of a `<script>` / `<style>` block (by its `lang` attribute) or of Astro
/// frontmatter, else `lang` itself.
pub fn embedded_at(lang: Lang, source: &str, at: usize) -> Lang {
    if !matches!(lang, Lang::Html | Lang::Vue | Lang::Svelte | Lang::Astro) {
        return lang;
    }
    let b = char_to_byte(source, at);
    if lang == Lang::Astro {
        if let Some((s, e)) = astro_frontmatter(source) {
            if b >= s && b <= e {
                return Lang::Ts;
            }
        }
    }
    let mut parser = Parser::new();
    if parser.set_language(&language_for(lang)).is_err() {
        return lang;
    }
    let Some(tree) = parser.parse(source, None) else { return lang };
    let mut node = tree.root_node().descendant_for_byte_range(b, b);
    while let Some(n) = node {
        match n.kind() {
            "script_element" | "style_element" => {
                // Only the block's content, not its tags.
                let content = {
                    let mut c = n.walk();
                    let found = n.children(&mut c).find(|x| x.kind() == "raw_text");
                    found
                };
                let inside = content.is_some_and(|c| b >= c.start_byte() && b <= c.end_byte());
                if !inside {
                    return lang;
                }
                let tag = n.child(0).map(|t| node_str(t, source)).unwrap_or("");
                let named = lang_attr(tag);
                return if n.kind() == "script_element" {
                    match named.as_deref() {
                        Some("ts" | "typescript") => Lang::Ts,
                        Some("tsx") => Lang::Tsx,
                        _ => Lang::Js,
                    }
                } else {
                    match named.as_deref() {
                        Some("scss" | "sass") => Lang::Scss,
                        Some("less") => Lang::Less,
                        _ => Lang::Css,
                    }
                };
            }
            "interpolation" | "expression" if lang != Lang::Html => return Lang::Ts,
            _ => {}
        }
        node = n.parent();
    }
    lang
}

/// How to comment code at a spot: the line-comment marker, if the language
/// has one there, and the block-comment pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommentStyle {
    pub line: Option<&'static str>,
    pub block: (&'static str, &'static str),
}

/// The comment style at char offset `at`: `<!-- -->` in markup, `//` in a
/// Vue/Svelte script block, `/* */` in CSS, `{/* */}` among JSX children.
/// `None` for languages without anything special (the caller's default).
pub fn comment_style_at(lang: Lang, source: &str, at: usize) -> Option<CommentStyle> {
    const SLASH: CommentStyle = CommentStyle { line: Some("//"), block: ("/* ", " */") };
    let style = |l: Lang| -> Option<CommentStyle> {
        Some(match l {
            Lang::Html | Lang::Vue | Lang::Svelte | Lang::Astro => CommentStyle { line: None, block: ("<!-- ", " -->") },
            Lang::Css => CommentStyle { line: None, block: ("/* ", " */") },
            Lang::Scss | Lang::Less => SLASH,
            Lang::Js | Lang::Ts | Lang::Tsx => SLASH,
            _ => return None,
        })
    };
    match lang {
        Lang::Html | Lang::Vue | Lang::Svelte | Lang::Astro => style(embedded_at(lang, source, at)),
        Lang::Js | Lang::Tsx => {
            let b = char_to_byte(source, at);
            let mut parser = Parser::new();
            parser.set_language(&language_for(lang)).ok()?;
            let tree = parser.parse(source, None)?;
            let mut node = tree.root_node().descendant_for_byte_range(b, b);
            while let Some(n) = node {
                match n.kind() {
                    // A line that starts with a tag nested in other JSX is
                    // a child of it: `{/* */}`. Inside a tag's attributes,
                    // or `{…}`, it is JavaScript.
                    "jsx_opening_element" | "jsx_self_closing_element" | "jsx_closing_element" if n.start_byte() == b => {
                        let el = if n.kind() == "jsx_self_closing_element" { Some(n) } else { n.parent() };
                        let nested = el.and_then(|e| e.parent()).is_some_and(|p| p.kind() == "jsx_element");
                        return Some(if nested { CommentStyle { line: None, block: ("{/* ", " */}") } } else { SLASH });
                    }
                    "jsx_expression" | "jsx_opening_element" | "jsx_self_closing_element" | "jsx_closing_element" => return Some(SLASH),
                    "jsx_element" | "jsx_text" => return Some(CommentStyle { line: None, block: ("{/* ", " */}") }),
                    _ => {}
                }
                node = n.parent();
            }
            Some(SLASH)
        }
        Lang::Css | Lang::Scss | Lang::Less => style(lang),
        _ => None,
    }
}

/// After a `>` typed at char offset `caret - 1` in a JSX file: the name of
/// the element it opens, when that element has no closing tag yet (`""`
/// for a fragment `<>`). `None` for a comparison, a generic, a
/// self-closing or already-closed tag.
pub fn jsx_close_tag(lang: Lang, source: &str, caret: usize) -> Option<String> {
    if !matches!(lang, Lang::Js | Lang::Tsx) {
        return None;
    }
    let b = char_to_byte(source, caret);
    if b == 0 || source.as_bytes().get(b - 1) != Some(&b'>') {
        return None;
    }
    let mut parser = Parser::new();
    parser.set_language(&language_for(lang)).ok()?;
    let tree = parser.parse(source, None)?;
    let mut node = tree.root_node().descendant_for_byte_range(b - 1, b);
    while let Some(n) = node {
        if n.kind() == "jsx_opening_element" && n.end_byte() == b {
            let name = n.child_by_field_name("name").map(|x| node_str(x, source).to_string()).unwrap_or_default();
            let parent = n.parent()?;
            if parent.kind() == "jsx_element" {
                let last = parent.child(parent.child_count().checked_sub(1)?)?;
                if last.kind() == "jsx_closing_element" && !last.is_missing() && last.end_byte() > last.start_byte() {
                    let closing = last.child_by_field_name("name").map(|x| node_str(x, source)).unwrap_or("");
                    if closing == name {
                        return None;
                    }
                }
            }
            return Some(name);
        }
        if matches!(n.kind(), "jsx_self_closing_element" | "jsx_closing_element" | "string" | "template_string" | "comment" | "type_arguments" | "type_parameters") {
            return None;
        }
        node = n.parent();
    }
    // Error recovery often leaves a just-typed, unclosed tag as an ERROR
    // node: accept `<Name …>` when it begins where an expression can.
    let before = &source[..b];
    let name = crate::webdev::html_close_tag(before, false)?;
    let lt = before.rfind('<')?;
    let prev = before[..lt].trim_end();
    let expression_start = prev.ends_with(['(', '{', '>', '=', ',', '?', ':', '[']) || prev.ends_with("return") || prev.ends_with("&&") || prev.ends_with("||") || prev.ends_with("=>");
    let in_error = {
        let mut n = tree.root_node().descendant_for_byte_range(b - 1, b);
        let mut err = false;
        while let Some(x) = n {
            if x.is_error() || x.has_error() {
                err = true;
                break;
            }
            n = x.parent();
        }
        err
    };
    (expression_start && in_error).then_some(name)
}

/// "Select larger syntax node": the char range of the smallest named node
/// that strictly contains `[start, end)` (char offsets), or the whole
/// document. `None` if parsing failed.
pub fn enclosing_node_range(lang: Lang, source: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language_for(lang)).ok()?;
    let tree = parser.parse(source, None)?;
    // char → byte.
    let mut char_to_byte: Vec<usize> = Vec::with_capacity(source.len() + 1);
    for (bi, _) in source.char_indices() {
        char_to_byte.push(bi);
    }
    char_to_byte.push(source.len());
    let sb = char_to_byte.get(start).copied()?;
    let eb = char_to_byte.get(end).copied()?;
    let root = tree.root_node();
    let mut node = root.descendant_for_byte_range(sb, eb)?;
    // Walk up until the node strictly contains the range.
    loop {
        let (ns, ne) = (node.start_byte(), node.end_byte());
        let contains = ns <= sb && ne >= eb;
        let strictly_larger = ns < sb || ne > eb;
        if contains && strictly_larger && (node.is_named() || node.parent().is_none()) {
            break;
        }
        match node.parent() {
            Some(p) => node = p,
            None => break,
        }
    }
    let (ns, ne) = (node.start_byte(), node.end_byte());
    // byte → char.
    let to_char = |b: usize| source[..b.min(source.len())].chars().count();
    Some((to_char(ns), to_char(ne)))
}
