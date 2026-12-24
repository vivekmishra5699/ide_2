//! The keymap: which key runs what, where.
//!
//! Bindings come from three places, in rising precedence: the defaults
//! (`commands::BINDINGS`, plus the chords and the context bindings below),
//! extensions (`ext_surface.rs`, checked by the extension host), and the
//! user's `keybindings.json` in VS Code's format (`keymap_file.rs`). Each
//! binding may have a `when` clause (`keymap_when.rs`) over the context the
//! app reports (`KeyContext`); of the bindings whose keys match and whose
//! `when` holds, the last one wins, as in VS Code (user over default, later
//! over earlier). A binding may be two strokes (`cmd+k cmd+s`).
//!
//! `App::keymap_key` runs first in `handle_key`: it finishes a pending
//! chord, starts one, and runs a binding that has a `when` of its own (or
//! a target that is not an app command). A binding without `when` is left
//! to the focus chain in `handle_key`, which asks `commands::lookup` — the
//! same resolution, so both agree on the winner.
//!
//! The terminal's allow-list is a context too: a default binding of a
//! command that is not safe while typing (`Command::allowed_while_typing`
//! and the few in `runs_from_terminal`) carries an implied
//! `!terminalFocus`, shown as such in the Keyboard Shortcuts editor.

use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use serde_json::Value;
use winit::keyboard::{Key, NamedKey};

use crate::commands::{self, Combo, Command, KeyId, KeyInput, ALT, CTRL, PRIMARY, SHIFT};
use crate::keymap_file;
use crate::keymap_when::{self, Context, CtxValue, When};

/// How long the second stroke of a chord is waited for.
pub const CHORD_TIMEOUT: Duration = Duration::from_secs(5);

// ------------------------------------------------------------ targets

/// Actions that only make sense with one part of the window focused: they
/// are reached by keys (context bindings), not from the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Widget {
    ChatAllowOnce,
    ChatAllowAlways,
    ChatDeny,
    TerminalCopy,
    TerminalPaste,
    TerminalFind,
    TerminalFindNext,
    TerminalFindPrev,
    TerminalFindToggleCase,
    SearchToggleCase,
    ExplorerCopy,
    ExplorerCut,
    ExplorerPaste,
    ExplorerDuplicate,
    ExplorerSelectAll,
    ExplorerUndo,
    ExplorerCopyPath,
    ExplorerCopyRelativePath,
    ExplorerTrash,
    ExplorerOpen,
    TabSwitcher,
    TabSwitcherBack,
    ChatFind,
    ChatFindNext,
    ChatFindPrev,
    /// ⌘K in the Debug Console clears it (its hint says so).
    DebugConsoleClear,
}

impl Widget {
    pub const ALL: &'static [Widget] = &[
        Widget::ChatAllowOnce,
        Widget::ChatAllowAlways,
        Widget::ChatDeny,
        Widget::TerminalCopy,
        Widget::TerminalPaste,
        Widget::TerminalFind,
        Widget::TerminalFindNext,
        Widget::TerminalFindPrev,
        Widget::TerminalFindToggleCase,
        Widget::SearchToggleCase,
        Widget::ExplorerCopy,
        Widget::ExplorerCut,
        Widget::ExplorerPaste,
        Widget::ExplorerDuplicate,
        Widget::ExplorerSelectAll,
        Widget::ExplorerUndo,
        Widget::ExplorerCopyPath,
        Widget::ExplorerCopyRelativePath,
        Widget::ExplorerTrash,
        Widget::ExplorerOpen,
        Widget::TabSwitcher,
        Widget::TabSwitcherBack,
        Widget::ChatFind,
        Widget::ChatFindNext,
        Widget::ChatFindPrev,
        Widget::DebugConsoleClear,
    ];

    pub fn label(self) -> &'static str {
        use Widget::*;
        match self {
            ChatAllowOnce => "Claude: Allow (approval card)",
            ChatAllowAlways => "Claude: Always Allow (approval card)",
            ChatDeny => "Claude: Deny (approval card)",
            TerminalCopy => "Terminal: Copy Selection",
            TerminalPaste => "Terminal: Paste into Active Terminal",
            TerminalFind => "Terminal: Find",
            TerminalFindNext => "Terminal: Find Next",
            TerminalFindPrev => "Terminal: Find Previous",
            TerminalFindToggleCase => "Terminal: Toggle Find Match Case",
            SearchToggleCase => "Search: Toggle Match Case",
            ExplorerCopy => "Explorer: Copy",
            ExplorerCut => "Explorer: Cut",
            ExplorerPaste => "Explorer: Paste",
            ExplorerDuplicate => "Explorer: Duplicate",
            ExplorerSelectAll => "Explorer: Select All",
            ExplorerUndo => "Explorer: Undo File Operation",
            ExplorerCopyPath => "Explorer: Copy Path of Selection",
            ExplorerCopyRelativePath => "Explorer: Copy Relative Path of Selection",
            ExplorerTrash => "Explorer: Move Selection to Trash",
            ExplorerOpen => "Explorer: Open Selection",
            TabSwitcher => "Open Editor Switcher (most recent first)",
            TabSwitcherBack => "Open Editor Switcher (backwards)",
            ChatFind => "Claude: Find in the Conversation",
            ChatFindNext => "Claude: Find Next in the Conversation",
            ChatFindPrev => "Claude: Find Previous in the Conversation",
            DebugConsoleClear => "Debug: Clear Console",
        }
    }

    pub fn id(self) -> &'static str {
        use Widget::*;
        match self {
            ChatAllowOnce => "ide2.chatAllowOnce",
            ChatAllowAlways => "ide2.chatAllowAlways",
            ChatDeny => "ide2.chatDeny",
            TerminalCopy => "workbench.action.terminal.copySelection",
            TerminalPaste => "workbench.action.terminal.paste",
            TerminalFind => "workbench.action.terminal.focusFind",
            TerminalFindNext => "workbench.action.terminal.findNext",
            TerminalFindPrev => "workbench.action.terminal.findPrevious",
            TerminalFindToggleCase => "workbench.action.terminal.toggleFindCaseSensitive",
            SearchToggleCase => "toggleSearchCaseSensitive",
            ExplorerCopy => "filesExplorer.copy",
            ExplorerCut => "filesExplorer.cut",
            ExplorerPaste => "filesExplorer.paste",
            ExplorerDuplicate => "ide2.explorerDuplicate",
            ExplorerSelectAll => "list.selectAll",
            ExplorerUndo => "ide2.explorerUndo",
            ExplorerCopyPath => "ide2.explorerCopyPath",
            ExplorerCopyRelativePath => "ide2.explorerCopyRelativePath",
            ExplorerTrash => "moveFileToTrash",
            ExplorerOpen => "explorer.openAndPassFocus",
            TabSwitcher => "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup",
            TabSwitcherBack => "workbench.action.quickOpenLeastRecentlyUsedEditorInGroup",
            ChatFind => "ide2.chatFind",
            ChatFindNext => "ide2.chatFindNext",
            ChatFindPrev => "ide2.chatFindPrev",
            DebugConsoleClear => "workbench.debug.panel.action.clearReplAction",
        }
    }
}

/// What a binding runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Cmd(Command),
    Widget(Widget),
    /// An extension's command (run through the extension host).
    Ext(String),
}

