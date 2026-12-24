//! The macOS menu bar (NSMenu), built from the same `menu::MENUS` table as
//! the in-window menus, with each command's shortcut shown.
//!
//! Shortcuts: AppKit gives a menu's key equivalents to the menu before the
//! window sees the key. So that typing in a text field (chat input, find
//! bar, explorer rename…) still works — ⌘C copies the field's selection, not
//! the editor's — a menu item fired by its shortcut is handed back as a key
//! press (`from_key`) and goes through the app's focus-aware key handling.
//! When the browser panel's page (a WKWebView) has the keyboard, the Edit
//! menu's clipboard / undo items go to it instead, through the responder
//! chain.

#![cfg(target_os = "macos")]

use std::ffi::CString;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::encode::Encode;
use objc2::{class, define_class, msg_send, sel, ClassType};
use winit::keyboard::NamedKey;

use crate::commands::{Command, KeyId, ALT, CTRL, PRIMARY, SHIFT};
use crate::menu::MENUS;

/// A menu item was chosen: with the mouse, or by its shortcut.
#[derive(Debug, Clone, Copy)]
pub struct MenuChoice {
    pub command: Command,
    pub from_key: bool,
}

type Sink = Box<dyn Fn(MenuChoice) + Send + Sync>;
static SINK: OnceLock<Sink> = OnceLock::new();
/// Menu item tag → command.
static COMMANDS: OnceLock<Vec<Command>> = OnceLock::new();
/// File › Open Recent (an `NSMenu`) and the items' target, as addresses.
static RECENT_MENU: OnceLock<usize> = OnceLock::new();
static TARGET: OnceLock<usize> = OnceLock::new();
/// Tags from here up are Open Recent folders (`Command::OpenRecentProject`).
const RECENT_TAG: isize = 100_000;

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[name = "Ide2MenuTarget"]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(ide2Menu:))]
        fn ide2_menu(&self, sender: *mut AnyObject) {
            unsafe { on_menu(sender) }
        }
    }
);

