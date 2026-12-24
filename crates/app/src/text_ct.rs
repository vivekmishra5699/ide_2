//! CoreText backend for `text.rs` (macOS).
//!
//! Shaping goes through `CTLine`, rasterization through CoreGraphics — the
//! same stack every native Mac app uses. That buys three things a portable
//! shaper can't give us here:
//!
//! * the system UI font at the right optical size and tracking (San Francisco
//!   is a variable font; drawn at its default instance small text collides),
//! * macOS font smoothing (stem darkening), which is what keeps text legible
//!   on 1x displays,
//! * font fallback and colour emoji without scanning every installed font at
//!   startup.
//!
//! Everything is raw FFI against the system frameworks, so this adds no
//! crates. Objects follow the CoreFoundation ownership rules: anything from a
//! `Create`/`Copy` call is released by us (`Cf` does it on drop).

#![allow(non_upper_case_globals, non_snake_case, clippy::missing_safety_doc)]

use std::collections::HashMap;
use std::ffi::{c_char, c_void};

use super::{FontKind, Raster, RasterKey, ShapedGlyph, SUBPIXEL_BINS};

type CFTypeRef = *const c_void;
type CFIndex = isize;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CGSize {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CFRange {
    location: CFIndex,
    length: CFIndex,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CGAffineTransform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}
const IDENTITY: CGAffineTransform = CGAffineTransform { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };

/// Stand-in for the opaque callback structs we only ever take the address of.
#[repr(C)]
struct Opaque {
    _p: [u8; 0],
}

const kCFStringEncodingUTF8: u32 = 0x0800_0100;
const kCGImageAlphaNone: u32 = 0;
const kCGImageAlphaPremultipliedLast: u32 = 1;
const kCTFontItalicTrait: u32 = 1 << 0;
const kCTFontBoldTrait: u32 = 1 << 1;
const kCTFontMonoSpaceTrait: u32 = 1 << 10;
const kCTFontColorGlyphsTrait: u32 = 1 << 13;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: Opaque;
    static kCFTypeDictionaryValueCallBacks: Opaque;
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFStringCreateWithBytes(alloc: CFTypeRef, bytes: *const u8, len: CFIndex, encoding: u32, external: u8) -> CFTypeRef;
    fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, size: CFIndex, encoding: u32) -> u8;
    fn CFDictionaryCreate(
        alloc: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        n: CFIndex,
        key_cb: *const Opaque,
        value_cb: *const Opaque,
    ) -> CFTypeRef;
    fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFAttributedStringCreate(alloc: CFTypeRef, s: CFTypeRef, attrs: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(a: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: CFIndex) -> CFTypeRef;
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    static kCTFontAttributeName: CFTypeRef;
    fn CTFontCreateWithName(name: CFTypeRef, size: f64, matrix: *const CGAffineTransform) -> CFTypeRef;
    fn CTFontCreateCopyWithSymbolicTraits(
        font: CFTypeRef,
        size: f64,
        matrix: *const CGAffineTransform,
        value: u32,
        mask: u32,
    ) -> CFTypeRef;
    fn CTFontGetAscent(font: CFTypeRef) -> f64;
    fn CTFontGetDescent(font: CFTypeRef) -> f64;
    fn CTFontGetSize(font: CFTypeRef) -> f64;
    fn CTFontGetSymbolicTraits(font: CFTypeRef) -> u32;
    fn CTFontGetGlyphsForCharacters(font: CFTypeRef, chars: *const u16, glyphs: *mut u16, count: CFIndex) -> bool;
    fn CTFontGetAdvancesForGlyphs(font: CFTypeRef, orientation: u32, glyphs: *const u16, advances: *mut CGSize, count: CFIndex) -> f64;
    fn CTFontGetBoundingRectsForGlyphs(font: CFTypeRef, orientation: u32, glyphs: *const u16, rects: *mut CGRect, count: CFIndex) -> CGRect;
    fn CTFontDrawGlyphs(font: CFTypeRef, glyphs: *const u16, positions: *const CGPoint, count: usize, ctx: CFTypeRef);
    fn CTFontCopyFamilyName(font: CFTypeRef) -> CFTypeRef;
    fn CTFontCopyPostScriptName(font: CFTypeRef) -> CFTypeRef;
    fn CTFontManagerCopyAvailableFontFamilyNames() -> CFTypeRef;
    fn CTFontCreateWithGraphicsFont(font: CFTypeRef, size: f64, matrix: *const CGAffineTransform, attributes: CFTypeRef) -> CFTypeRef;
    fn CTLineCreateWithAttributedString(s: CFTypeRef) -> CFTypeRef;
    fn CTLineGetGlyphRuns(line: CFTypeRef) -> CFTypeRef;
    fn CTLineGetTypographicBounds(line: CFTypeRef, ascent: *mut f64, descent: *mut f64, leading: *mut f64) -> f64;
    fn CTRunGetGlyphCount(run: CFTypeRef) -> CFIndex;
    fn CTRunGetGlyphs(run: CFTypeRef, range: CFRange, buf: *mut u16);
    fn CTRunGetPositions(run: CFTypeRef, range: CFRange, buf: *mut CGPoint);
    fn CTRunGetAttributes(run: CFTypeRef) -> CFTypeRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDataProviderCreateWithData(info: *mut c_void, data: *const c_void, size: usize, release: *const c_void) -> CFTypeRef;
    fn CGFontCreateWithDataProvider(provider: CFTypeRef) -> CFTypeRef;
    fn CGColorSpaceCreateDeviceGray() -> CFTypeRef;
    fn CGColorSpaceCreateDeviceRGB() -> CFTypeRef;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CFTypeRef,
        bitmap_info: u32,
    ) -> CFTypeRef;
    fn CGContextSetGrayFillColor(c: CFTypeRef, gray: f64, alpha: f64);
    fn CGContextSetTextMatrix(c: CFTypeRef, t: CGAffineTransform);
    fn CGContextSetShouldAntialias(c: CFTypeRef, v: bool);
    fn CGContextSetAllowsAntialiasing(c: CFTypeRef, v: bool);
    fn CGContextSetShouldSmoothFonts(c: CFTypeRef, v: bool);
    fn CGContextSetAllowsFontSmoothing(c: CFTypeRef, v: bool);
    fn CGContextSetShouldSubpixelPositionFonts(c: CFTypeRef, v: bool);
    fn CGContextSetAllowsFontSubpixelPositioning(c: CFTypeRef, v: bool);
    fn CGContextSetShouldSubpixelQuantizeFonts(c: CFTypeRef, v: bool);
    fn CGContextSetAllowsFontSubpixelQuantization(c: CFTypeRef, v: bool);
}