impl Target {
    pub fn id(&self) -> String {
        match self {
            Target::Cmd(c) => command_id(*c),
            Target::Widget(w) => w.id().to_string(),
            Target::Ext(s) => s.clone(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Target::Cmd(c) => match c.palette_category() {
                Some(cat) => format!("{cat}: {}", c.label()),
                None => c.label(),
            },
            Target::Widget(w) => w.label().to_string(),
            Target::Ext(s) => s.clone(),
        }
    }
}

/// Our id for a command: `ide2.` and its name in lower camel case
/// (`ide2.gitStageHunk`).
pub fn command_id(c: Command) -> String {
    match c {
        Command::Tab(n) => format!("workbench.action.openEditorAtIndex{n}"),
        Command::FoldLevel(n) => format!("editor.foldLevel{n}"),
        Command::OpenRecentProject(n) => format!("ide2.openRecentProject{}", n + 1),
        _ => {
            let name = format!("{c:?}");
            let mut chars = name.chars();
            let first = chars.next().map(|f| f.to_ascii_lowercase()).unwrap_or('x');
            format!("ide2.{first}{}", chars.as_str())
        }
    }
}

/// VS Code's ids for the commands that do the same thing here, so
/// keybindings copied from VS Code mostly work. (An id may appear twice for
/// two commands only where VS Code's single command does both.)
pub static VSCODE_IDS: &[(&str, Command)] = {
    use Command::*;
    &[
        ("workbench.action.showCommands", CommandPalette),
        ("workbench.action.quickOpen", FileFinder),
        ("workbench.action.gotoLine", GoToLine),
        ("workbench.action.gotoSymbol", GoToSymbol),
        ("workbench.action.showAllSymbols", GoToWorkspaceSymbol),
        ("workbench.action.files.newUntitledFile", NewFile),
        ("workbench.action.files.openFile", OpenFile),
        ("workbench.action.files.openFolder", OpenFolder),
        ("workbench.action.files.openFileFolder", OpenFolder),
        ("workbench.action.openRecent", OpenRecent),
        ("workbench.action.files.save", Save),
        ("workbench.action.files.saveAs", SaveAs),
        ("workbench.action.files.saveAll", SaveAll),
        ("workbench.action.closeActiveEditor", CloseTab),
        ("workbench.action.closeOtherEditors", CloseOtherTabs),
        ("workbench.action.closeAllEditors", CloseAllTabs),
        ("workbench.action.closeEditorsInGroup", CloseAllTabs),
        ("workbench.action.closeEditorsToTheLeft", CloseTabsToLeft),
        ("workbench.action.closeEditorsToTheRight", CloseTabsToRight),
        ("workbench.action.closeUnmodifiedEditors", CloseSavedTabs),
        ("workbench.action.pinEditor", TogglePinTab),
        ("workbench.action.unpinEditor", TogglePinTab),
        ("workbench.action.keepEditor", KeepEditorOpen),
        ("workbench.action.reopenClosedEditor", ReopenClosedTab),
        ("workbench.action.nextEditor", NextTab),
        ("workbench.action.previousEditor", PrevTab),
        ("workbench.action.nextEditorInGroup", NextTab),
        ("workbench.action.previousEditorInGroup", PrevTab),
        ("renameFile", RenameFile),
        ("explorer.newFile", ExplorerNewFile),
        ("explorer.newFolder", ExplorerNewFolder),
        ("revealFileInOS", RevealInFinder),
        ("workbench.action.files.revealActiveFileInWindows", RevealInFinder),
        ("copyFilePath", CopyPath),
        ("workbench.action.files.copyPathOfActiveFile", CopyPath),
        ("copyRelativeFilePath", CopyRelativePath),
        ("workbench.action.files.copyRelativePathOfActiveFile", CopyRelativePath),
        ("workbench.action.files.revert", ReloadFile),
        ("workbench.action.quit", Quit),
        ("undo", Undo),
        ("redo", Redo),
        ("editor.action.clipboardCutAction", Cut),
        ("editor.action.clipboardCopyAction", Copy),
        ("editor.action.clipboardPasteAction", Paste),
        ("editor.action.selectAll", SelectAll),
        ("expandLineSelection", SelectLine),
        ("editor.action.copyLinesDownAction", DuplicateLine),
        ("editor.action.copyLinesUpAction", DuplicateLine),
        ("editor.action.duplicateSelection", DuplicateLine),
        ("editor.action.deleteLines", DeleteLine),
        ("editor.action.moveLinesUpAction", MoveLineUp),
        ("editor.action.moveLinesDownAction", MoveLineDown),
        ("editor.action.joinLines", JoinLines),
        ("editor.action.transposeLetters", Transpose),
        ("editor.action.commentLine", ToggleLineComment),
        ("editor.action.addCommentLine", AddLineComment),
        ("editor.action.removeCommentLine", RemoveLineComment),
        ("editor.action.blockComment", ToggleBlockComment),
        ("editor.action.indentLines", Indent),
        ("editor.action.outdentLines", Outdent),
        ("editor.action.insertLineAfter", NewlineBelow),
        ("editor.action.insertLineBefore", NewlineAbove),
        ("deleteWordLeft", DeleteWordLeft),
        ("deleteWordRight", DeleteWordRight),
        ("deleteAllLeft", DeleteToLineStart),
        ("deleteAllRight", DeleteToLineEnd),
        ("editor.action.transformToUppercase", UpperCase),
        ("editor.action.transformToLowercase", LowerCase),
        ("editor.action.transformToTitlecase", TitleCase),
        ("editor.action.transformToSnakecase", SnakeCase),
        ("editor.action.transformToCamelcase", CamelCase),
        ("editor.action.sortLinesAscending", SortLines),
        ("editor.action.sortLinesDescending", SortLinesReverse),
        ("editor.action.reverseLines", ReverseLines),
        ("editor.action.removeDuplicateLines", UniqueLines),
        ("editor.action.trimTrailingWhitespace", TrimTrailingWhitespace),
        ("workbench.action.editor.changeEOL", ChangeEndOfLine),
        ("editor.action.indentUsingSpaces", IndentUsingSpaces),
        ("editor.action.indentUsingTabs", IndentUsingTabs),
        ("editor.action.detectIndentation", DetectIndentation),
        ("editor.action.indentationToSpaces", ConvertIndentationToSpaces),
        ("editor.action.indentationToTabs", ConvertIndentationToTabs),
        ("editor.action.addSelectionToNextFindMatch", SelectNextOccurrence),
        ("editor.action.selectHighlights", SelectAllOccurrences),
        ("editor.action.changeAll", SelectAllOccurrences),
        ("editor.action.insertCursorAbove", AddCursorAbove),
        ("editor.action.insertCursorBelow", AddCursorBelow),
        ("editor.action.insertCursorAtEndOfEachLineSelected", SplitSelectionIntoLines),
        ("editor.action.smartSelect.expand", ExpandSelection),
        ("editor.action.smartSelect.shrink", ShrinkSelection),
        ("editor.action.jumpToBracket", GoToMatchingBracket),
        ("editor.fold", Fold),
        ("editor.unfold", Unfold),
        ("editor.toggleFold", ToggleFold),
        ("editor.foldAll", FoldAll),
        ("editor.unfoldAll", UnfoldAll),
        ("editor.foldAllBlockComments", FoldFunctions),
        ("outline.focus", FocusOutline),
        ("references-view.showCallHierarchy", ShowCallHierarchy),
        ("editor.action.showCallHierarchy", ShowCallHierarchy),
        ("editor.action.formatDocument", FormatDocument),
        ("editor.action.rename", RenameSymbol),
        ("editor.action.quickFix", CodeActions),
        ("editor.action.revealDefinition", GoToDefinition),
        ("editor.action.goToDeclaration", GoToDeclaration),
        ("editor.action.goToTypeDefinition", GoToTypeDefinition),
        ("editor.action.goToImplementation", GoToImplementation),
        ("editor.action.goToReferences", FindReferences),
        ("editor.action.referenceSearch.trigger", FindReferences),
        ("editor.action.showHover", ShowHover),
        ("workbench.action.editor.changeLanguageMode", ChangeLanguageMode),
        ("editor.action.triggerSuggest", TriggerCompletion),
        ("editor.action.marker.nextInFiles", NextDiagnostic),
        ("editor.action.marker.prevInFiles", PrevDiagnostic),
        ("editor.action.marker.next", NextDiagnostic),
        ("editor.action.marker.prev", PrevDiagnostic),
        ("workbench.action.navigateBack", NavBack),
        ("workbench.action.navigateForward", NavForward),
        ("actions.find", Find),
        ("editor.action.startFindReplaceAction", Replace),
        ("workbench.action.findInFiles", FindInFiles),
        ("workbench.action.replaceInFiles", ReplaceInFiles),
        ("editor.action.nextMatchFindAction", FindNext),
        ("editor.action.previousMatchFindAction", FindPrev),
        ("toggleFindCaseSensitive", ToggleFindCase),
        ("toggleFindWholeWord", ToggleFindWholeWord),
        ("toggleFindRegex", ToggleFindRegex),
        ("toggleFindInSelection", ToggleFindInSelection),
        ("actions.findWithSelection", UseSelectionForFind),
        ("search.action.focusNextSearchResult", NextSearchResult),
        ("search.action.focusPreviousSearchResult", PrevSearchResult),
        ("workbench.action.quickTextSearch", QuickTextSearch),
        ("workbench.action.toggleSidebarVisibility", ToggleSidebar),
        ("workbench.action.terminal.toggleTerminal", ToggleTerminal),
        ("workbench.action.togglePanel", ToggleTerminal),
        ("workbench.actions.view.problems", ToggleProblems),
        ("workbench.action.splitEditor", SplitEditor),
        ("workbench.action.splitEditorRight", SplitEditor),
        ("workbench.action.splitEditorDown", SplitEditorDown),
        ("workbench.action.splitEditorOrthogonal", SplitEditorDown),
        ("workbench.action.splitEditorLeft", SplitEditorLeft),
        ("workbench.action.splitEditorUp", SplitEditorUp),
        ("workbench.action.closeGroup", CloseEditorGroup),
        ("workbench.action.focusLeftGroup", FocusGroupLeft),
        ("workbench.action.focusRightGroup", FocusGroupRight),
        ("workbench.action.focusAboveGroup", FocusGroupUp),
        ("workbench.action.focusBelowGroup", FocusGroupDown),
        ("workbench.action.focusPreviousGroup", FocusPrevGroup),
        ("workbench.action.moveEditorToLeftGroup", MoveEditorLeft),
        ("workbench.action.moveEditorToRightGroup", MoveEditorRight),
        ("workbench.action.moveEditorToAboveGroup", MoveEditorUp),
        ("workbench.action.moveEditorToBelowGroup", MoveEditorDown),
        ("workbench.action.moveEditorToPreviousGroup", MoveEditorToPrevGroup),
        ("workbench.action.toggleMaximizeEditorGroup", ToggleMaximizeGroup),
        ("workbench.action.evenEditorWidths", EvenGroupSizes),
        ("editor.action.revealDefinitionAside", OpenDefinitionToSide),
        ("inlineChat.start", InlineAssist),
        ("workbench.action.terminal.chat.start", InlineAssist),
        ("workbench.action.moveEditorToNextGroup", MoveEditorToOtherGroup),
        ("workbench.action.focusNextGroup", FocusNextGroup),
        ("workbench.action.joinAllGroups", JoinEditorGroups),
        ("workbench.view.explorer", FocusExplorer),
        ("workbench.view.search", FocusSearch),
        ("workbench.view.scm", FocusSourceControl),
        ("workbench.view.debug", FocusDebug),
        ("workbench.view.extensions", ShowExtensions),
        ("workbench.action.output.toggleOutput", ShowOutput),
        ("workbench.action.restartExtensionHost", RestartExtensionHost),
        ("workbench.action.selectTheme", SelectColorTheme),
        ("workbench.extensions.action.installVSIX", InstallExtensionVsix),
        ("workbench.action.selectIconTheme", SelectIconTheme),
        ("workbench.action.zoomIn", ZoomIn),
        ("workbench.action.zoomOut", ZoomOut),
        ("workbench.action.zoomReset", ZoomReset),
        ("editor.action.toggleMinimap", ToggleMinimap),
        ("editor.action.toggleWordWrap", ToggleWordWrap),
        ("workbench.action.toggleZenMode", ToggleZenMode),
        ("workbench.action.toggleCenteredLayout", ToggleCenteredLayout),
        ("workbench.action.openSettings", OpenSettings),
        ("workbench.action.openSettingsJson", OpenSettingsJson),
        ("workbench.action.openWorkspaceSettingsFile", OpenProjectSettings),
        ("workbench.action.openGlobalKeybindings", OpenKeyboardShortcuts),
        ("workbench.action.openGlobalKeybindingsFile", OpenKeybindings),
        ("workbench.files.action.showActiveFileInExplorer", RevealActiveFile),
        ("workbench.files.action.collapseExplorerFolders", CollapseTree),
        ("workbench.action.debug.start", DebugStart),
        ("workbench.action.debug.continue", DebugStart),
        ("workbench.action.debug.stepOver", DebugStepOver),
        ("workbench.action.debug.stepInto", DebugStepInto),
        ("workbench.action.debug.stepOut", DebugStepOut),
        ("workbench.action.debug.stop", DebugStop),
        ("workbench.action.debug.pause", DebugPause),
        ("workbench.action.debug.restart", DebugRestart),
        ("workbench.action.debug.selectandstart", DebugSelect),
        ("editor.debug.action.toggleBreakpoint", ToggleBreakpoint),
        ("editor.debug.action.runToCursor", DebugRunToCursor),
        ("editor.debug.action.selectionToRepl", DebugEvaluateSelection),
        ("editor.debug.action.selectionToWatch", DebugAddWatch),
        ("editor.debug.action.conditionalBreakpoint", DebugConditionalBreakpoint),
        ("editor.debug.action.addLogPoint", DebugAddLogpoint),
        ("workbench.debug.viewlet.action.removeAllBreakpoints", DebugRemoveAllBreakpoints),
        ("debug.addConfiguration", DebugAddConfiguration),
        ("workbench.debug.action.toggleRepl", ToggleDebugConsole),
        ("markdown.showPreviewToSide", MarkdownPreview),
        ("editor.action.organizeImports", OrganizeImports),
        ("workbench.action.tasks.runTask", RunTask),
        ("workbench.action.tasks.reRunTask", RerunTask),
        ("workbench.action.tasks.test", RunTests),
        ("testing.runAtCursor", RunTestAtCursor),
        ("testing.debugAtCursor", DebugTestAtCursor),
        ("testing.runCurrentFile", RunTestsInFile),
        ("testing.reRunLastRun", RerunLastTest),
        ("testing.runAll", RunAllTests),
        ("testing.reRunFailTests", RunFailedTests),
        ("testing.cancelRun", StopTestRun),
        ("testing.coverageAtCursor", RunTestAtCursorWithCoverage),
        ("testing.coverageCurrentFile", RunTestsInFileWithCoverage),
        ("testing.toggleInlineCoverage", ToggleCoverage),
        ("testing.clearTestResults", ClearTestResults),
        ("workbench.view.testing.focus", FocusTestExplorer),
        ("git.stageAll", GitStageAll),
        ("git.unstageAll", GitUnstageAll),
        ("git.commit", GitCommit),
        ("git.refresh", GitRefresh),
        ("git.checkout", GitSwitchBranch),
        ("git.pull", GitPull),
        ("git.pullRebase", GitPullRebase),
        ("git.push", GitPush),
        ("git.pushForce", GitForcePush),
        ("git.fetch", GitFetch),
        ("git.sync", GitSync),
        ("git.stash", GitStash),
        ("git.stashIncludeUntracked", GitStashUntracked),
        ("git.stashPopLatest", GitStashPop),
        ("git.stashApply", GitStashApply),
        ("git.stashDrop", GitStashDrop),
        ("git.openChange", GitOpenChanges),
        ("git.openFile", GitOpenFile),
        ("git.clean", GitDiscardFile),
        ("git.cleanAll", GitDiscardAll),
        ("git.revertSelectedRanges", GitRevertChange),
        ("git.commitAmend", GitCommitAmend),
        ("git.undoCommit", GitUncommit),
        ("git.stageSelectedRanges", GitStageHunk),
        ("git.init", GitInit),
        ("git.deleteBranch", GitDeleteBranch),
        ("git.renameBranch", GitRenameBranch),
        ("workbench.action.editor.nextChange", GitNextChange),
        ("workbench.action.editor.previousChange", GitPrevChange),
        ("merge-conflict.accept.current", MergeAcceptCurrent),
        ("merge-conflict.accept.incoming", MergeAcceptIncoming),
        ("merge-conflict.accept.both", MergeAcceptBoth),
        ("merge-conflict.next", MergeNextConflict),
        ("workbench.action.terminal.new", NewTerminal),
        ("workbench.action.terminal.kill", KillTerminal),
        ("workbench.action.terminal.focusNext", NextTerminal),
        ("workbench.action.terminal.focusPrevious", PrevTerminal),
        ("workbench.action.terminal.clear", ClearTerminal),
        ("workbench.action.installCommandLine", InstallCliCommand),
        ("workbench.action.openWalkthrough", Welcome),
        ("workbench.action.showWelcomePage", Welcome),
        ("git.clone", CloneRepository),
        ("workbench.action.openSnippets", ConfigureSnippets),
        ("workbench.action.showAboutDialog", About),
        ("workbench.action.openIssueReporter", ReportIssue),
        ("update.showCurrentReleaseNotes", ReleaseNotes),
    ]
};

/// Every command a binding can name: the palette's, the tab numbers, and
/// the ones added here.
pub fn all_commands() -> Vec<Command> {
    let mut v = Command::all();
    for n in 1..=9 {
        v.push(Command::Tab(n));
    }
    for c in [Command::AddLineComment, Command::RemoveLineComment, Command::OpenKeyboardShortcuts, Command::ImportVsCodeKeybindings, Command::ToggleKeybindingsTroubleshooting] {
        if !v.contains(&c) {
            v.push(c);
        }
    }
    v
}

/// A target by id: ours (`ide2.deleteLine`), VS Code's alias
/// (`editor.action.deleteLines`), the older names keybindings.json took
/// (`DeleteLine`, "Delete Line"), or else an extension's command when the
/// id looks like one. `None`: not known.
pub fn target_by_id(id: &str) -> Option<Target> {
    let id = id.trim();
    if let Some(w) = Widget::ALL.iter().find(|w| w.id() == id) {
        return Some(Target::Widget(*w));
    }
    if let Some((_, c)) = VSCODE_IDS.iter().find(|(v, _)| *v == id) {
        return Some(Target::Cmd(*c));
    }
    if let Some(n) = id.strip_prefix("workbench.action.openEditorAtIndex").and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=9).contains(n)) {
        return Some(Target::Cmd(Command::Tab(n)));
    }
    if let Some(n) = id.strip_prefix("editor.foldLevel").and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=5).contains(n)) {
        return Some(Target::Cmd(Command::FoldLevel(n)));
    }
    if id.starts_with("ide2.") {
        return all_commands().into_iter().find(|c| command_id(*c) == id).map(Target::Cmd);
    }
    if let Some(c) = commands::command_by_name(id) {
        return Some(Target::Cmd(c));
    }
    // Something of VS Code's own we have no counterpart for.
    const BUILTIN: &[&str] = &[
        "editor.", "workbench.", "explorer.", "search.", "debug.", "terminal.", "notebook.", "list.", "breadcrumbs.", "editor", "cursor", "scm.", "git.", "merge-conflict.",
        "markdown.", "keybindings.", "settings.", "problems.", "references-view.", "inlineChat.", "chat.", "github.copilot.", "outline.", "timeline.", "testing.", "filesExplorer.",
        "tab", "acceptSelectedSuggestion", "acceptRenameInput", "cancelSelection", "closeFindWidget", "closeReferenceSearch", "deleteLeft", "deleteRight", "repl.", "remote.", "type",
    ];
    if id.is_empty() || BUILTIN.iter().any(|p| id.starts_with(p)) || !id.contains('.') {
        return None;
    }
    Some(Target::Ext(id.to_string()))
}

