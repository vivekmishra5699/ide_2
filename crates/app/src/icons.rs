//! Vector icon set, drawn through the SDF shape pipeline.
//!
//! Icons are authored on a 24×24 grid in the style of Lucide: open strokes,
//! round caps, a 2-unit stroke weight. Because `quad` can rasterize
//! anti-aliased segments and arcs directly, an icon is just a small table of
//! primitives — no font, no atlas, no external asset, and it stays crisp at
//! any size or DPI.
//!
//! Icons are declared ahead of use, so unused entries are expected.
//!
//! To add an icon, transcribe its outline into `&[Seg]` in the 0..24 space and
//! give it a `const`. `icons::tests::geometry_stays_inside_the_grid` will catch
//! coordinates that escape the box.

#![allow(dead_code)] // the icon set is a design system: populated ahead of use

use crate::quad::{self, SolidQuadPipeline};

/// The grid icons are authored on. Everything scales from here.
pub const GRID: f32 = 24.0;
/// Stroke weight in grid units, matching Lucide's default.
const STROKE: f32 = 2.0;
/// Below roughly a pixel, strokes fade instead of reading as lines, so hold a
/// floor regardless of how small the icon is drawn.
const MIN_STROKE_PX: f32 = 1.0;

const TRANSPARENT: [f32; 4] = [0.0; 4];

