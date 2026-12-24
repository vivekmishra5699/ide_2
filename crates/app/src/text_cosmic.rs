//! Portable backend for `text.rs`: cosmic-text shaping + swash rasterization.
//!
//! Used on every platform except macOS (which has `text_ct.rs`), or anywhere
//! with `--features cosmic`.

use std::collections::HashMap;

use cosmic_text::{
    Attrs, Buffer as CtBuffer, CacheKey, CacheKeyFlags, Family, FontSystem, Metrics, Shaping, Style, SubpixelBin, SwashCache, SwashContent,
    Weight,
};

use super::{FontKind, Raster, RasterKey, ShapedGlyph};

static FONT_PREFETCH: std::sync::Mutex<Option<std::thread::JoinHandle<FontSystem>>> = std::sync::Mutex::new(None);

/// Start scanning the system fonts on a background thread, so the scan
/// (hundreds of ms on a cold disk cache) overlaps window and GPU setup.
pub fn prefetch() {
    if let Ok(h) = std::thread::Builder::new().name("ide2-fonts".into()).spawn(FontSystem::new) {
        if let Ok(mut slot) = FONT_PREFETCH.lock() {
            *slot = Some(h);
        }
    }
}

/// Code font preferences, best first.
const CODE_FONTS: &[&str] = &[
    "JetBrains Mono", "Cascadia Code", "Consolas", "SF Mono", "Menlo", "DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono",
    "Ubuntu Mono",
];
/// UI font preferences, best first.
const UI_FONTS: &[&str] = &["Inter", "Segoe UI", "Ubuntu", "Noto Sans", "Helvetica Neue", "DejaVu Sans", "Arial"];

fn has_family(db: &cosmic_text::fontdb::Database, name: &str) -> bool {
    db.faces().any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)))
}

struct Face {
    id: cosmic_text::fontdb::ID,
    size: f32,
    flags: CacheKeyFlags,
}

/// Whether a monospaced font family is installed: not known here.
pub fn code_font_installed(_name: &str) -> bool {
    false
}

pub struct Backend {
    font_system: FontSystem,
    swash_cache: SwashCache,
    scratch: CtBuffer,
    faces: Vec<Face>,
    face_ids: HashMap<(cosmic_text::fontdb::ID, u32, CacheKeyFlags), u32>,
}

impl Backend {
    pub fn new() -> Self {
        let prefetched = FONT_PREFETCH.lock().ok().and_then(|mut s| s.take()).and_then(|h| h.join().ok());
        let mut font_system = prefetched.unwrap_or_else(FontSystem::new);
        let mut scratch = CtBuffer::new(&mut font_system, Metrics::new(14.0, 18.0));
        scratch.set_size(&mut font_system, Some(100_000.0), Some(10_000.0));
        Self { font_system, swash_cache: SwashCache::new(), scratch, faces: Vec::new(), face_ids: HashMap::new() }
    }

    /// Point the generic monospace / sans-serif families at real installed
    /// fonts. Empty `code` / `ui` pick the best available default.
    pub fn set_families(&mut self, code: &str, ui: &str) -> (String, String) {
        let db = self.font_system.db_mut();
        let pick = |want: &str, list: &[&str]| -> Option<String> {
            if !want.trim().is_empty() && has_family(db, want.trim()) {
                return Some(want.trim().to_string());
            }
            list.iter().find(|n| has_family(db, n)).map(|s| s.to_string())
        };
        let code = pick(code, CODE_FONTS).unwrap_or_else(|| "monospace".into());
        let ui = pick(ui, UI_FONTS).unwrap_or_else(|| "sans-serif".into());
        db.set_monospace_family(code.clone());
        db.set_sans_serif_family(ui.clone());
        self.faces.clear();
        self.face_ids.clear();
        (code, ui)
    }

    /// No platform smoothing here; nothing changes.
    pub fn set_smoothing(&mut self, _on: bool) -> bool {
        false
    }

    pub fn font_options(&mut self, code: bool) -> Vec<String> {
        let db = self.font_system.db();
        let mut out = vec![String::new()];
        let mut more: Vec<String> = if code {
            db.faces()
                .filter(|f| f.monospaced)
                .flat_map(|f| f.families.iter().map(|(n, _)| n.clone()))
                .filter(|n| !n.starts_with('.') && !n.contains("Emoji"))
                .collect()
        } else {
            UI_FONTS.iter().filter(|n| has_family(db, n)).map(|s| s.to_string()).collect()
        };
        more.sort();
        more.dedup();
        out.extend(more);
        out
    }