/// Commands that change the text (or the selection) of the editor with the
/// caret: VS Code gives them `editorTextFocus`. A chord or a context
/// binding with no `when` of its own runs them only while the editor has
/// the keyboard — never from the find bar, the Search view, the Claude
/// prompt or the explorer (where ⌘K ⌘C would comment the file behind).
pub fn edits_editor(c: Command) -> bool {
    c.category() == "Edit"
        || matches!(
            c,
            Command::FormatDocument | Command::OrganizeImports | Command::FixAll | Command::GitRevertChange | Command::SelectNextOccurrence | Command::SelectAllOccurrences | Command::AddCursorAbove | Command::AddCursorBelow | Command::SplitSelectionIntoLines | Command::ExpandSelection | Command::ShrinkSelection
        )
}

/// Commands that still run from a focused terminal besides those safe while
/// typing (`Command::allowed_while_typing`): VS Code's `commandsToSkipShell`.
pub fn runs_from_terminal(c: Command) -> bool {
    c.allowed_while_typing()
        || matches!(
            c,
            Command::ToggleDebugConsole
                | Command::DebugRestart
                | Command::OpenKeybindings
                | Command::OpenKeyboardShortcuts
                | Command::SplitEditor
                | Command::MoveEditorToOtherGroup
                | Command::MarkdownPreview
                | Command::NextTerminal
                | Command::PrevTerminal
                | Command::ClearTerminal
                | Command::ToggleKeybindingsTroubleshooting
        )
}

// ------------------------------------------------------------ keys

/// One or two strokes.
pub type Keys = (Combo, Option<Combo>);

const SHIFTED: &[(char, char)] = &[
    ('~', '`'), ('!', '1'), ('@', '2'), ('#', '3'), ('$', '4'), ('%', '5'), ('^', '6'), ('&', '7'), ('*', '8'), ('(', '9'), (')', '0'), ('_', '-'), ('+', '='),
    ('{', '['), ('}', ']'), ('|', '\\'), (':', ';'), ('"', '\''), ('<', ','), ('>', '.'), ('?', '/'),
];

/// One stroke in VS Code's spelling (`cmd+shift+p`, `ctrl+alt+up`, `f5`).
/// `table`: written for macOS like `BINDINGS` (cmd = the primary
/// modifier, ctrl = Control) whatever the platform.
fn parse_stroke(s: &str, table: bool) -> Result<Combo, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty key".into());
    }
    let (mods_part, key_part) = if s.len() > 1 && s.ends_with('+') && !s.ends_with("++") {
        (&s[..s.len() - 1], "+")
    } else if s.ends_with("++") {
        (&s[..s.len() - 2], "+")
    } else {
        match s.rfind('+') {
            Some(i) => (&s[..i], &s[i + 1..]),
            None => ("", s),
        }
    };
    let mac = cfg!(target_os = "macos") || table;
    let mut mods = 0u8;
    for m in mods_part.split('+').filter(|m| !m.is_empty()) {
        mods |= match m.trim().to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" | "win" => {
                if mac {
                    PRIMARY
                } else {
                    CTRL
                }
            }
            "ctrl" | "control" => {
                if mac {
                    CTRL
                } else {
                    PRIMARY
                }
            }
            "shift" => SHIFT,
            "alt" | "option" | "opt" => ALT,
            "mod" | "primary" => PRIMARY,
            other => return Err(format!("unknown modifier \"{other}\"")),
        };
    }
    let lower = key_part.to_ascii_lowercase();
    let key = match lower.as_str() {
        "enter" | "return" => KeyId::Named(NamedKey::Enter),
        "escape" | "esc" => KeyId::Named(NamedKey::Escape),
        "tab" => KeyId::Named(NamedKey::Tab),
        "space" => KeyId::Named(NamedKey::Space),
        "backspace" => KeyId::Named(NamedKey::Backspace),
        "delete" | "del" => KeyId::Named(NamedKey::Delete),
        "insert" => KeyId::Named(NamedKey::Insert),
        "up" | "uparrow" | "arrowup" => KeyId::Named(NamedKey::ArrowUp),
        "down" | "downarrow" | "arrowdown" => KeyId::Named(NamedKey::ArrowDown),
        "left" | "leftarrow" | "arrowleft" => KeyId::Named(NamedKey::ArrowLeft),
        "right" | "rightarrow" | "arrowright" => KeyId::Named(NamedKey::ArrowRight),
        "home" => KeyId::Named(NamedKey::Home),
        "end" => KeyId::Named(NamedKey::End),
        "pageup" => KeyId::Named(NamedKey::PageUp),
        "pagedown" => KeyId::Named(NamedKey::PageDown),
        f if f.len() >= 2 && f.starts_with('f') && f[1..].chars().all(|c| c.is_ascii_digit()) => {
            let n: u8 = f[1..].parse().map_err(|_| format!("unknown key \"{key_part}\""))?;
            if !(1..=12).contains(&n) {
                return Err(format!("{key_part} is not supported (F1–F12)"));
            }
            KeyId::F(n)
        }
        _ => {
            let mut chars = key_part.chars();
            let c = chars.next().ok_or("missing key")?;
            if chars.next().is_some() {
                return Err(format!("unknown key \"{key_part}\""));
            }
            match SHIFTED.iter().find(|(s, _)| *s == c) {
                Some((_, base)) => {
                    mods |= SHIFT;
                    KeyId::Char(*base)
                }
                None => KeyId::Char(c.to_lowercase().next().unwrap_or(c)),
            }
        }
    };
    Ok(Combo { mods, key })
}

