//! Command registry + keymap.
//!
//! Every user-invocable action is a [`Command`]; menus, the command palette
//! (Cmd+Shift+P), the right-click menus and the keyboard all dispatch through
//! `App::run_command`. Bindings are expressed on the *unshifted* key with a
//! modifier mask, so `Cmd+Shift+[` is `(CMD|SHIFT, '[')` and works whatever
//! character the OS reports for the shifted key.

use winit::event::ElementState;
use winit::keyboard::{Key, ModifiersState, NamedKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    // File
    NewFile,
    OpenFile,
    OpenFolder,
    OpenRecent,
    /// The n-th folder of the native File › Open Recent menu.
    OpenRecentProject(usize),
    ClearRecentProjects,
    Save,
    SaveAs,
    SaveAll,
    CloseTab,
    CloseOtherTabs,
    CloseAllTabs,
    CloseTabsToLeft,
    CloseTabsToRight,
    CloseSavedTabs,
    TogglePinTab,
    KeepEditorOpen,
    ReopenClosedTab,
    NextTab,
    PrevTab,
    Tab(usize),
    RenameFile,
    DeleteFile,
    ExplorerNewFile,
    ExplorerNewFolder,
    RevealInFinder,
    CopyPath,
    CopyRelativePath,
    ReloadFile,
    ReopenWithEncoding,
    SaveWithEncoding,
    Quit,
    // Edit
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    SelectLine,
    SelectWord,
    DuplicateLine,
    DeleteLine,
    MoveLineUp,
    MoveLineDown,
    JoinLines,
    /// Reflow the comment / paragraph at the cursor (or the selected lines)
    /// to `preferred_line_length`, keeping comment markers and list markers.
    Rewrap,
    Transpose,
    ToggleLineComment,
    /// ⌘K ⌘C / ⌘K ⌘U: comment / uncomment the selected lines (`keymap_app.rs`).
    AddLineComment,
    RemoveLineComment,
    ToggleBlockComment,
    Indent,
    Outdent,
    NewlineBelow,
    NewlineAbove,
    DeleteWordLeft,
    DeleteWordRight,
    DeleteToLineStart,
    DeleteToLineEnd,
    UpperCase,
    LowerCase,
    TitleCase,
    SnakeCase,
    CamelCase,
    SortLines,
    SortLinesReverse,
    ReverseLines,
    UniqueLines,
    TrimTrailingWhitespace,
    // Line endings and indentation of the active file (status bar).
    ChangeEndOfLine,
    ChangeIndentation,
    IndentUsingSpaces,
    IndentUsingTabs,
    DetectIndentation,
    ConvertIndentationToSpaces,
    ConvertIndentationToTabs,
    // Selection / multi-cursor
    SelectNextOccurrence,
    SelectAllOccurrences,
    AddCursorAbove,
    AddCursorBelow,
    SplitSelectionIntoLines,
    ExpandSelection,
    ShrinkSelection,
    GoToMatchingBracket,
    // Folding
    Fold,
    Unfold,
    ToggleFold,
    FoldAll,
    UnfoldAll,
    /// Fold every function and method body (`outline_ui.rs`).
    FoldFunctions,
    /// Fold the regions at nesting level N (1 = outermost).
    FoldLevel(u8),
    // Code intelligence
    FormatDocument,
    RestartLanguageServer,
    RenameSymbol,
    CodeActions,
    GoToDefinition,
    GoToTypeDefinition,
    GoToImplementation,
    GoToDeclaration,
    FindReferences,
    ShowHover,
    /// Set the active file's language by hand (status-bar language button).
    ChangeLanguageMode,
    TriggerCompletion,
    /// Words from the open files in the completion list (`word_complete.rs`).
    ShowWordCompletions,
    NextDiagnostic,
    PrevDiagnostic,
    // Navigation
    FileFinder,
    CommandPalette,
    GoToLine,
    GoToSymbol,
    /// ⌘T: `workspace/symbol` across the running language servers.
    GoToWorkspaceSymbol,
    /// The caret to the next / previous symbol of the outline.
    NextSymbol,
    PrevSymbol,
    /// Select the symbol around the selection (again: its parent).
    SelectEnclosingSymbol,
    /// Callers / callees of the function at the caret, in the Outline view.
    ShowCallHierarchy,
    NavBack,
    NavForward,
    ScrollCursorCenter,
    ScrollCursorTop,
    ScrollCursorBottom,
    // Find
    Find,
    Replace,
    FindInFiles,
    /// The Search view with its Replace field focused (VS Code's ⇧⌘H).
    ReplaceInFiles,
    StructuralSearch,
    FindNext,
    FindPrev,
    ToggleFindCase,
    ToggleFindWholeWord,
    ToggleFindRegex,
    ToggleFindInSelection,
    UseSelectionForFind,
    NextSearchResult,
    PrevSearchResult,
    QuickTextSearch,
    // View
    ToggleSidebar,
    ToggleTerminal,
    ToggleProblems,
    /// The Timeline strip: everything that happened in the workspace, to
    /// scrub back through and restore.
    ToggleTimeline,
    /// The Resource Meter: what the editor and everything it started cost.
    ShowResourceMeter,
    ToggleChat,
    /// Claude panel conversations (`threads.rs`): a new one beside the
    /// others, the next / previous, History, rename and close the one shown.
    ClaudeNewConversation,
    ClaudeNextConversation,
    ClaudePrevConversation,
    ClaudeConversationHistory,
    ClaudeRenameConversation,
    ClaudeCloseConversation,
    /// The editor follows the conversation in view to each file it reads or
    /// edits; the conversation as a Markdown tab.
    ClaudeFollowAgent,
    ClaudeExportConversation,
    ToggleBrowser,
    SplitEditor,
    MoveEditorToOtherGroup,
    FocusOtherGroup,
    JoinEditorGroups,
    // Editor panes in four directions (`panes_app.rs`).
    SplitEditorDown,
    SplitEditorLeft,
    SplitEditorUp,
    CloseEditorGroup,
    FocusGroupLeft,
    FocusGroupRight,
    FocusGroupUp,
    FocusGroupDown,
    FocusNextGroup,
    FocusPrevGroup,
    MoveEditorLeft,
    MoveEditorRight,
    MoveEditorUp,
    MoveEditorDown,
    MoveEditorToPrevGroup,
    ToggleMaximizeGroup,
    EvenGroupSizes,
    OpenDefinitionToSide,
    FocusExplorer,
    FocusSearch,
    FocusSourceControl,
    FocusDebug,
    /// The Outline view (the active file's symbols).
    FocusOutline,
    /// The Extensions view (marketplace and installed extensions).
    ShowExtensions,
    ShowOutput,
    OpenExtensionSettings,
    RestartExtensionHost,
    /// Pick a colour theme, with a live preview.
    SelectColorTheme,
    /// Install an extension from a `.vsix` file.
    InstallExtensionVsix,
    /// Pick the file icon theme.
    SelectIconTheme,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    /// The Code Canvas: the whole project as a zoomable map of its code.
    ToggleCodeCanvas,
    ToggleMinimap,
    /// Zen mode: everything but the editor hidden, the text centred
    /// (`zen.rs`). VS Code's key is the chord ⌘K Z.
    ToggleZenMode,
    /// The editor column centred at a readable width, nothing else hidden.
    ToggleCenteredLayout,
    /// Jump labels on every place a typed character appears on screen
    /// (`jump.rs`; vim: `gz`).
    JumpToText,
    ToggleRelativeLineNumbers,
    ToggleWordWrap,
    ToggleVimMode,
    ToggleInlineBlame,
    ToggleTheme,
    OpenSettings,
    /// The user's `settings.json` in an editor tab.
    OpenSettingsJson,
    /// `<project>/.ide2/settings.json` (created if missing).
    OpenProjectSettings,
    /// Copilot ghost text on / off (also the status bar switch).
    ToggleInlineCompletions,
    OpenKeybindings,
    /// The Keyboard Shortcuts editor (⌘K ⌘S, `keymap_editor.rs`).
    OpenKeyboardShortcuts,
    ImportVsCodeKeybindings,
    /// Log every key, its context and the binding chosen.
    ToggleKeybindingsTroubleshooting,
    RevealActiveFile,
    CollapseTree,
    // Debug
    DebugStart,
    DebugStepOver,
    DebugStepInto,
    DebugStepOut,
    DebugStop,
    ToggleBreakpoint,
    /// The debugger for the person at the keyboard (`debug_ui.rs`).
    DebugPause,
    DebugRunToCursor,
    DebugEvaluateSelection,
    DebugAddWatch,
    DebugConditionalBreakpoint,
    DebugAddLogpoint,
    DebugRemoveAllBreakpoints,
    DebugToggleAllBreakpoints,
    DebugAddConfiguration,
    DebugAttach,
    DebugSelectThread,
    // Run: the active file / tests / any detected task, in a terminal.
    Run,
    /// Run the active file with a sampling profiler: the heat map.
    RunWithProfiler,
    /// The same two, asking for the program's arguments first (kept per
    /// file for later runs).
    RunWithArgs,
    RunWithProfilerArgs,
    ClearProfile,
    ToggleHeatMap,
    ShowHotSpots,
    RunTests,
    /// Tests from the editor (`test_ui.rs`): the test / suite / main at the
    /// caret, the active file's, the last run again, every test, the
    /// failed ones; Debug Test at Cursor; Stop.
    RunTestAtCursor,
    DebugTestAtCursor,
    RunTestsInFile,
    RerunLastTest,
    RunAllTests,
    RunFailedTests,
    StopTestRun,
    RunTestAtCursorWithCoverage,
    RunTestsInFileWithCoverage,
    /// Coverage from an lcov / coverage.json / Cobertura / Go profile file.
    LoadCoverageFile,
    ToggleCoverage,
    ClearTestResults,
    /// Run the active file's tests again whenever it is saved.
    ToggleTestWatch,
    FocusTestExplorer,
    RunTask,
    RerunTask,
    DebugSelect,
    /// Ask Claude to find a bug by running the program under the debugger.
    DebugWithClaude,
    DebugRestart,
    ToggleDebugConsole,
    FlutterHotReload,
    FlutterHotRestart,
    FlutterSelectDevice,
    MarkdownPreview,
    // Web
    OrganizeImports,
    FixAll,
    LivePreview,
    StopLivePreview,
    ToggleLiveValues,
    ClearLiveValues,
    /// Inspect to Source: pick an element of the browser panel's page.
    InspectElement,
    /// The element(s) the HTML tag / JSX at the caret made, flashed in the page.
    RevealInPage,
    OpenDevServer,
    OpenInDefaultBrowser,
    // Cargo (Rust projects): run in the integrated terminal.
    CargoRun,
    CargoBuild,
    CargoCheck,
    CargoTest,
    CargoClippy,
    CargoFmt,
    // Git
    GitStageAll,
    GitUnstageAll,
    GitCommit,
    GitRefresh,
    GitSwitchBranch,
    GitPull,
    GitPush,
    GitFetch,
    GitSync,
    GitStash,
    GitStashUntracked,
    GitStashPop,
    GitStashApply,
    GitStashDrop,
    GitViewHistory,
    GitFileHistory,
    MergeAcceptCurrent,
    MergeAcceptIncoming,
    MergeAcceptBoth,
    MergeNextConflict,
    TsCheckProject,
    GitOpenChanges,
    GitOpenFile,
    GitDiscardFile,
    GitDiscardAll,
    GitRevertChange,
    GitCommitAmend,
    GitUncommit,
    GitGenerateCommitMessage,
    /// Next / previous change against HEAD in the editor (wraps).
    GitNextChange,
    GitPrevChange,
    /// Show the change at the caret inline (removed lines, buttons).
    GitToggleHunk,
    /// Stage (or unstage, when staged) the change at the caret.
    GitStageHunk,
    GitStageHunkAndNext,
    GitPullRebase,
    GitForcePush,
    GitInit,
    GitCopyPermalink,
    GitDeleteBranch,
    GitRenameBranch,
    /// Every uncommitted change in one tab (`diff_tab.rs`).
    GitOpenProjectDiff,
    /// The work tree against the merge base with a branch.
    GitCompareWithBranch,
    /// A stash's changes in a diff tab.
    GitShowStash,
    /// Every line's author and age in a column left of the line numbers.
    ToggleBlameColumn,
    /// The clipboard against the selection (or the file), in a diff tab.
    DiffClipboardWithSelection,
    /// Claude's changes in the editor (`agent_review.rs`): keep / reject
    /// the one at the caret, all of the file's, next / previous.
    AgentKeepHunk,
    AgentRejectHunk,
    AgentKeepAll,
    AgentRejectAll,
    AgentNextHunk,
    AgentPrevHunk,
    /// Inline assistant (`inline_assist.rs`): ask Claude to rewrite the
    /// selection (or write at the caret); in the terminal, a command.
    InlineAssist,
    /// The inline assistant, filled in to explain / fix the selection or
    /// the problem at the caret.
    InlineAssistExplain,
    InlineAssistFix,
    // Misc
    About,
    /// The Welcome page, its sheets and the Help menu (`onboarding.rs`).
    Welcome,
    CloneRepository,
    ImportFromVsCode,
    SetupCheck,
    GettingStarted,
    ReleaseNotes,
    ReportIssue,
    CopySystemInfo,
    ConfigureSnippets,
    NewTerminal,
    KillTerminal,
    NextTerminal,
    PrevTerminal,
    ClearTerminal,
    /// Symlink the `ide2` command into a folder on `PATH` (`cli.rs`).
    InstallCliCommand,
}

