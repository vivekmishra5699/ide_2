//! Decoding picture files for the image viewer and for extension icons.
//!
//! On macOS the bitmap formats go through ImageIO, the system decoder: PNG,
//! JPEG, GIF, WebP, HEIC, AVIF, TIFF, BMP, ICO and ICNS all open without a
//! decoder crate per format, with EXIF rotation applied and colours
//! converted to sRGB. Elsewhere only PNG is decoded. SVG is rasterized with
//! `resvg` at whatever scale the viewer asks for, so it stays sharp when
//! zoomed.
//!
//! Every bitmap this module returns is RGBA8 with **premultiplied** alpha,
//! which is what the image pipeline samples and blends.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Longest side of a decoded bitmap. Larger pictures are scaled down while
/// decoding (the viewer still reports and zooms by their real size).
pub const MAX_SIDE: u32 = 8192;
/// Most pixels kept for one picture (96 MB of RGBA before mipmaps).
pub const MAX_PIXELS: u64 = 24_000_000;
/// Decoded frames of one animation may not exceed this many bytes; a longer
/// one is shown as a still.
const MAX_ANIMATION_BYTES: u64 = 160 << 20;
/// Files larger than this are not read at all.
const MAX_FILE_BYTES: u64 = 512 << 20;

/// One frame of a picture.
pub struct Frame {
    /// `w * h * 4` bytes, premultiplied RGBA.
    pub rgba: Vec<u8>,
    /// How long an animation shows this frame.
    pub delay: Duration,
}

/// A decoded picture.
pub struct Decoded {
    /// Size of the bitmaps in `frames` (and of `mips[0]`).
    pub w: u32,
    pub h: u32,
    /// Size of the picture itself; differs from `w`/`h` when it was scaled
    /// down to fit `MAX_SIDE` / `MAX_PIXELS`, and for SVG (its nominal size).
    pub orig_w: u32,
    pub orig_h: u32,
    /// More than one for an animation.
    pub frames: Vec<Frame>,
    /// Mipmap chain of the first frame below full size (level 1, 2, …); empty
    /// for animations.
    pub mips: Vec<Vec<u8>>,
    /// Some pixel is not fully opaque.
    pub has_alpha: bool,
    /// "PNG", "JPEG", "SVG"…
    pub format: String,
    /// The vector source, kept so the viewer can re-rasterize at another
    /// zoom.
    pub svg: Option<Arc<Svg>>,
}

/// Why a picture could not be shown.
#[derive(Debug)]
pub enum DecodeError {
    Io(std::io::Error),
    TooLarge(u64),
    /// The data is not a picture any decoder here understands.
    Unsupported,
    /// An SVG that failed to parse, with the parser's message.
    Svg(String),
}

impl DecodeError {
    pub fn message(&self) -> String {
        match self {
            DecodeError::Io(e) if e.kind() == std::io::ErrorKind::NotFound => "The file no longer exists.".into(),
            DecodeError::Io(e) => format!("Could not read the file: {e}"),
            DecodeError::TooLarge(n) => format!("The file is too large to preview ({} MB).", n / (1 << 20)),
            DecodeError::Unsupported => "This file is not an image the viewer can decode (it may be damaged).".into(),
            DecodeError::Svg(e) => format!("The SVG could not be parsed: {e}"),
        }
    }
}

/// Extensions the viewer opens as pictures instead of text. SVG is not in
/// the list: it is source code first, with a preview on request.
pub fn is_image_path(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png" | "apng" | "jpg" | "jpeg" | "jpe" | "jfif" | "gif" | "webp" | "bmp" | "ico" | "icns" | "tif" | "tiff" | "heic" | "heif" | "avif" | "cur"
    )
}

