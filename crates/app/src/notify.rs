//! Two small pieces of the operating system the Claude panel needs:
//!
//! * desktop notifications ("Claude finished", "Claude is waiting for you"),
//!   through `UNUserNotificationCenter`; clicking one brings the window
//!   forward;
//! * keeping the Mac awake while a turn runs (an IOKit power assertion,
//!   released when the `Awake` guard drops).
//!
//! `UNUserNotificationCenter` only exists for a process inside an app
//! bundle (it throws for a bare binary such as `target/debug/ide2`), so a
//! bare binary falls back to `osascript`'s `display notification`, where a
//! click opens Script Editor rather than this window. Callers never reach
//! either from a test run (`chat_extras` records what would be posted).

/// Post a notification. `Err` says why nothing was shown.
#[allow(dead_code)]
pub fn post(title: &str, body: &str) -> Result<(), String> {
    post_for(title, body, "")
}

/// Post a notification about `tag` (a conversation, `c3`): clicking it
/// calls the `on_click` handler with the tag after bringing the window
/// forward.
pub fn post_for(title: &str, body: &str, tag: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        mac::post(title, body, tag)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (title, body, tag);
        Err("desktop notifications are only implemented on macOS".into())
    }
}

/// What a click on a tagged notification does (set once at start-up).
pub fn on_click(f: Box<dyn Fn(String) + Send + Sync>) {
    let _ = CLICK.set(f);
}

#[allow(clippy::type_complexity)]
static CLICK: std::sync::OnceLock<Box<dyn Fn(String) + Send + Sync>> = std::sync::OnceLock::new();

/// The tag of a notification's identifier (`ide2-claude-<tag>-<ms>`).
pub fn tag_of(identifier: &str) -> Option<&str> {
    let rest = identifier.strip_prefix("ide2-claude-")?;
    let (tag, _) = rest.rsplit_once('-')?;
    (!tag.is_empty()).then_some(tag)
}

#[allow(dead_code)]
fn clicked(identifier: &str) {
    if let (Some(tag), Some(f)) = (tag_of(identifier), CLICK.get()) {
        f(tag.to_string());
    }
}

/// While alive, the Mac does not go to sleep for being idle (the display
/// still may). Dropping it releases the assertion.
pub struct Awake {
    #[cfg(target_os = "macos")]
    id: u32,
}

impl Awake {
    /// Take the assertion; `None` if the system refused it.
    pub fn hold(reason: &str) -> Option<Awake> {
        #[cfg(target_os = "macos")]
        {
            mac::assert_awake(reason).map(|id| Awake { id })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = reason;
            None
        }
    }

    /// The assertion's id, for `dump`.
    pub fn id(&self) -> u32 {
        #[cfg(target_os = "macos")]
        {
            self.id
        }
        #[cfg(not(target_os = "macos"))]
        {
            0
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        mac::release_awake(self.id);
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_void, CString};
    use std::sync::OnceLock;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, NSObject};
    use objc2::{class, define_class, msg_send, ClassType};

    // ---- keep awake (IOKit) ----