impl Command {
    /// Shortcuts that still make sense while the keyboard is in one of the
    /// app's text fields (the Claude prompt, a search box…): saving, moving
    /// between panels and tabs, pickers, build and debug. Everything else
    /// edits or navigates the code editor and must not fire from a field.
    pub fn allowed_while_typing(self) -> bool {
        use Command::*;
        matches!(
            self,
            NewFile
                | OpenFile
                | OpenFolder
                | Save
                | SaveAs
                | SaveAll
                | CloseTab
                | CloseOtherTabs
                | CloseAllTabs
                | CloseTabsToLeft
                | CloseTabsToRight
                | CloseSavedTabs
                | TogglePinTab
                | KeepEditorOpen
                | OpenRecent
                | ReopenClosedTab
                | NextTab
                | PrevTab
                | Tab(_)
                | Quit
                | FileFinder
                | CommandPalette
                | GoToLine
                | GoToSymbol
                | GoToWorkspaceSymbol
                | FocusOutline
                | Find
                | Replace
                | FindInFiles
                | ReplaceInFiles
                | StructuralSearch
                | NextSearchResult
                | PrevSearchResult
                | QuickTextSearch
                | ToggleSidebar
                | ToggleTerminal
                | ToggleProblems
                | ToggleTimeline
                | ShowResourceMeter
                | ToggleChat
                | ClaudeNewConversation
                | ClaudeNextConversation
                | ClaudePrevConversation
                | ClaudeConversationHistory
                | ClaudeRenameConversation
                | ClaudeCloseConversation
                | ClaudeFollowAgent
                | ClaudeExportConversation
                | ToggleBrowser
                | InspectElement
                | ToggleCodeCanvas
                | FocusExplorer
                | FocusSearch
                | FocusSourceControl
                | FocusDebug
                | ShowExtensions
                | ShowOutput
                | OpenExtensionSettings
                | RestartExtensionHost
                | SelectColorTheme
                | InstallExtensionVsix
                | SelectIconTheme
                | ZoomIn
                | ZoomOut
                | ZoomReset
                | ToggleTheme
                | OpenSettings
                | OpenKeyboardShortcuts
                | DebugStart
                | DebugStepOver
                | DebugStepInto
                | DebugStepOut
                | DebugStop
                | DebugPause
                | Run
                | RunWithProfiler
                | RunWithArgs
                | RunWithProfilerArgs
                | RunTests
                | RerunLastTest
                | RunAllTests
                | StopTestRun
                | FocusTestExplorer
                | RunTask
                | RerunTask
                | DebugSelect
                | DebugWithClaude
                | CargoRun
                | CargoBuild
                | CargoCheck
                | CargoTest
                | CargoClippy
                | CargoFmt
                | GitRefresh
                | GitSwitchBranch
                | GitPull
                | GitPush
                | GitFetch
                | GitSync
                | NewTerminal
                | KillTerminal
                | NextTerminal
                | PrevTerminal
        )
    }