pub fn is_svg_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// Read and decode `path`. SVG is rasterized at `svg_scale` device pixels
/// per SVG unit.
pub fn decode_file(path: &Path, svg_scale: f32) -> Result<Decoded, DecodeError> {
    let meta = std::fs::metadata(path).map_err(DecodeError::Io)?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(DecodeError::TooLarge(meta.len()));
    }
    let bytes = std::fs::read(path).map_err(DecodeError::Io)?;
    if is_svg_path(path) || looks_like_svg(&bytes) {
        let svg = Arc::new(Svg::parse(&bytes, path.parent())?);
        return Ok(svg.decoded(svg_scale));
    }
    decode_bytes(&bytes, true)
}

/// Decode a bitmap held in memory. `animate` keeps every frame of an
/// animation; otherwise only the first is decoded.
pub fn decode_bytes(bytes: &[u8], animate: bool) -> Result<Decoded, DecodeError> {
    let mut d = platform::decode(bytes, animate)?;
    if d.frames.len() == 1 {
        d.mips = build_mips(&d.frames[0].rgba, d.w, d.h);
    }
    Ok(d)
}

/// Decode a small picture (an extension's icon) to at most `side` pixels on
/// its longer edge.
pub fn decode_icon(bytes: &[u8], side: u32) -> Option<(u32, u32, Vec<u8>)> {
    if looks_like_svg(bytes) {
        let svg = Svg::parse(bytes, None).ok()?;
        let scale = side as f32 / svg.width.max(svg.height).max(1.0);
        let (w, h, rgba) = svg.rasterize(scale)?;
        return Some((w, h, rgba));
    }
    let d = platform::decode(bytes, false).ok()?;
    let frame = d.frames.into_iter().next()?;
    Some(shrink_to(frame.rgba, d.w, d.h, side))
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    let Ok(text) = std::str::from_utf8(head).or_else(|e| std::str::from_utf8(&head[..e.valid_up_to()])) else { return false };
    let t = text.trim_start_matches('\u{feff}').trim_start();
    t.starts_with("<svg") || (t.starts_with("<?xml") || t.starts_with("<!--") || t.starts_with("<!DOCTYPE svg")) && text.contains("<svg")
}

/// The decode size for a picture of `w` × `h`: the same, unless it breaks
/// the side or pixel budget.
fn budget_size(w: u32, h: u32) -> (u32, u32) {
    let (wf, hf) = (w.max(1) as f64, h.max(1) as f64);
    let s = (MAX_SIDE as f64 / wf.max(hf)).min((MAX_PIXELS as f64 / (wf * hf)).sqrt()).min(1.0);
    if s >= 1.0 {
        return (w.max(1), h.max(1));
    }
    (((wf * s).floor() as u32).max(1), ((hf * s).floor() as u32).max(1))
}

/// Halve a premultiplied RGBA bitmap (2×2 box filter; odd edges repeat the
/// last row / column).
fn halve(src: &[u8], w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    let (w, h) = (w as usize, h as usize);
    for y in 0..nh as usize {
        let y0 = (y * 2).min(h - 1);
        let y1 = (y * 2 + 1).min(h - 1);
        let (r0, r1) = (&src[y0 * w * 4..(y0 + 1) * w * 4], &src[y1 * w * 4..(y1 + 1) * w * 4]);
        let dst = &mut out[y * nw as usize * 4..(y + 1) * nw as usize * 4];
        for x in 0..nw as usize {
            let x0 = (x * 2).min(w - 1) * 4;
            let x1 = (x * 2 + 1).min(w - 1) * 4;
            for c in 0..4 {
                let sum = r0[x0 + c] as u32 + r0[x1 + c] as u32 + r1[x0 + c] as u32 + r1[x1 + c] as u32;
                dst[x * 4 + c] = ((sum + 2) / 4) as u8;
            }
        }
    }
    (nw, nh, out)
}

/// Mip levels 1.. of a bitmap, down to 1 × 1.
pub fn build_mips(rgba: &[u8], w: u32, h: u32) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let (mut cw, mut ch) = (w, h);
    while cw > 1 || ch > 1 {
        let (nw, nh, next) = halve(out.last().map(|v| v.as_slice()).unwrap_or(rgba), cw, ch);
        out.push(next);
        (cw, ch) = (nw, nh);
    }
    out
}