/// `cmd+k cmd+s` → two strokes.
pub fn parse_keys(s: &str) -> Result<Keys, String> {
    parse_keys_in(s, false)
}

fn parse_keys_in(s: &str, table: bool) -> Result<Keys, String> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    match parts.as_slice() {
        [one] => Ok((parse_stroke(one, table)?, None)),
        [a, b] => Ok((parse_stroke(a, table)?, Some(parse_stroke(b, table)?))),
        [] => Err("empty key".into()),
        _ => Err("at most two strokes (\"cmd+k cmd+s\")".into()),
    }
}

/// A stroke in VS Code's spelling and order (`ctrl+shift+alt+cmd+k`).
pub fn stroke_spec(c: Combo) -> String {
    let mac = cfg!(target_os = "macos");
    let mut s = String::new();
    let (ctrl_bit, cmd_bit) = if mac { (CTRL, PRIMARY) } else { (PRIMARY, CTRL) };
    if c.mods & ctrl_bit != 0 {
        s.push_str("ctrl+");
    }
    if c.mods & SHIFT != 0 {
        s.push_str("shift+");
    }
    if c.mods & ALT != 0 {
        s.push_str("alt+");
    }
    if c.mods & cmd_bit != 0 {
        s.push_str(if mac { "cmd+" } else { "meta+" });
    }
    let key = match c.key {
        KeyId::Char(ch) => ch.to_string(),
        KeyId::F(n) => format!("f{n}"),
        KeyId::Named(n) => match n {
            NamedKey::Enter => "enter".into(),
            NamedKey::Escape => "escape".into(),
            NamedKey::Tab => "tab".into(),
            NamedKey::Space => "space".into(),
            NamedKey::Backspace => "backspace".into(),
            NamedKey::Delete => "delete".into(),
            NamedKey::Insert => "insert".into(),
            NamedKey::ArrowUp => "up".into(),
            NamedKey::ArrowDown => "down".into(),
            NamedKey::ArrowLeft => "left".into(),
            NamedKey::ArrowRight => "right".into(),
            NamedKey::Home => "home".into(),
            NamedKey::End => "end".into(),
            NamedKey::PageUp => "pageup".into(),
            NamedKey::PageDown => "pagedown".into(),
            other => format!("{other:?}").to_ascii_lowercase(),
        },
    };
    s.push_str(&key);
    s
}

pub fn keys_spec(k: Keys) -> String {
    match k.1 {
        Some(b) => format!("{} {}", stroke_spec(k.0), stroke_spec(b)),
        None => stroke_spec(k.0),
    }
}

/// `⌘K ⌘S`.
pub fn keys_display(k: Keys) -> String {
    match k.1 {
        Some(b) => format!("{} {}", display_stroke(k.0), display_stroke(b)),
        None => display_stroke(k.0),
    }
}

fn display_stroke(c: Combo) -> String {
    let s = c.display();
    if s.ends_with('?') {
        // Keys `Combo::display` has no symbol for.
        let mut base = Combo { mods: c.mods, key: KeyId::Char(' ') }.display();
        base.pop();
        let name = match c.key {
            KeyId::Named(NamedKey::Home) => "Home",
            KeyId::Named(NamedKey::End) => "End",
            KeyId::Named(NamedKey::PageUp) => "PgUp",
            KeyId::Named(NamedKey::PageDown) => "PgDn",
            KeyId::Named(NamedKey::Insert) => "Ins",
            _ => "?",
        };
        return format!("{base}{name}");
    }
    s
}

/// The stroke a key press is, if it is one (not a lone modifier).
pub fn stroke_of(ev: &KeyInput, mods: winit::keyboard::ModifiersState) -> Option<Combo> {
    if matches!(&ev.logical_key, Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super | NamedKey::Meta | NamedKey::Hyper | NamedKey::CapsLock | NamedKey::Fn | NamedKey::AltGraph)) {
        return None;
    }
    let key = commands::base_key(ev)?;
    if let KeyId::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super | NamedKey::Meta) = key {
        return None;
    }
    Some(Combo { mods: commands::mods_mask(mods), key })
}

// ------------------------------------------------------------ defaults

#[derive(Clone, Copy)]
enum Def {
    C(Command),
    W(Widget),
}

/// VS Code's two-stroke defaults, for the commands that exist here.
static CHORDS: &[(&str, Def)] = {
    use Command::*;
    use Def::C;
    &[
        ("cmd+k cmd+s", C(OpenKeyboardShortcuts)),
        ("cmd+k m", C(ChangeLanguageMode)),
        ("cmd+k cmd+0", C(FoldAll)),
        ("cmd+k cmd+j", C(UnfoldAll)),
        ("cmd+k cmd+l", C(ToggleFold)),
        ("cmd+k cmd+c", C(AddLineComment)),
        ("cmd+k cmd+u", C(RemoveLineComment)),
        ("cmd+k cmd+w", C(CloseAllTabs)),
        ("cmd+k u", C(CloseSavedTabs)),
        ("cmd+k enter", C(KeepEditorOpen)),
        ("cmd+k shift+enter", C(TogglePinTab)),
        ("cmd+k cmd+t", C(SelectColorTheme)),
        ("cmd+k cmd+x", C(TrimTrailingWhitespace)),
        ("cmd+k v", C(MarkdownPreview)),
        ("cmd+k p", C(CopyPath)),
        ("cmd+k r", C(RevealInFinder)),
        ("cmd+k cmd+i", C(ShowHover)),
        // Panes (`panes_app.rs`): split down, focus by direction, maximise.
        ("cmd+k cmd+\\", C(SplitEditorDown)),
        ("cmd+k cmd+left", C(FocusGroupLeft)),
        ("cmd+k cmd+right", C(FocusGroupRight)),
        ("cmd+k cmd+up", C(FocusGroupUp)),
        ("cmd+k cmd+down", C(FocusGroupDown)),
        ("cmd+k cmd+m", C(ToggleMaximizeGroup)),
        ("cmd+k z", C(ToggleZenMode)),
        // Folding by level (`outline.rs`): ⌘K ⌘1 … ⌘K ⌘5.
        ("cmd+k cmd+1", C(FoldLevel(1))),
        ("cmd+k cmd+2", C(FoldLevel(2))),
        ("cmd+k cmd+3", C(FoldLevel(3))),
        ("cmd+k cmd+4", C(FoldLevel(4))),
        ("cmd+k cmd+5", C(FoldLevel(5))),
        // Tests (`test_ui.rs`): VS Code's ⌘; chords.
        ("cmd+; a", C(RunAllTests)),
        ("cmd+; c", C(RunTestAtCursor)),
        ("cmd+; f", C(RunTestsInFile)),
        ("cmd+; l", C(RerunLastTest)),
        ("cmd+; e", C(RunFailedTests)),
        ("cmd+; cmd+c", C(DebugTestAtCursor)),
        ("cmd+; cmd+x", C(ClearTestResults)),
    ]
};

/// Keys that mean something else where the focus is: what used to be
/// branches of `handle_key`. Later rows win over earlier ones.
static CONTEXT_DEFAULTS: &[(&str, Def, &str)] = {
    use Command::*;
    use Def::{C, W};
    use Widget as Wg;
    &[
        // ⌃Tab: the editor switcher by recency (`tabs.rs`), except where
        // the terminal cycles its tabs and in the Claude prompt.
        ("ctrl+tab", W(Wg::TabSwitcher), "!terminalFocus && !chatFocus"),
        ("ctrl+shift+tab", W(Wg::TabSwitcherBack), "!terminalFocus && !chatFocus"),
        // A focused terminal (VS Code's terminal bindings).
        ("cmd+k", C(ClearTerminal), "terminalFocus"),
        // … and clears the Debug Console's input box (not a chord there).
        ("cmd+k", W(Wg::DebugConsoleClear), "inDebugRepl"),
        // ⌘I: the inline assistant asks for a command (`inline_assist.rs`).
        ("cmd+i", C(InlineAssist), "terminalFocus"),
        ("cmd+c", W(Wg::TerminalCopy), "terminalFocus"),
        ("cmd+v", W(Wg::TerminalPaste), "terminalFocus"),
        ("cmd+f", W(Wg::TerminalFind), "terminalFocus"),
        ("cmd+g", W(Wg::TerminalFindNext), "terminalFocus && terminalFindVisible"),
        ("shift+cmd+g", W(Wg::TerminalFindPrev), "terminalFocus && terminalFindVisible"),
        ("ctrl+tab", C(NextTerminal), "terminalFocus"),
        ("ctrl+shift+tab", C(PrevTerminal), "terminalFocus"),
        ("alt+cmd+right", C(NextTerminal), "terminalFocus"),
        ("alt+cmd+left", C(PrevTerminal), "terminalFocus"),
        ("shift+cmd+]", C(NextTerminal), "terminalFocus"),
        ("shift+cmd+[", C(PrevTerminal), "terminalFocus"),
        // ⌥⌘C is Copy Path, but toggles case where a find field has the keys.
        ("alt+cmd+c", C(ToggleFindCase), "findInputFocussed"),
        ("alt+cmd+c", W(Wg::TerminalFindToggleCase), "terminalFindFocused"),
        ("alt+cmd+c", W(Wg::SearchToggleCase), "searchViewletFocus"),
        // The explorer's own clipboard, undo and keys on its selection.
        ("alt+cmd+c", W(Wg::ExplorerCopyPath), "explorerFocus"),
        ("shift+alt+cmd+c", W(Wg::ExplorerCopyRelativePath), "explorerFocus"),
        ("cmd+c", W(Wg::ExplorerCopy), "explorerFocus"),
        ("cmd+x", W(Wg::ExplorerCut), "explorerFocus"),
        ("cmd+v", W(Wg::ExplorerPaste), "explorerFocus"),
        ("cmd+d", W(Wg::ExplorerDuplicate), "explorerFocus"),
        ("cmd+a", W(Wg::ExplorerSelectAll), "explorerFocus"),
        ("cmd+z", W(Wg::ExplorerUndo), "explorerFocus"),
        ("cmd+backspace", W(Wg::ExplorerTrash), "explorerFocus"),
        ("cmd+down", W(Wg::ExplorerOpen), "explorerFocus"),
        // Claude's approval card: ⌘Y / ⌥⌘Y only from the prompt (elsewhere
        // Redo and Stage Change; a key meant for the editor must never grant
        // a standing permission), ⌥⌘Z wherever the keyboard is.
        ("cmd+y", W(Wg::ChatAllowOnce), "chatFocus && chatApprovalPending"),
        ("alt+cmd+y", W(Wg::ChatAllowAlways), "chatFocus && chatApprovalPending"),
        ("alt+cmd+z", W(Wg::ChatDeny), "chatApprovalPending"),
        // Conversations, from the Claude prompt (`threads.rs`).
        ("cmd+n", C(ClaudeNewConversation), "chatFocus"),
        ("shift+cmd+]", C(ClaudeNextConversation), "chatFocus"),
        ("shift+cmd+[", C(ClaudePrevConversation), "chatFocus"),
        ("cmd+f", W(Wg::ChatFind), "chatFocus"),
        ("cmd+g", W(Wg::ChatFindNext), "chatFocus && chatFindVisible"),
        ("shift+cmd+g", W(Wg::ChatFindPrev), "chatFocus && chatFindVisible"),
    ]
};