    pub fn label(self) -> String {
        use Command::*;
        let s = match self {
            NewFile => "New Untitled File",
            OpenFile => "Open File…",
            OpenFolder => "Open Folder…",
            OpenRecent => "Open Recent…",
            OpenRecentProject(n) => return format!("Open Recent Folder {}", n + 1),
            ClearRecentProjects => "Clear Recently Opened",
            Save => "Save",
            SaveAs => "Save As…",
            SaveAll => "Save All",
            CloseTab => "Close Editor",
            CloseOtherTabs => "Close Other Editors",
            CloseAllTabs => "Close All Editors",
            CloseTabsToLeft => "Close Editors to the Left",
            CloseTabsToRight => "Close Editors to the Right",
            CloseSavedTabs => "Close Saved Editors",
            TogglePinTab => "Pin / Unpin Editor",
            KeepEditorOpen => "Keep Editor Open (end preview)",
            ReopenClosedTab => "Reopen Closed Editor",
            NextTab => "Next Editor",
            PrevTab => "Previous Editor",
            Tab(n) => return format!("Go to Editor {n}"),
            RenameFile => "Rename File…",
            DeleteFile => "Move File to Trash",
            ExplorerNewFile => "New File in Explorer…",
            ExplorerNewFolder => "New Folder in Explorer…",
            RevealInFinder => "Reveal in Finder",
            CopyPath => "Copy Path",
            CopyRelativePath => "Copy Relative Path",
            ReloadFile => "Reload File from Disk",
            ReopenWithEncoding => "Reopen with Encoding…",
            SaveWithEncoding => "Save with Encoding…",
            Quit => "Quit",
            Undo => "Undo",
            Redo => "Redo",
            Cut => "Cut",
            Copy => "Copy",
            Paste => "Paste",
            SelectAll => "Select All",
            SelectLine => "Select Line",
            SelectWord => "Select Word",
            DuplicateLine => "Duplicate Line",
            DeleteLine => "Delete Line",
            MoveLineUp => "Move Line Up",
            MoveLineDown => "Move Line Down",
            JoinLines => "Join Lines",
            Rewrap => "Rewrap",
            Transpose => "Transpose Characters",
            ToggleLineComment => "Toggle Line Comment",
            AddLineComment => "Add Line Comment",
            RemoveLineComment => "Remove Line Comment",
            ToggleBlockComment => "Toggle Block Comment",
            Indent => "Indent Line",
            Outdent => "Outdent Line",
            NewlineBelow => "Insert Line Below",
            NewlineAbove => "Insert Line Above",
            DeleteWordLeft => "Delete Word Left",
            DeleteWordRight => "Delete Word Right",
            DeleteToLineStart => "Delete to Line Start",
            DeleteToLineEnd => "Delete to Line End",
            UpperCase => "Transform to Uppercase",
            LowerCase => "Transform to Lowercase",
            TitleCase => "Transform to Title Case",
            SnakeCase => "Transform to snake_case",
            CamelCase => "Transform to camelCase",
            SortLines => "Sort Lines Ascending",
            SortLinesReverse => "Sort Lines Descending",
            ReverseLines => "Reverse Lines",
            UniqueLines => "Delete Duplicate Lines",
            TrimTrailingWhitespace => "Trim Trailing Whitespace",
            ChangeEndOfLine => "Change End of Line Sequence",
            ChangeIndentation => "Change Indentation…",
            IndentUsingSpaces => "Indent Using Spaces",
            IndentUsingTabs => "Indent Using Tabs",
            DetectIndentation => "Detect Indentation from Content",
            ConvertIndentationToSpaces => "Convert Indentation to Spaces",
            ConvertIndentationToTabs => "Convert Indentation to Tabs",
            SelectNextOccurrence => "Add Selection to Next Find Match",
            SelectAllOccurrences => "Select All Occurrences",
            AddCursorAbove => "Add Cursor Above",
            AddCursorBelow => "Add Cursor Below",
            SplitSelectionIntoLines => "Split Selection into Lines",
            ExpandSelection => "Expand Selection",
            ShrinkSelection => "Shrink Selection",
            GoToMatchingBracket => "Go to Matching Bracket",
            Fold => "Fold",
            Unfold => "Unfold",
            ToggleFold => "Toggle Fold",
            FoldAll => "Fold All",
            UnfoldAll => "Unfold All",
            FoldFunctions => "Fold All Function Bodies",
            FoldLevel(1) => "Fold Level 1",
            FoldLevel(2) => "Fold Level 2",
            FoldLevel(3) => "Fold Level 3",
            FoldLevel(4) => "Fold Level 4",
            FoldLevel(_) => "Fold Level 5",
            FormatDocument => "Format Document",
            RestartLanguageServer => "Restart Language Server",
            RenameSymbol => "Rename Symbol",
            CodeActions => "Code Actions…",
            GoToDefinition => "Go to Definition",
            GoToTypeDefinition => "Go to Type Definition",
            GoToImplementation => "Go to Implementations",
            GoToDeclaration => "Go to Declaration",
            FindReferences => "Find All References",
            ShowHover => "Show Hover",
            ChangeLanguageMode => "Change Language Mode…",
            TriggerCompletion => "Trigger Suggest",
            ShowWordCompletions => "Show Word Completions",
            NextDiagnostic => "Go to Next Problem",
            PrevDiagnostic => "Go to Previous Problem",
            FileFinder => "Go to File…",
            CommandPalette => "Command Palette…",
            GoToLine => "Go to Line…",
            GoToSymbol => "Go to Symbol in Editor…",
            GoToWorkspaceSymbol => "Go to Symbol in Workspace…",
            NextSymbol => "Go to Next Symbol",
            PrevSymbol => "Go to Previous Symbol",
            SelectEnclosingSymbol => "Select Enclosing Symbol",
            ShowCallHierarchy => "Show Call Hierarchy",
            NavBack => "Go Back",
            NavForward => "Go Forward",
            ScrollCursorCenter => "Scroll Cursor to Center",
            ScrollCursorTop => "Scroll Cursor to Top",
            ScrollCursorBottom => "Scroll Cursor to Bottom",
            Find => "Find",
            Replace => "Replace",
            FindInFiles => "Find in Files",
            ReplaceInFiles => "Replace in Files",
            StructuralSearch => "Structural Search",
            FindNext => "Find Next",
            FindPrev => "Find Previous",
            ToggleFindCase => "Find: Toggle Match Case",
            ToggleFindWholeWord => "Find: Toggle Whole Word",
            ToggleFindRegex => "Find: Toggle Regex",
            ToggleFindInSelection => "Find: Toggle Find in Selection",
            UseSelectionForFind => "Find: Use Selection for Find",
            NextSearchResult => "Search: Go to Next Result",
            PrevSearchResult => "Search: Go to Previous Result",
            QuickTextSearch => "Search: Quick Text Search",
            ToggleSidebar => "Toggle Sidebar",
            ToggleTerminal => "Toggle Terminal",
            ToggleProblems => "Toggle Problems",
            ToggleTimeline => "Toggle Timeline (workspace history)",
            ShowResourceMeter => "Show Resource Meter",
            ToggleChat => "Toggle AI Chat",
            ClaudeNewConversation => "Claude: New Conversation",
            ClaudeNextConversation => "Claude: Next Conversation",
            ClaudePrevConversation => "Claude: Previous Conversation",
            ClaudeConversationHistory => "Claude: Conversation History…",
            ClaudeRenameConversation => "Claude: Rename Conversation",
            ClaudeCloseConversation => "Claude: Close Conversation",
            ClaudeFollowAgent => "Claude: Follow the Agent (toggle)",
            ClaudeExportConversation => "Claude: Export Conversation as Markdown",
            ToggleBrowser => "Toggle Browser",
            SplitEditor => "Split Editor Right",
            MoveEditorToOtherGroup => "Move Editor into Other Group",
            FocusOtherGroup => "Focus Other Editor Group",
            JoinEditorGroups => "Join Editor Groups (close split)",
            SplitEditorDown => "Split Editor Down",
            SplitEditorLeft => "Split Editor Left",
            SplitEditorUp => "Split Editor Up",
            CloseEditorGroup => "Close Editor Group",
            FocusGroupLeft => "Focus Left Editor Group",
            FocusGroupRight => "Focus Right Editor Group",
            FocusGroupUp => "Focus Editor Group Above",
            FocusGroupDown => "Focus Editor Group Below",
            FocusNextGroup => "Focus Next Editor Group",
            FocusPrevGroup => "Focus Previous Editor Group",
            MoveEditorLeft => "Move Editor into Left Group",
            MoveEditorRight => "Move Editor into Right Group",
            MoveEditorUp => "Move Editor into Group Above",
            MoveEditorDown => "Move Editor into Group Below",
            MoveEditorToPrevGroup => "Move Editor into Previous Group",
            ToggleMaximizeGroup => "Toggle Maximize Editor Group",
            EvenGroupSizes => "Reset Editor Group Sizes",
            OpenDefinitionToSide => "Open Definition to the Side",
            FocusExplorer => "Show Explorer",
            FocusSearch => "Show Search",
            FocusSourceControl => "Show Source Control",
            FocusDebug => "Show Run and Debug",
            FocusOutline => "Focus Outline",
            ShowExtensions => "Show Extensions",
            ShowOutput => "Show Output (extensions)",
            OpenExtensionSettings => "Preferences: Open Extension Settings (JSON)",
            RestartExtensionHost => "Extensions: Restart Extension Host",
            SelectColorTheme => "Preferences: Colour Theme",
            InstallExtensionVsix => "Extensions: Install from VSIX…",
            SelectIconTheme => "Preferences: File Icon Theme",
            ZoomIn => "Zoom In",
            ZoomOut => "Zoom Out",
            ZoomReset => "Reset Zoom",
            ToggleCodeCanvas => "Toggle Code Canvas",
            ToggleMinimap => "Toggle Minimap",
            ToggleZenMode => "View: Toggle Zen Mode",
            ToggleCenteredLayout => "View: Toggle Centered Layout",
            JumpToText => "Go: Jump to Text (Labels)",
            ToggleRelativeLineNumbers => "Toggle Relative Line Numbers",
            ToggleWordWrap => "Toggle Word Wrap",
            ToggleVimMode => "Toggle Vim Mode",
            ToggleInlineBlame => "Toggle Inline Git Blame",
            ToggleTheme => "Toggle Light/Dark Theme",
            OpenSettings => "Open Settings",
            OpenSettingsJson => "Preferences: Open User Settings (JSON)",
            OpenProjectSettings => "Open Project Settings",
            ToggleInlineCompletions => "Copilot: Toggle Inline Completions",
            OpenKeybindings => "Open Keyboard Shortcuts (JSON)",
            OpenKeyboardShortcuts => "Preferences: Open Keyboard Shortcuts",
            ImportVsCodeKeybindings => "Preferences: Import Keybindings from VS Code",
            ToggleKeybindingsTroubleshooting => "Developer: Toggle Keyboard Shortcuts Troubleshooting",
            RevealActiveFile => "Reveal Active File in Explorer",
            CollapseTree => "Collapse Folders in Explorer",
            DebugStart => "Debug: Start / Continue",
            DebugStepOver => "Debug: Step Over",
            DebugStepInto => "Debug: Step Into",
            DebugStepOut => "Debug: Step Out",
            DebugStop => "Debug: Stop",
            ToggleBreakpoint => "Debug: Toggle Breakpoint",
            DebugPause => "Debug: Pause",
            DebugRunToCursor => "Debug: Run to Cursor",
            DebugEvaluateSelection => "Debug: Evaluate Selection in Debug Console",
            DebugAddWatch => "Debug: Add to Watch",
            DebugConditionalBreakpoint => "Debug: Add Conditional Breakpoint…",
            DebugAddLogpoint => "Debug: Add Logpoint…",
            DebugRemoveAllBreakpoints => "Debug: Remove All Breakpoints",
            DebugToggleAllBreakpoints => "Debug: Enable / Disable All Breakpoints",
            DebugAddConfiguration => "Debug: Add Configuration…",
            DebugAttach => "Debug: Attach to Process…",
            DebugSelectThread => "Debug: Switch Thread…",
            Run => "Run Active File",
            RunWithProfiler => "Run with Profiler",
            RunWithArgs => "Run with Arguments…",
            RunWithProfilerArgs => "Run with Profiler (Arguments)…",
            ClearProfile => "Profiler: Clear Profile",
            ToggleHeatMap => "Profiler: Show / Hide Heat Map",
            ShowHotSpots => "Profiler: Show Hot Spots",
            RunTests => "Run Tests",
            RunTestAtCursor => "Run Test at Cursor",
            DebugTestAtCursor => "Debug Test at Cursor",
            RunTestsInFile => "Run Tests in File",
            RerunLastTest => "Rerun Last Test",
            RunAllTests => "Run All Tests",
            RunFailedTests => "Run Failed Tests",
            StopTestRun => "Stop Test Run",
            RunTestAtCursorWithCoverage => "Run Test at Cursor with Coverage",
            RunTestsInFileWithCoverage => "Run Tests in File with Coverage",
            LoadCoverageFile => "Load Coverage File…",
            ToggleCoverage => "Show / Hide Coverage",
            ClearTestResults => "Clear Test Results",
            ToggleTestWatch => "Watch Tests in File (run on save)",
            FocusTestExplorer => "Focus Test Explorer",
            RunTask => "Run Task…",
            RerunTask => "Rerun Last Task",
            DebugSelect => "Debug: Select and Start Debugging…",
            DebugWithClaude => "Debug: Ask Claude to Debug…",
            DebugRestart => "Debug: Restart",
            ToggleDebugConsole => "View: Toggle Debug Console",
            FlutterHotReload => "Flutter: Hot Reload",
            FlutterHotRestart => "Flutter: Hot Restart",
            FlutterSelectDevice => "Flutter: Select Device…",
            MarkdownPreview => "Markdown: Open Preview to the Side",
            OrganizeImports => "Organize Imports",
            FixAll => "Fix All Auto-Fixable Problems (ESLint)",
            LivePreview => "Live Preview: Show Page in Browser Panel",
            StopLivePreview => "Live Preview: Stop Server",
            ToggleLiveValues => "Toggle Live Values",
            ClearLiveValues => "Clear Live Values",
            InspectElement => "Inspect Element to Source",
            RevealInPage => "Reveal in Page",
            OpenDevServer => "Open Dev Server in Browser Panel",
            OpenInDefaultBrowser => "Open Page in Default Browser",
            CargoRun => "Cargo: Run",
            CargoBuild => "Cargo: Build",
            CargoCheck => "Cargo: Check",
            CargoTest => "Cargo: Test",
            CargoClippy => "Cargo: Clippy",
            CargoFmt => "Cargo: Format (rustfmt)",
            GitStageAll => "Git: Stage All Changes",
            GitUnstageAll => "Git: Unstage All Changes",
            GitCommit => "Git: Commit",
            GitRefresh => "Git: Refresh",
            GitSwitchBranch => "Git: Switch Branch…",
            GitPull => "Git: Pull",
            GitPush => "Git: Push",
            GitFetch => "Git: Fetch",
            GitSync => "Git: Sync (Pull, then Push)",
            GitStash => "Git: Stash",
            GitStashUntracked => "Git: Stash (Include Untracked)",
            GitStashPop => "Git: Pop Latest Stash",
            GitStashApply => "Git: Apply Stash…",
            GitStashDrop => "Git: Drop Stash…",
            GitViewHistory => "Git: View History…",
            GitFileHistory => "Git: View File History…",
            MergeAcceptCurrent => "Merge Conflict: Accept Current",
            MergeAcceptIncoming => "Merge Conflict: Accept Incoming",
            MergeAcceptBoth => "Merge Conflict: Accept Both",
            MergeNextConflict => "Merge Conflict: Next Conflict",
            TsCheckProject => "TypeScript: Check Whole Project",
            GitOpenChanges => "Git: Open Changes",
            GitOpenFile => "Git: Open File",
            GitDiscardFile => "Git: Discard Changes in Active File",
            GitDiscardAll => "Git: Discard All Changes",
            GitRevertChange => "Git: Revert Change at Cursor",
            GitCommitAmend => "Git: Amend Last Commit",
            GitUncommit => "Git: Undo Last Commit",
            GitGenerateCommitMessage => "Git: Write Commit Message with Claude",
            GitNextChange => "Go to Next Change",
            GitPrevChange => "Go to Previous Change",
            GitToggleHunk => "Git: Show Change Inline",
            GitStageHunk => "Git: Stage / Unstage Change",
            GitStageHunkAndNext => "Git: Stage Change and Go to Next",
            GitPullRebase => "Git: Pull (Rebase)",
            GitForcePush => "Git: Push (Force with Lease)",
            GitInit => "Git: Initialize Repository",
            GitCopyPermalink => "Git: Copy Permalink to Line",
            GitDeleteBranch => "Git: Delete Branch…",
            GitRenameBranch => "Git: Rename Branch…",
            GitOpenProjectDiff => "Git: Open Project Diff",
            GitCompareWithBranch => "Git: Compare with Branch…",
            GitShowStash => "Git: Show Stash…",
            ToggleBlameColumn => "Git: Toggle Blame Column",
            DiffClipboardWithSelection => "Diff Clipboard with Selection",
            AgentKeepHunk => "Claude: Keep Change",
            AgentRejectHunk => "Claude: Reject Change",
            AgentKeepAll => "Claude: Keep All Changes in File",
            AgentRejectAll => "Claude: Reject All Changes in File",
            AgentNextHunk => "Claude: Next Change",
            AgentPrevHunk => "Claude: Previous Change",
            InlineAssist => "Claude: Inline Assist…",
            InlineAssistExplain => "Claude: Explain This",
            InlineAssistFix => "Claude: Fix This",
            About => "About ide_2",
            Welcome => "Welcome",
            CloneRepository => "Clone Repository…",
            ImportFromVsCode => "Import from VS Code…",
            SetupCheck => "Setup Check…",
            GettingStarted => "Getting Started",
            ReleaseNotes => "What's New",
            ReportIssue => "Report an Issue",
            CopySystemInfo => "Copy Version and System Details",
            ConfigureSnippets => "Preferences: Configure Snippets",
            NewTerminal => "Terminal: New Terminal",
            KillTerminal => "Terminal: Kill the Active Terminal",
            NextTerminal => "Terminal: Focus Next Terminal",
            PrevTerminal => "Terminal: Focus Previous Terminal",
            ClearTerminal => "Terminal: Clear",
            InstallCliCommand => "Shell Command: Install 'ide2' Command in PATH",
        };
        s.to_string()
    }