/// Scale a bitmap down so its longer side is at most `side`.
fn shrink_to(mut rgba: Vec<u8>, mut w: u32, mut h: u32, side: u32) -> (u32, u32, Vec<u8>) {
    // Halve while that still leaves at least `side`, then one bilinear step.
    while w.max(h) >= side * 2 {
        (w, h, rgba) = halve(&rgba, w, h);
    }
    if w.max(h) <= side {
        return (w, h, rgba);
    }
    let s = side as f32 / w.max(h) as f32;
    let (nw, nh) = (((w as f32 * s).round() as u32).max(1), ((h as f32 * s).round() as u32).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        let fy = ((y as f32 + 0.5) * h as f32 / nh as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, ty) = (fy.floor() as u32, fy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..nw {
            let fx = ((x as f32 + 0.5) * w as f32 / nw as f32 - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, tx) = (fx.floor() as u32, fx.fract());
            let x1 = (x0 + 1).min(w - 1);
            for c in 0..4usize {
                let p = |px: u32, py: u32| rgba[((py * w + px) * 4) as usize + c] as f32;
                let top = p(x0, y0) * (1.0 - tx) + p(x1, y0) * tx;
                let bot = p(x0, y1) * (1.0 - tx) + p(x1, y1) * tx;
                out[((y * nw + x) * 4) as usize + c] = (top * (1.0 - ty) + bot * ty).round() as u8;
            }
        }
    }
    (nw, nh, out)
}

fn any_transparent(rgba: &[u8]) -> bool {
    rgba.chunks_exact(4).any(|p| p[3] != 255)
}

/// Straight-alpha RGBA → premultiplied, in place.
pub fn premultiply(rgba: &mut [u8]) {
    for p in rgba.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a == 255 {
            continue;
        }
        p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
        p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
        p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
    }
}

// ---- SVG ----

/// A parsed SVG document.
pub struct Svg {
    tree: resvg::usvg::Tree,
    /// Nominal size in SVG user units (CSS pixels).
    pub width: f32,
    pub height: f32,
}

impl Svg {
    pub fn parse(bytes: &[u8], dir: Option<&Path>) -> Result<Svg, DecodeError> {
        use resvg::usvg;
        let mut opt = usvg::Options { resources_dir: dir.map(Path::to_path_buf), ..Default::default() };
        // Fonts are only needed (and only scanned, once) for documents that
        // contain text.
        if bytes.windows(5).any(|w| w == b"<text") {
            opt.fontdb = system_fonts();
        }
        let tree = usvg::Tree::from_data(bytes, &opt).map_err(|e| DecodeError::Svg(e.to_string()))?;
        let size = tree.size();
        Ok(Svg { tree, width: size.width(), height: size.height() })
    }

    /// Rasterize at `scale` device pixels per unit, limited to the bitmap
    /// budget. Returns `(w, h, premultiplied rgba)`.
    pub fn rasterize(&self, scale: f32) -> Option<(u32, u32, Vec<u8>)> {
        use resvg::tiny_skia;
        let want_w = (self.width * scale).ceil().max(1.0);
        let want_h = (self.height * scale).ceil().max(1.0);
        // A sharper raster than this is not worth its memory: beyond it the
        // viewer magnifies.
        const SVG_MAX_SIDE: f32 = 4096.0;
        let k = (SVG_MAX_SIDE / want_w.max(want_h)).min(1.0);
        let (w, h) = (((want_w * k).round() as u32).max(1), ((want_h * k).round() as u32).max(1));
        let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
        let t = tiny_skia::Transform::from_scale(w as f32 / self.width.max(0.001), h as f32 / self.height.max(0.001));
        resvg::render(&self.tree, t, &mut pixmap.as_mut());
        Some((w, h, pixmap.take()))
    }