/// One primitive in icon space.
#[derive(Clone, Copy)]
pub enum Seg {
    /// Open polyline through the given points.
    Poly(&'static [(f32, f32)]),
    /// Polyline that closes back to its first point.
    Closed(&'static [(f32, f32)]),
    /// Stroked (hollow) circle.
    Circle { cx: f32, cy: f32, r: f32 },
    /// Filled circle.
    Dot { cx: f32, cy: f32, r: f32 },
    /// Stroked rounded rectangle.
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
    },
    /// Stroked partial ring. `rot` orients the arc's midpoint; `half` is the
    /// half-aperture in radians.
    Arc {
        cx: f32,
        cy: f32,
        r: f32,
        rot: f32,
        half: f32,
    },
}

/// A named icon: its glyph in the Codicons font (`'\0'` when it has none),
/// and the same shape as primitives on the 24×24 grid — what is drawn where
/// the icon font isn't available.
#[derive(Clone, Copy)]
pub struct Icon(pub &'static [Seg], pub char);

impl Icon {
    /// Draw into the square box whose top-left is (`x`, `y`) with side `size`.
    pub fn draw(self, q: &mut SolidQuadPipeline, x: f32, y: f32, size: f32, color: [f32; 4]) {
        self.draw_weighted(q, x, y, size, STROKE, color);
    }

    /// Draw the icon centered on (`cx`, `cy`).
    pub fn draw_centered(
        self,
        q: &mut SolidQuadPipeline,
        cx: f32,
        cy: f32,
        size: f32,
        color: [f32; 4],
    ) {
        self.draw(q, cx - size * 0.5, cy - size * 0.5, size, color);
    }

    /// Draw with an explicit stroke weight in grid units — use a heavier
    /// weight to signal emphasis without changing the icon's footprint.
    pub fn draw_weighted(
        self,
        q: &mut SolidQuadPipeline,
        x: f32,
        y: f32,
        size: f32,
        weight: f32,
        color: [f32; 4],
    ) {
        let s = size / GRID;
        // Whole-pixel strokes on whole-pixel positions. At UI sizes a Lucide
        // stroke scales to ~1.2 px; drawn as-is every horizontal and vertical
        // edge straddles two pixel rows and the icon turns to grey mush on a
        // 1x display. Rounding the weight and snapping each vertex to the
        // pixel grid (centers for odd weights, edges for even) keeps those
        // edges on exactly the pixels they cover.
        let t = (weight * s).max(MIN_STROKE_PX);
        let t = if t < 1.75 { 1.0 } else { t.round() };
        let odd = (t as i32) % 2 == 1;
        let snap = move |v: f32| if odd { v.floor() + 0.5 } else { v.round() };
        // Icon-space point → screen point.
        let p = |px: f32, py: f32| (snap(x + px * s), snap(y + py * s));

        for seg in self.0 {
            match *seg {
                Seg::Poly(points) => stroke_path(q, points, false, &p, t, color),
                Seg::Closed(points) => stroke_path(q, points, true, &p, t, color),
                Seg::Circle { cx, cy, r } => {
                    let (sx, sy) = p(cx, cy);
                    q.push_ring(sx, sy, (r * s).round().max(1.0), t, color);
                }
                Seg::Dot { cx, cy, r } => {
                    let (sx, sy) = p(cx, cy);
                    q.push_circle(sx, sy, r * s, color);
                }
                Seg::Rect { x: rx, y: ry, w, h, r } => {
                    // Snap the corners exactly like polyline vertices, then
                    // grow by half a stroke: the (inset) border's centerline
                    // runs through the same pixels a path would, so strokes
                    // that meet the box line up with it.
                    let (x0, y0) = p(rx, ry);
                    let (x1, y1) = p(rx + w, ry + h);
                    let (sx, sy) = (x0 - t * 0.5, y0 - t * 0.5);
                    q.push_rrect_border(
                        sx,
                        sy,
                        (x1 - x0) + t,
                        (y1 - y0) + t,
                        quad::all(r * s),
                        TRANSPARENT,
                        color,
                        t,
                    );
                }
                Seg::Arc { cx, cy, r, rot, half } => {
                    let (sx, sy) = p(cx, cy);
                    q.push_arc(sx, sy, (r * s).round().max(1.0), t, rot, half, color);
                }
            }
        }
    }
}

fn stroke_path(
    q: &mut SolidQuadPipeline,
    points: &[(f32, f32)],
    close: bool,
    p: &impl Fn(f32, f32) -> (f32, f32),
    thickness: f32,
    color: [f32; 4],
) {
    if points.len() < 2 {
        // A single point still deserves a mark — draw the round cap.
        if let Some(&(x, y)) = points.first() {
            let (sx, sy) = p(x, y);
            q.push_circle(sx, sy, thickness * 0.5, color);
        }
        return;
    }
    for pair in points.windows(2) {
        let (a, b) = (p(pair[0].0, pair[0].1), p(pair[1].0, pair[1].1));
        q.push_line(a.0, a.1, b.0, b.1, thickness, color);
    }
    if close {
        let (a, b) = (
            p(points[points.len() - 1].0, points[points.len() - 1].1),
            p(points[0].0, points[0].1),
        );
        q.push_line(a.0, a.1, b.0, b.1, thickness, color);
    }
}

// Radians for arc orientation. `rot` rotates the arc's midpoint onto +y
// (screen-down), so a quarter turn is the common case.
const Q: f32 = std::f32::consts::FRAC_PI_4;
const HALF_PI: f32 = std::f32::consts::FRAC_PI_2;
const PI: f32 = std::f32::consts::PI;

// ---- Disclosure & navigation ----

pub const CHEVRON_RIGHT: Icon = Icon(&[Seg::Poly(&[(9.0, 5.0), (16.0, 12.0), (9.0, 19.0)])], '\u{eab6}');
pub const CHEVRON_DOWN: Icon = Icon(&[Seg::Poly(&[(5.0, 9.0), (12.0, 16.0), (19.0, 9.0)])], '\u{eab4}');
pub const CHEVRON_LEFT: Icon = Icon(&[Seg::Poly(&[(15.0, 5.0), (8.0, 12.0), (15.0, 19.0)])], '\u{eab5}');
pub const CHEVRON_UP: Icon = Icon(&[Seg::Poly(&[(5.0, 15.0), (12.0, 8.0), (19.0, 15.0)])], '\u{eab7}');

pub const ARROW_LEFT: Icon = Icon(&[
    Seg::Poly(&[(20.0, 12.0), (4.0, 12.0)]),
    Seg::Poly(&[(10.0, 6.0), (4.0, 12.0), (10.0, 18.0)]),
], '\u{ea9b}');
pub const ARROW_RIGHT: Icon = Icon(&[
    Seg::Poly(&[(4.0, 12.0), (20.0, 12.0)]),
    Seg::Poly(&[(14.0, 6.0), (20.0, 12.0), (14.0, 18.0)]),
], '\u{ea9c}');

pub const ARROW_UP: Icon = Icon(&[
    Seg::Poly(&[(12.0, 20.0), (12.0, 4.0)]),
    Seg::Poly(&[(6.0, 10.0), (12.0, 4.0), (18.0, 10.0)]),
], '\u{eaa1}');

/// Clock face — past conversations.
pub const HISTORY: Icon = Icon(&[
    Seg::Circle { cx: 12.0, cy: 12.0, r: 9.0 },
    Seg::Poly(&[(12.0, 7.0), (12.0, 12.0), (15.5, 14.0)]),
], '\u{ea82}');

/// Sheet with a pen across its corner — start a new conversation.
pub const NEW_CHAT: Icon = Icon(&[
    Seg::Poly(&[(11.0, 4.0), (4.0, 4.0), (4.0, 20.0), (20.0, 20.0), (20.0, 13.0)]),
    Seg::Closed(&[(18.5, 2.5), (21.5, 5.5), (12.0, 15.0), (8.5, 15.5), (9.0, 12.0)]),
], '\u{ea73}');

/// Framed landscape — an attached image.
pub const IMAGE: Icon = Icon(&[
    Seg::Rect { x: 3.0, y: 4.0, w: 18.0, h: 16.0, r: 2.0 },
    Seg::Dot { cx: 8.5, cy: 9.5, r: 1.6 },
    Seg::Poly(&[(4.0, 17.0), (9.0, 12.5), (13.0, 16.0), (16.0, 13.5), (20.0, 17.0)]),
], '\u{eaea}');

// ---- Files ----

pub const FILE: Icon = Icon(&[
    Seg::Poly(&[
        (14.0, 3.0),
        (6.0, 3.0),
        (6.0, 21.0),
        (18.0, 21.0),
        (18.0, 7.0),
    ]),
    Seg::Poly(&[(14.0, 3.0), (14.0, 7.0), (18.0, 7.0)]),
], '\u{ea7b}');

/// Two stacked sheets — the Explorer.
pub const FILES: Icon = Icon(&[
    Seg::Poly(&[(15.0, 2.0), (9.0, 2.0), (9.0, 17.0), (21.0, 17.0), (21.0, 8.0), (15.0, 2.0)]),
    Seg::Poly(&[(15.0, 2.0), (15.0, 8.0), (21.0, 8.0)]),
    Seg::Poly(&[(5.0, 7.0), (3.0, 7.0), (3.0, 22.0), (15.0, 22.0), (15.0, 20.0)]),
], '\u{eaf0}');

pub const FILE_CODE: Icon = Icon(&[
    Seg::Poly(&[
        (14.0, 3.0),
        (6.0, 3.0),
        (6.0, 21.0),
        (18.0, 21.0),
        (18.0, 7.0),
    ]),
    Seg::Poly(&[(14.0, 3.0), (14.0, 7.0), (18.0, 7.0)]),
    Seg::Poly(&[(10.5, 12.5), (8.5, 15.0), (10.5, 17.5)]),
    Seg::Poly(&[(13.5, 12.5), (15.5, 15.0), (13.5, 17.5)]),
], '\u{eae9}');

pub const FOLDER: Icon = Icon(&[Seg::Closed(&[
    (3.0, 20.0),
    (3.0, 5.0),
    (9.0, 5.0),
    (11.0, 8.0),
    (21.0, 8.0),
    (21.0, 20.0),
])], '\u{ea83}');

/// Open folder — the front face shears right to suggest depth.
pub const FOLDER_OPEN: Icon = Icon(&[
    Seg::Poly(&[(3.0, 20.0), (3.0, 5.0), (9.0, 5.0), (11.0, 8.0), (19.0, 8.0), (19.0, 11.0)]),
    Seg::Closed(&[(3.0, 20.0), (6.0, 11.0), (22.0, 11.0), (19.0, 20.0)]),
], '\u{eaf7}');

// ---- Actions ----

pub const SEARCH: Icon = Icon(&[
    Seg::Circle { cx: 11.0, cy: 11.0, r: 7.0 },
    Seg::Poly(&[(16.2, 16.2), (21.0, 21.0)]),
], '\u{ea6d}');

pub const X: Icon = Icon(&[
    Seg::Poly(&[(6.0, 6.0), (18.0, 18.0)]),
    Seg::Poly(&[(18.0, 6.0), (6.0, 18.0)]),
], '\u{ea76}');

pub const PLUS: Icon = Icon(&[
    Seg::Poly(&[(12.0, 5.0), (12.0, 19.0)]),
    Seg::Poly(&[(5.0, 12.0), (19.0, 12.0)]),
], '\u{ea60}');

pub const MINUS: Icon = Icon(&[Seg::Poly(&[(5.0, 12.0), (19.0, 12.0)])], '\u{eb3b}');

pub const CHECK: Icon = Icon(&[Seg::Poly(&[(5.0, 13.0), (10.0, 18.0), (19.0, 6.0)])], '\u{eab2}');

pub const MORE_HORIZONTAL: Icon = Icon(&[
    Seg::Dot { cx: 5.5, cy: 12.0, r: 1.6 },
    Seg::Dot { cx: 12.0, cy: 12.0, r: 1.6 },
    Seg::Dot { cx: 18.5, cy: 12.0, r: 1.6 },
], '\u{ea7c}');

pub const COPY: Icon = Icon(&[
    Seg::Rect { x: 9.0, y: 9.0, w: 12.0, h: 12.0, r: 2.0 },
    Seg::Poly(&[(5.0, 15.0), (3.0, 15.0), (3.0, 3.0), (15.0, 3.0), (15.0, 5.0)]),
], '\u{ebcc}');

pub const TRASH: Icon = Icon(&[
    Seg::Poly(&[(4.0, 6.0), (20.0, 6.0)]),
    Seg::Poly(&[(9.0, 6.0), (9.0, 4.0), (15.0, 4.0), (15.0, 6.0)]),
    Seg::Poly(&[(6.0, 6.0), (7.0, 20.0), (17.0, 20.0), (18.0, 6.0)]),
], '\u{ea81}');

pub const SAVE: Icon = Icon(&[
    // Body with the corner clipped where the connector would sit.
    Seg::Closed(&[(3.0, 21.0), (3.0, 3.0), (16.0, 3.0), (21.0, 8.0), (21.0, 21.0)]),
    Seg::Poly(&[(7.0, 3.0), (7.0, 8.0), (15.0, 8.0), (15.0, 3.0)]),
    Seg::Poly(&[(7.0, 21.0), (7.0, 13.0), (17.0, 13.0), (17.0, 21.0)]),
], '\u{eb4b}');

/// Circular arrow — refresh / rescan.
pub const REFRESH: Icon = Icon(&[
    // Gap centred on straight-up; endpoints land at (6.3, 6.3) and (17.7, 6.3).
    Seg::Arc { cx: 12.0, cy: 12.0, r: 8.0, rot: 0.0, half: 2.356 },
    Seg::Poly(&[(13.6, 4.6), (17.7, 6.4), (16.2, 10.4)]),
], '\u{eb37}');

// ---- Panels & layout ----

pub const PANEL_LEFT: Icon = Icon(&[
    Seg::Rect { x: 3.0, y: 4.0, w: 18.0, h: 16.0, r: 2.0 },
    Seg::Poly(&[(9.0, 4.0), (9.0, 20.0)]),
], '\u{ebf3}');

pub const PANEL_BOTTOM: Icon = Icon(&[
    Seg::Rect { x: 3.0, y: 4.0, w: 18.0, h: 16.0, r: 2.0 },
    Seg::Poly(&[(3.0, 14.0), (21.0, 14.0)]),
], '\u{ebf2}');

pub const PANEL_RIGHT: Icon = Icon(&[
    Seg::Rect { x: 3.0, y: 4.0, w: 18.0, h: 16.0, r: 2.0 },
    Seg::Poly(&[(15.0, 4.0), (15.0, 20.0)]),
], '\u{ebf4}');

pub const SPLIT: Icon = Icon(&[
    Seg::Rect { x: 3.0, y: 4.0, w: 18.0, h: 16.0, r: 2.0 },
    Seg::Poly(&[(12.0, 4.0), (12.0, 20.0)]),
], '\u{eb56}');

pub const LIST: Icon = Icon(&[
    Seg::Poly(&[(9.0, 6.0), (20.0, 6.0)]),
    Seg::Poly(&[(9.0, 12.0), (20.0, 12.0)]),
    Seg::Poly(&[(9.0, 18.0), (20.0, 18.0)]),
    Seg::Dot { cx: 4.5, cy: 6.0, r: 1.4 },
    Seg::Dot { cx: 4.5, cy: 12.0, r: 1.4 },
    Seg::Dot { cx: 4.5, cy: 18.0, r: 1.4 },
], '\u{eb84}');

/// Sliders — stands in for settings; far more legible at 16px than a gear.
pub const SETTINGS: Icon = Icon(&[
    Seg::Poly(&[(3.0, 7.0), (6.5, 7.0)]),
    Seg::Poly(&[(11.5, 7.0), (21.0, 7.0)]),
    Seg::Circle { cx: 9.0, cy: 7.0, r: 2.5 },
    Seg::Poly(&[(3.0, 17.0), (11.5, 17.0)]),
    Seg::Poly(&[(16.5, 17.0), (21.0, 17.0)]),
    Seg::Circle { cx: 14.0, cy: 17.0, r: 2.5 },
], '\u{eb51}');

// ---- Tooling ----

pub const TERMINAL: Icon = Icon(&[
    Seg::Poly(&[(4.0, 17.0), (10.0, 11.0), (4.0, 5.0)]),
    Seg::Poly(&[(12.0, 19.0), (20.0, 19.0)]),
], '\u{ea85}');

pub const GIT_BRANCH: Icon = Icon(&[
    Seg::Poly(&[(6.0, 15.0), (6.0, 3.0)]),
    Seg::Circle { cx: 6.0, cy: 18.0, r: 3.0 },
    Seg::Circle { cx: 18.0, cy: 6.0, r: 3.0 },
    // Sweeps the quadrant from (18,9) round to (9,18).
    Seg::Arc { cx: 9.0, cy: 9.0, r: 9.0, rot: Q, half: Q },
], '\u{ec6f}');

/// Codicon-only glyphs (the vector fallback borrows a similar shape).
pub const ARROW_DOWN: Icon = Icon(ARROW_UP.0, '\u{ea9a}');
pub const DISCARD: Icon = Icon(REFRESH.0, '\u{eae2}');
pub const SYNC: Icon = Icon(REFRESH.0, '\u{ea77}');
pub const GO_TO_FILE: Icon = Icon(FILE.0, '\u{ea94}');
pub const DIFF: Icon = Icon(FILE.0, '\u{eae1}');
pub const REPO_PULL: Icon = Icon(ARROW_UP.0, '\u{eb40}');
pub const REPO_PUSH: Icon = Icon(ARROW_UP.0, '\u{eb41}');

pub const GIT_COMMIT: Icon = Icon(&[
    Seg::Circle { cx: 12.0, cy: 12.0, r: 4.0 },
    Seg::Poly(&[(2.0, 12.0), (8.0, 12.0)]),
    Seg::Poly(&[(16.0, 12.0), (22.0, 12.0)]),
], '\u{eafc}');

pub const PLAY: Icon = Icon(&[Seg::Closed(&[(7.0, 4.0), (20.0, 12.0), (7.0, 20.0)])], '\u{eb2c}');
pub const PAUSE: Icon = Icon(&[
    Seg::Poly(&[(9.0, 4.0), (9.0, 20.0)]),
    Seg::Poly(&[(15.0, 4.0), (15.0, 20.0)]),
], '\u{ead1}');
pub const STOP: Icon = Icon(&[Seg::Rect { x: 6.0, y: 6.0, w: 12.0, h: 12.0, r: 2.0 }], '\u{ead7}');

/// Step over — arc hopping a point.
pub const STEP_OVER: Icon = Icon(&[
    Seg::Arc { cx: 12.0, cy: 14.0, r: 7.0, rot: PI, half: HALF_PI },
    Seg::Poly(&[(19.0, 9.0), (19.0, 14.5), (14.0, 14.5)]),
    Seg::Dot { cx: 12.0, cy: 19.0, r: 1.8 },
], '\u{ead6}');
pub const STEP_INTO: Icon = Icon(&[
    Seg::Poly(&[(12.0, 4.0), (12.0, 14.0)]),
    Seg::Poly(&[(8.0, 10.0), (12.0, 14.0), (16.0, 10.0)]),
    Seg::Dot { cx: 12.0, cy: 19.0, r: 1.8 },
], '\u{ead4}');
pub const STEP_OUT: Icon = Icon(&[
    Seg::Poly(&[(12.0, 14.0), (12.0, 4.0)]),
    Seg::Poly(&[(8.0, 8.0), (12.0, 4.0), (16.0, 8.0)]),
    Seg::Dot { cx: 12.0, cy: 19.0, r: 1.8 },
], '\u{ead5}');

pub const BUG: Icon = Icon(&[
    Seg::Rect { x: 8.0, y: 7.0, w: 8.0, h: 12.0, r: 4.0 },
    Seg::Poly(&[(8.0, 11.0), (4.0, 11.0)]),
    Seg::Poly(&[(16.0, 11.0), (20.0, 11.0)]),
    Seg::Poly(&[(8.0, 16.0), (4.0, 18.0)]),
    Seg::Poly(&[(16.0, 16.0), (20.0, 18.0)]),
    Seg::Poly(&[(9.0, 7.5), (7.0, 4.0)]),
    Seg::Poly(&[(15.0, 7.5), (17.0, 4.0)]),
], '\u{eb91}');

/// Sparkle — the AI/assistant affordance.
pub const SPARKLE: Icon = Icon(&[
    Seg::Closed(&[(10.0, 3.0), (12.0, 8.0), (17.0, 10.0), (12.0, 12.0), (10.0, 17.0), (8.0, 12.0), (3.0, 10.0), (8.0, 8.0)]),
    Seg::Closed(&[(18.0, 14.0), (19.2, 17.0), (22.0, 18.0), (19.2, 19.0), (18.0, 22.0), (16.8, 19.0), (14.0, 18.0), (16.8, 17.0)]),
], '\u{ec10}');

pub const MESSAGE: Icon = Icon(&[Seg::Poly(&[
    (5.0, 18.0),
    (5.0, 5.0),
    (19.0, 5.0),
    (19.0, 16.0),
    (10.0, 16.0),
    (6.0, 20.0),
    (6.0, 16.0),
    (5.0, 16.0),
])], '\u{ea6b}');

// ---- Status ----

pub const ALERT_CIRCLE: Icon = Icon(&[
    Seg::Circle { cx: 12.0, cy: 12.0, r: 9.0 },
    Seg::Poly(&[(12.0, 7.0), (12.0, 13.0)]),
    Seg::Dot { cx: 12.0, cy: 16.5, r: 1.2 },
], '\u{ea87}');

pub const ALERT_TRIANGLE: Icon = Icon(&[
    Seg::Closed(&[(12.0, 3.5), (22.0, 20.5), (2.0, 20.5)]),
    Seg::Poly(&[(12.0, 10.0), (12.0, 15.0)]),
    Seg::Dot { cx: 12.0, cy: 18.0, r: 1.2 },
], '\u{ea6c}');

pub const INFO: Icon = Icon(&[
    Seg::Circle { cx: 12.0, cy: 12.0, r: 9.0 },
    Seg::Poly(&[(12.0, 11.0), (12.0, 17.0)]),
    Seg::Dot { cx: 12.0, cy: 7.5, r: 1.2 },
], '\u{ea74}');

pub const CHECK_CIRCLE: Icon = Icon(&[
    Seg::Circle { cx: 12.0, cy: 12.0, r: 9.0 },
    Seg::Poly(&[(7.5, 12.0), (11.0, 15.5), (16.5, 8.5)]),
], '\u{eba4}');

/// Globe — the embedded browser.
pub const GLOBE: Icon = Icon(&[
    Seg::Circle { cx: 12.0, cy: 12.0, r: 9.0 },
    Seg::Poly(&[(3.0, 12.0), (21.0, 12.0)]),
    // Meridian: an ellipse approximated by two arcs facing each other.
    Seg::Arc { cx: 12.0, cy: 12.0, r: 9.0, rot: 1.5708, half: 0.9 },
    Seg::Arc { cx: 12.0, cy: 12.0, r: 9.0, rot: -1.5708, half: 0.9 },
], '\u{eb01}');

// ---- Symbol kinds (outline / go-to-symbol) ----

/// Braces — functions and methods.
pub const BRACES: Icon = Icon(&[
    Seg::Poly(&[(9.0, 4.0), (7.0, 4.0), (6.0, 6.0), (6.0, 10.0), (4.0, 12.0), (6.0, 14.0), (6.0, 18.0), (7.0, 20.0), (9.0, 20.0)]),
    Seg::Poly(&[(15.0, 4.0), (17.0, 4.0), (18.0, 6.0), (18.0, 10.0), (20.0, 12.0), (18.0, 14.0), (18.0, 18.0), (17.0, 20.0), (15.0, 20.0)]),
], '\u{ea8c}');

/// Hexagon — types: classes, structs, interfaces, enums.
pub const HEXAGON: Icon = Icon(&[Seg::Closed(&[
    (12.0, 3.0),
    (20.0, 7.5),
    (20.0, 16.5),
    (12.0, 21.0),
    (4.0, 16.5),
    (4.0, 7.5),
])], '\u{eb5b}');

/// Diamond — fields and properties.
pub const DIAMOND: Icon = Icon(&[Seg::Closed(&[
    (12.0, 4.0),
    (20.0, 12.0),
    (12.0, 20.0),
    (4.0, 12.0),
])], '\u{eb61}');

/// Box — modules, namespaces, packages.
pub const BOX: Icon = Icon(&[
    Seg::Rect { x: 4.0, y: 4.0, w: 16.0, h: 16.0, r: 2.0 },
    Seg::Poly(&[(4.0, 10.0), (20.0, 10.0)]),
], '\u{eb5f}');

/// Small filled dot — unsaved-buffer marker, badges.
pub const DOT: Icon = Icon(&[Seg::Dot { cx: 12.0, cy: 12.0, r: 4.0 }], '\0');

/// Every icon in the set, paired with its name. Used by the geometry test and
/// the visual harness so neither can silently miss a new entry.
pub const ALL_ICONS: &[(&str, Icon)] = &[
    ("chevron_right", CHEVRON_RIGHT),
    ("chevron_down", CHEVRON_DOWN),
    ("chevron_left", CHEVRON_LEFT),
    ("chevron_up", CHEVRON_UP),
    ("arrow_left", ARROW_LEFT),
    ("arrow_right", ARROW_RIGHT),
    ("file", FILE),
    ("file_code", FILE_CODE),
    ("folder", FOLDER),
    ("folder_open", FOLDER_OPEN),
    ("search", SEARCH),
    ("x", X),
    ("plus", PLUS),
    ("minus", MINUS),
    ("check", CHECK),
    ("more_horizontal", MORE_HORIZONTAL),
    ("copy", COPY),
    ("trash", TRASH),
    ("save", SAVE),
    ("refresh", REFRESH),
    ("panel_left", PANEL_LEFT),
    ("panel_bottom", PANEL_BOTTOM),
    ("panel_right", PANEL_RIGHT),
    ("split", SPLIT),
    ("list", LIST),
    ("settings", SETTINGS),
    ("terminal", TERMINAL),
    ("git_branch", GIT_BRANCH),
    ("git_commit", GIT_COMMIT),
    ("play", PLAY),
    ("pause", PAUSE),
    ("stop", STOP),
    ("step_over", STEP_OVER),
    ("step_into", STEP_INTO),
    ("step_out", STEP_OUT),
    ("bug", BUG),
    ("sparkle", SPARKLE),
    ("message", MESSAGE),
    ("alert_circle", ALERT_CIRCLE),
    ("alert_triangle", ALERT_TRIANGLE),
    ("info", INFO),
    ("check_circle", CHECK_CIRCLE),
    ("dot", DOT),
    ("braces", BRACES),
    ("hexagon", HEXAGON),
    ("diamond", DIAMOND),
    ("box", BOX),
    ("globe", GLOBE),
];

// ---- Glyph-only icons (the vector shape is a stand-in) ----

/// The layout toggles when their panel is hidden.
pub const PANEL_LEFT_OFF: Icon = Icon(PANEL_LEFT.0, '\u{ec02}');
pub const PANEL_BOTTOM_OFF: Icon = Icon(PANEL_BOTTOM.0, '\u{ec01}');
pub const PANEL_RIGHT_OFF: Icon = Icon(PANEL_RIGHT.0, '\u{ec00}');

/// Source control (the activity bar).
pub const SOURCE_CONTROL: Icon = Icon(GIT_BRANCH.0, '\u{ea68}');
/// Create a file.
pub const NEW_FILE: Icon = Icon(FILE.0, '\u{ea7f}');
/// Create a folder.
pub const NEW_FOLDER: Icon = Icon(FOLDER.0, '\u{ea80}');
/// Collapse every folder in the tree.
pub const COLLAPSE_ALL: Icon = Icon(CHEVRON_UP.0, '\u{eac5}');
/// The embedded browser panel.
pub const BROWSER: Icon = Icon(GLOBE.0, '\u{eaae}');
/// Outline: variables and constants.
pub const SYMBOL_VARIABLE: Icon = Icon(DOT.0, '\u{ea88}');
/// Outline: enums.
pub const SYMBOL_ENUM: Icon = Icon(DIAMOND.0, '\u{ea95}');
/// Outline: modules and namespaces.
pub const SYMBOL_MODULE: Icon = Icon(BOX.0, '\u{ea8b}');
/// Outline: structs.
pub const SYMBOL_STRUCT: Icon = Icon(HEXAGON.0, '\u{ea91}');
/// Outline: functions.
pub const SYMBOL_FUNCTION: Icon = Icon(BRACES.0, '\u{ea8c}');

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &[(&str, Icon)] = ALL_ICONS;
    #[allow(dead_code)]
    const _UNUSED: &[(&str, Icon)] = &[
        ("chevron_right", CHEVRON_RIGHT),
        ("chevron_down", CHEVRON_DOWN),
        ("chevron_left", CHEVRON_LEFT),
        ("chevron_up", CHEVRON_UP),
        ("arrow_left", ARROW_LEFT),
        ("arrow_right", ARROW_RIGHT),
        ("file", FILE),
        ("file_code", FILE_CODE),
        ("folder", FOLDER),
        ("folder_open", FOLDER_OPEN),
        ("search", SEARCH),
        ("x", X),
        ("plus", PLUS),
        ("minus", MINUS),
        ("check", CHECK),
        ("more_horizontal", MORE_HORIZONTAL),
        ("copy", COPY),
        ("trash", TRASH),
        ("save", SAVE),
        ("refresh", REFRESH),
        ("panel_left", PANEL_LEFT),
        ("panel_bottom", PANEL_BOTTOM),
        ("panel_right", PANEL_RIGHT),
        ("split", SPLIT),
        ("list", LIST),
        ("settings", SETTINGS),
        ("terminal", TERMINAL),
        ("git_branch", GIT_BRANCH),
        ("git_commit", GIT_COMMIT),
        ("play", PLAY),
        ("pause", PAUSE),
        ("stop", STOP),
        ("step_over", STEP_OVER),
        ("step_into", STEP_INTO),
        ("step_out", STEP_OUT),
        ("bug", BUG),
        ("sparkle", SPARKLE),
        ("message", MESSAGE),
        ("alert_circle", ALERT_CIRCLE),
        ("alert_triangle", ALERT_TRIANGLE),
        ("info", INFO),
        ("check_circle", CHECK_CIRCLE),
        ("dot", DOT),
    ];

    /// A stray coordinate makes an icon overlap its neighbours instead of
    /// failing loudly, so assert every primitive stays on the 24×24 grid.
    /// Stroke half-width may extend one unit past the edge, which is fine.
    #[test]
    fn geometry_stays_inside_the_grid() {
        let ok = |v: f32| (-1.0..=GRID + 1.0).contains(&v);
        for (name, icon) in ALL {
            for seg in icon.0 {
                match *seg {
                    Seg::Poly(pts) | Seg::Closed(pts) => {
                        assert!(!pts.is_empty(), "{name}: empty path");
                        for &(x, y) in pts {
                            assert!(ok(x) && ok(y), "{name}: point ({x}, {y}) off-grid");
                        }
                    }
                    Seg::Circle { cx, cy, r } | Seg::Dot { cx, cy, r } => {
                        assert!(r > 0.0, "{name}: non-positive radius");
                        assert!(
                            ok(cx - r) && ok(cx + r) && ok(cy - r) && ok(cy + r),
                            "{name}: circle escapes the grid"
                        );
                    }
                    Seg::Rect { x, y, w, h, r } => {
                        assert!(w > 0.0 && h > 0.0, "{name}: empty rect");
                        assert!(r * 2.0 <= w.min(h), "{name}: radius exceeds the rect");
                        assert!(ok(x) && ok(y) && ok(x + w) && ok(y + h), "{name}: rect off-grid");
                    }
                    Seg::Arc { cx, cy, r, half, .. } => {
                        assert!(r > 0.0, "{name}: non-positive arc radius");
                        assert!(half > 0.0 && half <= PI, "{name}: arc aperture out of range");
                        assert!(
                            ok(cx - r) && ok(cx + r) && ok(cy - r) && ok(cy + r),
                            "{name}: arc escapes the grid"
                        );
                    }
                }
            }
        }
    }

    /// Every icon must actually draw something.
    #[test]
    fn no_icon_is_empty() {
        for (name, icon) in ALL {
            assert!(!icon.0.is_empty(), "{name}: no primitives");
        }
    }
}

/// Codicon `device-mobile` (Flutter device chip).
pub const DEVICE_MOBILE: Icon = Icon(&[Seg::Closed(&[(8.0, 3.0), (16.0, 3.0), (16.0, 21.0), (8.0, 21.0)])], '\u{eadb}');
/// Codicon `debug-console`.
pub const DEBUG_CONSOLE: Icon = Icon(&[Seg::Closed(&[(3.0, 5.0), (21.0, 5.0), (21.0, 19.0), (3.0, 19.0)]), Seg::Poly(&[(7.0, 10.0), (10.0, 12.0), (7.0, 14.0)])], '\u{eb9b}');
/// Codicon `open-preview`.
pub const OPEN_PREVIEW: Icon = Icon(&[Seg::Closed(&[(3.0, 4.0), (21.0, 4.0), (21.0, 20.0), (3.0, 20.0)]), Seg::Poly(&[(12.0, 4.0), (12.0, 20.0)])], '\u{eb28}');
/// Codicon `flame` (hot reload).
pub const FLAME: Icon = Icon(&[Seg::Poly(&[(12.0, 3.0), (17.0, 10.0), (17.0, 15.0), (12.0, 21.0), (7.0, 15.0), (7.0, 10.0), (12.0, 3.0)])], '\u{eaf2}');

// Browser panel (codicons: link-external, filter, error, warning, clear-all).
pub const LINK_EXTERNAL: Icon = Icon(ARROW_UP.0, '\u{eb14}');
pub const FILTER: Icon = Icon(SEARCH.0, '\u{eaf1}');
pub const ERROR: Icon = Icon(ALERT_CIRCLE.0, '\u{ea87}');
pub const WARNING: Icon = Icon(ALERT_TRIANGLE.0, '\u{ea6c}');
pub const CLEAR_ALL: Icon = Icon(TRASH.0, '\u{eabf}');

// ---- Image viewer and Extensions view ----
pub const ZOOM_IN: Icon = Icon(PLUS.0, '\u{eb81}');
pub const ZOOM_OUT: Icon = Icon(MINUS.0, '\u{eb82}');
/// Fit the picture to the view / show it at its real size.
pub const SCREEN_FULL: Icon = Icon(&[Seg::Rect { x: 4.0, y: 5.0, w: 16.0, h: 14.0, r: 1.0 }], '\u{eb4c}');
pub const SCREEN_NORMAL: Icon = Icon(&[Seg::Rect { x: 7.0, y: 8.0, w: 10.0, h: 8.0, r: 1.0 }], '\u{eb4d}');
pub const EXTENSIONS: Icon = Icon(
    &[
        Seg::Rect { x: 3.0, y: 11.0, w: 8.0, h: 8.0, r: 1.0 },
        Seg::Rect { x: 11.0, y: 11.0, w: 8.0, h: 8.0, r: 1.0 },
        Seg::Rect { x: 3.0, y: 3.0, w: 8.0, h: 8.0, r: 1.0 },
        Seg::Rect { x: 14.0, y: 2.0, w: 7.0, h: 7.0, r: 1.0 },
    ],
    '\u{eae6}',
);
pub const CLOUD_DOWNLOAD: Icon = Icon(ARROW_UP.0, '\u{eac2}');
pub const STAR_FULL: Icon = Icon(DIAMOND.0, '\u{eb59}');
pub const VERIFIED: Icon = Icon(CHECK_CIRCLE.0, '\u{ebe9}');
pub const GEAR: Icon = Icon(SETTINGS.0, '\u{eaf8}');
pub const PAINTCAN: Icon = Icon(BOX.0, '\u{eb2a}');
pub const SNIPPET: Icon = Icon(BRACES.0, '\u{eb66}');
pub const PACKAGE: Icon = Icon(BOX.0, '\u{eb29}');
pub const CODE: Icon = Icon(BRACES.0, '\u{eac4}');
pub const FILE_MEDIA: Icon = Icon(IMAGE.0, '\u{eaea}');
pub const TAG: Icon = Icon(DIAMOND.0, '\u{ea66}');
pub const PERSON: Icon = Icon(DOT.0, '\u{ea67}');
pub const BOOK: Icon = Icon(FILE.0, '\u{eaa4}');
pub const KEYBOARD: Icon = Icon(BRACES.0, '\u{ea65}');

/// The Codicons font (also loaded by the text backend as `FontKind::Icons`).
pub static CODICON_TTF: &[u8] = include_bytes!("../assets/icons/codicon.ttf");

/// The glyph of the codicon called `name` (`check`, `sync`, `git-branch`…),
/// as extensions write them in status bar text: `$(check) Done`. The names
/// come from the font itself.
pub fn codicon(name: &str) -> Option<char> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static TABLE: OnceLock<HashMap<String, char>> = OnceLock::new();
    // The font names each glyph once; these are other names VS Code
    // accepts for the same pictures.
    const ALIASES: &[(&str, &str)] = &[
        ("x", "close"),
        ("alert", "warning"),
        ("git-branch", "source-control"),
        ("plus", "add"),
        ("trashcan", "trash"),
        ("pencil", "edit"),
        ("light-bulb", "lightbulb"),
        ("primitive-dot", "circle-filled"),
        ("more", "ellipsis"),
        ("file-text", "file"),
    ];
    let table = TABLE
        .get_or_init(|| {
            let mut out = HashMap::new();
            let names = post_glyph_names(CODICON_TTF);
            let Ok(face) = ttf_parser::Face::parse(CODICON_TTF, 0) else { return out };
            let Some(cmap) = face.tables().cmap else { return out };
            for table in cmap.subtables.into_iter().filter(|t| t.is_unicode()) {
                table.codepoints(|cp| {
                    let (Some(ch), Some(glyph)) = (char::from_u32(cp), table.glyph_index(cp)) else { return };
                    if let Some(name) = names.get(glyph.0 as usize).filter(|n| !n.is_empty()) {
                        out.entry(name.clone()).or_insert(ch);
                    }
                });
            }
            out
        });
    table.get(name).or_else(|| ALIASES.iter().find(|(alias, _)| *alias == name).and_then(|(_, real)| table.get(*real))).copied()
}