    /// Palette category prefix.
    pub fn category(self) -> &'static str {
        use Command::*;
        match self {
            NewFile | OpenFile | OpenFolder | Save | SaveAs | SaveAll | CloseTab | CloseOtherTabs
            | CloseAllTabs | CloseTabsToLeft | CloseTabsToRight | CloseSavedTabs | TogglePinTab | KeepEditorOpen
            | OpenRecent | OpenRecentProject(_) | ClearRecentProjects | ReopenClosedTab | NextTab | PrevTab | Tab(_) | RenameFile | DeleteFile
            | ExplorerNewFile | ExplorerNewFolder | RevealInFinder | CopyPath | CopyRelativePath | ReloadFile | ReopenWithEncoding | SaveWithEncoding
            | CloneRepository | ImportFromVsCode | Quit => "File",
            Undo | Redo | Cut | Copy | Paste | SelectAll | SelectLine | SelectWord | DuplicateLine
            | DeleteLine | MoveLineUp | MoveLineDown | JoinLines | Rewrap | Transpose | ToggleLineComment | AddLineComment | RemoveLineComment
            | ToggleBlockComment | Indent | Outdent | NewlineBelow | NewlineAbove | DeleteWordLeft
            | DeleteWordRight | DeleteToLineStart | DeleteToLineEnd | UpperCase | LowerCase
            | TitleCase | SnakeCase | CamelCase | SortLines | SortLinesReverse | ReverseLines
            | UniqueLines | TrimTrailingWhitespace => "Edit",
            ChangeEndOfLine | ChangeIndentation | IndentUsingSpaces | IndentUsingTabs | DetectIndentation
            | ConvertIndentationToSpaces | ConvertIndentationToTabs => "Edit",
            SelectNextOccurrence | SelectAllOccurrences | AddCursorAbove | AddCursorBelow
            | SplitSelectionIntoLines | ExpandSelection | ShrinkSelection | GoToMatchingBracket => "Selection",
            Fold | Unfold | ToggleFold | FoldAll | UnfoldAll | FoldFunctions | FoldLevel(_) => "View",
            FormatDocument | RestartLanguageServer | RenameSymbol | CodeActions | GoToDefinition | FindReferences | ShowHover
            | TriggerCompletion | ShowWordCompletions | NextDiagnostic | PrevDiagnostic => "Code",
            GoToTypeDefinition | GoToImplementation | GoToDeclaration | ChangeLanguageMode => "Code",
            OpenDefinitionToSide => "Code",
            FileFinder | CommandPalette | GoToLine | GoToSymbol | GoToWorkspaceSymbol | NavBack | NavForward
            | ScrollCursorCenter | ScrollCursorTop | ScrollCursorBottom | JumpToText => "Go",
            NextSymbol | PrevSymbol | ShowCallHierarchy => "Go",
            SelectEnclosingSymbol => "Selection",
            FocusOutline => "View",
            Find | Replace | FindInFiles | ReplaceInFiles | StructuralSearch | FindNext | FindPrev | ToggleFindCase | ToggleFindWholeWord
            | ToggleFindRegex | ToggleFindInSelection | UseSelectionForFind | NextSearchResult | PrevSearchResult | QuickTextSearch => "Find",
            ToggleSidebar | ToggleTerminal | ToggleProblems | ToggleTimeline | ShowResourceMeter | ToggleChat | ToggleBrowser | SplitEditor | MoveEditorToOtherGroup | FocusOtherGroup | JoinEditorGroups | FocusExplorer
            | SplitEditorDown | SplitEditorLeft | SplitEditorUp | CloseEditorGroup | FocusGroupLeft | FocusGroupRight | FocusGroupUp | FocusGroupDown
            | FocusNextGroup | FocusPrevGroup | MoveEditorLeft | MoveEditorRight | MoveEditorUp | MoveEditorDown | MoveEditorToPrevGroup
            | ToggleMaximizeGroup | EvenGroupSizes
            | FocusSearch | FocusSourceControl | FocusDebug | ShowExtensions | ShowOutput | OpenExtensionSettings | RestartExtensionHost | SelectColorTheme | SelectIconTheme | InstallExtensionVsix | ZoomIn | ZoomOut | ZoomReset
            | ToggleCodeCanvas | ToggleMinimap | ToggleZenMode | ToggleCenteredLayout | ToggleRelativeLineNumbers | ToggleWordWrap | ToggleVimMode | ToggleInlineBlame
            | ToggleTheme | OpenSettings | OpenSettingsJson | OpenProjectSettings | ToggleInlineCompletions | OpenKeybindings | RevealActiveFile | CollapseTree => "View",
            OpenKeyboardShortcuts | ImportVsCodeKeybindings | ToggleKeybindingsTroubleshooting => "View",
            ClaudeNewConversation | ClaudeNextConversation | ClaudePrevConversation | ClaudeConversationHistory | ClaudeRenameConversation
            | ClaudeCloseConversation | ClaudeFollowAgent | ClaudeExportConversation => "AI",
            DebugStart | DebugStepOver | DebugStepInto | DebugStepOut | DebugStop | ToggleBreakpoint | DebugSelect | DebugWithClaude | DebugRestart
            | ToggleDebugConsole => "Debug",
            DebugPause | DebugRunToCursor | DebugEvaluateSelection | DebugAddWatch | DebugConditionalBreakpoint | DebugAddLogpoint | DebugRemoveAllBreakpoints
            | DebugToggleAllBreakpoints | DebugAddConfiguration | DebugAttach | DebugSelectThread => "Debug",
            FlutterHotReload | FlutterHotRestart | FlutterSelectDevice => "Flutter",
            MarkdownPreview => "Markdown",
            OrganizeImports | FixAll => "Code",
            LivePreview | StopLivePreview | ToggleLiveValues | ClearLiveValues | InspectElement | RevealInPage | OpenDevServer | OpenInDefaultBrowser => "Web",
            Run | RunWithProfiler | RunWithArgs | RunWithProfilerArgs | ClearProfile | ToggleHeatMap | ShowHotSpots | RunTests | RunTask | RerunTask => "Run",
            RunTestAtCursor | DebugTestAtCursor | RunTestsInFile | RerunLastTest | RunAllTests | RunFailedTests | StopTestRun | RunTestAtCursorWithCoverage
            | RunTestsInFileWithCoverage | LoadCoverageFile | ToggleCoverage | ClearTestResults | ToggleTestWatch | FocusTestExplorer => "Test",
            CargoRun | CargoBuild | CargoCheck | CargoTest | CargoClippy | CargoFmt => "Cargo",
            GitStageAll | GitUnstageAll | GitCommit | GitRefresh | GitSwitchBranch | GitPull | GitPush | GitFetch | GitSync
            | GitStash | GitStashUntracked | GitStashPop | GitStashApply | GitStashDrop | GitViewHistory | GitFileHistory
            | MergeAcceptCurrent | MergeAcceptIncoming | MergeAcceptBoth | MergeNextConflict | TsCheckProject
            | GitOpenChanges | GitOpenFile | GitDiscardFile | GitDiscardAll | GitRevertChange
            | GitCommitAmend | GitUncommit | GitGenerateCommitMessage | GitNextChange | GitPrevChange | GitToggleHunk
            | GitStageHunk | GitStageHunkAndNext | GitPullRebase | GitForcePush | GitInit | GitCopyPermalink
            | GitDeleteBranch | GitRenameBranch | GitOpenProjectDiff | GitCompareWithBranch | GitShowStash | ToggleBlameColumn => "Git",
            DiffClipboardWithSelection => "Edit",
            AgentKeepHunk | AgentRejectHunk | AgentKeepAll | AgentRejectAll | AgentNextHunk | AgentPrevHunk | InlineAssist | InlineAssistExplain
            | InlineAssistFix => "Claude",
            NewTerminal | KillTerminal | NextTerminal | PrevTerminal | ClearTerminal => "Terminal",
            About | Welcome | SetupCheck | GettingStarted | ReleaseNotes | ReportIssue | CopySystemInfo => "Help",
            ConfigureSnippets => "View",
            InstallCliCommand => "Shell Command",
        }
    }

    /// The category the palette shows before the label — none when the
    /// label carries its own ("Debug: Stop", "View: Toggle Timeline …"),
    /// so it never reads "Debug: Debug: Stop".
    pub fn palette_category(self) -> Option<&'static str> {
        match self.label().split_once(": ") {
            Some((own, _)) if !own.is_empty() && own.len() <= 24 && !own.contains(['(', '…', '.']) => None,
            _ => Some(self.category()),
        }
    }

    /// Human-readable shortcut for menus/palette, from the keymap
    /// (`keymap.rs`: the user's binding, else the default; `⌘K ⌘S` for a
    /// chord).
    pub fn shortcut(self) -> Option<String> {
        crate::keymap::shortcut(self)
    }

    /// Everything the palette lists.
    pub fn all() -> Vec<Command> {
        use Command::*;
        vec![
            CommandPalette, FileFinder, GoToLine, GoToSymbol, GoToWorkspaceSymbol, NewFile, OpenFile, OpenFolder, OpenRecent, ClearRecentProjects, Save, SaveAs,
            SaveAll, CloseTab, CloseOtherTabs, CloseAllTabs, CloseTabsToLeft, CloseTabsToRight, CloseSavedTabs, TogglePinTab, KeepEditorOpen, ReopenClosedTab, NextTab, PrevTab, RenameFile,
            DeleteFile, ExplorerNewFile, ExplorerNewFolder, RevealInFinder, CopyPath, CopyRelativePath, ReloadFile, ReopenWithEncoding, SaveWithEncoding, Quit, Undo, Redo, Cut,
            Copy, Paste, SelectAll, SelectLine, SelectWord, DuplicateLine, DeleteLine, MoveLineUp,
            MoveLineDown, JoinLines, Rewrap, Transpose, ToggleLineComment, AddLineComment, RemoveLineComment, ToggleBlockComment, Indent, Outdent,
            NewlineBelow, NewlineAbove, DeleteWordLeft, DeleteWordRight, DeleteToLineStart,
            DeleteToLineEnd, UpperCase, LowerCase, TitleCase, SnakeCase, CamelCase, SortLines,
            SortLinesReverse, ReverseLines, UniqueLines, TrimTrailingWhitespace, SelectNextOccurrence,
            ChangeEndOfLine, ChangeIndentation, IndentUsingSpaces, IndentUsingTabs, DetectIndentation,
            ConvertIndentationToSpaces, ConvertIndentationToTabs,
            SelectAllOccurrences, AddCursorAbove, AddCursorBelow, SplitSelectionIntoLines,
            ExpandSelection, ShrinkSelection, GoToMatchingBracket, Fold, Unfold, ToggleFold, FoldAll, UnfoldAll,
            FoldFunctions, FoldLevel(1), FoldLevel(2), FoldLevel(3), FoldLevel(4), FoldLevel(5),
            NextSymbol, PrevSymbol, SelectEnclosingSymbol, ShowCallHierarchy, FocusOutline,
            FormatDocument, RestartLanguageServer, RenameSymbol,
            CodeActions, GoToDefinition, GoToTypeDefinition, GoToImplementation, GoToDeclaration, FindReferences, ShowHover, ChangeLanguageMode, TriggerCompletion, ShowWordCompletions, NextDiagnostic,
            PrevDiagnostic, NavBack, NavForward, ScrollCursorCenter, ScrollCursorTop, ScrollCursorBottom, JumpToText,
            Find, Replace, FindInFiles, ReplaceInFiles, StructuralSearch, FindNext, FindPrev, ToggleFindCase, ToggleFindWholeWord,
            ToggleFindRegex, ToggleFindInSelection, UseSelectionForFind, NextSearchResult, PrevSearchResult, QuickTextSearch, ToggleSidebar, ToggleTerminal, ToggleProblems, ToggleTimeline, ShowResourceMeter, ToggleChat, ClaudeNewConversation, ClaudeNextConversation, ClaudePrevConversation, ClaudeConversationHistory, ClaudeRenameConversation, ClaudeCloseConversation, ClaudeFollowAgent, ClaudeExportConversation, ToggleBrowser,
            SplitEditor, MoveEditorToOtherGroup, FocusOtherGroup, JoinEditorGroups,
            SplitEditorDown, SplitEditorLeft, SplitEditorUp, CloseEditorGroup, FocusGroupLeft, FocusGroupRight, FocusGroupUp, FocusGroupDown,
            FocusNextGroup, FocusPrevGroup, MoveEditorLeft, MoveEditorRight, MoveEditorUp, MoveEditorDown, MoveEditorToPrevGroup,
            ToggleMaximizeGroup, EvenGroupSizes, OpenDefinitionToSide,
            FocusExplorer, FocusSearch, FocusSourceControl, FocusDebug, ShowExtensions, ShowOutput, OpenExtensionSettings, RestartExtensionHost, SelectColorTheme, SelectIconTheme, InstallExtensionVsix, ZoomIn, ZoomOut, ZoomReset,
            ToggleCodeCanvas, ToggleMinimap, ToggleZenMode, ToggleCenteredLayout, ToggleRelativeLineNumbers, ToggleWordWrap, ToggleVimMode, ToggleInlineBlame, ToggleTheme,
            OpenSettings, OpenSettingsJson, OpenProjectSettings, ToggleInlineCompletions, OpenKeybindings, OpenKeyboardShortcuts, ImportVsCodeKeybindings, ToggleKeybindingsTroubleshooting, RevealActiveFile, CollapseTree, DebugStart, DebugStepOver, DebugStepInto,
            DebugStepOut, DebugStop, ToggleBreakpoint, DebugSelect, DebugWithClaude, DebugRestart, ToggleDebugConsole,
            DebugPause, DebugRunToCursor, DebugEvaluateSelection, DebugAddWatch, DebugConditionalBreakpoint, DebugAddLogpoint, DebugRemoveAllBreakpoints,
            DebugToggleAllBreakpoints, DebugAddConfiguration, DebugAttach, DebugSelectThread,
            FlutterHotReload, FlutterHotRestart, FlutterSelectDevice, MarkdownPreview, OrganizeImports, FixAll, LivePreview, StopLivePreview, ToggleLiveValues, ClearLiveValues, InspectElement, RevealInPage, OpenDevServer, OpenInDefaultBrowser, Run, RunWithProfiler, RunWithArgs, RunWithProfilerArgs, ClearProfile, ToggleHeatMap, ShowHotSpots, RunTests, RunTestAtCursor, DebugTestAtCursor, RunTestsInFile, RerunLastTest, RunAllTests, RunFailedTests, StopTestRun, RunTestAtCursorWithCoverage, RunTestsInFileWithCoverage, LoadCoverageFile, ToggleCoverage, ClearTestResults, ToggleTestWatch, FocusTestExplorer, RunTask, RerunTask, CargoRun, CargoBuild, CargoCheck, CargoTest, CargoClippy,
            CargoFmt, GitStageAll, GitUnstageAll, GitCommit, GitRefresh, GitSwitchBranch, GitPull, GitPush, GitFetch, GitSync,
            GitStash, GitStashUntracked, GitStashPop, GitStashApply, GitStashDrop, GitViewHistory, GitFileHistory,
            MergeAcceptCurrent, MergeAcceptIncoming, MergeAcceptBoth, MergeNextConflict, TsCheckProject,
            GitOpenChanges, GitOpenFile, GitDiscardFile, GitDiscardAll, GitRevertChange,
            GitCommitAmend, GitUncommit, GitGenerateCommitMessage, GitNextChange, GitPrevChange, GitToggleHunk,
            GitStageHunk, GitStageHunkAndNext, GitPullRebase, GitForcePush, GitInit, GitCopyPermalink,
            GitDeleteBranch, GitRenameBranch, GitOpenProjectDiff, GitCompareWithBranch, GitShowStash, ToggleBlameColumn, DiffClipboardWithSelection,
            GitDeleteBranch, GitRenameBranch,
            AgentKeepHunk, AgentRejectHunk, AgentKeepAll, AgentRejectAll, AgentNextHunk, AgentPrevHunk, InlineAssist, InlineAssistExplain, InlineAssistFix,
            NewTerminal, KillTerminal, NextTerminal, PrevTerminal, ClearTerminal, InstallCliCommand, About,
            Welcome, CloneRepository, ImportFromVsCode, SetupCheck, GettingStarted, ReleaseNotes, ReportIssue, CopySystemInfo, ConfigureSnippets,
        ]
    }
}