// ------------------------------------------------------------ bindings

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    Extension,
    User,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Default => "Default",
            Source::Extension => "Extension",
            Source::User => "User",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub keys: Keys,
    pub target: Target,
    pub when: Option<When>,
    pub source: Source,
    pub args: Option<Value>,
    /// The entry of keybindings.json it comes from.
    pub entry: Option<usize>,
    /// No `when` of its own and its command does not run from a focused
    /// terminal: an implied `!terminalFocus`.
    pub guard: bool,
}

impl Binding {
    fn holds(&self, ctx: &KeyContext) -> bool {
        match &self.when {
            Some(w) => w.eval(ctx),
            None => !(self.guard && ctx.focus == Focus::Terminal),
        }
    }

    /// The `when` as shown (the implied one included).
    pub fn when_text(&self) -> String {
        match &self.when {
            Some(w) => w.to_string(),
            None if self.guard => "!terminalFocus".into(),
            None => String::new(),
        }
    }

    pub fn effective_when(&self) -> Option<When> {
        match &self.when {
            Some(w) => Some(w.clone()),
            None if self.guard => Some(When::Not(Box::new(When::Has("terminalFocus".into())))),
            None => None,
        }
    }
}

/// A user entry that removes bindings (`"-command"`).
#[derive(Clone, Debug)]
struct Removal {
    target: Target,
    keys: Option<Keys>,
    when: Option<String>,
}

/// The user's file as read (for the editor and for edits).
#[derive(Clone, Debug, Default)]
pub struct UserFile {
    pub entries: Vec<keymap_file::Entry>,
}

#[derive(Default)]
pub struct Keymap {
    /// Precedence order: later wins.
    pub list: Vec<Binding>,
    pub user: UserFile,
    /// Extension bindings removed by the user: (key, command).
    pub ext_removed: Vec<(String, String)>,
    /// How many entries of the user's file apply.
    pub applied: usize,
    /// Problems in the user's file, each with its line.
    pub problems: Vec<String>,
}

static KEYMAP: RwLock<Option<Keymap>> = RwLock::new(None);
static CONTEXT: RwLock<Option<KeyContext>> = RwLock::new(None);

fn def_target(d: Def) -> Target {
    match d {
        Def::C(c) => Target::Cmd(c),
        Def::W(w) => Target::Widget(w),
    }
}

fn guard_of(t: &Target) -> bool {
    matches!(t, Target::Cmd(c) if !runs_from_terminal(*c))
}

/// The defaults, in precedence order.
fn defaults() -> Vec<Binding> {
    let mut list = Vec::new();
    // `BINDINGS` is first-match-wins: reversed, so that later-wins agrees.
    for b in commands::BINDINGS.iter().rev() {
        list.push(Binding { keys: (b.combo, None), target: Target::Cmd(b.command), when: None, source: Source::Default, args: None, entry: None, guard: !runs_from_terminal(b.command) });
    }
    for (k, d) in CHORDS {
        if let Ok(keys) = parse_keys_in(k, true) {
            let target = def_target(*d);
            list.push(Binding { keys, guard: guard_of(&target), target, when: None, source: Source::Default, args: None, entry: None });
        }
    }
    for (k, d, w) in CONTEXT_DEFAULTS {
        if let (Ok(keys), Ok(when)) = (parse_keys_in(k, true), keymap_when::parse(w)) {
            list.push(Binding { keys, target: def_target(*d), when, source: Source::Default, args: None, entry: None, guard: false });
        }
    }
    list
}

/// Build the keymap from the defaults and the user's file text.
pub fn build(text: &str) -> Result<Keymap, keymap_file::FileError> {
    let entries = keymap_file::parse(text)?;
    let mut list = defaults();
    let mut problems = Vec::new();
    let mut removals = Vec::new();
    let mut ext_removed = Vec::new();
    let mut user = Vec::new();
    let mut applied = 0;
    for (i, e) in entries.iter().enumerate() {
        let at = format!("line {}", e.line);
        let Some(cmd) = e.command.as_deref().filter(|c| !c.trim().is_empty()) else {
            problems.push(format!("{at}: an entry without a \"command\""));
            continue;
        };
        let (remove, name) = match cmd.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, cmd),
        };
        let keys = match e.key.as_deref() {
            Some(k) => match parse_keys(k) {
                Ok(k) => Some(k),
                Err(err) => {
                    problems.push(format!("{at}: can't read the key \"{k}\" ({err})"));
                    continue;
                }
            },
            None => None,
        };
        let when = match e.when.as_deref().map(keymap_when::parse) {
            None => None,
            Some(Ok(w)) => w,
            Some(Err(err)) => {
                problems.push(format!("{at}: can't read \"when\": {err}"));
                continue;
            }
        };
        let Some(target) = target_by_id(name) else {
            problems.push(format!("{at}: unknown command \"{name}\""));
            continue;
        };
        if remove {
            if let Target::Ext(c) = &target {
                ext_removed.push((e.key.clone().unwrap_or_default(), c.clone()));
            }
            removals.push(Removal { target, keys, when: e.when.clone().filter(|w| !w.trim().is_empty()) });
            applied += 1;
            continue;
        }
        let Some(keys) = keys else {
            problems.push(format!("{at}: \"{name}\" has no \"key\""));
            continue;
        };
        // A plain character is typing everywhere (`App::keymap_key` never
        // looks it up): say so rather than list a binding that never fires.
        if keys.1.is_none() && keys.0.mods == 0 && matches!(keys.0.key, KeyId::Char(_)) {
            problems.push(format!("{at}: \"{}\" alone is typing, not a shortcut (add a modifier, or make it the second key of a chord)", e.key.as_deref().unwrap_or("")));
            continue;
        }
        let guard = when.is_none() && guard_of(&target);
        user.push(Binding { keys, target, when, source: Source::User, args: e.args.clone(), entry: Some(i), guard });
        applied += 1;
    }
    // A removal takes the defaults of its command (with that key, and that
    // `when`, when it names them).
    list.retain(|b| {
        !removals.iter().any(|r| {
            r.target == b.target
                && r.keys.is_none_or(|k| k == b.keys)
                && r.when.as_deref().is_none_or(|w| keymap_when::parse(w).ok().flatten().map(|w| w.to_string()) == b.when.as_ref().map(|w| w.to_string()))
        })
    });
    list.extend(user);
    Ok(Keymap { list, user: UserFile { entries }, ext_removed, applied, problems })
}

fn with<R>(f: impl FnOnce(&Keymap) -> R) -> R {
    {
        let g = KEYMAP.read().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = g.as_ref() {
            return f(k);
        }
    }
    let mut g = KEYMAP.write().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = Some(Keymap { list: defaults(), ..Default::default() });
    }
    f(g.as_ref().expect("keymap"))
}

/// Replace the live keymap.
pub fn install(k: Keymap) {
    *KEYMAP.write().unwrap_or_else(|e| e.into_inner()) = Some(k);
}

/// The context the next lookups are answered in (set at each key press).
pub fn set_context(ctx: KeyContext) {
    *CONTEXT.write().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
}

fn current_context() -> KeyContext {
    CONTEXT.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

fn stroke_eq(bound: Combo, pressed: Combo) -> bool {
    bound == pressed
}

/// On Linux / Windows a Control binding written for macOS (`CTRL`) is
/// reached with the primary modifier when nothing else claims that.
fn stroke_eq_fallback(bound: Combo, pressed: Combo) -> bool {
    if cfg!(target_os = "macos") || bound.key != pressed.key || bound.mods & CTRL == 0 {
        return false;
    }
    ((bound.mods & !CTRL) | PRIMARY) == pressed.mods
}

/// What the first stroke of a key press means here.
#[derive(Clone, Debug, PartialEq)]
pub enum First {
    None,
    /// A single-stroke binding (its index in the list).
    Single(usize),
    /// The start of a chord.
    Prefix,
}

impl Keymap {
    /// Resolve a first stroke in `ctx`.
    pub fn resolve_first(&self, stroke: Combo, ctx: &KeyContext) -> (First, Option<Binding>) {
        for pass in 0..2 {
            for (i, b) in self.list.iter().enumerate().rev() {
                let hit = if pass == 0 { stroke_eq(b.keys.0, stroke) } else { stroke_eq_fallback(b.keys.0, stroke) };
                if hit && b.holds(ctx) {
                    return if b.keys.1.is_some() { (First::Prefix, None) } else { (First::Single(i), Some(b.clone())) };
                }
            }
        }
        (First::None, None)
    }

    /// The binding a chord finishes as, if any.
    pub fn resolve_second(&self, first: Combo, second: Combo, ctx: &KeyContext) -> Option<Binding> {
        self.list.iter().rev().find(|b| b.keys.0 == first && b.keys.1 == Some(second) && b.holds(ctx)).cloned()
    }

    /// The binding shown for `t`: the user's newest, else the first default
    /// row of `BINDINGS` (the order menus have always shown), else a context
    /// default, else a chord. Extension bindings are not included.
    pub fn binding_for(&self, t: &Target) -> Option<Binding> {
        if let Some(b) = self.list.iter().rev().find(|b| b.source == Source::User && &b.target == t) {
            return Some(b.clone());
        }
        // Defaults sit in the list reversed, then chords, then context rows.
        let defaults: Vec<&Binding> = self.list.iter().filter(|b| b.source == Source::Default && &b.target == t).collect();
        defaults
            .iter()
            .rev()
            .find(|b| b.keys.1.is_none() && b.when.is_none())
            .or_else(|| defaults.iter().find(|b| b.keys.1.is_none()))
            .or_else(|| defaults.first())
            .map(|b| (*b).clone())
    }
}

/// Resolve a first stroke in `ctx` (the live keymap).
pub fn resolve_first(stroke: Combo, ctx: &KeyContext) -> (First, Option<Binding>) {
    with(|k| k.resolve_first(stroke, ctx))
}

/// Whether any binding starts with this stroke, in any context.
pub fn bound_anywhere(stroke: Combo) -> bool {
    with(|k| k.list.iter().any(|b| b.keys.0 == stroke || stroke_eq_fallback(b.keys.0, stroke)))
}

/// The binding a chord finishes as, if any (the live keymap).
pub fn resolve_second(first: Combo, second: Combo, ctx: &KeyContext) -> Option<Binding> {
    with(|k| k.resolve_second(first, second, ctx))
}

/// `commands::lookup`: the app command a single stroke runs in the current
/// context (`None` when the winner is a chord, a widget action or an
/// extension's command — `App::keymap_key` handles those).
pub fn lookup_command(stroke: Combo) -> Option<Command> {
    let ctx = current_context();
    match resolve_first(stroke, &ctx) {
        (First::Single(_), Some(Binding { target: Target::Cmd(c), .. })) => Some(c),
        _ => None,
    }
}

/// The binding shown for `t` (the live keymap; see `Keymap::binding_for`).
pub fn binding_for(t: &Target) -> Option<Binding> {
    with(|k| k.binding_for(t))
}

/// `Command::shortcut`: the keys shown in menus and the palette.
pub fn shortcut(c: Command) -> Option<String> {
    binding_for(&Target::Cmd(c)).map(|b| keys_display(b.keys))
}

pub fn widget_shortcut(w: Widget) -> Option<String> {
    binding_for(&Target::Widget(w)).map(|b| keys_display(b.keys))
}

/// A shortcut as `&'static str` for the menus that draw static labels
/// (right-click menus): each distinct text is kept once, so this follows
/// rebinding without leaking per frame.
pub fn intern(text: String) -> &'static str {
    static SEEN: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = seen.iter().find(|s| **s == text) {
        return s;
    }
    let s: &'static str = Box::leak(text.into_boxed_str());
    seen.push(s);
    s
}