// `NSFont` is toll-free bridged to `CTFont` and is the only public way to ask
// for the system font at a specific weight.
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// Owned CoreFoundation object.
struct Cf(CFTypeRef);
impl Cf {
    fn new(p: CFTypeRef) -> Option<Cf> {
        if p.is_null() { None } else { Some(Cf(p)) }
    }
}
impl Drop for Cf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

fn cfstr(s: &str) -> Option<Cf> {
    Cf::new(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as CFIndex, kCFStringEncodingUTF8, 0) })
}

fn cf_to_string(s: CFTypeRef) -> String {
    if s.is_null() {
        return String::new();
    }
    let mut buf = [0u8; 256];
    let ok = unsafe { CFStringGetCString(s, buf.as_mut_ptr() as *mut c_char, buf.len() as CFIndex, kCFStringEncodingUTF8) };
    if ok == 0 {
        return String::new();
    }
    let n = buf.iter().position(|&b| b == 0).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

const WEIGHT_REGULAR: f64 = 0.0;
const WEIGHT_MEDIUM: f64 = 0.23;
const WEIGHT_SEMIBOLD: f64 = 0.3;

/// `[NSFont systemFontOfSize:weight:]` / `monospacedSystemFontOfSize:weight:`.
fn system_font(mono: bool, size: f64, weight: f64) -> Option<Cf> {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let cls = objc_getClass(c"NSFont".as_ptr());
        let sel = sel_registerName(if mono { c"monospacedSystemFontOfSize:weight:".as_ptr() } else { c"systemFontOfSize:weight:".as_ptr() });
        let send: unsafe extern "C" fn(*mut c_void, *mut c_void, f64, f64) -> *mut c_void =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let font = if cls.is_null() || sel.is_null() { std::ptr::null_mut() } else { send(cls, sel, size, weight) };
        let out = if font.is_null() { None } else { Cf::new(CFRetain(font as CFTypeRef)) };
        objc_autoreleasePoolPop(pool);
        out
    }
}

fn named_font(family: &str, size: f64) -> Option<Cf> {
    let name = cfstr(family)?;
    Cf::new(unsafe { CTFontCreateWithName(name.0, size, std::ptr::null()) })
}

