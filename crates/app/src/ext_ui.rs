//! The Extensions view: what the sidebar list and the detail sheet show, and
//! everything a click there sets in motion (searching the marketplace,
//! installing, enabling, picking a theme).
//!
//! Network and disk work runs on worker threads and comes back as
//! `UserEvent::Ext`. The view is rebuilt into a flat list of `ExtItem`s
//! (`ExtPanel::items`) whenever its inputs change; the renderer draws that
//! list and click zones refer to its indices, so the two can't drift apart.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::ext::manifest::{Manifest, Support};
use crate::ext::market::{self, Category, Details, Listing};
use crate::ext::{self, Registry};
use crate::ext_compat::{self, Verdict};
use crate::field::{FieldEvent, FieldState};
use crate::{App, Handoff, PickKind, SidebarView, ToastKind, UserEvent};

/// Results asked for per marketplace page.
const PAGE: usize = 30;
/// Rows per section on the landing list, and how many of the most
/// downloaded extensions are looked at to find them.
const LANDING_ROWS: usize = 6;
const LANDING_CANDIDATES: usize = 30;
/// Typing pauses this long before the marketplace is asked.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(280);
/// Simultaneous small downloads (icons, manifests).
const MAX_FETCHES: usize = 6;
/// Icon atlas: cells per side and the pixel size of one cell.
pub const ICON_GRID: u32 = 12;
pub const ICON_CELL: u32 = 80;
/// Cells at the end of the atlas kept for the icons extensions put in the
/// window itself (activity bar, title bar, trees).
pub const SURFACE_SLOTS: u32 = 36;

/// A button on a row or in the detail sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtAct {
    Install,
    Uninstall,
    Enable,
    Disable,
    Update,
    /// Choose one of the extension's colour themes.
    PickTheme,
    /// Choose one of the extension's file icon themes.
    PickIconTheme,
    /// Install one that is known not to work here, having read so.
    InstallAnyway,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowState {
    /// On the marketplace, usable here.
    Available,
    /// On the marketplace, nothing in it is usable here.
    Unsupported,
    /// Its manifest has not arrived yet, so support is unknown.
    Checking,
    Installing,
    Installed { enabled: bool, update: Option<String> },
}

/// One extension as the list shows it.
#[derive(Clone, Debug)]
pub struct ExtRow {
    pub id: String,
    pub title: String,
    pub publisher: String,
    pub description: String,
    pub version: String,
    pub downloads: Option<u64>,
    pub rating: Option<f32>,
    pub verified: bool,
    /// Slot in the icon atlas, once its icon is there.
    pub icon: Option<u16>,
    pub state: RowState,
    /// What it adds ("3 colour themes"), or why it can't be used.
    pub tag: String,
    pub support: Option<Support>,
    /// Installed, with code: how it is doing in the extension host
    /// ("Running", "Could not start: …"). Empty otherwise.
    pub note: String,
    /// How well it is known to work here (`ext_compat.rs`).
    pub verdict: Option<Verdict>,
}

#[derive(Clone, Debug)]
pub enum ExtItem {
    /// Section heading; `more` shows a "See all" link to that category.
    Header { title: String, more: Option<Category> },
    Row(ExtRow),
    /// A line of plain text (empty state, error).
    Note { text: String, error: bool },
    /// "Load more results".
    More,
}

/// The sheet shown for one extension.
#[derive(Clone, Debug, Default)]
pub struct Detail {
    pub id: String,
    pub listing: Option<Listing>,
    pub details: Option<Details>,
    /// Its manifest: from disk when installed, else from the marketplace.
    pub manifest: Option<Manifest>,
    /// README as Markdown, cleaned of HTML and images.
    pub readme: Option<String>,
    pub readme_failed: bool,
    pub error: Option<String>,
    /// First README row shown.
    pub scroll: usize,
}

/// Something small to download.
#[derive(Clone, Debug)]
enum Fetch {
    Icon { id: String, url: String },
    Manifest { id: String, version: String, url: String },
}

#[derive(Clone, Debug)]
pub enum ExtEvent {
    /// A marketplace page arrived. `section` is set for a landing section.
    Search { seq: u64, section: Option<Category>, append: bool, result: Result<(Vec<Listing>, u64), String> },
    Icon { id: String, image: Handoff<Option<(u32, u32, Vec<u8>)>> },
    Manifest { id: String, manifest: Option<Manifest> },
    Details { id: String, result: Result<Details, String> },
    Readme { id: String, text: Option<String> },
    Installed { id: String, title: String, result: Result<PathBuf, String> },
}

pub struct ExtPanel {
    pub query: String,
    pub field: FieldState,
    /// The search box has the keyboard.
    pub focused: bool,
    pub category: Category,
    /// Marketplace results for the current query / category.
    results: Vec<Listing>,
    total: u64,
    /// Landing page: most-downloaded per category.
    sections: Vec<(Category, Vec<Listing>)>,
    pub loading: bool,
    error: Option<String>,
    /// Bumped per search; answers to older ones are dropped.
    seq: u64,
    search_due: Option<Instant>,
    loaded: bool,
    /// The list as drawn (see the module docs), and its first visible item.
    pub items: Vec<ExtItem>,
    pub scroll: usize,
    installing: HashSet<String>,
    /// How each extension with code is doing in the extension host: a
    /// short note for its row ("Running", "Could not start: …").
    pub host_notes: HashMap<String, String>,
    /// Icon atlas slots by extension id (`None` = it has no usable icon).
    icons: HashMap<String, Option<u16>>,
    next_slot: u16,
    /// Manifests of marketplace extensions, to say what works before
    /// anything is installed (`None` = could not be fetched).
    manifests: HashMap<String, Option<Manifest>>,
    queue: VecDeque<Fetch>,
    queued: HashSet<String>,
    in_flight: usize,
    pub detail: Option<Detail>,
    /// Marketplace versions of installed extensions (for "Update").
    latest: HashMap<String, String>,
}

impl Default for ExtPanel {
    fn default() -> Self {
        Self {
            query: String::new(),
            field: FieldState::default(),
            focused: false,
            category: Category::All,
            results: Vec::new(),
            total: 0,
            sections: Vec::new(),
            loading: false,
            error: None,
            seq: 0,
            search_due: None,
            loaded: false,
            items: Vec::new(),
            scroll: 0,
            installing: HashSet::new(),
            host_notes: HashMap::new(),
            icons: HashMap::new(),
            next_slot: 0,
            manifests: HashMap::new(),
            queue: VecDeque::new(),
            queued: HashSet::new(),
            in_flight: 0,
            detail: None,
            latest: HashMap::new(),
        }
    }
}

/// Does an installed extension belong under `cat`?
fn in_category(m: &Manifest, cat: Category) -> bool {
    match cat {
        Category::All => true,
        Category::Themes => !m.themes.is_empty(),
        Category::Languages => !m.grammars.is_empty() || !m.languages.is_empty(),
        Category::Snippets => !m.snippets.is_empty(),
        Category::IconThemes => !m.icon_themes.is_empty(),
    }
}

/// Why a marketplace extension can't be used, in a few words.
fn unsupported_reason(m: &Manifest) -> String {
    if let Some(known) = builtin_equivalent(&m.id) {
        return format!("Built into ide_2: {known}");
    }
    "Written for the web version of VS Code only".to_string()
}