unsafe fn ns_string(s: &str) -> *mut AnyObject {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

unsafe fn on_menu(sender: *mut AnyObject) {
    let tag: isize = unsafe { msg_send![sender, tag] };
    let recent = (tag >= RECENT_TAG).then(|| Command::OpenRecentProject((tag - RECENT_TAG) as usize));
    let Some(command) = recent.or_else(|| COMMANDS.get().and_then(|c| c.get(tag as usize)).copied()) else { return };
    let app: *mut AnyObject = unsafe { msg_send![class!(NSApplication), sharedApplication] };
    let ev: *mut AnyObject = unsafe { msg_send![app, currentEvent] };
    // NSEventTypeKeyDown = 10.
    let from_key = !ev.is_null() && {
        let t: usize = unsafe { msg_send![ev, type] };
        t == 10
    };
    // The web page has the keyboard: its own copy / paste / undo.
    let standard: Option<Sel> = match command {
        Command::Copy => Some(sel!(copy:)),
        Command::Cut => Some(sel!(cut:)),
        Command::Paste => Some(sel!(paste:)),
        Command::SelectAll => Some(sel!(selectAll:)),
        Command::Undo => Some(sel!(undo:)),
        Command::Redo => Some(sel!(redo:)),
        _ => None,
    };
    if let Some(action) = standard {
        if unsafe { web_view_has_focus(app) } {
            let null: *mut AnyObject = std::ptr::null_mut();
            let _: bool = unsafe { msg_send![app, sendAction: action, to: null, from: sender] };
            return;
        }
    }
    if let Some(sink) = SINK.get() {
        sink(MenuChoice { command, from_key });
    }
}

/// Whether the key window's first responder belongs to a WKWebView.
unsafe fn web_view_has_focus(app: *mut AnyObject) -> bool {
    let win: *mut AnyObject = unsafe { msg_send![app, keyWindow] };
    if win.is_null() {
        return false;
    }
    let mut view: *mut AnyObject = unsafe { msg_send![win, firstResponder] };
    let wk = class!(WKWebView);
    // Walk up from the first responder (a WKWebView's content view is a
    // subview of it).
    for _ in 0..12 {
        if view.is_null() {
            return false;
        }
        let is_wk: bool = unsafe { msg_send![view, isKindOfClass: wk] };
        if is_wk {
            return true;
        }
        let responds: bool = unsafe { msg_send![view, respondsToSelector: sel!(superview)] };
        if !responds {
            return false;
        }
        view = unsafe { msg_send![view, superview] };
    }
    false
}

/// AppKit key equivalent (string, modifier mask) for a binding.
fn key_equivalent(command: Command) -> Option<(String, usize)> {
    let combo = crate::commands::combo_for(command)?;
    const CMD: usize = 1 << 20;
    const SHIFT_M: usize = 1 << 17;
    const OPT: usize = 1 << 19;
    const CTRL_M: usize = 1 << 18;
    let mut mask = 0;
    if combo.mods & PRIMARY != 0 {
        mask |= CMD;
    }
    if combo.mods & SHIFT != 0 {
        mask |= SHIFT_M;
    }
    if combo.mods & ALT != 0 {
        mask |= OPT;
    }
    if combo.mods & CTRL != 0 {
        mask |= CTRL_M;
    }
    let fkey = |n: u32| char::from_u32(n).map(|c| c.to_string());
    let key = match combo.key {
        KeyId::Char(c) => Some(c.to_lowercase().to_string()),
        KeyId::F(n) => fkey(0xF704 + n as u32 - 1),
        KeyId::Named(n) => match n {
            NamedKey::ArrowUp => fkey(0xF700),
            NamedKey::ArrowDown => fkey(0xF701),
            NamedKey::ArrowLeft => fkey(0xF702),
            NamedKey::ArrowRight => fkey(0xF703),
            NamedKey::Home => fkey(0xF729),
            NamedKey::End => fkey(0xF72B),
            NamedKey::PageUp => fkey(0xF72C),
            NamedKey::PageDown => fkey(0xF72D),
            NamedKey::Delete => fkey(0xF728),
            NamedKey::Enter => Some("\r".into()),
            NamedKey::Tab => Some("\t".into()),
            NamedKey::Space => Some(" ".into()),
            NamedKey::Backspace => Some("\u{8}".into()),
            NamedKey::Escape => Some("\u{1b}".into()),
            NamedKey::F1 => fkey(0xF704),
            NamedKey::F2 => fkey(0xF705),
            NamedKey::F3 => fkey(0xF706),
            NamedKey::F4 => fkey(0xF707),
            NamedKey::F5 => fkey(0xF708),
            NamedKey::F6 => fkey(0xF709),
            NamedKey::F7 => fkey(0xF70A),
            NamedKey::F8 => fkey(0xF70B),
            NamedKey::F9 => fkey(0xF70C),
            NamedKey::F10 => fkey(0xF70D),
            NamedKey::F11 => fkey(0xF70E),
            NamedKey::F12 => fkey(0xF70F),
            _ => None,
        },
    }?;
    Some((key, mask))
}

unsafe fn new_menu(title: &str) -> *mut AnyObject {
    let m: *mut AnyObject = unsafe { msg_send![class!(NSMenu), alloc] };
    unsafe { msg_send![m, initWithTitle: ns_string(title)] }
}

unsafe fn new_item(title: &str, action: Option<Sel>, key: &str, mask: usize) -> *mut AnyObject {
    let it: *mut AnyObject = unsafe { msg_send![class!(NSMenuItem), alloc] };
    let it: *mut AnyObject = unsafe { msg_send![it, initWithTitle: ns_string(title), action: action, keyEquivalent: ns_string(key)] };
    let _: () = unsafe { msg_send![it, setKeyEquivalentModifierMask: mask] };
    it
}

unsafe fn add_submenu(bar: *mut AnyObject, menu: *mut AnyObject, title: &str) {
    let top = unsafe { new_item(title, None, "", 0) };
    let _: () = unsafe { msg_send![top, setSubmenu: menu] };
    let _: () = unsafe { msg_send![bar, addItem: top] };
}

/// Replace the app's menu bar. `sink` receives chosen commands (on the
/// main thread). Call once the app has finished launching.
pub fn install(app_name: &str, sink: Sink) {
    if SINK.set(sink).is_err() {
        return;
    }
    let mut commands: Vec<Command> = Vec::new();
    unsafe {
        let target: Retained<MenuTarget> = msg_send![MenuTarget::class(), new];
        let target_ptr: *mut AnyObject = Retained::into_raw(target).cast();
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let bar = new_menu("");
        let mut add_command = |menu: *mut AnyObject, command: Command, title: Option<&str>| {
            let (key, mask) = key_equivalent(command).unwrap_or_default();
            let label = title.map(str::to_string).unwrap_or_else(|| command.label());
            let it = new_item(&label, Some(sel!(ide2Menu:)), &key, mask);
            let _: () = msg_send![it, setTarget: target_ptr];
            let _: () = msg_send![it, setTag: commands.len() as isize];
            commands.push(command);
            let _: () = msg_send![menu, addItem: it];
        };
        let separator = |menu: *mut AnyObject| {
            let sep: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
            let _: () = msg_send![menu, addItem: sep];
        };

        // App menu: About, Settings, Services, Hide, Quit (ours, so unsaved
        // changes are asked about).
        let app_menu = new_menu(app_name);
        add_command(app_menu, Command::About, Some(&format!("About {app_name}")));
        separator(app_menu);
        add_command(app_menu, Command::OpenSettings, Some("Settings…"));
        add_command(app_menu, Command::OpenKeyboardShortcuts, Some("Keyboard Shortcuts…"));
        separator(app_menu);
        let services = new_menu("Services");
        let services_item = new_item("Services", None, "", 0);
        let _: () = msg_send![services_item, setSubmenu: services];
        let _: () = msg_send![app_menu, addItem: services_item];
        let _: () = msg_send![app, setServicesMenu: services];
        separator(app_menu);
        let hide = new_item(&format!("Hide {app_name}"), Some(sel!(hide:)), "h", 1 << 20);
        let _: () = msg_send![app_menu, addItem: hide];
        let hide_others = new_item("Hide Others", Some(sel!(hideOtherApplications:)), "h", (1 << 20) | (1 << 19));
        let _: () = msg_send![app_menu, addItem: hide_others];
        let show_all = new_item("Show All", Some(sel!(unhideAllApplications:)), "", 0);
        let _: () = msg_send![app_menu, addItem: show_all];
        separator(app_menu);
        add_command(app_menu, Command::Quit, Some(&format!("Quit {app_name}")));
        add_submenu(bar, app_menu, app_name);

        let _ = TARGET.set(target_ptr as usize);
        for m in MENUS {
            let menu = new_menu(m.label);
            for &c in m.items {
                if c == Command::Quit || (m.label == "File" && matches!(c, Command::OpenSettings | Command::OpenKeyboardShortcuts)) {
                    continue; // in the app menu on macOS
                }
                if c == Command::OpenRecent {
                    // A submenu: the folders (`set_recent`), More…, Clear.
                    let sub = new_menu("Open Recent");
                    let _: () = msg_send![sub, setAutoenablesItems: false];
                    add_command(sub, Command::OpenRecent, Some("More…"));
                    add_command(sub, Command::ClearRecentProjects, None);
                    let top = new_item("Open Recent", None, "", 0);
                    let _: () = msg_send![top, setSubmenu: sub];
                    let _: () = msg_send![menu, addItem: top];
                    let _ = RECENT_MENU.set(sub as usize);
                    continue;
                }
                add_command(menu, c, None);
            }
            add_submenu(bar, menu, m.label);
        }

        // Window menu (AppKit fills in the window list).
        let window_menu = new_menu("Window");
        let minimize = new_item("Minimize", Some(sel!(performMiniaturize:)), "m", 1 << 20);
        let _: () = msg_send![window_menu, addItem: minimize];
        let zoom = new_item("Zoom", Some(sel!(performZoom:)), "", 0);
        let _: () = msg_send![window_menu, addItem: zoom];
        separator(window_menu);
        let front = new_item("Bring All to Front", Some(sel!(arrangeInFront:)), "", 0);
        let _: () = msg_send![window_menu, addItem: front];
        add_submenu(bar, window_menu, "Window");
        let _: () = msg_send![app, setWindowsMenu: window_menu];

        let _: () = msg_send![app, setMainMenu: bar];
    }
    let _ = COMMANDS.set(commands);
}

/// Put `folders` (label, still exists) at the top of File › Open Recent;
/// a missing folder is greyed out. Main thread only.
pub fn set_recent(folders: &[(String, bool)]) {
    let (Some(&menu), Some(&target)) = (RECENT_MENU.get(), TARGET.get()) else { return };
    let menu = menu as *mut AnyObject;
    let target = target as *mut AnyObject;
    unsafe {
        // The previous folders, and the separator under them.
        let n: isize = msg_send![menu, numberOfItems];
        for i in (0..n).rev() {
            let it: *mut AnyObject = msg_send![menu, itemAtIndex: i];
            let tag: isize = msg_send![it, tag];
            let sep: bool = msg_send![it, isSeparatorItem];
            if tag >= RECENT_TAG || sep {
                let _: () = msg_send![menu, removeItemAtIndex: i];
            }
        }
        for (k, (label, exists)) in folders.iter().enumerate() {
            let it = new_item(label, Some(sel!(ide2Menu:)), "", 0);
            let _: () = msg_send![it, setTarget: target];
            let _: () = msg_send![it, setTag: RECENT_TAG + k as isize];
            let _: () = msg_send![it, setEnabled: *exists];
            let _: () = msg_send![menu, insertItem: it, atIndex: k as isize];
        }
        if !folders.is_empty() {
            let sep: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
            let _: () = msg_send![menu, insertItem: sep, atIndex: folders.len() as isize];
        }
    }
}

/// The keymap changed (`keymap.rs`): every command item gets the key that
/// runs it now (none when only a chord does). Main thread only.
pub fn refresh_keys() {
    let Some(commands) = COMMANDS.get() else { return };
    unsafe fn walk(menu: *mut AnyObject, commands: &[Command]) {
        let n: isize = unsafe { msg_send![menu, numberOfItems] };
        for i in 0..n {
            let it: *mut AnyObject = unsafe { msg_send![menu, itemAtIndex: i] };
            let sub: *mut AnyObject = unsafe { msg_send![it, submenu] };
            if !sub.is_null() {
                unsafe { walk(sub, commands) };
                continue;
            }
            let action: Option<Sel> = unsafe { msg_send![it, action] };
            if action != Some(sel!(ide2Menu:)) {
                continue;
            }
            let tag: isize = unsafe { msg_send![it, tag] };
            let Some(&command) = usize::try_from(tag).ok().and_then(|t| commands.get(t)) else { continue };
            if tag >= RECENT_TAG {
                continue;
            }
            let (key, mask) = key_equivalent(command).unwrap_or_default();
            let _: () = unsafe { msg_send![it, setKeyEquivalent: ns_string(&key)] };
            let _: () = unsafe { msg_send![it, setKeyEquivalentModifierMask: mask] };
        }
    }
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let bar: *mut AnyObject = msg_send![app, mainMenu];
        if !bar.is_null() {
            walk(bar, commands);
        }
    }
}

