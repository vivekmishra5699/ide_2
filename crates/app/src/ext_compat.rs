//! How well a VS Code extension works here, said before it is installed.
//!
//! Three sources, in this order: a table of extensions that were actually
//! run in this editor (`KNOWN`, each with what was seen), the table of jobs
//! the editor does itself (`ext_ui::builtin_equivalent`), and the
//! extension's manifest (themes, snippets and grammars always work; code
//! that was never tried is "Not tested", never "Works").
//!
//! Pure logic: the Extensions view, its detail sheet and the VS Code import
//! draw what this says.

use crate::ext::manifest::{Manifest, Support};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Run here and seen working, or made only of parts that always work.
    Works,
    /// Runs, with something missing or not checked (the note says what).
    Partial,
    /// The editor does this itself; the extension isn't needed.
    BuiltIn,
    /// Has code nobody has tried here yet.
    Untested,
    /// Tried, and it didn't work.
    Broken,
}

impl Level {
    /// The badge.
    pub fn label(self) -> &'static str {
        match self {
            Level::Works => "Works",
            Level::Partial => "Partly works",
            Level::BuiltIn => "Built in",
            Level::Untested => "Not tested",
            Level::Broken => "Doesn't work yet",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub level: Level,
    /// A sentence or two: what was seen, or why.
    pub note: String,
    /// The editor does this job itself, so the extension adds little here.
    pub redundant: bool,
}

struct Known {
    id: &'static str,
    level: Level,
    redundant: bool,
    note: &'static str,
}

/// An extension that adds something the editor doesn't have.
const fn k(id: &'static str, level: Level, note: &'static str) -> Known {
    Known { id, level, redundant: false, note }
}

/// An extension whose job the editor also does itself.
const fn dup(id: &'static str, level: Level, note: &'static str) -> Known {
    Known { id, level, redundant: true, note }
}

/// Extensions that were run in this editor, and what was seen. Runs: 18
/// popular extensions on 23 November 2026 (`ZED_PARITY_AUDIT.md`,
/// "Extension UI and real extensions") and the `qa/exthost` suite on
/// 2 December 2026. Add a row only for something that was run.
const KNOWN: &[Known] = &[
    // qa/exthost, 2 December: what they are for was checked, not only that
    // they start.
    dup("dbaeumer.vscode-eslint", Level::Works, "Tested: problems, quick fixes and fix on save. ide_2 also has ESLint built in, so you don't need it."),
    dup("esbenp.prettier-vscode", Level::Works, "Tested: Format Document and format on save. ide_2 also has Prettier built in, so you don't need it."),
    dup("prettier.prettier-vscode", Level::Untested, "The older esbenp.prettier-vscode was tested and works; this one hasn't been. ide_2 has Prettier built in."),
    dup("bradlc.vscode-tailwindcss", Level::Works, "Tested: completion, hovers and colours. ide_2 also has Tailwind CSS built in, so you don't need it."),
    k("streetsidesoftware.code-spell-checker", Level::Works, "Tested: misspellings are marked in the editor."),
    k("formulahendry.auto-rename-tag", Level::Works, "Tested: editing a tag renames its pair."),
    // 23 November: started, and what they draw was looked at.
    dup("anthropic.claude-code", Level::Partial, "Its chat opens in the side bar and as a tab. Sending a prompt hasn't been tested. ide_2 has its own Claude panel."),
    dup("usernamehw.errorlens", Level::Works, "Tested: messages show at the end of the line. ide_2 can also show them itself (Settings, Inline problems)."),
    k("oderwat.indent-rainbow", Level::Works, "Tested: indentation is coloured."),
    dup("vscodevim.vim", Level::Partial, "Starts and shows its mode; editing with it hasn't been checked. ide_2 has Vim mode built in (Settings)."),
    dup("eamodio.gitlens", Level::Partial, "Starts and shows its status bar items. Its side bar views and pages haven't been tested. ide_2 has blame, history and diffs built in."),
    // 23 November: seen active, nothing more.
    k("gruntfuggly.todo-tree", Level::Partial, "Starts. What it finds hasn't been checked."),
    k("christian-kohler.path-intellisense", Level::Partial, "Starts. Its suggestions haven't been checked."),
    k("aaron-bond.better-comments", Level::Partial, "Starts. Its colours haven't been checked."),
    k("wix.vscode-import-cost", Level::Partial, "Starts, and uses a lot of memory while it measures packages."),
    // Failed on 23 November and not run again since.
    dup("editorconfig.editorconfig", Level::BuiltIn, "ide_2 reads .editorconfig files itself. The extension can't start here (it needs WebAssembly)."),
    dup("vue.volar", Level::BuiltIn, "ide_2 runs the same Vue language server itself. The extension is kept switched off."),
    k("github.vscode-pull-request-github", Level::Broken, "It didn't start when it was last tried, in November 2026."),
    dup("yzhang.markdown-all-in-one", Level::BuiltIn, "ide_2 has Markdown preview built in. The extension didn't start when it was last tried, in November 2026."),
];

/// Extensions that can't be brought over because their licence only allows
/// Microsoft's own VS Code, or because they need parts of VS Code that
/// don't exist here at all. (Open VSX doesn't carry them either.)
const MICROSOFT_ONLY: &[(&str, Level, &str)] = &[
    ("ms-python.vscode-pylance", Level::BuiltIn, "Only licensed for VS Code. ide_2 uses Pyright, the open-source type checker Pylance is based on."),
    ("ms-vscode.cpptools", Level::BuiltIn, "Only licensed for VS Code. ide_2 uses clangd and LLDB."),
    ("ms-vscode-remote.remote-ssh", Level::Broken, "Only licensed for VS Code, and ide_2 can't open remote folders yet."),
    ("ms-vscode-remote.remote-ssh-edit", Level::Broken, "Part of Remote SSH, which ide_2 can't do yet."),
    ("ms-vscode.remote-explorer", Level::Broken, "ide_2 can't open remote folders yet."),
    ("ms-vscode-remote.remote-containers", Level::Broken, "Only licensed for VS Code, and ide_2 can't open containers yet."),
    ("ms-vscode-remote.remote-wsl", Level::Broken, "For Windows only."),
    ("ms-vsliveshare.vsliveshare", Level::Broken, "Only licensed for VS Code."),
];

/// What is known about extension `id` (any case).
fn known(id: &str) -> Option<Verdict> {
    if let Some(k) = KNOWN.iter().find(|k| k.id.eq_ignore_ascii_case(id)) {
        return Some(Verdict { level: k.level, note: k.note.to_string(), redundant: k.redundant });
    }
    MICROSOFT_ONLY.iter().find(|m| m.0.eq_ignore_ascii_case(id)).map(|m| Verdict { level: m.1, note: m.2.to_string(), redundant: m.1 == Level::BuiltIn })
}

/// The verdict on extension `id`. `manifest`: its `package.json`, when it is
/// at hand; without it only what the tables say can be told (`None`: nothing
/// is known yet).
pub fn assess(id: &str, manifest: Option<&Manifest>) -> Option<Verdict> {
    if let Some(v) = known(id) {
        return Some(v);
    }
    if let Some(what) = crate::ext_ui::builtin_equivalent(&id.to_ascii_lowercase()) {
        return Some(Verdict { level: Level::BuiltIn, note: format!("ide_2 has this built in: {what}."), redundant: true });
    }
    if id.to_ascii_lowercase().starts_with("ms-toolsai.jupyter") {
        return Some(Verdict { level: Level::Broken, note: "ide_2 can't open notebooks yet.".into(), redundant: false });
    }
    let m = manifest?;
    let missing = m.unavailable_features();
    let (level, note) = match m.support() {
        Support::None => (Level::Broken, "Its code is written for the web version of VS Code only.".into()),
        _ if m.main.is_none() => (Level::Works, format!("{}.", capital(&m.provides_line()))),
        // Code plus parts the extension host doesn't have.
        _ if !missing.is_empty() => (Level::Untested, format!("Hasn't been tried here. It uses parts of VS Code that ide_2 doesn't have yet: {}.", missing.join(", ").to_lowercase())),
        _ => (Level::Untested, "Its code hasn't been tried here. It may work.".into()),
    };
    Some(Verdict { level, note, redundant: false })
}

/// Installing this deserves a question first.
pub fn warn_before_install(v: &Verdict) -> bool {
    v.level == Level::Broken
}

/// Whether the VS Code import ticks this extension by itself: only what is
/// known to do something here that the editor doesn't already do.
pub fn import_by_default(v: &Verdict) -> bool {
    !v.redundant && matches!(v.level, Level::Works | Level::Partial)
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => "Nothing to run".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: &str) -> Manifest {
        Manifest::parse(json, None).unwrap()
    }