/// Whether a monospaced font family called `name` is installed. (Asked for
/// one that isn't, CoreText answers with another font.)
pub fn code_font_installed(name: &str) -> bool {
    named_font(name, 12.0).is_some_and(|f| family_of(f.0).eq_ignore_ascii_case(name) && unsafe { CTFontGetSymbolicTraits(f.0) } & kCTFontMonoSpaceTrait != 0)
}

/// The icon fonts, built into the binary.
use crate::icons::CODICON_TTF;
static SETI_TTF: &[u8] = include_bytes!("../assets/icons/seti.ttf");

/// A font from TrueType data that lives for the whole program.
fn data_font(bytes: &'static [u8], size: f64) -> Option<Cf> {
    unsafe {
        // No release callback: the bytes are static.
        let provider = Cf::new(CGDataProviderCreateWithData(std::ptr::null_mut(), bytes.as_ptr() as *const c_void, bytes.len(), std::ptr::null()))?;
        let cg = Cf::new(CGFontCreateWithDataProvider(provider.0))?;
        Cf::new(CTFontCreateWithGraphicsFont(cg.0, size, std::ptr::null(), std::ptr::null()))
    }
}

fn family_of(font: CFTypeRef) -> String {
    Cf::new(unsafe { CTFontCopyFamilyName(font) }).map(|n| cf_to_string(n.0)).unwrap_or_default()
}

/// True when `family` names an installed font (CoreText silently substitutes
/// Helvetica for unknown names, so compare what came back).
fn family_exists(family: &str) -> bool {
    named_font(family, 12.0).is_some_and(|f| family_of(f.0).eq_ignore_ascii_case(family))
}

struct Face {
    font: Cf,
    /// `{kCTFontAttributeName: font}`, reused for every line shaped in it.
    attrs: Cf,
    ascent: f32,
    descent: f32,
    /// Bitmap (emoji) face: rasterize in colour.
    color: bool,
    /// An icon font: drawn without font smoothing, which would fatten its
    /// one-pixel strokes into blobs.
    icon: bool,
    /// Glyph ids for printable ASCII and the fixed cell advance — only built
    /// for monospace primaries (the shaping fast path).
    ascii: Option<Box<([u16; 128], f32)>>,
}

pub struct Backend {
    faces: Vec<Face>,
    /// `(kind, size×64)` → the face we created for it.
    primary: HashMap<(u8, u32), u32>,
    /// Fonts CoreText handed back in a run, by `(PostScript name, size×64, traits)`.
    by_name: HashMap<(String, u32, u32), u32>,
    /// Pointer identity of faces we hold (they are retained, so stable).
    by_ptr: HashMap<usize, u32>,
    code_family: String,
    ui_family: String,
    smoothing: bool,
    gray: Cf,
    rgb: Cf,
    glyph_buf: Vec<u16>,
    pos_buf: Vec<CGPoint>,
    family_lists: Option<(Vec<String>, Vec<String>)>,
}

/// Nothing to warm up: CoreText resolves fonts on demand.
pub fn prefetch() {}

impl Backend {
    pub fn new() -> Self {
        Self {
            faces: Vec::new(),
            primary: HashMap::new(),
            by_name: HashMap::new(),
            by_ptr: HashMap::new(),
            code_family: String::new(),
            ui_family: String::new(),
            smoothing: true,
            gray: Cf(unsafe { CGColorSpaceCreateDeviceGray() }),
            rgb: Cf(unsafe { CGColorSpaceCreateDeviceRGB() }),
            glyph_buf: Vec::new(),
            pos_buf: Vec::new(),
            family_lists: None,
        }
    }

    /// Drop every face. Callers must also drop anything holding face ids
    /// (shaped lines, rasterized glyphs).
    fn clear_faces(&mut self) {
        self.faces.clear();
        self.primary.clear();
        self.by_name.clear();
        self.by_ptr.clear();
    }

    /// Use these families (empty = the system fonts). Returns display names
    /// of what is in effect.
    pub fn set_families(&mut self, code: &str, ui: &str) -> (String, String) {
        let resolve = |want: &str| -> String {
            let want = want.trim();
            if want.is_empty() || !family_exists(want) { String::new() } else { want.to_string() }
        };
        let (code, ui) = (resolve(code), resolve(ui));
        if code != self.code_family || ui != self.ui_family {
            self.code_family = code;
            self.ui_family = ui;
            self.clear_faces();
        }
        let shown = |f: &str, default: &str| if f.is_empty() { default.to_string() } else { f.to_string() };
        (shown(&self.code_family, "SF Mono"), shown(&self.ui_family, "San Francisco"))
    }