/// `Command::shortcut` as a static string (see `intern`).
pub fn shortcut_static(c: Command) -> Option<&'static str> {
    shortcut(c).map(intern)
}

/// A context action's keys as a static string (see `intern`).
pub fn widget_shortcut_static(w: Widget) -> Option<&'static str> {
    widget_shortcut(w).map(intern)
}

/// `commands::combo_for`: the single key that runs `c` (menus' key
/// equivalents); `None` when only a chord does.
pub fn combo_for(c: Command) -> Option<Combo> {
    binding_for(&Target::Cmd(c)).filter(|b| b.keys.1.is_none()).map(|b| b.keys.0)
}

/// Every binding, in precedence order (for the Keyboard Shortcuts editor).
pub fn snapshot() -> (Vec<Binding>, UserFile, Vec<(String, String)>, Vec<String>) {
    with(|k| (k.list.clone(), k.user.clone(), k.ext_removed.clone(), k.problems.clone()))
}

/// Whether the user removed an extension's binding (`{"key", "command": "-ext.cmd"}`).
pub fn ext_removed(key: &str, command: &str) -> bool {
    with(|k| k.ext_removed.iter().any(|(rk, rc)| rc == command && (rk.is_empty() || normalize_ext_key(rk) == key)))
}

/// A key as the extension host writes it (`ctrl+shift+alt+cmd+k`), for
/// comparing with what a user wrote.
pub fn normalize_ext_key(spec: &str) -> String {
    spec.split_whitespace()
        .map(|s| {
            let s = s.to_ascii_lowercase();
            let (mods, key) = match s.rfind('+') {
                Some(i) if i + 1 < s.len() => (&s[..i], &s[i + 1..]),
                _ => ("", s.as_str()),
            };
            let has = |m: &[&str]| mods.split('+').any(|x| m.contains(&x));
            let mut out = String::new();
            for (on, name) in [(has(&["ctrl", "control"]), "ctrl+"), (has(&["shift"]), "shift+"), (has(&["alt", "option", "opt"]), "alt+"), (has(&["cmd", "meta", "win", "super"]), "cmd+")] {
                if on {
                    out.push_str(name);
                }
            }
            out.push_str(key);
            out
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ------------------------------------------------------------ context

/// What has the keyboard, in the order `handle_key` asks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    Editor,
    Menu,
    Palette,
    Popup,
    QuickFinder,
    DebugField,
    /// The inline assistant's field (editor or terminal).
    AssistField,
    /// The Test Explorer's filter box (`test_ui.rs`).
    TestFilter,
    /// The Problems panel's filter box (`problems_filter.rs`).
    ProblemsFilter,
    ExtDetail,
    ExtSearch,
    SearchView,
    Structural,
    GitPanel,
    Symbols,
    /// The breadcrumb drop-down (`outline_ui.rs`).
    Crumbs,
    /// The Outline view, focused.
    Outline,
    Rename,
    BrowserField,
    CodeActions,
    TermFind,
    FindBar,
    TreeEdit,
    Explorer,
    /// The conversation History list / a conversation's rename field
    /// (`threads.rs`).
    ChatHistory,
    ChatRename,
    Chat,
    DebugConsole,
    Terminal,
    Settings,
    Canvas,
    Image,
    KeymapEditor,
    /// The Welcome page (`onboarding.rs`).
    Welcome,
    /// One of its sheets: clone, import, setup check, About.
    Sheet,
}

impl Focus {
    /// States that own the keyboard outright: context bindings and chords
    /// are not looked at (the state's own handler is).
    pub fn modal(self) -> bool {
        matches!(
            self,
            Focus::Menu | Focus::Palette | Focus::Popup | Focus::QuickFinder | Focus::DebugField | Focus::AssistField | Focus::ExtDetail | Focus::Symbols | Focus::Crumbs | Focus::ChatHistory | Focus::ChatRename | Focus::Rename | Focus::BrowserField | Focus::CodeActions | Focus::TreeEdit | Focus::Settings | Focus::KeymapEditor | Focus::Sheet
        )
    }

    /// A text field has the keys (not the code editor).
    pub fn text_field(self) -> bool {
        matches!(
            self,
            Focus::Palette | Focus::QuickFinder | Focus::DebugField | Focus::AssistField | Focus::TestFilter | Focus::ProblemsFilter | Focus::ExtSearch | Focus::SearchView | Focus::Structural | Focus::GitPanel | Focus::Symbols | Focus::Rename | Focus::BrowserField | Focus::TermFind | Focus::FindBar | Focus::TreeEdit | Focus::ChatRename | Focus::Chat | Focus::DebugConsole | Focus::Settings | Focus::KeymapEditor | Focus::Sheet
        )
    }

    pub fn name(self) -> String {
        let s = format!("{self:?}");
        let mut c = s.chars();
        c.next().map(|f| f.to_ascii_lowercase().to_string() + c.as_str()).unwrap_or_default()
    }
}

/// The context keys the app answers, read once per key press.
#[derive(Clone, Debug, Default)]
pub struct KeyContext {
    pub focus: Focus,
    pub editor_text: bool,
    pub has_selection: bool,
    pub multi_cursor: bool,
    pub readonly: bool,
    pub lang: String,
    pub ext: String,
    pub filename: String,
    pub find_visible: bool,
    pub debug: &'static str,
    pub chat_visible: bool,
    pub approval_pending: bool,
    pub chat_find_visible: bool,
    pub project_diff: bool,
    pub suggest: bool,
    pub vim: &'static str,
    pub diff: bool,
    pub sidebar_visible: bool,
    pub viewlet: &'static str,
    pub panel_visible: bool,
    pub term_find_visible: bool,
    pub terminals: usize,
    pub editor_open: bool,
    pub groups: usize,
}

/// The keys `KeyContext` answers (name, what it means), for the editor's
/// help line and for troubleshooting.
pub const CONTEXT_KEYS: &[(&str, &str)] = &[
    ("editorTextFocus", "the code editor has the keyboard"),
    ("editorFocus", "the editor or its find bar"),
    ("textInputFocus", "the editor or any text field"),
    ("inputFocus", "the editor or any text field"),
    ("editorHasSelection", "some text is selected"),
    ("editorHasMultipleSelections", "more than one cursor"),
    ("editorReadonly", "a diff or picture tab"),
    ("editorLangId", "the active file's language (python, rust…)"),
    ("resourceExtname", "the active file's extension (.py)"),
    ("resourceFilename", "the active file's name"),
    ("inDiffEditor", "a diff tab is active"),
    ("editorIsOpen", "a tab is open"),
    ("multipleEditorGroups", "the editor is split"),
    ("findWidgetVisible", "the find bar shows"),
    ("findInputFocussed", "the find bar has the keyboard"),
    ("suggestWidgetVisible", "the completion list shows"),
    ("terminalFocus", "a terminal has the keyboard"),
    ("terminalFindFocused", "the terminal's find field has the keyboard"),
    ("terminalFindVisible", "the terminal's find bar shows"),
    ("terminalIsOpen", "a terminal exists"),
    ("terminalCount", "how many terminals"),
    ("explorerFocus", "the file explorer has the keyboard"),
    ("searchViewletFocus", "the Search view has the keyboard"),
    ("structuralSearchFocus", "structural search has the keyboard"),
    ("scmFocus", "the Source Control view has the keyboard"),
    ("outlineFocus", "the Outline view has the keyboard"),
    ("testingExplorerFilterFocus", "the Test Explorer's filter has the keyboard"),
    ("chatFocus", "the Claude prompt has the keyboard"),
    ("chatVisible", "the Claude panel is open"),
    ("chatApprovalPending", "Claude waits for an approval"),
    ("chatFindVisible", "the find field over the conversation shows"),
    ("projectDiffFocus", "the Project Diff tab has the keyboard"),
    ("inDebugMode", "a debug session runs"),
    ("debugState", "inactive, running or stopped"),
    ("inDebugRepl", "the Debug Console has the keyboard"),
    ("vimActive", "vim mode is on"),
    ("vimMode", "normal, insert, visual, replace"),
    ("sideBarVisible", "the side bar shows"),
    ("sideBarFocus", "a side bar view has the keyboard"),
    ("activeViewlet", "workbench.view.explorer, .search, .scm, .debug, .extensions"),
    ("panelFocus", "the terminal or Debug Console has the keyboard"),
    ("panelVisible", "the bottom panel shows"),
    ("inQuickOpen", "the command palette is open"),
    ("isMac", "macOS"),
    ("isLinux", "Linux"),
    ("isWindows", "Windows"),
];

impl Context for KeyContext {
    fn get(&self, key: &str) -> CtxValue {
        use CtxValue::{Bool, Num, Str};
        let f = self.focus;
        match key {
            "editorTextFocus" => Bool(self.editor_text),
            "editorFocus" => Bool(self.editor_text || f == Focus::FindBar),
            "textInputFocus" | "inputFocus" => Bool(self.editor_text || f.text_field()),
            "editorHasSelection" => Bool(self.has_selection),
            "editorHasMultipleSelections" => Bool(self.multi_cursor),
            "editorReadonly" => Bool(self.readonly),
            "editorLangId" | "resourceLangId" => Str(self.lang.clone()),
            "resourceExtname" => Str(self.ext.clone()),
            "resourceFilename" => Str(self.filename.clone()),
            "inDiffEditor" | "isInDiffEditor" => Bool(self.diff),
            "editorIsOpen" => Bool(self.editor_open),
            "multipleEditorGroups" => Bool(self.groups > 1),
            "findWidgetVisible" => Bool(self.find_visible),
            "findInputFocussed" | "findInputFocus" => Bool(f == Focus::FindBar),
            "suggestWidgetVisible" => Bool(self.suggest),
            "terminalFocus" => Bool(f == Focus::Terminal),
            "terminalFindFocused" => Bool(f == Focus::TermFind),
            "terminalFindVisible" => Bool(self.term_find_visible),
            "terminalIsOpen" | "terminalHasBeenCreated" => Bool(self.terminals > 0),
            "terminalCount" => Num(self.terminals as f64),
            "explorerFocus" | "filesExplorerFocus" | "explorerViewletFocus" => Bool(f == Focus::Explorer),
            "searchViewletFocus" | "searchViewFocus" | "searchInputBoxFocus" => Bool(f == Focus::SearchView),
            "structuralSearchFocus" => Bool(f == Focus::Structural),
            "scmFocus" => Bool(f == Focus::GitPanel),
            "outlineFocus" | "outlineFocused" => Bool(f == Focus::Outline),
            "testingExplorerFilterFocus" => Bool(f == Focus::TestFilter),
            "chatFocus" | "inChat" | "chatInputFocus" => Bool(f == Focus::Chat),
            "chatVisible" => Bool(self.chat_visible),
            "chatApprovalPending" => Bool(self.approval_pending),
            "chatFindVisible" => Bool(self.chat_find_visible),
            "projectDiffFocus" => Bool(f == Focus::Editor && self.project_diff),
            "inDebugMode" => Bool(self.debug != "inactive"),
            "debugState" => Str(self.debug.to_string()),
            "inDebugRepl" | "debugConsoleFocus" => Bool(f == Focus::DebugConsole),
            "vimActive" | "vim.active" => Bool(!self.vim.is_empty()),
            "vimMode" | "vim.mode" => Str(self.vim.to_string()),
            "sideBarVisible" => Bool(self.sidebar_visible),
            "sideBarFocus" => Bool(matches!(f, Focus::Explorer | Focus::SearchView | Focus::Structural | Focus::GitPanel | Focus::ExtSearch | Focus::Outline | Focus::TestFilter)),
            "activeViewlet" => Str(self.viewlet.to_string()),
            "panelFocus" => Bool(matches!(f, Focus::Terminal | Focus::DebugConsole | Focus::TermFind)),
            "panelVisible" | "terminalVisible" => Bool(self.panel_visible),
            "inQuickOpen" => Bool(f == Focus::Palette),
            "inKeybindings" => Bool(f == Focus::KeymapEditor),
            "focusedPart" => Str(f.name()),
            "isMac" => Bool(cfg!(target_os = "macos")),
            "isLinux" => Bool(cfg!(target_os = "linux")),
            "isWindows" => Bool(cfg!(target_os = "windows")),
            "isWeb" => Bool(false),
            _ => CtxValue::Undefined,
        }
    }
}

impl KeyContext {
    /// The keys that are true (or set), for troubleshooting.
    pub fn summary(&self) -> String {
        let mut on = Vec::new();
        for (k, _) in CONTEXT_KEYS {
            match self.get(k) {
                CtxValue::Bool(true) => on.push(k.to_string()),
                CtxValue::Str(s) if !s.is_empty() => on.push(format!("{k}={s}")),
                CtxValue::Num(n) if n != 0.0 => on.push(format!("{k}={n}")),
                _ => {}
            }
        }
        format!("focus={} {}", self.focus.name(), on.join(" "))
    }
}

// ------------------------------------------------------------ app state

/// The keymap's per-window state (`App::keymap`).
#[derive(Default)]
pub struct KeymapUi {
    /// First stroke of a chord, waiting for the second, and until when.
    pub pending: Option<(Combo, Instant)>,
    /// Developer: log every key, the context and the binding chosen.
    pub troubleshoot: bool,
    /// The last few decisions (for `dump`).
    pub trace: Vec<String>,
    /// The status-bar line shown while a chord waits.
    pub chord_msg: Option<String>,
    /// The file's text as last loaded (the watcher's echo of our own
    /// writes is skipped).
    pub loaded: Option<String>,
    /// Watches keybindings.json for edits made outside the app.
    pub watch: Option<crate::keymap_app::KeysWatcher>,
    /// The Keyboard Shortcuts editor, while open.
    pub editor: Option<crate::keymap_editor::KeymapEditor>,
    /// The context the editor was opened from (its "Here" filter).
    pub editor_context: Option<KeyContext>,
}

pub fn keybindings_path() -> PathBuf {
    crate::settings::config_dir().join("keybindings.json")
}

/// The template written when the file doesn't exist yet.
pub const TEMPLATE: &str = r#"// Keyboard shortcuts, in VS Code's format. Entries here override the
// defaults; the Keyboard Shortcuts editor (⌘K ⌘S) writes this file too.
//   "key":     "cmd+shift+k", "ctrl+alt+up", "f6", or two strokes "cmd+k cmd+d"
//   "command": an id ("editor.action.deleteLines", "ide2.gitStageHunk", or an
//              extension's command); "-id" removes that command's default key
//   "when":    optional context, e.g. "editorTextFocus && editorLangId == python"
// Comments and trailing commas are fine; saved changes apply at once.
[
  // { "key": "cmd+shift+k", "command": "editor.action.deleteLines", "when": "editorTextFocus" },
  // { "key": "cmd+shift+b", "command": "-ide2.toggleBrowser" }
]
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(focus: Focus) -> KeyContext {
        KeyContext { focus, editor_text: focus == Focus::Editor, debug: "inactive", ..Default::default() }
    }

    fn k(s: &str) -> Combo {
        parse_stroke(s, true).unwrap()
    }

    #[test]
    fn keys_parse_and_print() {
        assert_eq!(k("cmd+shift+p"), Combo { mods: PRIMARY | SHIFT, key: KeyId::Char('p') });
        assert_eq!(k("ctrl+tab"), Combo { mods: CTRL, key: KeyId::Named(NamedKey::Tab) });
        assert_eq!(k("cmd++"), Combo { mods: PRIMARY | SHIFT, key: KeyId::Char('=') });
        assert_eq!(k("cmd+}"), Combo { mods: PRIMARY | SHIFT, key: KeyId::Char(']') });
        assert_eq!(k("F5"), Combo { mods: 0, key: KeyId::F(5) });
        assert_eq!(k("alt+cmd+left"), Combo { mods: PRIMARY | ALT, key: KeyId::Named(NamedKey::ArrowLeft) });
        assert!(parse_stroke("hyper+k", true).is_err());
        assert!(parse_stroke("cmd+f20", true).is_err());
        assert!(parse_keys("a b c").is_err());
        let two = parse_keys_in("cmd+k cmd+s", true).unwrap();
        assert_eq!(two.1, Some(k("cmd+s")));
        if cfg!(target_os = "macos") {
            assert_eq!(keys_spec(two), "cmd+k cmd+s");
            assert_eq!(keys_display(two), "⌘K ⌘S");
            assert_eq!(stroke_spec(k("shift+alt+cmd+c")), "shift+alt+cmd+c");
            assert_eq!(stroke_spec(k("ctrl+shift+tab")), "ctrl+shift+tab");
        }
    }

    #[test]
    fn ids_and_aliases() {
        assert_eq!(command_id(Command::GitStageHunk), "ide2.gitStageHunk");
        assert_eq!(target_by_id("ide2.gitStageHunk"), Some(Target::Cmd(Command::GitStageHunk)));
        assert_eq!(target_by_id("editor.action.commentLine"), Some(Target::Cmd(Command::ToggleLineComment)));
        assert_eq!(target_by_id("workbench.action.files.save"), Some(Target::Cmd(Command::Save)));
        assert_eq!(target_by_id("DeleteLine"), Some(Target::Cmd(Command::DeleteLine)));
        assert_eq!(target_by_id("Delete Line"), Some(Target::Cmd(Command::DeleteLine)));
        assert_eq!(target_by_id("workbench.action.openEditorAtIndex3"), Some(Target::Cmd(Command::Tab(3))));
        assert_eq!(target_by_id("filesExplorer.copy"), Some(Target::Widget(Widget::ExplorerCopy)));
        assert_eq!(target_by_id("editor.action.notHere"), None);
        assert_eq!(target_by_id("eamodio.gitlens.showQuickRepoStatus"), Some(Target::Ext("eamodio.gitlens.showQuickRepoStatus".into())));
        // Every id resolves back to its command.
        for c in all_commands() {
            assert_eq!(target_by_id(&command_id(c)), Some(Target::Cmd(c)), "{c:?}");
        }
        for w in Widget::ALL {
            assert_eq!(target_by_id(w.id()), Some(Target::Widget(*w)));
        }
        for (id, _) in VSCODE_IDS {
            assert!(target_by_id(id).is_some(), "{id}");
        }
    }

    #[test]
    fn defaults_keep_the_old_lookup() {
        let km = build("").unwrap();
        let c = ctx(Focus::Editor);
        let resolve_first = |s, c: &KeyContext| km.resolve_first(s, c);
        let shortcut = |cmd| km.binding_for(&Target::Cmd(cmd)).map(|b| keys_display(b.keys));
        let one = |s: &str| match resolve_first(k(s), &c) {
            (First::Single(_), Some(b)) => Some(b.target),
            _ => None,
        };
        // BINDINGS is first-match-wins: ⌥⌘C is Copy Path, ⇧⌘P the palette.
        assert_eq!(one("alt+cmd+c"), Some(Target::Cmd(Command::CopyPath)));
        assert_eq!(one("shift+cmd+p"), Some(Target::Cmd(Command::CommandPalette)));
        assert_eq!(one("alt+cmd+y"), Some(Target::Cmd(Command::GitStageHunk)));
        assert_eq!(resolve_first(k("cmd+k"), &c).0, First::Prefix);
        // Every BINDINGS row is still what its key runs in the editor
        // (unless a context row says otherwise for that key).
        for b in commands::BINDINGS {
            let first = commands::BINDINGS.iter().find(|x| x.combo == b.combo).map(|x| x.command);
            if let (First::Single(_), Some(got)) = resolve_first(b.combo, &c) {
                if got.when.is_none() {
                    assert_eq!(Some(got.target), first.map(Target::Cmd), "{:?}", b.combo);
                }
            }
        }
        assert_eq!(shortcut(Command::Save).as_deref(), Some(if cfg!(target_os = "macos") { "⌘S" } else { "^S" }));
        assert_eq!(shortcut(Command::CommandPalette), Some(Combo { mods: PRIMARY | SHIFT, key: KeyId::Char('p') }.display()));
        assert_eq!(shortcut(Command::OpenKeyboardShortcuts).as_deref(), Some(if cfg!(target_os = "macos") { "⌘K ⌘S" } else { "^K ^S" }));
        assert!(km.binding_for(&Target::Cmd(Command::OpenKeyboardShortcuts)).is_some_and(|b| b.keys.1.is_some()));
    }

    #[test]
    fn context_bindings_and_chords() {
        let km = build("").unwrap();
        let resolve_first = |s, c: &KeyContext| km.resolve_first(s, c);
        let resolve_second = |a, b, c: &KeyContext| km.resolve_second(a, b, c);
        let single =|s: &str, f: Focus| match resolve_first(k(s), &ctx(f)) {
            (First::Single(_), Some(b)) => Some(b.target),
            (First::Prefix, _) => Some(Target::Ext("<prefix>".into())),
            _ => None,
        };
        assert_eq!(single("cmd+k", Focus::Terminal), Some(Target::Cmd(Command::ClearTerminal)));
        assert_eq!(single("cmd+k", Focus::Editor), Some(Target::Ext("<prefix>".into())));
        assert_eq!(single("alt+cmd+c", Focus::FindBar), Some(Target::Cmd(Command::ToggleFindCase)));
        assert_eq!(single("alt+cmd+c", Focus::Explorer), Some(Target::Widget(Widget::ExplorerCopyPath)));
        assert_eq!(single("alt+cmd+c", Focus::SearchView), Some(Target::Widget(Widget::SearchToggleCase)));
        assert_eq!(single("cmd+v", Focus::Terminal), Some(Target::Widget(Widget::TerminalPaste)));
        assert_eq!(single("ctrl+tab", Focus::Terminal), Some(Target::Cmd(Command::NextTerminal)));
        assert_eq!(single("ctrl+tab", Focus::Editor), Some(Target::Widget(Widget::TabSwitcher)));
        assert_eq!(single("ctrl+tab", Focus::Chat), Some(Target::Cmd(Command::NextTab)));
        // The allow-list as context: ⌘Z does nothing from the terminal, ⌘S does.
        assert_eq!(single("cmd+z", Focus::Terminal), None);
        assert_eq!(single("cmd+s", Focus::Terminal), Some(Target::Cmd(Command::Save)));
        // Approval keys need a pending card.
        let mut c = ctx(Focus::Chat);
        assert_eq!(resolve_first(k("cmd+y"), &c).1.map(|b| b.target), Some(Target::Cmd(Command::Redo)));
        c.approval_pending = true;
        assert_eq!(resolve_first(k("cmd+y"), &c).1.map(|b| b.target), Some(Target::Widget(Widget::ChatAllowOnce)));
        assert_eq!(resolve_first(k("alt+cmd+y"), &c).1.map(|b| b.target), Some(Target::Widget(Widget::ChatAllowAlways)));
        let mut e = ctx(Focus::Editor);
        e.approval_pending = true;
        assert_eq!(resolve_first(k("alt+cmd+y"), &e).1.map(|b| b.target), Some(Target::Cmd(Command::GitStageHunk)));
        assert_eq!(resolve_first(k("alt+cmd+z"), &e).1.map(|b| b.target), Some(Target::Widget(Widget::ChatDeny)));
        // Chords.
        let ed = ctx(Focus::Editor);
        assert_eq!(resolve_second(k("cmd+k"), k("cmd+s"), &ed).map(|b| b.target), Some(Target::Cmd(Command::OpenKeyboardShortcuts)));
        assert_eq!(resolve_second(k("cmd+k"), k("m"), &ed).map(|b| b.target), Some(Target::Cmd(Command::ChangeLanguageMode)));
        assert!(resolve_second(k("cmd+k"), k("cmd+9"), &ed).is_none());
        // Panes and the inline assistant (merged tracks).
        assert_eq!(resolve_second(k("cmd+k"), k("cmd+left"), &ed).map(|b| b.target), Some(Target::Cmd(Command::FocusGroupLeft)));
        assert_eq!(resolve_second(k("cmd+k"), k("cmd+\\"), &ed).map(|b| b.target), Some(Target::Cmd(Command::SplitEditorDown)));
        assert_eq!(single("cmd+i", Focus::Terminal), Some(Target::Cmd(Command::InlineAssist)));
        assert_eq!(single("cmd+i", Focus::Editor), Some(Target::Cmd(Command::InlineAssist)));
        assert_eq!(single("shift+escape", Focus::Terminal), None);
        // Outline and tests (merged tracks).
        assert_eq!(resolve_second(k("cmd+k"), k("cmd+3"), &ed).map(|b| b.target), Some(Target::Cmd(Command::FoldLevel(3))));
        assert_eq!(resolve_second(k("cmd+;"), k("a"), &ed).map(|b| b.target), Some(Target::Cmd(Command::RunAllTests)));
        assert_eq!(single("ctrl+cmd+t", Focus::Editor), Some(Target::Cmd(Command::RunTestAtCursor)));
        // Threads and polish (merged tracks).
        assert_eq!(single("cmd+n", Focus::Chat), Some(Target::Cmd(Command::ClaudeNewConversation)));
        assert_eq!(single("cmd+n", Focus::Editor), Some(Target::Cmd(Command::NewFile)));
        assert_eq!(single("cmd+f", Focus::Chat), Some(Target::Widget(Widget::ChatFind)));
        assert_eq!(single("shift+cmd+]", Focus::Chat), Some(Target::Cmd(Command::ClaudeNextConversation)));
        assert_eq!(resolve_second(k("cmd+k"), k("z"), &ed).map(|b| b.target), Some(Target::Cmd(Command::ToggleZenMode)));
    }

    #[test]
    fn user_file_overrides_removes_and_adds() {
        let text = r#"[
            // rebind
            { "key": "cmd+shift+k", "command": "editor.action.commentLine", "when": "editorLangId == python" },
            { "key": "cmd+shift+k", "command": "-editor.action.deleteLines" },
            { "key": "cmd+k cmd+d", "command": "editor.action.deleteLines" },
            { "key": "cmd+alt+k", "command": "eamodio.gitlens.toggle" },
            { "key": "cmd+k", "command": "-workbench.action.terminal.clear", "when": "terminalFocus" },
            { "key": "cmd+nope", "command": "x" },
            { "key": "f6", "command": "editor.action.unknownThing" },
            { "key": "f7", "command": "ide2.save", "when": "a &&" },
        ]"#;
        let km = build(text).unwrap();
        assert_eq!(km.applied, 5, "{:?}", km.problems);
        assert_eq!(km.problems.len(), 3, "{:?}", km.problems);
        assert!(km.problems[0].starts_with("line 8"), "{:?}", km.problems);
        let resolve_first = |s, c: &KeyContext| km.resolve_first(s, c);
        let resolve_second = |a, b, c: &KeyContext| km.resolve_second(a, b, c);
        let shortcut = |cmd| km.binding_for(&Target::Cmd(cmd)).map(|b| keys_display(b.keys));
        let mut py = ctx(Focus::Editor);
        py.lang = "python".into();
        let rs = KeyContext { lang: "rust".into(), ..ctx(Focus::Editor) };
        let t = |s: &str, c: &KeyContext| resolve_first(k(s), c).1.map(|b| b.target);
        assert_eq!(t("cmd+shift+k", &py), Some(Target::Cmd(Command::ToggleLineComment)));
        // The default (Delete Line) is removed: nothing in Rust.
        assert_eq!(t("cmd+shift+k", &rs), None);
        assert_eq!(resolve_second(k("cmd+k"), k("cmd+d"), &rs).map(|b| b.target), Some(Target::Cmd(Command::DeleteLine)));
        assert_eq!(shortcut(Command::DeleteLine).as_deref(), Some(if cfg!(target_os = "macos") { "⌘K ⌘D" } else { "^K ^D" }));
        assert_eq!(t("alt+cmd+k", &rs), Some(Target::Ext("eamodio.gitlens.toggle".into())));
        // ⌘K in the terminal now starts the chords.
        assert_eq!(resolve_first(k("cmd+k"), &ctx(Focus::Terminal)).0, First::Prefix);
    }

    /// A plain letter is typing, never a shortcut: reported, not bound.
    #[test]
    fn a_plain_letter_is_reported_not_bound() {
        let km = build("[\n { \"key\": \"a\", \"command\": \"ide2.save\" },\n { \"key\": \"cmd+k a\", \"command\": \"ide2.save\" }\n]").unwrap();
        assert_eq!(km.applied, 1, "{:?}", km.problems);
        assert!(km.problems[0].starts_with("line 2: \"a\" alone is typing"), "{:?}", km.problems);
    }

    /// ⌘K in the Debug Console clears it, as its hint says (qa2-app: it
    /// started a chord there).
    #[test]
    fn cmd_k_clears_the_debug_console() {
        let km = build("").unwrap();
        let t = |s: &str, f: Focus| km.resolve_first(k(s), &ctx(f));
        assert_eq!(t("cmd+k", Focus::DebugConsole).1.map(|b| b.target), Some(Target::Widget(Widget::DebugConsoleClear)));
        assert_eq!(t("cmd+k", Focus::Editor).0, First::Prefix);
    }

    /// A user file of 500 entries (qa2-app): resolving a key stays well
    /// under a keystroke's budget (it runs on every key press).
    #[test]
    fn five_hundred_user_entries_resolve_fast() {
        let mut text = String::from("[\n");
        for i in 0..500 {
            let key = format!("ctrl+alt+shift+f{}", 1 + i % 12);
            let when = match i % 3 {
                0 => "editorLangId == python && !inDebugRepl".to_string(),
                1 => format!("resourceFilename == 'f{i}.rs' || terminalFocus"),
                _ => "editorTextFocus && !editorReadonly".to_string(),
            };
            text.push_str(&format!("  {{ \"key\": \"{key}\", \"command\": \"ide2.save\", \"when\": \"{when}\" }},\n"));
        }
        text.push(']');
        let km = build(&text).unwrap();
        assert_eq!(km.applied, 500, "{:?}", km.problems);
        let c = ctx(Focus::Editor);
        let keys = [k("cmd+s"), k("cmd+k"), k("ctrl+alt+shift+f5"), k("escape"), k("cmd+shift+p")];
        let t = std::time::Instant::now();
        let n = 2000;
        for i in 0..n {
            std::hint::black_box(km.resolve_first(keys[i % keys.len()], &c));
        }
        let per_key = t.elapsed() / n as u32;
        // Debug build, every binding's `when` evaluated: a few µs.
        assert!(per_key < std::time::Duration::from_micros(500), "{per_key:?} per key");
        eprintln!("keymap: {} bindings, {per_key:?} per key (debug build)", km.list.len());
    }

    #[test]
    fn bad_file_is_an_error_with_a_place() {
        let e = build("[\n { \"key\": \"a\" \"command\": \"b\" }\n]").err().unwrap();
        assert_eq!(e.line, 2);
    }
}