/// Popular code extensions whose job this editor already does itself, so
/// the list can say that instead of only "can't run".
pub fn builtin_equivalent(id: &str) -> Option<&'static str> {
    Some(match id {
        "ms-python.python" | "ms-pyright.pyright" | "ms-python.debugpy" | "charliermarsh.ruff" | "ms-python.black-formatter" => "Python (Pyright, debugpy, Ruff)",
        "rust-lang.rust-analyzer" => "Rust (rust-analyzer)",
        "golang.go" => "Go (gopls, Delve)",
        "dart-code.dart-code" | "dart-code.flutter" => "Dart and Flutter",
        "llvm-vs-code-extensions.vscode-clangd" | "ms-vscode.cpptools" | "vadimcn.vscode-lldb" => "C / C++ (clangd, LLDB)",
        "dbaeumer.vscode-eslint" => "ESLint",
        "esbenp.prettier-vscode" | "prettier.prettier-vscode" => "Prettier (format on save)",
        "bradlc.vscode-tailwindcss" => "Tailwind CSS",
        "vue.volar" | "svelte.svelte-vscode" | "astro-build.astro-vscode" => "Vue, Svelte and Astro",
        "eamodio.gitlens" | "mhutchie.git-graph" | "donjayamanne.githistory" => "Git blame, history and diffs",
        "ritwickdey.liveserver" | "ms-vscode.live-server" => "Live Preview",
        "github.copilot" | "github.copilot-chat" | "anthropic.claude-code" => "the assistant panel",
        "vscodevim.vim" | "asvetliakov.vscode-neovim" => "Vim mode",
        "formulahendry.auto-close-tag" | "formulahendry.auto-rename-tag" => "tag auto-close",
        "streetsidesoftware.code-spell-checker" | "usernamehw.errorlens" | "editorconfig.editorconfig" => return None,
        "yzhang.markdown-all-in-one" | "bierner.markdown-preview-github-styles" | "shd101wyy.markdown-preview-enhanced" => "Markdown preview",
        "redhat.vscode-yaml" | "tamasfe.even-better-toml" => "YAML and TOML",
        "ms-vscode.vscode-typescript-next" | "ecmel.vscode-html-css" | "zignd.html-css-class-completion" => "TypeScript, HTML and CSS",
        _ => return None,
    })
}

/// What the detail sheet lists under "In ide_2": each part of the
/// extension, and whether it works here.
pub fn provides_lines(m: &Manifest) -> Vec<(bool, String)> {
    let mut out: Vec<(bool, String)> = Vec::new();
    let names = |all: Vec<&str>| -> String {
        let shown: Vec<&str> = all.iter().take(6).copied().collect();
        let more = all.len().saturating_sub(shown.len());
        format!("{}{}", shown.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() })
    };
    if !m.themes.is_empty() {
        out.push((true, format!("Colour themes: {}", names(m.themes.iter().map(|t| t.label.as_str()).collect()))));
    }
    if !m.icon_themes.is_empty() {
        out.push((true, format!("File icon themes: {}", names(m.icon_themes.iter().map(|t| t.label.as_str()).collect()))));
    }
    if !m.grammars.is_empty() {
        let langs = m.grammar_languages();
        out.push((true, if langs.is_empty() { "Syntax grammars (used by other languages)".to_string() } else { format!("Syntax highlighting: {}", names(langs.iter().map(|l| l.name.as_str()).collect())) }));
    }
    if !m.snippets.is_empty() {
        let mut langs: Vec<&str> = m.snippets.iter().flat_map(|s| s.languages.iter().map(String::as_str)).collect();
        langs.sort_unstable();
        langs.dedup();
        out.push((true, if langs.is_empty() { "Snippets (all languages)".to_string() } else { format!("Snippets for {}", names(langs)) }));
    }
    if m.main.is_some() {
        out.push((true, "Its code runs in ide_2's extension host (a small JavaScript engine, not Node.js), with the same access to your files and programs as the editor".to_string()));
        let missing = m.unavailable_features();
        for f in &m.code_features {
            if missing.contains(&f.as_str()) {
                out.push((false, format!("{f}: not available in ide_2 yet")));
            } else if f != "Features implemented in code" {
                out.push((true, f.clone()));
            }
        }
    } else {
        for f in &m.code_features {
            out.push((false, format!("{f}: needs code this package only ships for the web")));
        }
    }
    if let Some(known) = builtin_equivalent(&m.id) {
        out.push((true, format!("ide_2 has this built in: {known}")));
    }
    out
}

/// Links shown in the detail sheet: `(label, url)`.
pub fn detail_links(d: &Detail) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let repo = d.details.as_ref().and_then(|x| x.repository.clone()).or_else(|| d.manifest.as_ref().and_then(|m| m.repository.clone()));
    if let Some(r) = repo.filter(|r| r.starts_with("http")) {
        out.push(("Repository".into(), r));
    }
    if let Some(h) = d.details.as_ref().and_then(|x| x.homepage.clone()).filter(|h| h.starts_with("http")) {
        if !out.iter().any(|(_, u)| *u == h) {
            out.push(("Homepage".into(), h));
        }
    }
    let (ns, name) = match (&d.listing, &d.manifest) {
        (Some(l), _) => (l.namespace.clone(), l.name.clone()),
        (None, Some(m)) => (m.publisher.clone(), m.name.clone()),
        _ => return out,
    };
    out.push(("Open VSX page".into(), format!("https://open-vsx.org/extension/{ns}/{name}")));
    out
}

/// URL of a file inside the same published version as `any_file_url`.
fn sibling_file_url(any_file_url: &str, file: &str) -> Option<String> {
    let cut = any_file_url.rfind("/file/")?;
    Some(format!("{}/file/{file}", &any_file_url[..cut]))
}

/// Turn a README into Markdown this app's text layout can show: images,
/// badges and HTML wrappers go, their text stays.
pub fn clean_readme(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_code = false;
    for raw in src.lines() {
        if raw.trim_start().starts_with("```") {
            in_code = !in_code;
            out.push_str(raw);
            out.push('\n');
            continue;
        }
        if in_code {
            out.push_str(raw);
            out.push('\n');
            continue;
        }
        let mut line = String::with_capacity(raw.len());
        let c: Vec<char> = raw.chars().collect();
        let mut i = 0;
        while i < c.len() {
            // `![alt](url)` and `[![alt](img)](link)`: dropped.
            if c[i] == '!' && c.get(i + 1) == Some(&'[') {
                if let Some(close) = c[i..].iter().position(|x| *x == ']').map(|p| p + i) {
                    if c.get(close + 1) == Some(&'(') {
                        if let Some(end) = c[close..].iter().position(|x| *x == ')').map(|p| p + close) {
                            i = end + 1;
                            continue;
                        }
                    }
                }
            }
            // HTML tags: dropped (their text content stays); comments too.
            if c[i] == '<' && c.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == '/' || *n == '!') {
                if let Some(end) = c[i..].iter().position(|x| *x == '>').map(|p| p + i) {
                    let tag: String = c[i + 1..end].iter().collect::<String>().to_lowercase();
                    if tag.starts_with("br") || tag.starts_with("/p") || tag.starts_with("/div") || tag.starts_with("/h") {
                        line.push(' ');
                    }
                    i = end + 1;
                    continue;
                }
            }
            line.push(c[i]);
            i += 1;
        }
        // A link left with no text (it wrapped an image) goes too.
        let mut cleaned = line;
        while let Some(start) = cleaned.find("[](") {
            let Some(end) = cleaned[start..].find(')') else { break };
            cleaned.replace_range(start..start + end + 1, "");
        }
        let t = cleaned.trim_end();
        // Lines that were only badges / wrappers leave nothing behind.
        if t.trim().is_empty() && !raw.trim().is_empty() {
            continue;
        }
        out.push_str(t);
        out.push('\n');
    }
    // HTML entities that are common in READMEs.
    let out = out.replace("&nbsp;", " ").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'");
    // Collapse the runs of blank lines stripping leaves behind.
    let mut collapsed = String::with_capacity(out.len());
    let mut blanks = 0;
    for l in out.lines() {
        if l.trim().is_empty() {
            blanks += 1;
            if blanks > 1 {
                continue;
            }
        } else {
            blanks = 0;
        }
        collapsed.push_str(l);
        collapsed.push('\n');
    }
    collapsed.trim().to_string()
}