    #[test]
    fn tables_answer_without_a_manifest_and_in_any_case() {
        assert_eq!(assess("esbenp.Prettier-VSCode", None).unwrap().level, Level::Works);
        assert_eq!(assess("Vue.volar", None).unwrap().level, Level::BuiltIn);
        assert_eq!(assess("ms-python.vscode-pylance", None).unwrap().level, Level::BuiltIn);
        assert_eq!(assess("ms-python.python", None).unwrap().level, Level::BuiltIn);
        assert_eq!(assess("ms-toolsai.jupyter-keymap", None).unwrap().level, Level::Broken);
        assert!(assess("someone.unknown", None).is_none(), "nothing is claimed about the unknown");
    }

    #[test]
    fn themes_work_and_untried_code_is_not_called_working() {
        let theme = manifest(r#"{"name":"t","publisher":"p","version":"1.0.0","engines":{"vscode":"*"},"contributes":{"themes":[{"label":"T","uiTheme":"vs-dark","path":"./t.json"}]}}"#);
        assert_eq!(assess("p.t", Some(&theme)).unwrap().level, Level::Works);
        let code = manifest(r#"{"name":"c","publisher":"p","version":"1.0.0","engines":{"vscode":"*"},"main":"./out/x.js","activationEvents":["*"],"contributes":{"commands":[{"command":"c.x","title":"X"}]}}"#);
        let v = assess("p.c", Some(&code)).unwrap();
        assert_eq!(v.level, Level::Untested);
        assert!(!import_by_default(&v));
    }

    #[test]
    fn every_row_is_one_plain_sentence_or_more_and_ids_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for (id, note) in KNOWN.iter().map(|k| (k.id, k.note)).chain(MICROSOFT_ONLY.iter().map(|m| (m.0, m.2))) {
            assert_eq!(id, id.to_ascii_lowercase(), "{id}");
            assert!(seen.insert(id), "{id} twice");
            assert!(note.ends_with('.'), "{id}: {note}");
        }
    }

    #[test]
    fn the_import_ticks_only_what_adds_something() {
        let on = |id: &str| import_by_default(&assess(id, None).unwrap());
        assert!(on("streetsidesoftware.code-spell-checker"));
        assert!(on("oderwat.indent-rainbow"));
        assert!(!on("dbaeumer.vscode-eslint"), "built in already");
        assert!(!on("anthropic.claude-code"), "ide_2 has its own panel");
        assert!(!on("vscodevim.vim"));
        assert!(!on("github.vscode-pull-request-github"));
    }

    #[test]
    fn only_known_failures_ask_first() {
        assert!(warn_before_install(&assess("github.vscode-pull-request-github", None).unwrap()));
        assert!(!warn_before_install(&assess("eamodio.gitlens", None).unwrap()));
        assert!(!warn_before_install(&assess("golang.go", None).unwrap()));
    }
}