    /// The document as a `Decoded` picture rasterized at `scale`.
    pub fn decoded(self: &Arc<Self>, scale: f32) -> Decoded {
        let (w, h, rgba) = self.rasterize(scale).unwrap_or((1, 1, vec![0; 4]));
        Decoded {
            w,
            h,
            orig_w: (self.width.round() as u32).max(1),
            orig_h: (self.height.round() as u32).max(1),
            mips: build_mips(&rgba, w, h),
            has_alpha: any_transparent(&rgba),
            frames: vec![Frame { rgba, delay: Duration::ZERO }],
            format: "SVG".into(),
            svg: Some(self.clone()),
        }
    }
}

/// The installed fonts, scanned once (files are memory-mapped on use).
fn system_fonts() -> Arc<resvg::usvg::fontdb::Database> {
    static DB: std::sync::OnceLock<Arc<resvg::usvg::fontdb::Database>> = std::sync::OnceLock::new();
    DB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    })
    .clone()
}

// ---- Bitmap decoders ----

#[cfg(target_os = "macos")]
mod platform {
    //! ImageIO through raw FFI (no crates), following the CoreFoundation
    //! ownership rules: what a `Create`/`Copy` call returns is released here.
    #![allow(non_upper_case_globals, non_snake_case)]

    use super::{any_transparent, budget_size, DecodeError, Decoded, Frame, MAX_ANIMATION_BYTES};
    use std::ffi::{c_char, c_void};
    use std::time::Duration;

