//! The clipboard, through one door.
//!
//! In a background test run (`background_launch()`: `IDE2_SCRIPT`,
//! `IDE2_BACKGROUND`) and in unit tests the clipboard is a string inside
//! this process: a test must never read what the user copied in another
//! app, nor replace it. Copy and paste inside the app behave the same.

use std::borrow::Cow;
use std::sync::Mutex;

static TEST_TEXT: Mutex<String> = Mutex::new(String::new());

/// Same calls as `arboard::Clipboard` (the ones used here).
pub struct Clipboard(Option<arboard::Clipboard>);

impl Clipboard {
    pub fn new() -> Result<Self, arboard::Error> {
        if cfg!(test) || crate::background_launch() {
            Ok(Self(None))
        } else {
            arboard::Clipboard::new().map(|c| Self(Some(c)))
        }
    }

    pub fn get_text(&mut self) -> Result<String, arboard::Error> {
        match &mut self.0 {
            Some(c) => c.get_text(),
            None => {
                let t = TEST_TEXT.lock().map(|t| t.clone()).unwrap_or_default();
                if t.is_empty() { Err(arboard::Error::ContentNotAvailable) } else { Ok(t) }
            }
        }
    }

    pub fn set_text<'a, T: Into<Cow<'a, str>>>(&mut self, text: T) -> Result<(), arboard::Error> {
        match &mut self.0 {
            Some(c) => c.set_text(text),
            None => {
                if let Ok(mut t) = TEST_TEXT.lock() {
                    *t = text.into().into_owned();
                }
                Ok(())
            }
        }
    }

    /// A picture on the clipboard; never one in a test run.
    pub fn get_image(&mut self) -> Result<arboard::ImageData<'static>, arboard::Error> {
        match &mut self.0 {
            Some(c) => c.get_image(),
            None => Err(arboard::Error::ContentNotAvailable),
        }
    }
}