impl ExtPanel {
    fn icon_slot(&self, id: &str) -> Option<u16> {
        self.icons.get(id).copied().flatten()
    }

    /// Reserve an atlas cell. When the atlas is full it starts over (rows
    /// off screen re-request their icons when they come back).
    fn take_slot(&mut self) -> u16 {
        if self.next_slot as u32 >= ICON_GRID * ICON_GRID - SURFACE_SLOTS {
            self.next_slot = 0;
            self.icons.retain(|_, v| v.is_none());
        }
        let s = self.next_slot;
        self.next_slot += 1;
        s
    }

    fn installed_row(&self, e: &ext::Installed) -> ExtRow {
        let m = &e.manifest;
        let update = self.latest.get(&m.id).filter(|v| ext::version_cmp(v, &m.version) == std::cmp::Ordering::Greater).cloned();
        let remote = self.results.iter().chain(self.sections.iter().flat_map(|s| s.1.iter())).find(|l| l.id() == m.id);
        ExtRow {
            id: m.id.clone(),
            title: m.display_name.clone(),
            publisher: m.publisher.clone(),
            description: m.description.clone(),
            version: m.version.clone(),
            downloads: remote.map(|l| l.downloads),
            rating: remote.and_then(|l| l.rating),
            verified: remote.is_some_and(|l| l.verified),
            icon: self.icon_slot(&m.id),
            state: if self.installing.contains(&m.id) { RowState::Installing } else { RowState::Installed { enabled: e.enabled, update } },
            tag: m.provides_line(),
            support: Some(m.support()),
            note: self.host_notes.get(&m.id).filter(|_| e.enabled).cloned().unwrap_or_default(),
            verdict: ext_compat::assess(&m.id, Some(m)),
        }
    }

    fn market_row(&self, l: &Listing) -> ExtRow {
        let id = l.id();
        let manifest = self.manifests.get(&id);
        let (state, tag, support) = match manifest {
            _ if self.installing.contains(&id) => (RowState::Installing, String::new(), None),
            Some(Some(m)) if m.has_usable_parts() => (RowState::Available, m.provides_line(), Some(m.support())),
            Some(Some(m)) => (RowState::Unsupported, unsupported_reason(m), Some(Support::None)),
            // Couldn't check: let the install decide (it refuses packages
            // with nothing usable, and says why).
            Some(None) => (RowState::Available, String::new(), None),
            None => (RowState::Checking, String::new(), None),
        };
        let verdict = ext_compat::assess(&id, manifest.and_then(Option::as_ref));
        ExtRow {
            id,
            title: l.display_name.clone(),
            publisher: l.namespace.clone(),
            description: l.description.clone(),
            version: l.version.clone(),
            downloads: Some(l.downloads),
            rating: l.rating,
            verified: l.verified,
            icon: self.icon_slot(&l.id()),
            state,
            tag,
            support,
            note: String::new(),
            verdict,
        }
    }

    /// Rebuild `items` from the current state.
    pub fn rebuild(&mut self, reg: &Registry) {
        let mut items: Vec<ExtItem> = Vec::new();
        let q = self.query.trim().to_lowercase();
        let matches = |m: &Manifest| -> bool {
            q.is_empty() || q.split_whitespace().all(|w| m.display_name.to_lowercase().contains(w) || m.id.contains(w) || m.description.to_lowercase().contains(w))
        };
        let installed: Vec<&ext::Installed> = reg.installed.iter().filter(|e| in_category(&e.manifest, self.category) && matches(&e.manifest)).collect();
        let installed_ids: HashSet<&str> = reg.installed.iter().map(|e| e.manifest.id.as_str()).collect();
        if !installed.is_empty() {
            items.push(ExtItem::Header { title: format!("Installed  {}", installed.len()), more: None });
            items.extend(installed.iter().map(|e| ExtItem::Row(self.installed_row(e))));
        }
        let landing = q.is_empty() && self.category == Category::All;
        if landing {
            if reg.installed.is_empty() && self.sections.is_empty() && !self.loading && self.error.is_none() {
                items.push(ExtItem::Note { text: "Themes, file icons, snippets and language grammars from the Open VSX marketplace.".into(), error: false });
            }
            for (cat, list) in &self.sections {
                let title = match cat {
                    Category::Themes => "Popular themes",
                    Category::IconThemes => "Popular file icon themes",
                    Category::Languages => "Popular languages",
                    Category::Snippets => "Popular snippets",
                    Category::All => "Popular",
                };
                // A landing section lists only what it is about and what
                // works here, the fully working ones first. (The
                // marketplace files icon themes under "Themes" and language
                // servers under "Snippets", so its categories alone don't
                // say.) Rows still being checked are held back rather than
                // shown and then removed.
                let fits = |id: &str| -> Option<bool> {
                    let m = self.manifests.get(id)?.as_ref()?;
                    Some(match cat {
                        Category::Themes => !m.themes.is_empty(),
                        Category::IconThemes => !m.icon_themes.is_empty(),
                        // A language this editor doesn't already highlight.
                        Category::Languages => m.grammar_languages().iter().any(|l| l.extensions.first().is_some_and(|e| crate::syntax::Lang::from_path(std::path::Path::new(&format!("x{e}"))).is_none())),
                        Category::Snippets => !m.snippets.is_empty(),
                        Category::All => m.has_usable_parts(),
                    })
                };
                let mut rows: Vec<ExtRow> = list.iter().filter(|l| !installed_ids.contains(l.id().as_str()) && fits(&l.id()) == Some(true)).map(|l| self.market_row(l)).collect();
                rows.sort_by_key(|r| r.support != Some(Support::Full));
                rows.truncate(LANDING_ROWS);
                if rows.is_empty() {
                    continue;
                }
                items.push(ExtItem::Header { title: title.to_string(), more: Some(*cat) });
                items.extend(rows.into_iter().map(ExtItem::Row));
            }
        } else {
            let rows: Vec<ExtRow> = self.results.iter().filter(|l| !installed_ids.contains(l.id().as_str())).map(|l| self.market_row(l)).collect();
            if !rows.is_empty() {
                let shown = self.results.len() as u64;
                let title = if self.total > shown { format!("Marketplace  {shown} of {}", market::short_count(self.total)) } else { format!("Marketplace  {}", rows.len()) };
                items.push(ExtItem::Header { title, more: None });
                items.extend(rows.into_iter().map(ExtItem::Row));
                if (self.results.len() as u64) < self.total && !self.loading {
                    items.push(ExtItem::More);
                }
            } else if !self.loading && self.error.is_none() && self.loaded && installed.is_empty() {
                items.push(ExtItem::Note { text: "No extensions found.".into(), error: false });
            }
        }
        if self.loading {
            items.push(ExtItem::Note { text: if landing { "Loading the marketplace…".into() } else { "Searching…".into() }, error: false });
        }
        if let Some(e) = &self.error {
            items.push(ExtItem::Note { text: e.clone(), error: true });
        }
        self.items = items;
        self.scroll = self.scroll.min(self.items.len().saturating_sub(1));
    }