    type CFStringRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(alloc: *const c_void, s: *const std::ffi::c_char, encoding: u32) -> CFStringRef;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(kind: CFStringRef, level: u32, name: CFStringRef, id: *mut u32) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    fn cf_string(s: &str) -> CFStringRef {
        let c = CString::new(s.replace('\0', "")).unwrap_or_default();
        unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) }
    }

    pub fn assert_awake(reason: &str) -> Option<u32> {
        // kIOPMAssertionTypePreventUserIdleSystemSleep, kIOPMAssertionLevelOn.
        let kind = cf_string("PreventUserIdleSystemSleep");
        let name = cf_string(reason);
        let mut id = 0u32;
        let rc = unsafe { IOPMAssertionCreateWithName(kind, 255, name, &mut id) };
        unsafe {
            CFRelease(kind);
            CFRelease(name);
        }
        (rc == 0).then_some(id)
    }

    pub fn release_awake(id: u32) {
        unsafe {
            IOPMAssertionRelease(id);
        }
    }

    // ---- notifications ----

    // Loads the framework so its classes exist at run time.
    #[link(name = "UserNotifications", kind = "framework")]
    unsafe extern "C" {}

    unsafe fn ns_string(s: &str) -> *mut AnyObject {
        let c = CString::new(s.replace('\0', "")).unwrap_or_default();
        unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
    }

    /// True when this process runs from an app bundle (the only case in which
    /// `UNUserNotificationCenter` can be used).
    fn in_bundle() -> bool {
        unsafe {
            let bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
            if bundle.is_null() {
                return false;
            }
            let id: *mut AnyObject = msg_send![bundle, bundleIdentifier];
            !id.is_null()
        }
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; no Drop impl.
        #[unsafe(super(NSObject))]
        #[name = "Ide2NotificationDelegate"]
        struct Delegate;

        impl Delegate {
            /// The user clicked the notification: bring the editor forward.
            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(&self, _center: *mut AnyObject, response: *mut AnyObject, handler: &block2::Block<dyn Fn()>) {
                unsafe { bring_forward() };
                // Which conversation it was about: show that one.
                unsafe {
                    if !response.is_null() {
                        let n: *mut AnyObject = msg_send![response, notification];
                        let req: *mut AnyObject = if n.is_null() { std::ptr::null_mut() } else { msg_send![n, request] };
                        let id: *mut AnyObject = if req.is_null() { std::ptr::null_mut() } else { msg_send![req, identifier] };
                        if !id.is_null() {
                            let utf8: *const std::ffi::c_char = msg_send![id, UTF8String];
                            if !utf8.is_null() {
                                super::clicked(&std::ffi::CStr::from_ptr(utf8).to_string_lossy());
                            }
                        }
                    }
                }
                handler.call(());
            }

            /// Shown even while the app is in front (the "always" setting).
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(&self, _center: *mut AnyObject, _n: *mut AnyObject, handler: &block2::Block<dyn Fn(usize)>) {
                // Banner | List | Sound.
                handler.call(((1 << 4) | (1 << 3) | (1 << 1),));
            }
        }
    );

    /// Activate the app and put its window in front (un-minimised).
    unsafe fn bring_forward() {
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![app, activateIgnoringOtherApps: true];
            let windows: *mut AnyObject = msg_send![app, windows];
            let n: usize = msg_send![windows, count];
            for i in 0..n {
                let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                let can: bool = msg_send![w, canBecomeMainWindow];
                if !can {
                    continue;
                }
                let mini: bool = msg_send![w, isMiniaturized];
                if mini {
                    let _: () = msg_send![w, deminiaturize: std::ptr::null::<AnyObject>()];
                }
                let _: () = msg_send![w, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
                break;
            }
        }
    }

    struct Center(*mut AnyObject);
    // SAFETY: the notification center is documented as thread-safe; the
    // pointer is the process-wide singleton, never freed.
    unsafe impl Send for Center {}
    unsafe impl Sync for Center {}

    /// The center, with our delegate set and permission asked for (once).
    fn center() -> *mut AnyObject {
        static CENTER: OnceLock<Center> = OnceLock::new();
        CENTER
            .get_or_init(|| unsafe {
                let center: *mut AnyObject = msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
                let delegate: Retained<Delegate> = msg_send![Delegate::class(), new];
                let _: () = msg_send![center, setDelegate: &*delegate];
                // The center holds its delegate weakly: keep ours alive.
                std::mem::forget(delegate);
                let asked = RcBlock::new(|granted: Bool, _err: *mut AnyObject| {
                    tracing::info!("notifications allowed: {}", granted.as_bool());
                });
                // Alert | Sound.
                let _: () = msg_send![center, requestAuthorizationWithOptions: (1usize << 2) | (1usize << 1), completionHandler: &*asked];
                Center(center)
            })
            .0
    }

    pub fn post(title: &str, body: &str, tag: &str) -> Result<(), String> {
        if !in_bundle() {
            return post_osascript(title, body);
        }
        unsafe {
            let center = center();
            let content: *mut AnyObject = msg_send![class!(UNMutableNotificationContent), new];
            let _: () = msg_send![content, setTitle: ns_string(title)];
            let _: () = msg_send![content, setBody: ns_string(body)];
            let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
            let id = if tag.is_empty() { format!("ide2-claude-{ms}") } else { format!("ide2-claude-{tag}-{ms}") };
            let req: *mut AnyObject = msg_send![class!(UNNotificationRequest), requestWithIdentifier: ns_string(&id), content: content, trigger: std::ptr::null::<AnyObject>()];
            let done = RcBlock::new(|err: *mut AnyObject| {
                if !err.is_null() {
                    tracing::warn!("notification not posted");
                }
            });
            let _: () = msg_send![center, addNotificationRequest: req, withCompletionHandler: &*done];
            let _: () = msg_send![content, release];
        }
        Ok(())
    }

    /// A bare binary has no bundle identifier: AppleScript posts it instead
    /// (as Script Editor, so a click does not bring this window forward).
    fn post_osascript(title: &str, body: &str) -> Result<(), String> {
        let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let script = format!("display notification {} with title {}", quote(body), quote(title));
        let mut child = std::process::Command::new("osascript").args(["-e", &script]).spawn().map_err(|e| format!("osascript: {e}"))?;
        let _ = std::thread::Builder::new().name("ide2-notify".into()).spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_notification_names_its_conversation() {
        assert_eq!(super::tag_of("ide2-claude-c3-1764000000000"), Some("c3"));
        assert_eq!(super::tag_of("ide2-claude-1764000000000"), None);
        assert_eq!(super::tag_of("other-c3-1"), None);
    }
}