// ---------------------------------------------------------------- keymap

/// Modifier bits. `PRIMARY` is Cmd on macOS and Ctrl elsewhere; `CTRL` is
/// the literal Control key (used for macOS-specific Ctrl bindings).
pub const PRIMARY: u8 = 1;
pub const SHIFT: u8 = 2;
pub const ALT: u8 = 4;
pub const CTRL: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyId {
    Char(char),
    Named(NamedKey),
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Combo {
    pub mods: u8,
    pub key: KeyId,
}

impl Combo {
    /// The combo as a `KeyInput::parse` spec (`cmd+shift+p`, `ctrl+f5`).
    pub fn spec(self) -> Option<String> {
        let mut s = String::new();
        if self.mods & PRIMARY != 0 {
            s.push_str(if cfg!(target_os = "macos") { "cmd+" } else { "ctrl+" });
        }
        if self.mods & CTRL != 0 {
            s.push_str("ctrl+");
        }
        if self.mods & ALT != 0 {
            s.push_str("alt+");
        }
        if self.mods & SHIFT != 0 {
            s.push_str("shift+");
        }
        let key = match self.key {
            KeyId::Char(c) => c.to_string(),
            KeyId::F(n) => format!("f{n}"),
            KeyId::Named(n) => match n {
                NamedKey::Enter => "enter".into(),
                NamedKey::Escape => "escape".into(),
                NamedKey::Tab => "tab".into(),
                NamedKey::Backspace => "backspace".into(),
                NamedKey::Delete => "delete".into(),
                NamedKey::Space => "space".into(),
                NamedKey::ArrowUp => "up".into(),
                NamedKey::ArrowDown => "down".into(),
                NamedKey::ArrowLeft => "left".into(),
                NamedKey::ArrowRight => "right".into(),
                NamedKey::Home => "home".into(),
                NamedKey::End => "end".into(),
                NamedKey::PageUp => "pageup".into(),
                NamedKey::PageDown => "pagedown".into(),
                other => {
                    let name = format!("{other:?}");
                    if let Some(n) = name.strip_prefix('F').filter(|n| n.parse::<u8>().is_ok()) {
                        format!("f{n}")
                    } else {
                        return None;
                    }
                }
            },
        };
        s.push_str(&key);
        Some(s)
    }

    pub fn display(self) -> String {
        let mut s = String::new();
        if self.mods & CTRL != 0 {
            s.push('⌃');
        }
        if self.mods & ALT != 0 {
            s.push('⌥');
        }
        if self.mods & SHIFT != 0 {
            s.push('⇧');
        }
        if self.mods & PRIMARY != 0 {
            s.push(if cfg!(target_os = "macos") { '⌘' } else { '^' });
        }
        match self.key {
            KeyId::Char(c) => s.push_str(&c.to_uppercase().to_string()),
            KeyId::F(n) => s.push_str(&format!("F{n}")),
            KeyId::Named(n) => s.push_str(match n {
                NamedKey::Enter => "↩",
                NamedKey::Backspace => "⌫",
                NamedKey::Delete => "⌦",
                NamedKey::Tab => "⇥",
                NamedKey::Escape => "⎋",
                NamedKey::ArrowUp => "↑",
                NamedKey::ArrowDown => "↓",
                NamedKey::ArrowLeft => "←",
                NamedKey::ArrowRight => "→",
                NamedKey::Space => "Space",
                _ => "?",
            }),
        }
        s
    }
}

pub struct Binding {
    pub combo: Combo,
    pub command: Command,
}

const fn b(mods: u8, key: KeyId, command: Command) -> Binding {
    Binding { combo: Combo { mods, key }, command }
}
const fn c(mods: u8, ch: char, command: Command) -> Binding {
    b(mods, KeyId::Char(ch), command)
}
const fn n(mods: u8, key: NamedKey, command: Command) -> Binding {
    b(mods, KeyId::Named(key), command)
}
const fn f(mods: u8, num: u8, command: Command) -> Binding {
    b(mods, KeyId::F(num), command)
}

/// Default keymap. First match wins, so put the more specific (more
/// modifiers) binding first when two share a key.
pub static BINDINGS: &[Binding] = &[
    // Palette & navigation
    c(PRIMARY | SHIFT, 'p', Command::CommandPalette),
    f(0, 1, Command::CommandPalette),
    c(PRIMARY, 'p', Command::FileFinder),
    c(PRIMARY | SHIFT, 'o', Command::GoToSymbol),
    // VS Code / Zed: ⌘T searches symbols in the whole workspace.
    c(PRIMARY, 't', Command::GoToWorkspaceSymbol),
    c(CTRL, 'g', Command::GoToLine),
    c(CTRL, '-', Command::NavBack),
    c(CTRL | SHIFT, '-', Command::NavForward),
    c(CTRL | SHIFT, '_', Command::NavForward),
    n(PRIMARY | ALT, NamedKey::ArrowLeft, Command::PrevTab),
    n(PRIMARY | ALT, NamedKey::ArrowRight, Command::NextTab),
    c(PRIMARY | SHIFT, '[', Command::PrevTab),
    c(PRIMARY | SHIFT, ']', Command::NextTab),
    n(CTRL | SHIFT, NamedKey::Tab, Command::PrevTab),
    n(CTRL, NamedKey::Tab, Command::NextTab),
    c(PRIMARY, '1', Command::Tab(1)),
    c(PRIMARY, '2', Command::Tab(2)),
    c(PRIMARY, '3', Command::Tab(3)),
    c(PRIMARY, '4', Command::Tab(4)),
    c(PRIMARY, '5', Command::Tab(5)),
    c(PRIMARY, '6', Command::Tab(6)),
    c(PRIMARY, '7', Command::Tab(7)),
    c(PRIMARY, '8', Command::Tab(8)),
    c(PRIMARY, '9', Command::Tab(9)),
    // File
    c(PRIMARY, 'n', Command::NewFile),
    c(PRIMARY, 'o', Command::OpenFolder),
    // Zed: ⌥⌘O opens the recent folders (VS Code's ⌃R is the shell's
    // reverse search in the terminal, and vim's redo).
    c(PRIMARY | ALT, 'o', Command::OpenRecent),
    c(PRIMARY | ALT, 's', Command::SaveAll),
    c(PRIMARY | SHIFT, 's', Command::SaveAs),
    c(PRIMARY, 's', Command::Save),
    c(PRIMARY | SHIFT, 't', Command::ReopenClosedTab),
    c(PRIMARY | ALT, 't', Command::CloseOtherTabs),
    c(PRIMARY, 'w', Command::CloseTab),
    c(PRIMARY, 'q', Command::Quit),
    c(PRIMARY | ALT, 'c', Command::CopyPath),
    c(PRIMARY | ALT | SHIFT, 'c', Command::CopyRelativePath),
    // Edit
    c(PRIMARY | SHIFT, 'z', Command::Redo),
    c(PRIMARY, 'z', Command::Undo),
    c(PRIMARY, 'y', Command::Redo),
    c(PRIMARY, 'x', Command::Cut),
    c(PRIMARY, 'c', Command::Copy),
    c(PRIMARY, 'v', Command::Paste),
    c(PRIMARY, 'a', Command::SelectAll),
    c(PRIMARY | SHIFT, 'd', Command::DuplicateLine),
    c(PRIMARY | SHIFT, 'k', Command::DeleteLine),
    n(ALT | SHIFT, NamedKey::ArrowUp, Command::DuplicateLine),
    n(ALT | SHIFT, NamedKey::ArrowDown, Command::DuplicateLine),
    n(ALT, NamedKey::ArrowUp, Command::MoveLineUp),
    n(ALT, NamedKey::ArrowDown, Command::MoveLineDown),
    c(CTRL, 'j', Command::JoinLines),
    c(ALT, 'q', Command::Rewrap),
    c(CTRL, 't', Command::Transpose),
    c(PRIMARY, '/', Command::ToggleLineComment),
    // ⌥⇧A first (VS Code's key, the one menus show): macOS keeps ⇧⌘/ for
    // the Help menu's search field.
    c(ALT | SHIFT, 'a', Command::ToggleBlockComment),
    c(PRIMARY | SHIFT, '/', Command::ToggleBlockComment),
    c(PRIMARY, ']', Command::Indent),
    c(PRIMARY, '[', Command::Outdent),
    n(PRIMARY | SHIFT, NamedKey::Enter, Command::NewlineAbove),
    n(PRIMARY, NamedKey::Enter, Command::NewlineBelow),
    n(ALT, NamedKey::Backspace, Command::DeleteWordLeft),
    n(CTRL, NamedKey::Backspace, Command::DeleteWordLeft),
    n(ALT, NamedKey::Delete, Command::DeleteWordRight),
    n(CTRL, NamedKey::Delete, Command::DeleteWordRight),
    n(PRIMARY, NamedKey::Backspace, Command::DeleteToLineStart),
    n(PRIMARY, NamedKey::Delete, Command::DeleteToLineEnd),
    c(CTRL, 'k', Command::DeleteToLineEnd),
    // Selection
    c(PRIMARY | SHIFT, 'l', Command::SelectAllOccurrences),
    c(PRIMARY, 'd', Command::SelectNextOccurrence),
    n(PRIMARY | ALT, NamedKey::ArrowUp, Command::AddCursorAbove),
    n(PRIMARY | ALT, NamedKey::ArrowDown, Command::AddCursorBelow),
    n(PRIMARY | CTRL | SHIFT, NamedKey::ArrowRight, Command::ExpandSelection),
    n(PRIMARY | CTRL | SHIFT, NamedKey::ArrowLeft, Command::ShrinkSelection),
    n(CTRL | SHIFT, NamedKey::ArrowRight, Command::ExpandSelection),
    n(CTRL | SHIFT, NamedKey::ArrowLeft, Command::ShrinkSelection),
    c(PRIMARY | SHIFT, '\\', Command::GoToMatchingBracket),
    c(CTRL, 'm', Command::GoToMatchingBracket),
    // Folding (Zed / VS Code): ⌥⌘[ fold, ⌥⌘] unfold.
    c(PRIMARY | ALT, '[', Command::Fold),
    c(PRIMARY | ALT, ']', Command::Unfold),
    // Symbols (`outline_ui.rs`): ⌃⇧↑ / ⌃⇧↓ step through the outline
    // (VS Code and Zed leave them unbound); ⇧⌥H call hierarchy (VS Code);
    // ⌃⇧O the Outline view (free in both).
    n(CTRL | SHIFT, NamedKey::ArrowDown, Command::NextSymbol),
    n(CTRL | SHIFT, NamedKey::ArrowUp, Command::PrevSymbol),
    c(ALT | SHIFT, 'h', Command::ShowCallHierarchy),
    c(CTRL | SHIFT, 'o', Command::FocusOutline),
    // Code
    c(PRIMARY | SHIFT, 'i', Command::FormatDocument),
    c(ALT | SHIFT, 'f', Command::FormatDocument),
    f(0, 2, Command::RenameSymbol),
    c(PRIMARY, '.', Command::CodeActions),
    f(SHIFT, 12, Command::FindReferences),
    // ⌘F12 implementations (VS Code), ⌃F12 declaration (Zed); type
    // definition has no VS Code key and Zed's ⌘F12 is taken: ⇧⌘F12.
    f(PRIMARY | SHIFT, 12, Command::GoToTypeDefinition),
    f(PRIMARY, 12, Command::GoToImplementation),
    f(CTRL, 12, Command::GoToDeclaration),
    f(0, 12, Command::GoToDefinition),
    n(CTRL, NamedKey::Space, Command::TriggerCompletion),
    n(PRIMARY, NamedKey::Space, Command::TriggerCompletion),
    f(SHIFT, 8, Command::PrevDiagnostic),
    f(0, 8, Command::NextDiagnostic),
    // Git changes in the editor (VS Code: ⌥F3 / ⇧⌥F3; Zed: ⌘' expands,
    // ⌥⌘Y stages).
    f(ALT | SHIFT, 3, Command::GitPrevChange),
    f(ALT, 3, Command::GitNextChange),
    // ⌥F5 / ⇧⌥F5 (VS Code's "next / previous difference") are bound below
    // to Claude's changes under review; with none in the file they fall
    // back to these (`agent_review_command`), so they work in diff tabs.
    // Project Diff (Zed has no default key; ⌃⇧D is free in both).
    c(CTRL | SHIFT, 'd', Command::GitOpenProjectDiff),
    c(PRIMARY, '\'', Command::GitToggleHunk),
    c(PRIMARY | ALT | SHIFT, 'y', Command::GitStageHunkAndNext),
    c(PRIMARY | ALT, 'y', Command::GitStageHunk),
    // Claude's changes in the editor. (Zed's ⌘Y / ⌘N in a review are Redo
    // and New File here.)
    n(PRIMARY | ALT | SHIFT, NamedKey::Enter, Command::AgentKeepAll),
    n(PRIMARY | ALT, NamedKey::Enter, Command::AgentKeepHunk),
    n(PRIMARY | ALT | SHIFT, NamedKey::Backspace, Command::AgentRejectAll),
    n(PRIMARY | ALT, NamedKey::Backspace, Command::AgentRejectHunk),
    f(ALT | SHIFT, 5, Command::AgentPrevHunk),
    f(ALT, 5, Command::AgentNextHunk),
    // Inline assistant (VS Code and Zed: ⌘I).
    c(PRIMARY, 'i', Command::InlineAssist),
    // Find
    c(PRIMARY | SHIFT, 'f', Command::FindInFiles),
    c(PRIMARY | ALT | SHIFT, 'f', Command::StructuralSearch),
    c(PRIMARY | ALT, 'f', Command::Replace),
    c(PRIMARY, 'f', Command::Find),
    // As in VS Code: Replace in Files (Replace in the file is ⌥⌘F; not ⌘H:
    // macOS hides the app with it, before the editor sees it).
    c(PRIMARY | SHIFT, 'h', Command::ReplaceInFiles),
    c(PRIMARY | SHIFT, 'g', Command::FindPrev),
    c(PRIMARY, 'g', Command::FindNext),
    c(PRIMARY | ALT, 'c', Command::ToggleFindCase),
    c(PRIMARY | ALT, 'w', Command::ToggleFindWholeWord),
    c(PRIMARY | ALT, 'r', Command::ToggleFindRegex),
    c(PRIMARY | ALT, 'x', Command::ToggleFindRegex),
    c(PRIMARY | ALT, 'l', Command::ToggleFindInSelection),
    c(PRIMARY, 'e', Command::UseSelectionForFind),
    f(SHIFT, 4, Command::PrevSearchResult),
    f(0, 4, Command::NextSearchResult),
    // Zed's ⌥⌘F is Replace here.
    c(CTRL | SHIFT, 'f', Command::QuickTextSearch),
    // View
    c(PRIMARY | SHIFT, 'b', Command::ToggleBrowser),
    // As in Chrome / Safari DevTools: select an element to inspect.
    c(PRIMARY | SHIFT, 'c', Command::InspectElement),
    c(PRIMARY | ALT, 'm', Command::ToggleCodeCanvas),
    // Split view (VS Code: ⌘\ splits; ⌃⌘→ moves the editor across).
    c(PRIMARY, '\\', Command::SplitEditor),
    n(PRIMARY | CTRL, NamedKey::ArrowRight, Command::MoveEditorToOtherGroup),
    n(PRIMARY | CTRL, NamedKey::ArrowLeft, Command::MoveEditorToPrevGroup),
    // Zed: shift-escape zooms the focused pane.
    n(SHIFT, NamedKey::Escape, Command::ToggleMaximizeGroup),
    c(PRIMARY, 'b', Command::ToggleSidebar),
    c(PRIMARY, 'j', Command::ToggleTerminal),
    c(CTRL, '`', Command::ToggleTerminal),
    c(CTRL | SHIFT, '`', Command::NewTerminal),
    c(PRIMARY | SHIFT, 'm', Command::ToggleProblems),
    c(CTRL | SHIFT, 't', Command::ToggleTimeline),
    c(CTRL | SHIFT, 'm', Command::ShowResourceMeter),
    c(PRIMARY, 'l', Command::ToggleChat),
    c(PRIMARY | SHIFT, 'e', Command::FocusExplorer),
    c(PRIMARY | SHIFT, 'x', Command::ShowExtensions),
    c(CTRL | SHIFT, 'g', Command::FocusSourceControl),
    c(PRIMARY, '=', Command::ZoomIn),
    c(PRIMARY, '+', Command::ZoomIn),
    c(PRIMARY, '-', Command::ZoomOut),
    c(PRIMARY, '0', Command::ZoomReset),
    c(PRIMARY, ',', Command::OpenSettings),
    // VS Code: ⌘K ⌘S; one chord here.
    c(PRIMARY | SHIFT, ',', Command::OpenKeybindings),
    c(ALT, 'z', Command::ToggleWordWrap),
    // Zen mode: a single key until chords land (VS Code: ⌘K Z).
    c(PRIMARY | CTRL, 'z', Command::ToggleZenMode),
    // Jump labels (vim: gz).
    c(PRIMARY | ALT, 'j', Command::JumpToText),
    c(CTRL, 'l', Command::ScrollCursorCenter),
    // Debug
    f(SHIFT, 5, Command::DebugStop),
    f(PRIMARY | SHIFT, 5, Command::DebugRestart),
    c(PRIMARY | SHIFT, 'y', Command::ToggleDebugConsole),
    c(PRIMARY | SHIFT, 'v', Command::MarkdownPreview),
    c(ALT | SHIFT, 'o', Command::OrganizeImports),
    f(0, 5, Command::DebugStart),
    f(0, 9, Command::ToggleBreakpoint),
    f(0, 6, Command::DebugPause),
    // Cargo
    c(PRIMARY | SHIFT, 'r', Command::RunTests),
    // Tests from the editor (VS Code's are ⌘; chords): ⌃⌘T the test at the
    // caret, ⌃⇧⌘T debug it, ⌃⌘U the file's tests, ⌃⌘L the last run again.
    c(PRIMARY | CTRL | SHIFT, 't', Command::DebugTestAtCursor),
    c(PRIMARY | CTRL, 't', Command::RunTestAtCursor),
    c(PRIMARY | CTRL, 'u', Command::RunTestsInFile),
    c(PRIMARY | CTRL, 'l', Command::RerunLastTest),
    c(PRIMARY, 'r', Command::Run),
    c(PRIMARY | CTRL, 'r', Command::RunWithProfiler),
    f(0, 10, Command::DebugStepOver),
    f(SHIFT, 11, Command::DebugStepOut),
    f(0, 11, Command::DebugStepInto),
];

/// A key press, reduced to the parts the app reads. Real ones come from
/// winit (`from_winit`); the scripted-input test hook synthesizes them
/// (`parse`), which is why the app doesn't take winit's `KeyEvent` directly —
/// that type can't be constructed outside winit.
#[derive(Clone, Debug)]
pub struct KeyInput {
    pub logical_key: Key,
    /// Text the press produces, if any.
    pub text: Option<winit::keyboard::SmolStr>,
    pub state: ElementState,
    /// The key with no modifiers applied (`P` for ⇧⌘P is `p`).
    pub base: Key,
}

impl KeyInput {
    pub fn from_winit(ev: &winit::event::KeyEvent) -> Self {
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        let base: Key = {
            use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
            ev.key_without_modifiers()
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        let base: Key = ev.logical_key.clone();
        Self { logical_key: ev.logical_key.clone(), text: ev.text.clone(), state: ev.state, base }
    }

    /// Build a press from a spec such as `cmd+shift+p`, `ctrl+g`, `enter`,
    /// `f12` or `a`. Returns the key and the modifiers held with it.
    pub fn parse(spec: &str) -> Option<(KeyInput, ModifiersState)> {
        let spec = spec.trim();
        // The key is the last `+`-separated token; a trailing `+` is the
        // plus key itself (`cmd++`).
        let (mods_part, key_part) = if spec.len() > 1 && spec.ends_with('+') {
            (spec[..spec.len() - 1].trim_end_matches('+'), "+")
        } else {
            match spec.rfind('+') {
                Some(i) if i > 0 => (&spec[..i], &spec[i + 1..]),
                _ => ("", spec),
            }
        };
        let mut mods = ModifiersState::empty();
        for m in mods_part.split('+').filter(|m| !m.is_empty()) {
            mods |= match m.to_ascii_lowercase().as_str() {
                "cmd" | "super" | "meta" | "win" => ModifiersState::SUPER,
                "ctrl" | "control" => ModifiersState::CONTROL,
                "shift" => ModifiersState::SHIFT,
                "alt" | "opt" | "option" => ModifiersState::ALT,
                _ => return None,
            };
        }
        let named = |n: NamedKey, text: Option<&str>| {
            (Key::Named(n), Key::Named(n), text.map(winit::keyboard::SmolStr::new))
        };
        let lower = key_part.to_ascii_lowercase();
        let (logical_key, base, text) = match lower.as_str() {
            "enter" | "return" => named(NamedKey::Enter, Some("\r")),
            "esc" | "escape" => named(NamedKey::Escape, None),
            "tab" => named(NamedKey::Tab, Some("\t")),
            "backspace" => named(NamedKey::Backspace, None),
            "delete" | "del" => named(NamedKey::Delete, None),
            "space" => named(NamedKey::Space, Some(" ")),
            "up" => named(NamedKey::ArrowUp, None),
            "down" => named(NamedKey::ArrowDown, None),
            "left" => named(NamedKey::ArrowLeft, None),
            "right" => named(NamedKey::ArrowRight, None),
            "home" => named(NamedKey::Home, None),
            "end" => named(NamedKey::End, None),
            "pageup" => named(NamedKey::PageUp, None),
            "pagedown" => named(NamedKey::PageDown, None),
            f if f.len() >= 2 && f.starts_with('f') && f[1..].parse::<u8>().is_ok() => {
                let n = match f[1..].parse::<u8>().ok()? {
                    1 => NamedKey::F1,
                    2 => NamedKey::F2,
                    3 => NamedKey::F3,
                    4 => NamedKey::F4,
                    5 => NamedKey::F5,
                    6 => NamedKey::F6,
                    7 => NamedKey::F7,
                    8 => NamedKey::F8,
                    9 => NamedKey::F9,
                    10 => NamedKey::F10,
                    11 => NamedKey::F11,
                    12 => NamedKey::F12,
                    _ => return None,
                };
                named(n, None)
            }
            _ => {
                let mut chars = key_part.chars();
                let c = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                let shifted = if mods.shift_key() { c.to_uppercase().next().unwrap_or(c) } else { c };
                let s = winit::keyboard::SmolStr::new(shifted.to_string());
                let base = winit::keyboard::SmolStr::new(c.to_lowercase().to_string());
                (Key::Character(s.clone()), Key::Character(base), Some(s))
            }
        };
        // Cmd/Ctrl chords produce no text.
        let text = if mods.super_key() || mods.control_key() { None } else { text };
        Some((KeyInput { logical_key, text, state: ElementState::Pressed, base }, mods))
    }
}

/// The base (unshifted, unmodified) key of an event.
pub fn base_key(ev: &KeyInput) -> Option<KeyId> {
    let key: Key = ev.base.clone();
    match key {
        Key::Character(s) => {
            let ch = s.chars().next()?;
            Some(KeyId::Char(ch.to_lowercase().next().unwrap_or(ch)))
        }
        Key::Named(named) => match named {
            NamedKey::F1 => Some(KeyId::F(1)),
            NamedKey::F2 => Some(KeyId::F(2)),
            NamedKey::F3 => Some(KeyId::F(3)),
            NamedKey::F4 => Some(KeyId::F(4)),
            NamedKey::F5 => Some(KeyId::F(5)),
            NamedKey::F6 => Some(KeyId::F(6)),
            NamedKey::F7 => Some(KeyId::F(7)),
            NamedKey::F8 => Some(KeyId::F(8)),
            NamedKey::F9 => Some(KeyId::F(9)),
            NamedKey::F10 => Some(KeyId::F(10)),
            NamedKey::F11 => Some(KeyId::F(11)),
            NamedKey::F12 => Some(KeyId::F(12)),
            other => Some(KeyId::Named(other)),
        },
        _ => None,
    }
}

/// Modifier mask of a key event. On macOS the Command key is PRIMARY and
/// Control is CTRL; elsewhere Control is PRIMARY (and CTRL bindings that
/// would collide simply lose to the PRIMARY ones listed first).
pub fn mods_mask(m: ModifiersState) -> u8 {
    let mut mask = 0;
    if cfg!(target_os = "macos") {
        if m.super_key() {
            mask |= PRIMARY;
        }
        if m.control_key() {
            mask |= CTRL;
        }
    } else {
        if m.control_key() {
            mask |= PRIMARY;
        }
        if m.super_key() {
            mask |= CTRL;
        }
    }
    if m.shift_key() {
        mask |= SHIFT;
    }
    if m.alt_key() {
        mask |= ALT;
    }
    mask
}

/// Look up the command bound to a key event, if any: the binding that wins
/// in the current key context (`keymap::set_context`, set at each key
/// press), when it is a single-stroke binding of an app command.
pub fn lookup(ev: &KeyInput, mods: ModifiersState) -> Option<Command> {
    let key = base_key(ev)?;
    let mask = mods_mask(mods);
    // Bindings need at least one modifier or an F-key / named key to fire;
    // bare characters are typing.
    if mask == 0 && matches!(key, KeyId::Char(_)) {
        return None;
    }
    crate::keymap::lookup_command(Combo { mods: mask, key })
}

/// The character typed by a key event, when it's plain text (no Cmd/Ctrl).
pub fn typed_text(ev: &KeyInput, mods: ModifiersState) -> Option<String> {
    if mods.super_key() || mods.control_key() {
        return None;
    }
    let t = ev.text.as_ref()?;
    let filtered: String = t.chars().filter(|c| !c.is_control()).collect();
    if filtered.is_empty() {
        None
    } else {
        Some(filtered)
    }
}

/// The shortcut that runs `command` now (the user's, else the default);
/// `None` when only a chord does (`keymap::combo_for`).
pub fn combo_for(command: Command) -> Option<Combo> {
    crate::keymap::combo_for(command)
}

/// The template written when keybindings.json doesn't exist yet.
pub const KEYBINDINGS_TEMPLATE: &str = crate::keymap::TEMPLATE;

/// A command by id (`DeleteLine`) or palette name (`Delete Line`,
/// with or without its category), ignoring case.
pub fn command_by_name(name: &str) -> Option<Command> {
    let want = name.trim().to_lowercase();
    Command::all().into_iter().find(|c| {
        format!("{c:?}").to_lowercase() == want
            || c.label().to_lowercase() == want
            || format!("{}: {}", c.category(), c.label()).to_lowercase() == want
    })
}

#[cfg(test)]
mod user_key_tests {
    use super::*;

    #[test]
    fn palette_never_doubles_a_category() {
        for c in Command::all() {
            let shown = match c.palette_category() {
                Some(cat) => format!("{cat}: {}", c.label()),
                None => c.label(),
            };
            let mut parts = shown.splitn(3, ": ");
            let (a, b) = (parts.next(), parts.next());
            assert!(parts.next().is_none() || a != b, "{shown}");
            assert!(!shown.contains(": ") || shown.split(": ").count() == 2, "two prefixes: {shown}");
        }
        assert_eq!(Command::DebugWithClaude.palette_category(), None);
        assert_eq!(Command::Undo.palette_category(), Some("Edit"));
    }
}