    /// The detail sheet's extension as a row (title, state, icon…).
    pub fn detail_row(&self, reg: &Registry) -> Option<ExtRow> {
        let d = self.detail.as_ref()?;
        if let Some(e) = reg.get(&d.id) {
            let mut row = self.installed_row(e);
            if let Some(l) = &d.listing {
                row.downloads = Some(l.downloads);
                row.rating = l.rating;
                row.verified = l.verified;
            }
            return Some(row);
        }
        let l = d.listing.as_ref()?;
        let mut row = self.market_row(l);
        // The sheet fetched the manifest itself; go by that.
        if let Some(m) = &d.manifest {
            if !self.installing.contains(&d.id) {
                row.state = if m.has_usable_parts() { RowState::Available } else { RowState::Unsupported };
                row.tag = if m.has_usable_parts() { m.provides_line() } else { unsupported_reason(m) };
            }
            row.verdict = ext_compat::assess(&d.id, Some(m));
        }
        Some(row)
    }

    /// Listing for `id` from whatever list holds it.
    fn listing(&self, id: &str) -> Option<&Listing> {
        self.results.iter().chain(self.sections.iter().flat_map(|s| s.1.iter())).find(|l| l.id() == id)
    }
}

impl App {
    /// Open the Extensions view (the activity bar icon, or its command).
    pub(crate) fn show_extensions(&mut self) {
        self.show_sidebar_view(SidebarView::Extensions);
        self.ext.focused = true;
        self.search_focused = false;
        self.git_panel.focused = false;
        self.explorer_focused = false;
        self.terminal_focused = false;
        self.chat.focused = false;
        if !self.ext.loaded {
            self.ext_search_now();
        }
        self.ext_refresh_list();
        self.request_redraw();
    }