unsafe fn ns_to_string(s: *mut AnyObject) -> String {
    if s.is_null() {
        return String::new();
    }
    let p: *const std::ffi::c_char = unsafe { msg_send![s, UTF8String] };
    if p.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

/// Test hook: the menu bar as `Menu > Item [key mask]` lines.
pub fn dump() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let bar: *mut AnyObject = msg_send![app, mainMenu];
        if bar.is_null() {
            return out;
        }
        let n: isize = msg_send![bar, numberOfItems];
        for i in 0..n {
            let top: *mut AnyObject = msg_send![bar, itemAtIndex: i];
            let sub: *mut AnyObject = msg_send![top, submenu];
            let title = ns_to_string(msg_send![top, title]);
            if sub.is_null() {
                continue;
            }
            let m: isize = msg_send![sub, numberOfItems];
            let mut items = Vec::new();
            for j in 0..m {
                let it: *mut AnyObject = msg_send![sub, itemAtIndex: j];
                let sep: bool = msg_send![it, isSeparatorItem];
                if sep {
                    continue;
                }
                let t = ns_to_string(msg_send![it, title]);
                let k = ns_to_string(msg_send![it, keyEquivalent]);
                let mask: usize = msg_send![it, keyEquivalentModifierMask];
                // A submenu (Open Recent): its items, greyed ones marked.
                let inner: *mut AnyObject = msg_send![it, submenu];
                if !inner.is_null() {
                    let c: isize = msg_send![inner, numberOfItems];
                    let mut subs = Vec::new();
                    for x in 0..c {
                        let si: *mut AnyObject = msg_send![inner, itemAtIndex: x];
                        let s: bool = msg_send![si, isSeparatorItem];
                        let on: bool = msg_send![si, isEnabled];
                        if !s {
                            subs.push(format!("{}{}", ns_to_string(msg_send![si, title]), if on { "" } else { " (disabled)" }));
                        }
                    }
                    items.push(format!("{t} ▸ ({})", subs.join(", ")));
                    continue;
                }
                if k.is_empty() {
                    items.push(t);
                } else {
                    items.push(format!("{t} [{} {mask:#x}]", k.escape_unicode()));
                }
            }
            out.push(format!("{title} > {}", items.join(" | ")));
        }
    }
    out
}

/// Test hook: offer a key equivalent to the menu bar, as AppKit does for a
/// real key press. Returns whether a menu item took it.
pub fn press(chars: &str, mask: usize) -> bool {
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let bar: *mut AnyObject = msg_send![app, mainMenu];
        let win: *mut AnyObject = msg_send![app, keyWindow];
        let num: isize = if win.is_null() { 0 } else { msg_send![win, windowNumber] };
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct NSPoint {
            x: f64,
            y: f64,
        }
        unsafe impl objc2::encode::Encode for NSPoint {
            const ENCODING: objc2::encode::Encoding = objc2::encode::Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
        }
        let s = ns_string(chars);
        let null: *mut AnyObject = std::ptr::null_mut();
        let ev: *mut AnyObject = msg_send![class!(NSEvent), keyEventWithType: 10usize, location: NSPoint { x: 0.0, y: 0.0 }, modifierFlags: mask, timestamp: 0.0f64, windowNumber: num, context: null, characters: s, charactersIgnoringModifiers: s, isARepeat: false, keyCode: 0u16];
        if ev.is_null() || bar.is_null() {
            return false;
        }
        msg_send![bar, performKeyEquivalent: ev]
    }
}