    /// Toggle macOS font smoothing. Returns true when it changed (glyph
    /// bitmaps must be re-rasterized).
    pub fn set_smoothing(&mut self, on: bool) -> bool {
        let changed = self.smoothing != on;
        self.smoothing = on;
        changed
    }

    /// Families for the settings page: "" (default) first, then installed
    /// ones — monospaced only for the code font.
    pub fn font_options(&mut self, code: bool) -> Vec<String> {
        if self.family_lists.is_none() {
            let mut mono = vec![String::new()];
            let mut all = vec![String::new()];
            if let Some(arr) = Cf::new(unsafe { CTFontManagerCopyAvailableFontFamilyNames() }) {
                let n = unsafe { CFArrayGetCount(arr.0) };
                for i in 0..n {
                    let name = cf_to_string(unsafe { CFArrayGetValueAtIndex(arr.0, i) });
                    if name.is_empty() || name.starts_with('.') || name.contains("Emoji") {
                        continue;
                    }
                    let Some(f) = named_font(&name, 12.0) else { continue };
                    if unsafe { CTFontGetSymbolicTraits(f.0) } & kCTFontMonoSpaceTrait != 0 {
                        mono.push(name);
                    } else if UI_CHOICES.contains(&name.as_str()) {
                        all.push(name);
                    }
                }
            }
            self.family_lists = Some((mono, all));
        }
        let lists = self.family_lists.as_ref().unwrap();
        if code { lists.0.clone() } else { lists.1.clone() }
    }