    /// Rebuild the list, and queue icons / manifests for what it shows.
    pub(crate) fn ext_refresh_list(&mut self) {
        self.ext.rebuild(&self.ext_registry);
        // Installed extensions' icons come from disk.
        let mut local: Vec<(String, PathBuf)> = Vec::new();
        for e in &self.ext_registry.installed {
            if self.ext.icons.contains_key(&e.manifest.id) {
                continue;
            }
            match e.manifest.icon.as_deref().and_then(|p| ext::manifest::resolve_inside(&e.dir, &e.dir, p)) {
                Some(path) => local.push((e.manifest.id.clone(), path)),
                None => {
                    self.ext.icons.insert(e.manifest.id.clone(), None);
                }
            }
        }
        for (id, path) in local {
            // `None` until it arrives, so it is asked for only once.
            self.ext.icons.insert(id.clone(), None);
            let proxy = self.proxy.clone();
            let _ = std::thread::Builder::new().name("ide2-ext-icon".into()).spawn(move || {
                let image = std::fs::read(&path).ok().and_then(|b| crate::imgdecode::decode_icon(&b, ICON_CELL));
                let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Icon { id, image: Handoff::new(image) }));
            });
        }
        // Marketplace rows: icon and manifest, a few at a time.
        let mut manifests: Vec<Fetch> = Vec::new();
        let wanted: Vec<Listing> = self.ext.results.iter().chain(self.ext.sections.iter().flat_map(|s| s.1.iter())).cloned().collect();
        for l in wanted {
            let id = l.id();
            if !self.ext.icons.contains_key(&id) && self.ext.queued.insert(format!("icon:{id}")) {
                match l.icon_url.clone() {
                    Some(url) => self.ext.queue.push_back(Fetch::Icon { id: id.clone(), url }),
                    None => {
                        self.ext.icons.insert(id.clone(), None);
                    }
                }
            }
            if !self.ext.manifests.contains_key(&id) && self.ext_registry.get(&id).is_none() && self.ext.queued.insert(format!("manifest:{id}")) {
                match l.download_url.as_deref().and_then(|u| sibling_file_url(u, "package.json")) {
                    // Ahead of the icons: what a row can do matters more
                    // than its picture.
                    Some(url) => manifests.push(Fetch::Manifest { id: id.clone(), version: l.version.clone(), url }),
                    None => {
                        self.ext.manifests.insert(id.clone(), None);
                    }
                }
            }
        }
        for job in manifests.into_iter().rev() {
            self.ext.queue.push_front(job);
        }
        self.ext_pump();
        self.request_redraw();
    }

    /// Start queued downloads, up to the concurrency limit.
    fn ext_pump(&mut self) {
        while self.ext.in_flight < MAX_FETCHES {
            let Some(job) = self.ext.queue.pop_front() else { break };
            self.ext.in_flight += 1;
            let proxy = self.proxy.clone();
            let cache = crate::settings::config_dir().join("extensions").join("cache");
            let _ = std::thread::Builder::new().name("ide2-ext-fetch".into()).spawn(move || match job {
                Fetch::Icon { id, url } => {
                    // Icons are cached on disk under the URL's own name
                    // (it carries the version).
                    let key: String = url.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' }).collect();
                    let file = cache.join("icons").join(key.chars().rev().take(120).collect::<String>().chars().rev().collect::<String>());
                    let bytes = std::fs::read(&file).ok().or_else(|| {
                        let b = market::fetch_bytes(&url, 2 << 20).ok()?;
                        let _ = std::fs::create_dir_all(file.parent()?);
                        let _ = std::fs::write(&file, &b);
                        Some(b)
                    });
                    let image = bytes.and_then(|b| crate::imgdecode::decode_icon(&b, ICON_CELL));
                    let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Icon { id, image: Handoff::new(image) }));
                }
                Fetch::Manifest { id, version, url } => {
                    // A published version never changes, so its manifest is
                    // kept on disk: the list is instant the next time.
                    let safe = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect::<String>();
                    let file = cache.join("manifests").join(format!("{}@{}.json", safe(&id), safe(&version)));
                    let text = std::fs::read_to_string(&file).ok().or_else(|| {
                        let t = market::fetch_text(&url, 4 << 20).ok()?;
                        if let Some(dir) = file.parent() {
                            let _ = std::fs::create_dir_all(dir);
                        }
                        let _ = std::fs::write(&file, &t);
                        Some(t)
                    });
                    let manifest = text.and_then(|t| Manifest::parse(&t, None).ok());
                    let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Manifest { id, manifest }));
                }
            });
        }
    }

    /// Ask the marketplace for the current query / category now.
    fn ext_search_now(&mut self) {
        self.ext.search_due = None;
        self.ext.seq += 1;
        self.ext.loading = true;
        self.ext.error = None;
        self.ext.loaded = true;
        let seq = self.ext.seq;
        let query = self.ext.query.trim().to_string();
        let category = self.ext.category;
        let spawn = |section: Option<Category>, query: String, cat: Category, size: usize, proxy: winit::event_loop::EventLoopProxy<UserEvent>| {
            let _ = std::thread::Builder::new().name("ide2-ext-search".into()).spawn(move || {
                let result = market::search(&query, cat, 0, size);
                let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Search { seq, section, append: false, result }));
            });
        };
        if query.is_empty() && category == Category::All {
            // Landing: the most used of each kind that works here. More than
            // is shown is fetched, since some will turn out unusable.
            self.ext.sections.clear();
            for cat in [Category::Themes, Category::IconThemes, Category::Languages, Category::Snippets] {
                spawn(Some(cat), String::new(), cat, LANDING_CANDIDATES, self.proxy.clone());
            }
        } else {
            self.ext.results.clear();
            self.ext.total = 0;
            spawn(None, query, category, PAGE, self.proxy.clone());
        }
        self.ext.scroll = 0;
        self.ext_refresh_list();
    }

    /// The next page of the current search.
    pub(crate) fn ext_load_more(&mut self) {
        if self.ext.loading {
            return;
        }
        self.ext.loading = true;
        let (seq, query, category, offset) = (self.ext.seq, self.ext.query.trim().to_string(), self.ext.category, self.ext.results.len());
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-ext-search".into()).spawn(move || {
            let result = market::search(&query, category, offset, PAGE);
            let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Search { seq, section: None, append: true, result }));
        });
        self.ext_refresh_list();
    }

    pub(crate) fn ext_set_category(&mut self, cat: Category) {
        if self.ext.category != cat {
            self.ext.category = cat;
            self.ext_search_now();
        }
    }

    /// A key while the Extensions search box has the keyboard.
    pub(crate) fn ext_key(&mut self, ev: &crate::commands::KeyInput) -> bool {
        match self.ext.field.key(&mut self.ext.query, ev, self.modifiers, false) {
            FieldEvent::Cancel => {
                if self.ext.query.is_empty() {
                    self.ext.focused = false;
                } else {
                    self.ext.query.clear();
                    self.ext_search_now();
                }
            }
            FieldEvent::Submit => self.ext_search_now(),
            FieldEvent::Edited => {
                // Installed matches filter at once; the marketplace is
                // asked when typing pauses.
                self.ext.search_due = Some(Instant::now() + SEARCH_DEBOUNCE);
                self.ext.scroll = 0;
                self.ext_refresh_list();
            }
            FieldEvent::Moved => {}
            FieldEvent::Ignored => return false,
        }
        self.request_redraw();
        true
    }

    /// Debounced search; returns when to wake up for it.
    pub(crate) fn tick_extensions(&mut self, now: Instant) -> Option<Instant> {
        match self.ext.search_due {
            Some(due) if now >= due => {
                self.ext_search_now();
                None
            }
            due => due,
        }
    }

    /// Scroll the list by whole items.
    pub(crate) fn ext_scroll(&mut self, items: i32) {
        let max = self.ext.items.len().saturating_sub(3) as i32;
        self.ext.scroll = (self.ext.scroll as i32 + items).clamp(0, max.max(0)) as usize;
        self.request_redraw();
    }

    pub(crate) fn on_ext_event(&mut self, ev: ExtEvent) {
        match ev {
            ExtEvent::Search { seq, section, append, result } => {
                if seq != self.ext.seq {
                    return;
                }
                match result {
                    Ok((list, total)) => match section {
                        Some(cat) => {
                            self.ext.sections.retain(|s| s.0 != cat);
                            self.ext.sections.push((cat, list));
                            // Keep the sections in a fixed order however
                            // the answers arrive.
                            let order = |c: Category| Category::ALL.iter().position(|x| *x == c).unwrap_or(9);
                            self.ext.sections.sort_by_key(|s| match s.0 {
                                Category::Themes => 0,
                                Category::IconThemes => 1,
                                Category::Languages => 2,
                                Category::Snippets => 3,
                                c => 4 + order(c),
                            });
                            if self.ext.sections.len() >= 4 {
                                self.ext.loading = false;
                            }
                        }
                        None => {
                            if append {
                                let have: HashSet<String> = self.ext.results.iter().map(Listing::id).collect();
                                self.ext.results.extend(list.into_iter().filter(|l| !have.contains(&l.id())));
                            } else {
                                self.ext.results = list;
                            }
                            self.ext.total = total;
                            self.ext.loading = false;
                        }
                    },
                    Err(e) => {
                        self.ext.loading = false;
                        self.ext.error = Some(e);
                    }
                }
                // Marketplace versions of what is installed, for "Update".
                let found: Vec<(String, String)> = self.ext.results.iter().chain(self.ext.sections.iter().flat_map(|s| s.1.iter())).map(|l| (l.id(), l.version.clone())).collect();
                for (id, v) in found {
                    if self.ext_registry.get(&id).is_some() {
                        self.ext.latest.insert(id, v);
                    }
                }
                self.ext_refresh_list();
            }
            ExtEvent::Icon { id, image } => {
                self.ext.in_flight = self.ext.in_flight.saturating_sub(usize::from(self.ext.queued.contains(&format!("icon:{id}"))));
                self.ext.queued.remove(&format!("icon:{id}"));
                let slot = match image.take().flatten() {
                    Some((w, h, rgba)) => {
                        let slot = self.ext.take_slot();
                        if let Some(r) = self.renderer.as_mut() {
                            r.ext_icon_upload(slot, w, h, &rgba);
                        }
                        Some(slot)
                    }
                    None => None,
                };
                self.ext.icons.insert(id, slot);
                self.ext_pump();
                self.ext.rebuild(&self.ext_registry);
                self.request_redraw();
            }
            ExtEvent::Manifest { id, manifest } => {
                self.ext.in_flight = self.ext.in_flight.saturating_sub(1);
                self.ext.queued.remove(&format!("manifest:{id}"));
                if let Some(d) = self.ext.detail.as_mut().filter(|d| d.id == id && d.manifest.is_none()) {
                    d.manifest = manifest.clone();
                }
                self.ext.manifests.insert(id, manifest);
                self.ext_pump();
                self.ext.rebuild(&self.ext_registry);
                self.request_redraw();
            }
            ExtEvent::Details { id, result } => {
                let Some(d) = self.ext.detail.as_mut().filter(|d| d.id == id) else { return };
                match result {
                    Ok(details) => {
                        // README and (if not known yet) the manifest.
                        let proxy = self.proxy.clone();
                        let (readme, manifest_url, rid) = (details.readme_url.clone(), details.manifest_url.clone(), id.clone());
                        let need_manifest = d.manifest.is_none();
                        let _ = std::thread::Builder::new().name("ide2-ext-readme".into()).spawn(move || {
                            if need_manifest {
                                let manifest = manifest_url.and_then(|u| market::fetch_text(&u, 4 << 20).ok()).and_then(|t| Manifest::parse(&t, None).ok());
                                let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Manifest { id: rid.clone(), manifest }));
                            }
                            let text = readme.and_then(|u| market::fetch_text(&u, 1 << 20).ok()).map(|t| clean_readme(&t));
                            let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Readme { id: rid, text }));
                        });
                        if need_manifest {
                            // Balance the `in_flight` decrement its answer makes.
                            self.ext.in_flight += 1;
                        }
                        if self.ext_registry.get(&id).is_some() {
                            self.ext.latest.insert(id.clone(), details.listing.version.clone());
                        }
                        d.listing = Some(details.listing.clone());
                        d.details = Some(details);
                    }
                    Err(e) => {
                        // An installed extension still has everything local.
                        if d.manifest.is_none() {
                            d.error = Some(e);
                        }
                        d.readme_failed = d.readme.is_none();
                    }
                }
                self.ext.rebuild(&self.ext_registry);
                self.request_redraw();
            }
            ExtEvent::Readme { id, text } => {
                if let Some(d) = self.ext.detail.as_mut().filter(|d| d.id == id) {
                    match text.filter(|t| !t.trim().is_empty()) {
                        Some(t) => d.readme = Some(t),
                        None => d.readme_failed = d.readme.is_none(),
                    }
                }
                self.request_redraw();
            }
            ExtEvent::Installed { id, title, result } => {
                self.ext.installing.remove(&id);
                match result.and_then(|dir| self.ext_registry.installed_at(&dir)) {
                    Ok(id) => {
                        // Its icon and manifest are now read from disk.
                        self.ext.icons.remove(&id);
                        let themes: Vec<String> = self.ext_registry.themes().into_iter().filter(|t| t.ext_id == id).map(|t| t.label).collect();
                        let m = self.ext_registry.get(&id).map(|e| e.manifest.clone());
                        if let (Some(d), Some(m)) = (self.ext.detail.as_mut().filter(|d| d.id == id), m.clone()) {
                            d.manifest = Some(m);
                        }
                        let what = m.as_ref().map(Manifest::provides_line).filter(|s| !s.is_empty());
                        self.toast(ToastKind::Success, match what {
                            Some(w) => format!("Installed {title}: {w}"),
                            None => format!("Installed {title}"),
                        });
                        self.ext_contributions_changed();
                        // A theme pack: go straight to choosing one. File
                        // icons have nothing to choose between: use them.
                        let icon_themes: Vec<String> = self.ext_registry.icon_themes().into_iter().filter(|(k, _, _)| k.starts_with(&format!("{id}/"))).map(|t| t.0).collect();
                        if !themes.is_empty() {
                            self.open_theme_picker(Some(&id));
                        } else if let [only] = icon_themes.as_slice() {
                            self.set_icon_theme(only);
                        } else if !icon_themes.is_empty() {
                            self.open_icon_theme_picker(Some(&id));
                        }
                    }
                    Err(e) => self.toast(ToastKind::Error, format!("Could not install {title}: {e}")),
                }
                self.ext_refresh_list();
            }
        }
    }

    /// "Preferences: File Icon Theme": the built-in icons and the icon
    /// themes of enabled extensions (or only `from`'s).
    pub(crate) fn open_icon_theme_picker(&mut self, from: Option<&str>) {
        let mut items: Vec<String> = Vec::new();
        let mut details: Vec<String> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        if from.is_none() {
            items.push("Seti".into());
            details.push("Built in".into());
            keys.push(String::new());
        }
        for (key, label, ext_name) in self.ext_registry.icon_themes() {
            if from.is_some_and(|id| !key.starts_with(&format!("{id}/"))) {
                continue;
            }
            // Two themes may share a label; the picker goes by position.
            items.push(if items.contains(&label) { format!("{label} ({ext_name})") } else { label });
            details.push(ext_name);
            keys.push(key);
        }
        if items.is_empty() {
            return;
        }
        let current = keys.iter().position(|k| k == self.ext_registry.icon_theme()).and_then(|i| items.get(i).cloned());
        self.pick_icon_themes = keys;
        self.open_pick(PickKind::IconTheme, "Select a file icon theme", items, details, current);
    }

    /// Switch the file icon theme (`key` empty = the built-in icons).
    pub(crate) fn set_icon_theme(&mut self, key: &str) {
        self.ext_registry.set_icon_theme(key);
        self.apply_icon_theme();
    }

    /// Hand the chosen icon theme to the renderer (reloading it if needed).
    fn apply_icon_theme(&mut self) {
        let loaded = self.ext_registry.load_icon_theme();
        let theme = match loaded {
            Some(Ok(t)) => Some(t),
            Some(Err(e)) => {
                self.toast(ToastKind::Error, e);
                self.ext_registry.set_icon_theme("");
                None
            }
            None => None,
        };
        if let Some(r) = self.renderer.as_mut() {
            if r.icon_theme_key() != theme.as_ref().map(|t| t.key.as_str()) {
                r.set_icon_theme(theme);
            }
        }
        self.request_redraw();
    }

    /// Installed extensions changed: everything that reads them catches up.
    pub(crate) fn ext_contributions_changed(&mut self) {
        self.apply_icon_theme();
        let (langs, sources) = self.ext_registry.grammar_setup();
        if let Some(r) = self.renderer.as_mut() {
            r.set_grammars(langs, sources);
        }
        // The active theme may have appeared, changed or gone.
        if let Some(r) = self.renderer.as_mut() {
            r.apply_settings(&self.user_settings);
        }
        // Extensions with code start, stop or reload in the host.
        self.host_extensions_changed();
        self.request_redraw();
    }

    /// A row's (or the detail sheet's) button.
    pub(crate) fn ext_act(&mut self, id: &str, act: ExtAct) {
        match act {
            ExtAct::Install | ExtAct::Update | ExtAct::InstallAnyway => {
                if self.ext.installing.contains(id) {
                    return;
                }
                // Known not to work: its page says why, and has the button
                // that installs it all the same.
                let manifest = self.ext.manifests.get(id).and_then(Option::as_ref);
                if act == ExtAct::Install && ext_compat::assess(id, manifest).is_some_and(|v| ext_compat::warn_before_install(&v)) {
                    self.ext_open_detail(id);
                    return;
                }
                // Known to have nothing usable here: say so instead of
                // downloading it to find out.
                if let Some(Some(m)) = self.ext.manifests.get(id) {
                    if !m.has_usable_parts() {
                        self.toast(ToastKind::Error, format!("{} can't be installed: {}.", m.display_name, unsupported_reason(m)));
                        return;
                    }
                }
                let listing = self.ext.listing(id).cloned().or_else(|| self.ext.detail.as_ref().filter(|d| d.id == id).and_then(|d| d.listing.clone()));
                let Some(listing) = listing else {
                    // An update of something not in the current list: look
                    // it up first.
                    self.toast(ToastKind::Error, "Open the extension's page first so its download can be found.");
                    return;
                };
                self.ext.installing.insert(id.to_string());
                let (proxy, root, id, title) = (self.proxy.clone(), self.ext_registry.root().to_path_buf(), id.to_string(), listing.display_name.clone());
                let _ = std::thread::Builder::new().name("ide2-ext-install".into()).spawn(move || {
                    let _ = std::fs::create_dir_all(&root);
                    let result = market::download_and_install(&listing, &root);
                    let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Installed { id, title, result }));
                });
            }
            ExtAct::Uninstall => {
                let Some(e) = self.ext_registry.get(id) else { return };
                let title = e.manifest.display_name.clone();
                self.ext_leave_theme_of(id);
                match self.ext_registry.uninstall(id) {
                    Ok(()) => {
                        self.ext.icons.remove(id);
                        self.ext.latest.remove(id);
                        self.toast(ToastKind::Info, format!("Uninstalled {title}"));
                    }
                    Err(e) => self.toast(ToastKind::Error, e),
                }
                self.ext_contributions_changed();
            }
            ExtAct::Enable | ExtAct::Disable => {
                // A disabled extension's theme stays the chosen one (it
                // shows again when the extension is enabled); the default
                // theme stands in meanwhile.
                let on = act == ExtAct::Enable;
                self.ext_registry.set_enabled(id, on);
                self.ext_contributions_changed();
            }
            ExtAct::PickTheme => self.open_theme_picker(Some(id)),
            ExtAct::PickIconTheme => self.open_icon_theme_picker(Some(id)),
        }
        self.ext_refresh_list();
    }

    /// The active colour theme comes from extension `id`, which is going
    /// away: fall back to the default theme.
    fn ext_leave_theme_of(&mut self, id: &str) {
        let current = self.user_settings.theme.clone();
        if self.ext_registry.themes().iter().any(|t| t.ext_id == id && t.label.eq_ignore_ascii_case(&current)) {
            self.user_settings.theme = crate::settings::Settings::default().theme;
            self.persist_settings();
        }
    }

    /// Show the detail sheet for list item `idx`.
    pub(crate) fn ext_open_item(&mut self, idx: usize) {
        let Some(ExtItem::Row(row)) = self.ext.items.get(idx) else { return };
        let id = row.id.clone();
        self.ext_open_detail(&id);
    }

    pub(crate) fn ext_open_detail(&mut self, id: &str) {
        let listing = self.ext.listing(id).cloned();
        let installed = self.ext_registry.get(id).cloned();
        let manifest = installed.as_ref().map(|e| e.manifest.clone()).or_else(|| self.ext.manifests.get(id).cloned().flatten());
        // An installed extension's README is on disk.
        let readme = installed.as_ref().and_then(|e| {
            std::fs::read_dir(&e.dir).ok()?.flatten().find(|f| f.file_name().to_string_lossy().to_lowercase().starts_with("readme")).and_then(|f| std::fs::read_to_string(f.path()).ok())
        });
        let (ns, name) = match (&listing, &installed) {
            (Some(l), _) => (l.namespace.clone(), l.name.clone()),
            (None, Some(e)) => (e.manifest.publisher.clone(), e.manifest.name.clone()),
            _ => return,
        };
        self.ext.detail = Some(Detail { id: id.to_string(), listing, manifest, readme: readme.map(|t| clean_readme(&t)), ..Default::default() });
        self.ext.focused = false;
        let (proxy, id) = (self.proxy.clone(), id.to_string());
        let _ = std::thread::Builder::new().name("ide2-ext-details".into()).spawn(move || {
            let result = market::details(&ns, &name);
            let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Details { id, result }));
        });
        self.request_redraw();
    }

    pub(crate) fn ext_close_detail(&mut self) {
        self.ext.detail = None;
        self.request_redraw();
    }

    /// "Preferences: Colour Theme": built-in themes and those of enabled
    /// extensions (or only `from`'s), previewed as the selection moves.
    pub(crate) fn open_theme_picker(&mut self, from: Option<&str>) {
        let mut items: Vec<String> = Vec::new();
        let mut details: Vec<String> = Vec::new();
        if from.is_none() {
            for (_, label) in crate::settings::THEMES {
                items.push(label.to_string());
                details.push("Built in".into());
            }
        }
        for t in self.ext_registry.themes().into_iter().filter(|t| from.is_none_or(|id| t.ext_id == id)) {
            details.push(format!("{}{}", t.from, if t.light { " · light" } else { "" }));
            items.push(t.label);
        }
        if items.is_empty() {
            return;
        }
        let current_id = self.user_settings.theme.clone();
        let current = crate::settings::THEMES.iter().find(|(id, _)| *id == current_id).map(|(_, l)| l.to_string()).unwrap_or(current_id);
        let current = items.iter().find(|i| i.eq_ignore_ascii_case(&current)).cloned();
        self.open_pick(PickKind::Theme, "Select a colour theme (↑↓ to preview)", items, details, current);
        self.theme_preview();
    }

    /// The setting value for a theme picker row (built-ins are stored by id).
    fn theme_value_of(label: &str) -> String {
        crate::settings::THEMES.iter().find(|(_, l)| *l == label).map(|(id, _)| id.to_string()).unwrap_or_else(|| label.to_string())
    }

    /// Show the theme under the picker's selection without saving it.
    pub(crate) fn theme_preview(&mut self) {
        let Some(p) = self.palette.as_ref().filter(|p| p.pick == Some(PickKind::Theme)) else { return };
        let Some(label) = p.matches.get(p.selected).and_then(|&i| p.items.get(i)) else { return };
        let theme = crate::theme::Theme::from_name(&Self::theme_value_of(label));
        if let Some(r) = self.renderer.as_mut() {
            r.set_theme(theme);
        }
        self.request_redraw();
    }

    /// A theme was chosen in the picker.
    pub(crate) fn theme_pick(&mut self, label: &str) {
        self.user_settings.theme = Self::theme_value_of(label);
        self.persist_settings();
    }

    /// Language ids the active file goes by: the editor's own and, when an
    /// extension declares the file type, that extension's.
    fn snippet_languages(&self) -> Vec<String> {
        let path = &self.active_file().path;
        let mut out = vec![ide_lsp_client::registry::document_language_id_for_path(path).to_string()];
        if let Some(l) = self.ext_registry.language_for(path) {
            if !out.contains(&l.id) {
                out.push(l.id.clone());
            }
        }
        out
    }

    /// Offer the extension snippets whose prefix could complete the word at
    /// the caret. They join the completion list like one more server's
    /// answer (`server: "snippets"`), so they are ranked, filtered and
    /// accepted exactly like every other item.
    pub(crate) fn offer_snippets(&mut self) {
        if !self.ext_registry.may_have_snippets() {
            return;
        }
        let f = self.active_file();
        if f.is_view() {
            return;
        }
        let (line, start, col) = self.word_start_at_cursor();
        let line_text = f.editor.buffer.line(line).unwrap_or_default();
        let word: String = line_text.chars().skip(start).take(col.saturating_sub(start)).collect();
        let Some(first) = word.chars().next().map(|c| c.to_ascii_lowercase()) else { return };
        let langs = self.snippet_languages();
        let lang_refs: Vec<&str> = langs.iter().map(String::as_str).collect();
        let lists = self.ext_registry.snippets_for(&lang_refs);
        // Everything starting with the word's first letter: the list then
        // stays valid as the word grows or shrinks, and the popup's own
        // filter narrows it.
        let matching: Vec<&crate::ext::snippets::Snippet> = lists
            .iter()
            .flat_map(|l| l.iter())
            .filter(|s| s.prefix.chars().next().is_some_and(|c| c.to_ascii_lowercase() == first))
            .filter(|s| s.scope.is_empty() || s.scope.iter().any(|sc| langs.contains(sc)))
            .take(300)
            .collect();
        if matching.is_empty() {
            if let Some(c) = self.completion.as_mut() {
                c.all.retain(|i| i.server != "snippets");
            }
            return;
        }
        let f = self.active_file();
        let path = (!f.untitled).then(|| f.path.clone());
        let wants = |name: &str| matching.iter().any(|s| s.body.contains(name));
        let style = crate::syntax::Lang::from_path(&f.path).and_then(|lang| {
            let head = f.editor.buffer.selections.primary().head;
            crate::syntax::comment_style_at(lang, &f.editor.buffer.text(), head)
        });
        let ctx = crate::ext::snippets::Context {
            file: path,
            workspace: Some(self.workspace_root.clone()),
            selected_text: String::new(),
            current_line: line_text.trim_end_matches(['\n', '\r']).to_string(),
            current_word: word.clone(),
            line_index: line,
            clipboard: if wants("CLIPBOARD") { crate::clip::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default() } else { String::new() },
            line_comment: style.as_ref().and_then(|s| s.line).unwrap_or("//").to_string(),
            block_comment: style.as_ref().map(|s| (s.block.0.trim().to_string(), s.block.1.trim().to_string())).unwrap_or(("/*".into(), "*/".into())),
            now: crate::ext::snippets::local_now(),
        };
        let items: Vec<crate::lsp::CompletionItem> = matching
            .iter()
            .map(|s| {
                let (insert_text, caret, stops) = crate::lsp::expand_snippet_stops(&crate::ext::snippets::resolve(&s.body, &ctx));
                let mut doc = format!("```\n{insert_text}\n```");
                if !s.description.is_empty() && s.description != s.name {
                    doc = format!("{}\n\n{doc}", s.description);
                }
                crate::lsp::CompletionItem {
                    label: s.prefix.clone(),
                    insert_text,
                    caret,
                    stops,
                    filter_text: s.prefix.clone(),
                    sort_text: s.prefix.to_lowercase(),
                    detail: Some(s.name.clone()),
                    // LSP CompletionItemKind.Snippet
                    kind: 15,
                    replace_start: None,
                    additional_edits: Vec::new(),
                    server: "snippets",
                    raw: None,
                    documentation: Some(doc),
                    command: None,
                }
            })
            .collect();
        let uri = self.active_file().uri.clone();
        let anchor_col = crate::lsp::char_to_utf16_col(&line_text, start);
        let _ = self.proxy.send_event(UserEvent::CompletionResult { file_uri: uri, server: "snippets", anchor_line: line as u32, anchor_col, items, incomplete: false });
    }

    /// "Extensions: Install from VSIX…": pick a package file and install it.
    pub(crate) fn install_vsix_dialog(&mut self) {
        if crate::dialog_suppressed("file dialog: Install extension from VSIX") {
            return;
        }
        let Some(path) = rfd::FileDialog::new().set_title("Install extension from VSIX").add_filter("VS Code extension", &["vsix"]).pick_file() else { return };
        self.install_vsix_file(path);
    }

    pub(crate) fn install_vsix_file(&mut self, path: PathBuf) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (proxy, root) = (self.proxy.clone(), self.ext_registry.root().to_path_buf());
        let _ = std::thread::Builder::new().name("ide2-ext-install".into()).spawn(move || {
            let _ = std::fs::create_dir_all(&root);
            let result = std::fs::read(&path).map_err(|e| format!("Could not read the file: {e}")).and_then(|bytes| market::install_vsix(&bytes, &root));
            let _ = proxy.send_event(UserEvent::Ext(ExtEvent::Installed { id: String::new(), title: name, result }));
        });
    }

    /// Test hook: the list and the detail sheet as text.
    pub(crate) fn ext_state_lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "view query={:?} category={:?} loading={} error={:?} items={} scroll={} installed={} theme={:?}",
            self.ext.query,
            self.ext.category,
            self.ext.loading,
            self.ext.error,
            self.ext.items.len(),
            self.ext.scroll,
            self.ext_registry.installed.iter().map(|e| format!("{}@{}{}", e.manifest.id, e.manifest.version, if e.enabled { "" } else { "(off)" })).collect::<Vec<_>>().join(","),
            self.user_settings.theme,
        )];
        for (i, item) in self.ext.items.iter().enumerate().take(14) {
            out.push(match item {
                ExtItem::Header { title, .. } => format!("  {i}: == {title}"),
                ExtItem::Row(r) => format!("  {i}: {} [{}] {:?} icon={} tag={:?} here={}", r.id, r.title, r.state, r.icon.is_some(), r.tag, r.verdict.as_ref().map_or("-", |v| v.level.label())),
                ExtItem::Note { text, error } => format!("  {i}: note{} {text}", if *error { "(error)" } else { "" }),
                ExtItem::More => format!("  {i}: (load more)"),
            });
        }
        if let Some(d) = &self.ext.detail {
            out.push(format!(
                "detail {} listing={} details={} manifest={:?} readme={} error={:?}",
                d.id,
                d.listing.is_some(),
                d.details.is_some(),
                d.manifest.as_ref().map(|m| (m.support(), m.provides_line())),
                d.readme.as_ref().map(|r| r.len()).unwrap_or(0),
                d.error
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readme_keeps_text_and_drops_images_badges_and_html() {
        let src = "<p align=\"center\">\n  <img src=\"logo.png\" width=\"120\">\n</p>\n\n# Night Owl <sup>beta</sup>\n\n[![Version](https://img.shields.io/v.svg)](https://x.y) [![Installs](https://img.shields.io/i.svg)](https://x.y)\n\nA theme for the night owls.&nbsp;Fine-tuned &amp; accessible.<br>\n![screenshot](shot.png)\n\n## Install\n\n```\n<code> stays ![as is](x)\n```\n\nSee [the docs](https://docs.example).\n<!-- hidden -->\n";
        let out = clean_readme(src);
        assert!(out.starts_with("# Night Owl beta"), "{out}");
        assert!(out.contains("A theme for the night owls. Fine-tuned & accessible."));
        assert!(out.contains("<code> stays ![as is](x)"));
        assert!(out.contains("See [the docs](https://docs.example)."));
        assert!(!out.contains("img") && !out.contains("shields.io") && !out.contains("hidden") && !out.contains("screenshot"), "{out}");
        assert!(!out.contains("\n\n\n"));
    }

    #[test]
    fn manifest_url_sits_beside_the_download() {
        assert_eq!(
            sibling_file_url("https://open-vsx.org/api/a/b/1.2.0/file/a.b-1.2.0.vsix", "package.json").as_deref(),
            Some("https://open-vsx.org/api/a/b/1.2.0/file/package.json")
        );
        assert_eq!(sibling_file_url("https://example.com/x.vsix", "package.json"), None);
    }

    #[test]
    fn list_shows_installed_first_and_filters_them_as_you_type() {
        let _turn = crate::ext::tests::TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("ide2-extui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("vsx").join("acme.night-1.0.0");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), r#"{ "name": "night", "publisher": "acme", "displayName": "Night", "version": "1.0.0", "contributes": { "themes": [{ "label": "Night", "path": "./t.json" }] } }"#).unwrap();
        let reg = Registry::load_from(base.join("vsx"), base.join("state.json"));
        let mut p = ExtPanel::default();
        let listing = |ns: &str, name: &str, v: &str| Listing { namespace: ns.into(), name: name.into(), display_name: name.into(), version: v.into(), downloads: 10, download_url: Some("https://x/1/file/a.vsix".into()), ..Default::default() };
        p.results = vec![listing("acme", "night", "1.2.0"), listing("other", "dawn", "0.1.0"), listing("corp", "lens", "3.0.0")];
        p.total = 3;
        p.loaded = true;
        p.query = "n".into();
        p.latest.insert("acme.night".into(), "1.2.0".into());
        p.manifests.insert("other.dawn".into(), Manifest::parse(r#"{ "name": "dawn", "publisher": "other", "version": "0.1.0", "contributes": { "snippets": [{ "language": "go", "path": "s.json" }] } }"#, None).ok());
        p.manifests.insert("corp.lens".into(), Manifest::parse(r#"{ "name": "lens", "publisher": "corp", "version": "3.0.0", "browser": "x.js" }"#, None).ok());
        p.results.push(listing("corp", "runner", "1.0.0"));
        p.manifests.insert("corp.runner".into(), Manifest::parse(r#"{ "name": "runner", "publisher": "corp", "version": "1.0.0", "main": "x.js", "contributes": { "commands": [{ "command": "runner.go", "title": "Go" }] } }"#, None).ok());
        p.rebuild(&reg);
        let rows: Vec<&ExtRow> = p.items.iter().filter_map(|i| if let ExtItem::Row(r) = i { Some(r) } else { None }).collect();
        // Installed first (with its update), not repeated under Marketplace.
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec!["acme.night", "other.dawn", "corp.lens", "corp.runner"]);
        assert_eq!(rows[0].state, RowState::Installed { enabled: true, update: Some("1.2.0".into()) });
        assert_eq!(rows[0].tag, "Colour theme");
        assert_eq!((rows[1].state.clone(), rows[1].tag.as_str()), (RowState::Available, "Snippets"));
        // An extension with code installs: the extension host runs it.
        assert_eq!((rows[3].state.clone(), rows[3].tag.as_str()), (RowState::Available, "1 command"));
        // One written for the web only can't run here.
        assert_eq!(rows[2].state, RowState::Unsupported);
        assert!(rows[2].tag.contains("web version"));
        // A query that doesn't match the installed one hides it.
        p.query = "dawn".into();
        p.rebuild(&reg);
        assert!(!p.items.iter().any(|i| matches!(i, ExtItem::Row(r) if r.id == "acme.night")));
        // Category filter applies to installed extensions by what they hold.
        p.query.clear();
        p.category = Category::Snippets;
        p.rebuild(&reg);
        assert!(!p.items.iter().any(|i| matches!(i, ExtItem::Row(r) if r.id == "acme.night")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn well_known_code_extensions_point_at_the_built_in_feature() {
        assert_eq!(builtin_equivalent("dbaeumer.vscode-eslint"), Some("ESLint"));
        assert!(builtin_equivalent("ms-python.python").unwrap().contains("Pyright"));
        assert_eq!(builtin_equivalent("some.random-extension"), None);
    }
}