    fn attrs(kind: FontKind) -> Attrs<'static> {
        let a = Attrs::new();
        match kind {
            FontKind::Mono => a.family(Family::Monospace),
            FontKind::MonoBold => a.family(Family::Monospace).weight(Weight::BOLD),
            FontKind::MonoItalic => a.family(Family::Monospace).style(Style::Italic),
            FontKind::Ui => a.family(Family::SansSerif),
            FontKind::UiMedium => a.family(Family::SansSerif).weight(Weight::MEDIUM),
            FontKind::UiBold => a.family(Family::SansSerif).weight(Weight::SEMIBOLD),
            FontKind::UiItalic => a.family(Family::SansSerif).style(Style::Italic),
            // The icon fonts are only loaded by the CoreText backend; the
            // renderer draws vector icons here instead.
            FontKind::Icons | FontKind::FileIcons => a.family(Family::SansSerif),
        }
    }

    fn set_text(&mut self, text: &str, size: f32, kind: FontKind) {
        self.scratch.set_metrics(&mut self.font_system, Metrics::new(size, (size * 1.3).round()));
        self.scratch.set_text(&mut self.font_system, text, &Self::attrs(kind), Shaping::Advanced);
        self.scratch.shape_until_scroll(&mut self.font_system, false);
    }

    /// Ascent and descent of `kind` at `size`, in pixels. cosmic-text only
    /// reports the baseline of a laid-out line, so derive them from that.
    pub fn metrics(&mut self, size: f32, kind: FontKind) -> (f32, f32) {
        self.set_text("M", size, kind);
        let line_h = (size * 1.3).round();
        let baseline = self.scratch.layout_runs().next().map(|r| r.line_y).unwrap_or(size);
        // Inverse of the caller's centering: baseline = (h - (a+d))/2 + a,
        // assuming a + d ≈ 1.2 em.
        let total = size * 1.2;
        let ascent = baseline - (line_h - total) * 0.5;
        (ascent, total - ascent)
    }

    pub fn mono_advance(&mut self, size: f32) -> f32 {
        self.set_text("M", size, FontKind::Mono);
        self.scratch.layout_runs().flat_map(|r| r.glyphs.iter()).next().map(|g| g.w).unwrap_or(size * 0.6)
    }

    pub fn shape(&mut self, text: &str, size: f32, kind: FontKind, out: &mut Vec<ShapedGlyph>) -> f32 {
        self.set_text(text, size, kind);
        let mut width = 0.0f32;
        for run in self.scratch.layout_runs() {
            width = width.max(run.line_w);
            for g in run.glyphs.iter() {
                let key = (g.font_id, g.font_size.to_bits(), g.cache_key_flags);
                let font = match self.face_ids.get(&key) {
                    Some(&i) => i,
                    None => {
                        let i = self.faces.len() as u32;
                        self.faces.push(Face { id: g.font_id, size: g.font_size, flags: g.cache_key_flags });
                        self.face_ids.insert(key, i);
                        i
                    }
                };
                out.push(ShapedGlyph { font, glyph: g.glyph_id, x: g.x + g.font_size * g.x_offset, y: g.y - g.font_size * g.y_offset });
            }
        }
        width
    }

    pub fn rasterize(&mut self, key: RasterKey) -> Option<Raster> {
        let face = self.faces.get(key.font as usize)?;
        let x_bin = match key.bin {
            0 => SubpixelBin::Zero,
            1 => SubpixelBin::One,
            2 => SubpixelBin::Two,
            _ => SubpixelBin::Three,
        };
        let cache_key = CacheKey {
            font_id: face.id,
            glyph_id: key.glyph,
            font_size_bits: face.size.to_bits(),
            x_bin,
            y_bin: SubpixelBin::Zero,
            flags: face.flags,
        };
        let image = self.swash_cache.get_image_uncached(&mut self.font_system, cache_key)?;
        let (w, h) = (image.placement.width, image.placement.height);
        match image.content {
            SwashContent::Mask => Some(Raster { w, h, left: image.placement.left, top: image.placement.top, color: false, data: image.data }),
            SwashContent::Color => {
                // swash gives straight RGBA; the atlas wants premultiplied.
                let mut data = image.data;
                for px in data.chunks_exact_mut(4) {
                    let a = px[3] as u32;
                    for c in &mut px[..3] {
                        *c = ((*c as u32 * a + 127) / 255) as u8;
                    }
                }
                Some(Raster { w, h, left: image.placement.left, top: image.placement.top, color: true, data })
            }
            SwashContent::SubpixelMask => None,
        }
    }
}
