//! In-window menu bar (File / Edit / Selection / View / Go / Run / Terminal
//! / Help). Same shape as VS Code on Linux/Windows; on macOS we draw inside
//! the window rather than using NSMenu so the same code works cross-platform.
//!
//! State lives here; rendering is in `renderer::draw_menu_bar`. Click
//! routing comes through `HitTarget::MenuLabel` / `MenuItem`. Each item is
//! a [`Command`]; labels and shortcuts come from the command registry so
//! menus, palette and keymap can never disagree.

use crate::commands::Command;

pub struct Menu {
    pub label: &'static str,
    pub items: &'static [Command],
}

pub static MENUS: &[Menu] = &[
    Menu {
        label: "File",
        items: &[
            Command::NewFile,
            Command::OpenFile,
            Command::OpenFolder,
            Command::OpenRecent,
            Command::CloneRepository,
            Command::Save,
            Command::SaveAs,
            Command::SaveAll,
            Command::ReloadFile,
            Command::RenameFile,
            Command::DeleteFile,
            Command::CloseTab,
            Command::CloseOtherTabs,
            Command::CloseTabsToRight,
            Command::CloseSavedTabs,
            Command::TogglePinTab,
            Command::ReopenClosedTab,
            Command::ImportFromVsCode,
            Command::OpenSettings,
            Command::OpenKeyboardShortcuts,
            Command::Quit,
        ],
    },
    Menu {
        label: "Edit",
        items: &[
            Command::Undo,
            Command::Redo,
            Command::Cut,
            Command::Copy,
            Command::Paste,
            Command::Find,
            Command::Replace,
            Command::FindInFiles,
            Command::StructuralSearch,
            Command::ToggleLineComment,
            Command::ToggleBlockComment,
            Command::FormatDocument,
            Command::OrganizeImports,
            Command::FixAll,
            Command::JoinLines,
            Command::SortLines,
            Command::UpperCase,
            Command::LowerCase,
        ],
    },
    Menu {
        label: "Selection",
        items: &[
            Command::SelectAll,
            Command::SelectLine,
            Command::ExpandSelection,
            Command::ShrinkSelection,
            Command::SelectNextOccurrence,
            Command::SelectAllOccurrences,
            Command::AddCursorAbove,
            Command::AddCursorBelow,
            Command::SplitSelectionIntoLines,
            Command::DuplicateLine,
            Command::MoveLineUp,
            Command::MoveLineDown,
            Command::DeleteLine,
        ],
    },
    Menu {
        label: "View",
        items: &[
            Command::CommandPalette,
            Command::ToggleSidebar,
            Command::FocusExplorer,
            Command::FocusSearch,
            Command::FocusSourceControl,
            Command::FocusDebug,
            Command::ShowExtensions,
            Command::SelectColorTheme,
            Command::SelectIconTheme,
            Command::ToggleTerminal,
            Command::ToggleProblems,
            Command::ToggleTimeline,
            Command::ShowResourceMeter,
            Command::ToggleChat,
            Command::ToggleBrowser,
            Command::ToggleCodeCanvas,
            Command::ToggleMinimap,
            Command::ToggleZenMode,
            Command::ToggleCenteredLayout,
            Command::ToggleRelativeLineNumbers,
            Command::ToggleInlineBlame,
            Command::ToggleVimMode,
            Command::ToggleTheme,
            Command::ZoomIn,
            Command::ZoomOut,
            Command::ZoomReset,
        ],
    },
    Menu {
        label: "Go",
        items: &[
            Command::NavBack,
            Command::NavForward,
            Command::FileFinder,
            Command::GoToLine,
            Command::GoToSymbol,
            Command::GoToWorkspaceSymbol,
            Command::GoToDefinition,
            Command::GoToTypeDefinition,
            Command::GoToImplementation,
            Command::GoToDeclaration,
            Command::FindReferences,
            Command::GoToMatchingBracket,
            Command::NextDiagnostic,
            Command::PrevDiagnostic,
            Command::NextTab,
            Command::PrevTab,
        ],
    },
    Menu {
        label: "Run",
        items: &[
            Command::Run,
            Command::RunWithArgs,
            Command::RunWithProfiler,
            Command::RunWithProfilerArgs,
            Command::ShowHotSpots,
            Command::RunTests,
            Command::RunTestAtCursor,
            Command::DebugTestAtCursor,
            Command::RunTestsInFile,
            Command::RerunLastTest,
            Command::RunAllTests,
            Command::LoadCoverageFile,
            Command::RunTask,
            Command::RerunTask,
            Command::OpenDevServer,
            Command::LivePreview,
            Command::ToggleLiveValues,
            Command::InspectElement,
            Command::RevealInPage,
            Command::OpenInDefaultBrowser,
            Command::DebugSelect,
            Command::DebugWithClaude,
            Command::DebugRestart,
            Command::ToggleDebugConsole,
            Command::FlutterHotReload,
            Command::FlutterHotRestart,
            Command::CargoRun,
            Command::CargoBuild,
            Command::CargoCheck,
            Command::CargoTest,
            Command::CargoClippy,
            Command::CargoFmt,
            Command::DebugStart,
            Command::DebugStepOver,
            Command::DebugStepInto,
            Command::DebugStepOut,
            Command::DebugStop,
            Command::ToggleBreakpoint,
            Command::DebugPause,
            Command::DebugRunToCursor,
            Command::DebugConditionalBreakpoint,
            Command::DebugAddLogpoint,
            Command::DebugAddConfiguration,
            Command::DebugAttach,
        ],
    },
    Menu {
        label: "Terminal",
        items: &[Command::ToggleTerminal, Command::NewTerminal, Command::KillTerminal, Command::NextTerminal, Command::PrevTerminal, Command::ClearTerminal],
    },
    Menu {
        label: "Help",
        items: &[
            Command::Welcome,
            Command::GettingStarted,
            Command::CommandPalette,
            Command::OpenKeyboardShortcuts,
            Command::SetupCheck,
            Command::ReleaseNotes,
            Command::ReportIssue,
            Command::CopySystemInfo,
            Command::About,
        ],
    },
];

#[derive(Default)]
pub struct MenuBar {
    /// Index of currently open dropdown, or None.
    pub open: Option<usize>,
    /// Item highlighted with the arrow keys in the open dropdown.
    pub selected: Option<usize>,
}

impl MenuBar {
    pub fn close(&mut self) {
        self.open = None;
        self.selected = None;
    }
    pub fn toggle(&mut self, idx: usize) {
        self.selected = None;
        if self.open == Some(idx) {
            self.open = None;
        } else {
            self.open = Some(idx);
        }
    }
    /// Switch to another menu (hovering its title, or ←/→).
    pub fn switch_to(&mut self, idx: usize) {
        if self.open != Some(idx) {
            self.open = Some(idx);
            self.selected = None;
        }
    }
    /// Move the keyboard highlight by `delta` items, wrapping.
    pub fn step(&mut self, delta: i32) {
        let Some(open) = self.open else { return };
        let n = MENUS[open].items.len() as i32;
        if n == 0 {
            return;
        }
        let next = match self.selected {
            Some(i) => (i as i32 + delta).rem_euclid(n),
            None if delta > 0 => 0,
            None => n - 1,
        };
        self.selected = Some(next as usize);
    }
}