    type CFTypeRef = *const c_void;
    type CFIndex = isize;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct CGRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }

    #[repr(C)]
    struct Opaque {
        _p: [u8; 0],
    }

    const kCFStringEncodingUTF8: u32 = 0x0800_0100;
    const kCFNumberSInt32Type: CFIndex = 3;
    const kCFNumberDoubleType: CFIndex = 13;
    const kCGImageAlphaPremultipliedLast: u32 = 1;
    const kCGBlendModeCopy: i32 = 17;
    const kCGInterpolationHigh: i32 = 3;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: Opaque;
        static kCFTypeDictionaryValueCallBacks: Opaque;
        static kCFBooleanTrue: CFTypeRef;
        static kCFBooleanFalse: CFTypeRef;
        static kCFAllocatorNull: CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
        fn CFDataCreateWithBytesNoCopy(alloc: CFTypeRef, bytes: *const u8, len: CFIndex, dealloc: CFTypeRef) -> CFTypeRef;
        fn CFDictionaryCreate(alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: CFIndex, kcb: *const Opaque, vcb: *const Opaque) -> CFTypeRef;
        fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFNumberCreate(alloc: CFTypeRef, ty: CFIndex, value: *const c_void) -> CFTypeRef;
        fn CFNumberGetValue(num: CFTypeRef, ty: CFIndex, out: *mut c_void) -> u8;
        fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, size: CFIndex, encoding: u32) -> u8;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        static kCGColorSpaceSRGB: CFTypeRef;
        fn CGColorSpaceCreateWithName(name: CFTypeRef) -> CFTypeRef;
        fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bits: usize, bytes_per_row: usize, space: CFTypeRef, info: u32) -> CFTypeRef;
        fn CGContextDrawImage(ctx: CFTypeRef, rect: CGRect, image: CFTypeRef);
        fn CGContextSetBlendMode(ctx: CFTypeRef, mode: i32);
        fn CGContextSetInterpolationQuality(ctx: CFTypeRef, q: i32);
        fn CGImageGetWidth(image: CFTypeRef) -> usize;
        fn CGImageGetHeight(image: CFTypeRef) -> usize;
    }

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        static kCGImageSourceShouldCache: CFTypeRef;
        static kCGImageSourceCreateThumbnailFromImageAlways: CFTypeRef;
        static kCGImageSourceCreateThumbnailWithTransform: CFTypeRef;
        static kCGImageSourceThumbnailMaxPixelSize: CFTypeRef;
        static kCGImagePropertyPixelWidth: CFTypeRef;
        static kCGImagePropertyPixelHeight: CFTypeRef;
        static kCGImagePropertyOrientation: CFTypeRef;
        static kCGImagePropertyGIFDictionary: CFTypeRef;
        static kCGImagePropertyGIFUnclampedDelayTime: CFTypeRef;
        static kCGImagePropertyGIFDelayTime: CFTypeRef;
        static kCGImagePropertyPNGDictionary: CFTypeRef;
        static kCGImagePropertyAPNGUnclampedDelayTime: CFTypeRef;
        static kCGImagePropertyAPNGDelayTime: CFTypeRef;
        static kCGImagePropertyWebPDictionary: CFTypeRef;
        static kCGImagePropertyWebPUnclampedDelayTime: CFTypeRef;
        static kCGImagePropertyWebPDelayTime: CFTypeRef;
        fn CGImageSourceCreateWithData(data: CFTypeRef, options: CFTypeRef) -> CFTypeRef;
        fn CGImageSourceGetCount(src: CFTypeRef) -> usize;
        fn CGImageSourceGetType(src: CFTypeRef) -> CFTypeRef;
        fn CGImageSourceCopyPropertiesAtIndex(src: CFTypeRef, index: usize, options: CFTypeRef) -> CFTypeRef;
        fn CGImageSourceCreateImageAtIndex(src: CFTypeRef, index: usize, options: CFTypeRef) -> CFTypeRef;
        fn CGImageSourceCreateThumbnailAtIndex(src: CFTypeRef, index: usize, options: CFTypeRef) -> CFTypeRef;
    }

    /// Releases a CoreFoundation object on drop.
    struct Cf(CFTypeRef);
    impl Drop for Cf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) }
            }
        }
    }

    unsafe fn dict(pairs: &[(CFTypeRef, CFTypeRef)]) -> Cf {
        let keys: Vec<CFTypeRef> = pairs.iter().map(|p| p.0).collect();
        let vals: Vec<CFTypeRef> = pairs.iter().map(|p| p.1).collect();
        Cf(unsafe { CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), vals.as_ptr(), pairs.len() as CFIndex, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks) })
    }

    unsafe fn number(d: CFTypeRef, key: CFTypeRef) -> Option<f64> {
        if d.is_null() {
            return None;
        }
        let v = unsafe { CFDictionaryGetValue(d, key) };
        if v.is_null() {
            return None;
        }
        let mut out = 0f64;
        (unsafe { CFNumberGetValue(v, kCFNumberDoubleType, &mut out as *mut f64 as *mut c_void) } != 0).then_some(out)
    }

    /// Frame delay from the container's own properties (GIF / APNG / WebP).
    unsafe fn frame_delay(props: CFTypeRef) -> Option<f64> {
        unsafe {
            let sets = [
                (kCGImagePropertyGIFDictionary, kCGImagePropertyGIFUnclampedDelayTime, kCGImagePropertyGIFDelayTime),
                (kCGImagePropertyPNGDictionary, kCGImagePropertyAPNGUnclampedDelayTime, kCGImagePropertyAPNGDelayTime),
                (kCGImagePropertyWebPDictionary, kCGImagePropertyWebPUnclampedDelayTime, kCGImagePropertyWebPDelayTime),
            ];
            for (d, unclamped, clamped) in sets {
                let sub = CFDictionaryGetValue(props, d);
                if sub.is_null() {
                    continue;
                }
                if let Some(t) = number(sub, unclamped).filter(|t| *t > 0.0).or_else(|| number(sub, clamped)) {
                    return Some(t);
                }
            }
            None
        }
    }

    fn format_name(uti: &str) -> String {
        match uti {
            "public.png" => "PNG",
            "public.jpeg" => "JPEG",
            "com.compuserve.gif" => "GIF",
            "org.webmproject.webp" | "public.webp" => "WebP",
            "public.heic" | "public.heif" | "public.heics" => "HEIC",
            "public.avif" => "AVIF",
            "public.tiff" => "TIFF",
            "com.microsoft.bmp" => "BMP",
            "com.microsoft.ico" => "ICO",
            "com.microsoft.cur" => "CUR",
            "com.apple.icns" => "ICNS",
            "com.adobe.photoshop-image" => "PSD",
            other => return other.rsplit('.').next().unwrap_or("image").to_ascii_uppercase(),
        }
        .to_string()
    }

    /// Draw `image` into a fresh premultiplied sRGB RGBA8 bitmap of `w` × `h`.
    unsafe fn rasterize(image: CFTypeRef, w: usize, h: usize, space: CFTypeRef) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; w * h * 4];
        unsafe {
            let ctx = Cf(CGBitmapContextCreate(buf.as_mut_ptr() as *mut c_void, w, h, 8, w * 4, space, kCGImageAlphaPremultipliedLast));
            if ctx.0.is_null() {
                return None;
            }
            CGContextSetBlendMode(ctx.0, kCGBlendModeCopy);
            CGContextSetInterpolationQuality(ctx.0, kCGInterpolationHigh);
            CGContextDrawImage(ctx.0, CGRect { x: 0.0, y: 0.0, w: w as f64, h: h as f64 }, image);
        }
        Some(buf)
    }

    pub fn decode(bytes: &[u8], animate: bool) -> Result<Decoded, DecodeError> {
        unsafe {
            let data = Cf(CFDataCreateWithBytesNoCopy(std::ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex, kCFAllocatorNull));
            if data.0.is_null() {
                return Err(DecodeError::Unsupported);
            }
            let src = Cf(CGImageSourceCreateWithData(data.0, std::ptr::null()));
            if src.0.is_null() {
                return Err(DecodeError::Unsupported);
            }
            let count = CGImageSourceGetCount(src.0);
            if count == 0 {
                return Err(DecodeError::Unsupported);
            }
            let uti = {
                let t = CGImageSourceGetType(src.0);
                let mut buf = [0 as c_char; 128];
                if !t.is_null() && CFStringGetCString(t, buf.as_mut_ptr(), buf.len() as CFIndex, kCFStringEncodingUTF8) != 0 {
                    std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
                } else {
                    String::new()
                }
            };
            // ICO / ICNS hold the same icon at several sizes: show the largest.
            let multi_size = matches!(uti.as_str(), "com.microsoft.ico" | "com.microsoft.cur" | "com.apple.icns");
            let dims = |i: usize| -> Option<(u32, u32, u32)> {
                let props = Cf(CGImageSourceCopyPropertiesAtIndex(src.0, i, std::ptr::null()));
                let w = number(props.0, kCGImagePropertyPixelWidth)?;
                let h = number(props.0, kCGImagePropertyPixelHeight)?;
                let o = number(props.0, kCGImagePropertyOrientation).unwrap_or(1.0) as u32;
                Some((w as u32, h as u32, o))
            };
            let first = if multi_size { (0..count).max_by_key(|&i| dims(i).map(|d| d.0 as u64 * d.1 as u64).unwrap_or(0)).unwrap_or(0) } else { 0 };
            let (pw, ph, orient) = dims(first).ok_or(DecodeError::Unsupported)?;
            if pw == 0 || ph == 0 {
                return Err(DecodeError::Unsupported);
            }
            // EXIF orientations 5–8 turn the picture on its side.
            let (orig_w, orig_h) = if (5..=8).contains(&orient) { (ph, pw) } else { (pw, ph) };
            let (w, h) = budget_size(orig_w, orig_h);
            let space = Cf(CGColorSpaceCreateWithName(kCGColorSpaceSRGB));

            // Still pictures: the "thumbnail" call is ImageIO's decoder with
            // rotation applied and (for huge pictures) scaling done while
            // decoding, without ever holding the full-size bitmap.
            let max_side = w.max(h) as i32;
            let max_num = Cf(CFNumberCreate(std::ptr::null(), kCFNumberSInt32Type, &max_side as *const i32 as *const c_void));
            let thumb_opts = dict(&[
                (kCGImageSourceCreateThumbnailFromImageAlways, kCFBooleanTrue),
                (kCGImageSourceCreateThumbnailWithTransform, kCFBooleanTrue),
                (kCGImageSourceThumbnailMaxPixelSize, max_num.0),
                (kCGImageSourceShouldCache, kCFBooleanFalse),
            ]);
            let frame_opts = dict(&[(kCGImageSourceShouldCache, kCFBooleanFalse)]);

            let frame_count = if animate && !multi_size && count > 1 && (w as u64 * h as u64 * 4 * count as u64) <= MAX_ANIMATION_BYTES { count } else { 1 };
            let mut frames: Vec<Frame> = Vec::with_capacity(frame_count);
            if frame_count == 1 {
                let img = Cf(CGImageSourceCreateThumbnailAtIndex(src.0, first, thumb_opts.0));
                let img = if img.0.is_null() { Cf(CGImageSourceCreateImageAtIndex(src.0, first, frame_opts.0)) } else { img };
                if img.0.is_null() {
                    return Err(DecodeError::Unsupported);
                }
                // The decoder has the last word on the size (rounding).
                let (iw, ih) = (CGImageGetWidth(img.0), CGImageGetHeight(img.0));
                let (w, h) = if iw > 0 && ih > 0 && iw <= w as usize + 1 && ih <= h as usize + 1 { (iw, ih) } else { (w as usize, h as usize) };
                let rgba = rasterize(img.0, w, h, space.0).ok_or(DecodeError::Unsupported)?;
                let has_alpha = any_transparent(&rgba);
                return Ok(Decoded {
                    w: w as u32,
                    h: h as u32,
                    orig_w,
                    orig_h,
                    frames: vec![Frame { rgba, delay: Duration::ZERO }],
                    mips: Vec::new(),
                    has_alpha,
                    format: format_name(&uti),
                    svg: None,
                });
            }
            for i in 0..frame_count {
                // ImageIO composes each animation frame onto the ones
                // before it, so every frame is a whole picture.
                let img = Cf(CGImageSourceCreateImageAtIndex(src.0, i, frame_opts.0));
                if img.0.is_null() {
                    break;
                }
                let Some(rgba) = rasterize(img.0, w as usize, h as usize, space.0) else { break };
                let props = Cf(CGImageSourceCopyPropertiesAtIndex(src.0, i, std::ptr::null()));
                let secs = if props.0.is_null() { None } else { frame_delay(props.0) }.unwrap_or(0.1);
                // Browsers treat very short delays as 100 ms; so do we.
                let secs = if secs < 0.011 { 0.1 } else { secs };
                frames.push(Frame { rgba, delay: Duration::from_secs_f64(secs.min(10.0)) });
            }
            if frames.is_empty() {
                return Err(DecodeError::Unsupported);
            }
            let has_alpha = frames.iter().any(|f| any_transparent(&f.rgba));
            Ok(Decoded { w, h, orig_w, orig_h, frames, mips: Vec::new(), has_alpha, format: format_name(&uti), svg: None })
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    //! Without a system decoder only PNG is understood.
    use super::{any_transparent, premultiply, DecodeError, Decoded, Frame};
    use std::time::Duration;

    pub fn decode(bytes: &[u8], _animate: bool) -> Result<Decoded, DecodeError> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().map_err(|_| DecodeError::Unsupported)?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or(DecodeError::Unsupported)?];
        let info = reader.next_frame(&mut buf).map_err(|_| DecodeError::Unsupported)?;
        let (w, h) = (info.width, info.height);
        let n = (w * h) as usize;
        let mut rgba: Vec<u8> = match info.color_type {
            png::ColorType::Rgba => buf[..n * 4].to_vec(),
            png::ColorType::Rgb => buf[..n * 3].chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::Grayscale => buf[..n].iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::GrayscaleAlpha => buf[..n * 2].chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            _ => return Err(DecodeError::Unsupported),
        };
        premultiply(&mut rgba);
        let has_alpha = any_transparent(&rgba);
        Ok(Decoded { w, h, orig_w: w, orig_h: h, frames: vec![Frame { rgba, delay: Duration::ZERO }], mips: Vec::new(), has_alpha, format: "PNG".into(), svg: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A straight-alpha RGBA bitmap as PNG bytes.
    fn png_bytes(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(rgba).unwrap();
        }
        out
    }

    #[test]
    fn png_decodes_premultiplied_with_mips() {
        // Left pixel opaque red, right pixel half-transparent white.
        let src = [255, 0, 0, 255, 255, 255, 255, 128];
        let d = decode_bytes(&png_bytes(2, 1, &src), true).expect("decode");
        assert_eq!((d.w, d.h, d.orig_w, d.orig_h), (2, 1, 2, 1));
        assert_eq!(d.format, "PNG");
        assert!(d.has_alpha);
        let px = &d.frames[0].rgba;
        assert_eq!(&px[0..4], &[255, 0, 0, 255]);
        // Premultiplied: colour ≈ alpha.
        assert_eq!(px[7], 128);
        assert!((px[4] as i32 - 128).abs() <= 2, "{:?}", &px[4..8]);
        // 2×1 → one more level (1×1).
        assert_eq!(d.mips.len(), 1);
        assert_eq!(d.mips[0].len(), 4);
    }

    #[test]
    fn garbage_is_refused() {
        assert!(matches!(decode_bytes(b"not a picture at all", true), Err(DecodeError::Unsupported)));
    }

    #[test]
    fn budget_keeps_small_pictures_and_shrinks_huge_ones() {
        assert_eq!(budget_size(800, 600), (800, 600));
        let (w, h) = budget_size(20000, 10000);
        assert!(w <= MAX_SIDE && (w as u64 * h as u64) <= MAX_PIXELS);
        // Aspect ratio survives.
        assert!((w as f32 / h as f32 - 2.0).abs() < 0.01);
    }

    #[test]
    fn mips_go_down_to_one_pixel() {
        let rgba = vec![200u8; 5 * 3 * 4];
        let mips = build_mips(&rgba, 5, 3);
        // 5×3 → 2×1 → 1×1
        assert_eq!(mips.iter().map(|m| m.len()).collect::<Vec<_>>(), vec![2 * 4, 4]);
        assert!(mips.iter().all(|m| m.iter().all(|&b| b == 200)));
    }

    #[test]
    fn svg_rasterizes_at_the_requested_scale() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="#00ff00"/></svg>"##;
        assert!(looks_like_svg(svg));
        let doc = Arc::new(Svg::parse(svg, None).expect("parse"));
        let d = doc.decoded(3.0);
        assert_eq!((d.w, d.h, d.orig_w, d.orig_h), (30, 60, 10, 20));
        assert_eq!(&d.frames[0].rgba[0..4], &[0, 255, 0, 255]);
        assert!(!d.has_alpha);
    }

    #[test]
    fn icons_are_shrunk_to_the_requested_side() {
        let rgba = vec![255u8; 100 * 50 * 4];
        let (w, h, out) = decode_icon(&png_bytes(100, 50, &rgba), 32).expect("icon");
        assert_eq!((w, h), (32, 16));
        assert_eq!(out.len(), 32 * 16 * 4);
    }

    #[test]
    fn image_extensions() {
        assert!(is_image_path(Path::new("a/b/photo.JPG")));
        assert!(is_image_path(Path::new("x.webp")));
        assert!(!is_image_path(Path::new("x.svg")));
        assert!(is_svg_path(Path::new("x.SVG")));
        assert!(!is_image_path(Path::new("x.rs")));
    }
}