    fn make_face(font: Cf, mono_primary: bool) -> Face {
        let keys = [unsafe { kCTFontAttributeName }];
        let vals = [font.0];
        let attrs = Cf(unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        });
        let traits = unsafe { CTFontGetSymbolicTraits(font.0) };
        let ascii = if mono_primary {
            let chars: Vec<u16> = (0u16..128).collect();
            let mut glyphs = [0u16; 128];
            unsafe { CTFontGetGlyphsForCharacters(font.0, chars.as_ptr(), glyphs.as_mut_ptr(), 128) };
            let mut adv = CGSize::default();
            let m = glyphs[b'M' as usize];
            unsafe { CTFontGetAdvancesForGlyphs(font.0, 0, &m, &mut adv, 1) };
            Some(Box::new((glyphs, adv.width as f32)))
        } else {
            None
        };
        Face {
            ascent: unsafe { CTFontGetAscent(font.0) } as f32,
            descent: unsafe { CTFontGetDescent(font.0) } as f32,
            color: traits & kCTFontColorGlyphsTrait != 0,
            icon: false,
            attrs,
            font,
            ascii,
        }
    }

    fn primary_face(&mut self, kind: FontKind, size: f32) -> u32 {
        let key = (kind as u8, (size * 64.0).round() as u32);
        if let Some(&i) = self.primary.get(&key) {
            return i;
        }
        let size64 = size as f64;
        if matches!(kind, FontKind::Icons | FontKind::FileIcons) {
            let bytes = if kind == FontKind::Icons { CODICON_TTF } else { SETI_TTF };
            let font = data_font(bytes, size64).or_else(|| named_font("Helvetica Neue", size64)).expect("CoreText always resolves a font");
            let ptr = font.0 as usize;
            let idx = self.faces.len() as u32;
            let mut face = Self::make_face(font, false);
            face.icon = true;
            self.faces.push(face);
            self.primary.insert(key, idx);
            self.by_ptr.insert(ptr, idx);
            return idx;
        }
        let (mono, weight, bold, italic) = match kind {
            FontKind::Mono => (true, WEIGHT_REGULAR, false, false),
            FontKind::MonoBold => (true, WEIGHT_SEMIBOLD, true, false),
            FontKind::MonoItalic => (true, WEIGHT_REGULAR, false, true),
            FontKind::Ui => (false, WEIGHT_REGULAR, false, false),
            FontKind::UiMedium => (false, WEIGHT_MEDIUM, false, false),
            FontKind::UiBold => (false, WEIGHT_SEMIBOLD, true, false),
            FontKind::UiItalic => (false, WEIGHT_REGULAR, false, true),
            FontKind::Icons | FontKind::FileIcons => unreachable!("handled above"),
        };
        let family = if mono { self.code_family.clone() } else { self.ui_family.clone() };
        let with_traits = |f: Cf, traits: u32| -> Cf {
            match Cf::new(unsafe { CTFontCreateCopyWithSymbolicTraits(f.0, 0.0, std::ptr::null(), traits, traits) }) {
                Some(t) => t,
                None => f,
            }
        };
        let mut font = if family.is_empty() {
            system_font(mono, size64, weight)
        } else {
            named_font(&family, size64).map(|f| if bold { with_traits(f, kCTFontBoldTrait) } else { f })
        }
        .or_else(|| named_font(if mono { "Menlo" } else { "Helvetica Neue" }, size64))
        .expect("CoreText always resolves a font");
        if italic {
            font = with_traits(font, kCTFontItalicTrait);
        }
        let ptr = font.0 as usize;
        let idx = self.faces.len() as u32;
        self.faces.push(Self::make_face(font, mono));
        self.primary.insert(key, idx);
        self.by_ptr.insert(ptr, idx);
        idx
    }

    /// Face id for a font CoreText returned in a run (ours, or a fallback).
    fn run_face(&mut self, font: CFTypeRef) -> u32 {
        if let Some(&i) = self.by_ptr.get(&(font as usize)) {
            return i;
        }
        let name = Cf::new(unsafe { CTFontCopyPostScriptName(font) }).map(|n| cf_to_string(n.0)).unwrap_or_default();
        let size = unsafe { CTFontGetSize(font) };
        let traits = unsafe { CTFontGetSymbolicTraits(font) };
        let key = (name, (size * 64.0).round() as u32, traits);
        if let Some(&i) = self.by_name.get(&key) {
            return i;
        }
        let idx = self.faces.len() as u32;
        let owned = Cf(unsafe { CFRetain(font) });
        self.by_ptr.insert(font as usize, idx);
        self.faces.push(Self::make_face(owned, false));
        self.by_name.insert(key, idx);
        idx
    }

    /// Ascent and descent of `kind` at `size`, in pixels.
    pub fn metrics(&mut self, size: f32, kind: FontKind) -> (f32, f32) {
        let f = self.primary_face(kind, size);
        let face = &self.faces[f as usize];
        (face.ascent, face.descent)
    }

    /// Cell advance of the code font at `size`.
    pub fn mono_advance(&mut self, size: f32) -> f32 {
        let f = self.primary_face(FontKind::Mono, size);
        self.faces[f as usize].ascii.as_ref().map(|a| a.1).unwrap_or(size * 0.6)
    }

    /// Shape one line. Appends glyphs (pen-relative, y down from the
    /// baseline) to `out` and returns the line's advance width.
    pub fn shape(&mut self, text: &str, size: f32, kind: FontKind, out: &mut Vec<ShapedGlyph>) -> f32 {
        let face_idx = self.primary_face(kind, size);

        // Fast path: printable ASCII in the code font needs no shaping — one
        // glyph per byte on a fixed grid. This is nearly every line of code.
        if let Some(table) = self.faces[face_idx as usize].ascii.as_deref() {
            if text.bytes().all(|b| (0x20..0x7f).contains(&b)) {
                let (glyphs, adv) = (&table.0, table.1);
                out.reserve(text.len());
                for (i, b) in text.bytes().enumerate() {
                    if b != b' ' {
                        out.push(ShapedGlyph { font: face_idx, glyph: glyphs[b as usize], x: i as f32 * adv, y: 0.0 });
                    }
                }
                return text.len() as f32 * adv;
            }
        }

        let Some(string) = cfstr(text) else { return 0.0 };
        let attrs = self.faces[face_idx as usize].attrs.0;
        let Some(attributed) = Cf::new(unsafe { CFAttributedStringCreate(std::ptr::null(), string.0, attrs) }) else {
            return 0.0;
        };
        let Some(line) = Cf::new(unsafe { CTLineCreateWithAttributedString(attributed.0) }) else { return 0.0 };
        let runs = unsafe { CTLineGetGlyphRuns(line.0) };
        let run_count = if runs.is_null() { 0 } else { unsafe { CFArrayGetCount(runs) } };
        for r in 0..run_count {
            let run = unsafe { CFArrayGetValueAtIndex(runs, r) };
            let n = unsafe { CTRunGetGlyphCount(run) }.max(0) as usize;
            if n == 0 {
                continue;
            }
            self.glyph_buf.resize(n, 0);
            self.pos_buf.resize(n, CGPoint::default());
            let all = CFRange { location: 0, length: 0 };
            unsafe {
                CTRunGetGlyphs(run, all, self.glyph_buf.as_mut_ptr());
                CTRunGetPositions(run, all, self.pos_buf.as_mut_ptr());
            }
            let run_font = unsafe { CFDictionaryGetValue(CTRunGetAttributes(run), kCTFontAttributeName) };
            let face = if run_font.is_null() { face_idx } else { self.run_face(run_font) };
            out.reserve(n);
            for i in 0..n {
                out.push(ShapedGlyph {
                    font: face,
                    glyph: self.glyph_buf[i],
                    x: self.pos_buf[i].x as f32,
                    y: -(self.pos_buf[i].y as f32),
                });
            }
        }
        unsafe { CTLineGetTypographicBounds(line.0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) as f32 }
    }

    /// Rasterize one glyph at one sub-pixel phase.
    pub fn rasterize(&mut self, key: RasterKey) -> Option<Raster> {
        let face = self.faces.get(key.font as usize)?;
        let font = face.font.0;
        let glyph = key.glyph;
        let rect = unsafe { CTFontGetBoundingRectsForGlyphs(font, 0, &glyph, std::ptr::null_mut(), 1) };
        if !(rect.size.width > 0.0 && rect.size.height > 0.0) || !rect.origin.x.is_finite() {
            return Some(Raster { w: 0, h: 0, left: 0, top: 0, color: false, data: Vec::new() });
        }
        // One spare pixel all round: smoothing fattens stems past the outline.
        const PAD: i32 = 1;
        let shift = key.bin as f64 / SUBPIXEL_BINS as f64;
        let x0 = (rect.origin.x + shift).floor() as i32 - PAD;
        let x1 = (rect.origin.x + rect.size.width + shift).ceil() as i32 + PAD;
        let y0 = rect.origin.y.floor() as i32 - PAD;
        let y1 = (rect.origin.y + rect.size.height).ceil() as i32 + PAD;
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        if w == 0 || h == 0 || w > 1024 || h > 1024 {
            return None;
        }
        // CoreGraphics' origin is bottom-left; the bitmap's first row is the top.
        let pos = CGPoint { x: shift - x0 as f64, y: -(y0 as f64) };
        let color = face.color;
        let smooth = self.smoothing && !face.icon;
        let mut data;
        unsafe {
            let ctx = if color {
                data = vec![0u8; w * h * 4];
                CGBitmapContextCreate(data.as_mut_ptr() as *mut c_void, w, h, 8, w * 4, self.rgb.0, kCGImageAlphaPremultipliedLast)
            } else {
                // An opaque grey canvas is what lets CoreGraphics apply font
                // smoothing; the pixel value is then the coverage. Smoothing
                // depends on polarity, so dark-on-light text gets its own
                // bitmap, drawn black on white and inverted.
                data = vec![if key.on_light { 255u8 } else { 0u8 }; w * h];
                CGBitmapContextCreate(data.as_mut_ptr() as *mut c_void, w, h, 8, w, self.gray.0, kCGImageAlphaNone)
            };
            let ctx = Cf::new(ctx)?;
            CGContextSetAllowsAntialiasing(ctx.0, true);
            CGContextSetShouldAntialias(ctx.0, true);
            CGContextSetAllowsFontSmoothing(ctx.0, smooth);
            CGContextSetShouldSmoothFonts(ctx.0, smooth);
            CGContextSetAllowsFontSubpixelPositioning(ctx.0, true);
            CGContextSetShouldSubpixelPositionFonts(ctx.0, true);
            CGContextSetAllowsFontSubpixelQuantization(ctx.0, false);
            CGContextSetShouldSubpixelQuantizeFonts(ctx.0, false);
            CGContextSetTextMatrix(ctx.0, IDENTITY);
            if !color {
                CGContextSetGrayFillColor(ctx.0, if key.on_light { 0.0 } else { 1.0 }, 1.0);
            }
            CTFontDrawGlyphs(font, &glyph, &pos, 1, ctx.0);
        }
        if !color && key.on_light {
            for b in data.iter_mut() {
                *b = 255 - *b;
            }
        }
        Some(Raster { w: w as u32, h: h as u32, left: x0, top: y1, color, data })
    }
}

/// Proportional families offered for the UI font.
const UI_CHOICES: &[&str] = &[
    "Helvetica Neue", "Helvetica", "Avenir Next", "Avenir", "Lucida Grande", "Verdana", "Optima", "Gill Sans", "Geneva", "Arial",
    "Inter", "IBM Plex Sans", "Roboto",
];