/// Glyph names from a TrueType font's `post` table (version 2), by glyph
/// index; empty where the font uses a standard name or gives none.
fn post_glyph_names(font: &[u8]) -> Vec<String> {
    let u16_at = |at: usize| font.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize);
    let u32_at = |at: usize| font.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let find = || -> Option<(usize, usize)> {
        let tables = u16_at(4)?;
        (0..tables).find_map(|i| {
            let rec = 12 + 16 * i;
            (font.get(rec..rec + 4)? == b"post").then(|| Some((u32_at(rec + 8)?, u32_at(rec + 12)?)))?
        })
    };
    let Some((start, len)) = find() else { return Vec::new() };
    if u32_at(start) != Some(0x0002_0000) {
        return Vec::new();
    }
    let Some(count) = u16_at(start + 32) else { return Vec::new() };
    // The strings follow the index array: each a length byte and its text.
    let mut custom: Vec<String> = Vec::new();
    let mut at = start + 34 + 2 * count;
    let end = (start + len).min(font.len());
    while at < end {
        let n = font[at] as usize;
        let Some(bytes) = font.get(at + 1..at + 1 + n) else { break };
        custom.push(String::from_utf8_lossy(bytes).into_owned());
        at += 1 + n;
    }
    (0..count)
        .map(|g| match u16_at(start + 34 + 2 * g) {
            // Below 258: one of the standard Macintosh glyph names.
            Some(i) if i >= 258 => custom.get(i - 258).cloned().unwrap_or_default(),
            _ => String::new(),
        })
        .collect()
}

#[cfg(test)]
mod codicon_tests {
    #[test]
    fn names_resolve_to_the_glyphs_the_editor_already_uses() {
        assert_eq!(super::codicon("check"), Some(super::CHECK.1));
        assert_eq!(super::codicon("sync"), Some(super::SYNC.1));
        // An alias VS Code accepts for a glyph the font names differently.
        assert_eq!(super::codicon("git-branch"), super::codicon("source-control"));
        assert!(super::codicon("source-control").is_some() && super::codicon("x").is_some());
        assert_eq!(super::codicon("no-such-icon-name"), None);
    }
}

