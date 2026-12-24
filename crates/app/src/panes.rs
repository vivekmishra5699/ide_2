//! Editor panes: a binary tree of horizontal / vertical splits whose leaves
//! are editor groups. A leaf's id is the group id (`OpenFile.group`); ids
//! are kept dense (`0..n`), so code that walks `0..group_count` keeps
//! working. Pure layout logic here; the `App` side is `panes_app.rs`, the
//! drawing `pane_view.rs`.

use serde::{Deserialize, Serialize};

/// `(x0, y0, x1, y1)` in window pixels. A pane's `y0` is the top of its
/// tab strip.
pub type Rect = (f32, f32, f32, f32);

/// Smallest pane the layout gives out while there is room for it.
pub const MIN_W: f32 = 180.0;
pub const MIN_H: f32 = 120.0;

/// How a split's two children sit: `Row` side by side (a vertical
/// divider), `Col` one above the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    Row,
    Col,
}

/// A direction to split, focus or move in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    pub fn axis(self) -> Axis {
        match self {
            Dir::Left | Dir::Right => Axis::Row,
            Dir::Up | Dir::Down => Axis::Col,
        }
    }
    /// The new pane goes first (left of / above) the old one.
    pub fn before(self) -> bool {
        matches!(self, Dir::Left | Dir::Up)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Node {
    Leaf(usize),
    Split { axis: Axis, ratio: f32, a: Box<Node>, b: Box<Node> },
}

impl Default for Node {
    fn default() -> Self {
        Node::Leaf(0)
    }
}

/// A divider between the two children of a split, for drawing and
/// dragging. `path` leads from the root to the split (false = `a`).
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    pub path: Vec<bool>,
    pub axis: Axis,
    /// Where it sits (x for `Row`, y for `Col`) and the span it covers on
    /// the other axis.
    pub pos: f32,
    pub span: (f32, f32),
    /// The split's whole rect (a drag maps the pointer into it).
    pub node: Rect,
}

/// Where along `[start, start + len)` a split cuts, keeping both sides at
/// their minimum while there is room.
fn cut(start: f32, len: f32, ratio: f32, min_a: f32, min_b: f32) -> f32 {
    if len >= min_a + min_b {
        (start + len * ratio).round().clamp(start + min_a, start + len - min_b)
    } else {
        (start + len * (min_a / (min_a + min_b).max(1.0))).round()
    }
}

fn halves(r: Rect, axis: Axis, ratio: f32, a: &Node, b: &Node) -> (Rect, Rect, f32) {
    match axis {
        Axis::Row => {
            let c = cut(r.0, r.2 - r.0, ratio, a.min_extent(axis), b.min_extent(axis));
            ((r.0, r.1, c, r.3), (c, r.1, r.2, r.3), c)
        }
        Axis::Col => {
            let c = cut(r.1, r.3 - r.1, ratio, a.min_extent(axis), b.min_extent(axis));
            ((r.0, r.1, r.2, c), (r.0, c, r.2, r.3), c)
        }
    }
}

impl Node {
    pub fn leaves(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<usize>) {
        match self {
            Node::Leaf(id) => out.push(*id),
            Node::Split { a, b, .. } => {
                a.collect(out);
                b.collect(out);
            }
        }
    }

    pub fn count(&self) -> usize {
        match self {
            Node::Leaf(_) => 1,
            Node::Split { a, b, .. } => a.count() + b.count(),
        }
    }

    pub fn contains(&self, id: usize) -> bool {
        match self {
            Node::Leaf(i) => *i == id,
            Node::Split { a, b, .. } => a.contains(id) || b.contains(id),
        }
    }

    /// The leaves are exactly `0..n`, each once.
    pub fn is_valid(&self, n: usize) -> bool {
        let mut l = self.leaves();
        l.sort_unstable();
        l.len() == n && l.iter().enumerate().all(|(i, &id)| i == id)
    }

    /// The two groups side by side of the old session format.
    pub fn two(ratio: f32) -> Node {
        Node::Split { axis: Axis::Row, ratio: ratio.clamp(0.1, 0.9), a: Box::new(Node::Leaf(0)), b: Box::new(Node::Leaf(1)) }
    }

    /// Put leaf `new` beside leaf `target`, on side `dir`, halving its room.
    pub fn split(&mut self, target: usize, new: usize, dir: Dir) -> bool {
        match self {
            Node::Leaf(id) if *id == target => {
                let (old, fresh) = (Box::new(Node::Leaf(target)), Box::new(Node::Leaf(new)));
                let (a, b) = if dir.before() { (fresh, old) } else { (old, fresh) };
                *self = Node::Split { axis: dir.axis(), ratio: 0.5, a, b };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => a.split(target, new, dir) || b.split(target, new, dir),
        }
    }

    /// Take leaf `id` out; its sibling gets the room. The last leaf stays.
    pub fn remove(&mut self, id: usize) -> bool {
        let Node::Split { a, b, .. } = self else { return false };
        if matches!(**a, Node::Leaf(i) if i == id) {
            *self = std::mem::take(&mut **b);
            return true;
        }
        if matches!(**b, Node::Leaf(i) if i == id) {
            *self = std::mem::take(&mut **a);
            return true;
        }
        a.remove(id) || b.remove(id)
    }

    /// After group `removed` is gone: the ids above it move down one.
    pub fn renumber_after(&mut self, removed: usize) {
        match self {
            Node::Leaf(id) => {
                if *id > removed {
                    *id -= 1;
                }
            }
            Node::Split { a, b, .. } => {
                a.renumber_after(removed);
                b.renumber_after(removed);
            }
        }
    }

    /// The leaf that takes the room when leaf `id` goes: in its sibling
    /// subtree, the one nearest the divider between them.
    pub fn heir(&self, id: usize) -> Option<usize> {
        let Node::Split { a, b, .. } = self else { return None };
        if matches!(**a, Node::Leaf(i) if i == id) {
            return b.leaves().first().copied();
        }
        if matches!(**b, Node::Leaf(i) if i == id) {
            return a.leaves().last().copied();
        }
        if a.contains(id) {
            a.heir(id)
        } else {
            b.heir(id)
        }
    }

    /// Leaves in a row along `axis` (a chain of same-axis splits), for
    /// evening out.
    fn weight(&self, axis: Axis) -> f32 {
        match self {
            Node::Split { axis: ax, a, b, .. } if *ax == axis => a.weight(axis) + b.weight(axis),
            _ => 1.0,
        }
    }

    /// Even out sizes: panes in a row (or column) get the same room.
    pub fn equalize(&mut self) {
        if let Node::Split { axis, ratio, a, b } = self {
            let (wa, wb) = (a.weight(*axis), b.weight(*axis));
            *ratio = wa / (wa + wb);
            a.equalize();
            b.equalize();
        }
    }

    /// The least room this subtree needs along `axis`.
    pub fn min_extent(&self, axis: Axis) -> f32 {
        match self {
            Node::Leaf(_) => match axis {
                Axis::Row => MIN_W,
                Axis::Col => MIN_H,
            },
            Node::Split { axis: ax, a, b, .. } if *ax == axis => a.min_extent(axis) + b.min_extent(axis),
            Node::Split { a, b, .. } => a.min_extent(axis).max(b.min_extent(axis)),
        }
    }

    /// Every leaf's rect inside `r`, in leaf order.
    pub fn layout(&self, r: Rect, out: &mut Vec<(usize, Rect)>) {
        match self {
            Node::Leaf(id) => out.push((*id, r)),
            Node::Split { axis, ratio, a, b } => {
                let (ra, rb, _) = halves(r, *axis, *ratio, a, b);
                a.layout(ra, out);
                b.layout(rb, out);
            }
        }
    }

    /// Leaf `id`'s rect inside `r` (walks one path; no allocation).
    pub fn rect_of(&self, id: usize, r: Rect) -> Option<Rect> {
        match self {
            Node::Leaf(i) => (*i == id).then_some(r),
            Node::Split { axis, ratio, a, b } => {
                let (ra, rb, _) = halves(r, *axis, *ratio, a, b);
                if a.contains(id) {
                    a.rect_of(id, ra)
                } else {
                    b.rect_of(id, rb)
                }
            }
        }
    }

    /// Every divider inside `r`.
    pub fn dividers(&self, r: Rect) -> Vec<Divider> {
        let mut out = Vec::new();
        self.walk_dividers(r, &mut Vec::new(), &mut out);
        out
    }

    fn walk_dividers(&self, r: Rect, path: &mut Vec<bool>, out: &mut Vec<Divider>) {
        if let Node::Split { axis, ratio, a, b } = self {
            let (ra, rb, c) = halves(r, *axis, *ratio, a, b);
            let span = match axis {
                Axis::Row => (r.1, r.3),
                Axis::Col => (r.0, r.2),
            };
            out.push(Divider { path: path.clone(), axis: *axis, pos: c, span, node: r });
            path.push(false);
            a.walk_dividers(ra, path, out);
            path.pop();
            path.push(true);
            b.walk_dividers(rb, path, out);
            path.pop();
        }
    }

    fn at_path_mut(&mut self, path: &[bool]) -> Option<&mut Node> {
        match path.split_first() {
            None => Some(self),
            Some((&side, rest)) => match self {
                Node::Split { a, b, .. } => if side { b } else { a }.at_path_mut(rest),
                Node::Leaf(_) => None,
            },
        }
    }

    /// Move divider `d` to window coordinate `pos` (x for a vertical
    /// divider, y for a horizontal one), keeping both sides at their
    /// minimum. Returns the new ratio.
    pub fn drag_divider(&mut self, d: &Divider, pos: f32) -> Option<f32> {
        let node = self.at_path_mut(&d.path)?;
        let Node::Split { axis, ratio, a, b } = node else { return None };
        let (start, len) = match axis {
            Axis::Row => (d.node.0, d.node.2 - d.node.0),
            Axis::Col => (d.node.1, d.node.3 - d.node.1),
        };
        if len <= 1.0 {
            return None;
        }
        let (min_a, min_b) = (a.min_extent(*axis), b.min_extent(*axis));
        let lo = (min_a / len).min(0.5);
        let hi = (1.0 - min_b / len).max(0.5);
        *ratio = ((pos - start) / len).clamp(lo, hi);
        Some(*ratio)
    }

    /// Move leaf `id` to the far `dir` edge of the whole layout, spanning
    /// it (vim `ctrl-w H J K L`).
    pub fn move_to_edge(&mut self, id: usize, dir: Dir) -> bool {
        if self.count() < 2 || !self.remove(id) {
            return false;
        }
        let rest = Box::new(std::mem::take(self));
        let me = Box::new(Node::Leaf(id));
        let (a, b) = if dir.before() { (me, rest) } else { (rest, me) };
        let n = (a.weight(dir.axis()) + b.weight(dir.axis())).max(1.0);
        let ratio = if dir.before() { 1.0 / n } else { 1.0 - 1.0 / n };
        *self = Node::Split { axis: dir.axis(), ratio, a, b };
        true
    }

    /// The ratio of the topmost split, for the old one-number format.
    pub fn root_ratio(&self) -> f32 {
        match self {
            Node::Split { ratio, .. } => *ratio,
            Node::Leaf(_) => 0.5,
        }
    }

    /// `row(0.50: 0, col(0.30: 1, 2))`, for `dump`.
    pub fn describe(&self) -> String {
        match self {
            Node::Leaf(id) => id.to_string(),
            Node::Split { axis, ratio, a, b } => {
                format!("{}({:.2}: {}, {})", if *axis == Axis::Row { "row" } else { "col" }, ratio, a.describe(), b.describe())
            }
        }
    }
}

/// The pane next to `from` on side `dir`: one that touches that edge and
/// overlaps it on the other axis, the nearest, then the one overlapping
/// most.
pub fn neighbor(rects: &[(usize, Rect)], from: usize, dir: Dir) -> Option<usize> {
    let &(_, f) = rects.iter().find(|(id, _)| *id == from)?;
    let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| (a1.min(b1) - a0.max(b0)).max(0.0);
    rects
        .iter()
        .filter(|(id, _)| *id != from)
        .filter_map(|&(id, r)| {
            let (gap, ov) = match dir {
                Dir::Right => (r.0 - f.2, overlap(f.1, f.3, r.1, r.3)),
                Dir::Left => (f.0 - r.2, overlap(f.1, f.3, r.1, r.3)),
                Dir::Down => (r.1 - f.3, overlap(f.0, f.2, r.0, r.2)),
                Dir::Up => (f.1 - r.3, overlap(f.0, f.2, r.0, r.2)),
            };
            (gap > -2.0 && ov > 0.5).then_some((id, gap, ov))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1).then(b.2.total_cmp(&a.2)))
        .map(|(id, _, _)| id)
}

/// Which part of a pane a drop lands on: the middle (into that pane) or
/// an edge (a new pane on that side).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropZone {
    Center,
    Edge(Dir),
}

/// The drop zone under `(x, y)` in pane rect `r` (its body: below the
/// tab strip): the outer quarter on each side is an edge.
pub fn drop_zone(r: Rect, x: f32, y: f32) -> DropZone {
    let (w, h) = ((r.2 - r.0).max(1.0), (r.3 - r.1).max(1.0));
    let (fx, fy) = ((x - r.0) / w, (y - r.1) / h);
    let edge = 0.25;
    // The nearest edge, if within its band.
    let cands = [(fx, Dir::Left), (1.0 - fx, Dir::Right), (fy, Dir::Up), (1.0 - fy, Dir::Down)];
    match cands.iter().filter(|(d, _)| *d < edge).min_by(|a, b| a.0.total_cmp(&b.0)) {
        Some(&(_, dir)) => DropZone::Edge(dir),
        None => DropZone::Center,
    }
}

/// The part of pane rect `r` a drop zone highlights.
pub fn zone_rect(r: Rect, z: DropZone) -> Rect {
    let (mx, my) = ((r.0 + r.2) * 0.5, (r.1 + r.3) * 0.5);
    match z {
        DropZone::Center => r,
        DropZone::Edge(Dir::Left) => (r.0, r.1, mx, r.3),
        DropZone::Edge(Dir::Right) => (mx, r.1, r.2, r.3),
        DropZone::Edge(Dir::Up) => (r.0, r.1, r.2, my),
        DropZone::Edge(Dir::Down) => (r.0, my, r.2, r.3),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = (0.0, 0.0, 1000.0, 800.0);

    fn rects(n: &Node) -> Vec<(usize, Rect)> {
        let mut v = Vec::new();
        n.layout(AREA, &mut v);
        v
    }

    #[test]
    fn split_four_ways_and_nest() {
        let mut t = Node::Leaf(0);
        assert!(t.split(0, 1, Dir::Right));
        assert!(t.split(1, 2, Dir::Down));
        assert!(t.split(0, 3, Dir::Up));
        assert_eq!(t.leaves(), vec![3, 0, 1, 2]);
        assert!(t.is_valid(4));
        let r = rects(&t);
        let of = |id| r.iter().find(|(i, _)| *i == id).unwrap().1;
        assert_eq!(of(3), (0.0, 0.0, 500.0, 400.0));
        assert_eq!(of(0), (0.0, 400.0, 500.0, 800.0));
        assert_eq!(of(1), (500.0, 0.0, 1000.0, 400.0));
        assert_eq!(of(2), (500.0, 400.0, 1000.0, 800.0));
        assert_eq!(t.rect_of(2, AREA), Some(of(2)));
        assert!(t.split(2, 4, Dir::Left));
        assert_eq!(t.rect_of(4, AREA), Some((500.0, 400.0, 750.0, 800.0)));
    }

    #[test]
    fn remove_gives_room_to_sibling_and_renumbers() {
        let mut t = Node::Leaf(0);
        t.split(0, 1, Dir::Right);
        t.split(1, 2, Dir::Down);
        assert_eq!(t.heir(1), Some(2));
        assert_eq!(t.heir(2), Some(1));
        assert_eq!(t.heir(0), Some(1));
        assert!(t.remove(1));
        assert_eq!(t.describe(), "row(0.50: 0, 2)");
        t.renumber_after(1);
        assert!(t.is_valid(2));
        assert!(t.remove(0));
        assert_eq!(t, Node::Leaf(1));
        assert!(!t.remove(1), "the last pane stays");
    }

    #[test]
    fn closing_in_every_order_keeps_a_valid_tree() {
        fn perms(v: Vec<usize>) -> Vec<Vec<usize>> {
            if v.len() <= 1 {
                return vec![v];
            }
            let mut out = Vec::new();
            for i in 0..v.len() {
                let mut rest = v.clone();
                let x = rest.remove(i);
                for mut p in perms(rest) {
                    p.insert(0, x);
                    out.push(p);
                }
            }
            out
        }
        let mut grid = Node::Leaf(0);
        grid.split(0, 1, Dir::Right);
        grid.split(1, 2, Dir::Down);
        grid.split(0, 3, Dir::Down);
        grid.split(2, 4, Dir::Left);
        for order in perms(vec![0, 1, 2, 3, 4]) {
            let mut t = grid.clone();
            // Ids as the app keeps them: dense, renumbered after each close.
            let mut ids: Vec<usize> = (0..5).collect();
            for &orig in &order[..4] {
                let id = ids.iter().position(|&o| o == orig).unwrap();
                let heir = t.heir(id).expect("an heir while two or more are left");
                assert!(t.remove(id));
                t.renumber_after(id);
                ids.remove(id);
                assert!(t.is_valid(ids.len()), "{order:?}: {}", t.describe());
                let heir = if heir > id { heir - 1 } else { heir };
                let r = t.rect_of(heir, AREA).unwrap();
                assert!(r.2 - r.0 >= MIN_W && r.3 - r.1 >= MIN_H);
                // The panes left still tile the whole area.
                let area: f32 = rects(&t).iter().map(|(_, r)| (r.2 - r.0) * (r.3 - r.1)).sum();
                assert_eq!(area, 1000.0 * 800.0, "{order:?}");
            }
            assert_eq!(t.count(), 1);
        }
    }

    #[test]
    fn neighbors_by_direction() {
        let mut t = Node::Leaf(0);
        t.split(0, 1, Dir::Right);
        t.split(0, 2, Dir::Down);
        t.split(1, 3, Dir::Down);
        let r = rects(&t);
        assert_eq!(neighbor(&r, 0, Dir::Right), Some(1));
        assert_eq!(neighbor(&r, 0, Dir::Down), Some(2));
        assert_eq!(neighbor(&r, 2, Dir::Right), Some(3));
        assert_eq!(neighbor(&r, 3, Dir::Up), Some(1));
        assert_eq!(neighbor(&r, 3, Dir::Left), Some(2));
        assert_eq!(neighbor(&r, 0, Dir::Left), None);
        assert_eq!(neighbor(&r, 0, Dir::Up), None);
    }

    #[test]
    fn minimum_sizes_and_drag() {
        let mut t = Node::Leaf(0);
        t.split(0, 1, Dir::Right);
        let d = t.dividers(AREA).remove(0);
        assert_eq!(d.pos, 500.0);
        t.drag_divider(&d, 990.0);
        let r = rects(&t);
        assert_eq!(r[1].1 .2 - r[1].1 .0, MIN_W, "dragged to the edge: the right pane keeps its minimum");
        t.drag_divider(&d, 300.0);
        assert_eq!(t.rect_of(0, AREA).unwrap().2, 300.0);
        // Three in a row in 400 px: the cut still keeps each at its minimum
        // where it can.
        let mut t = Node::Leaf(0);
        t.split(0, 1, Dir::Right);
        t.split(1, 2, Dir::Right);
        let mut v = Vec::new();
        t.layout((0.0, 0.0, 600.0, 400.0), &mut v);
        assert!(v.iter().all(|(_, r)| r.2 - r.0 >= MIN_W - 0.5), "{v:?}");
    }

    #[test]
    fn equalize_and_move_to_edge() {
        let mut t = Node::Leaf(0);
        t.split(0, 1, Dir::Right);
        t.split(1, 2, Dir::Right);
        t.equalize();
        let r = rects(&t);
        let widths: Vec<f32> = r.iter().map(|(_, r)| (r.2 - r.0).round()).collect();
        assert!(widths.iter().all(|w| (w - 333.0).abs() <= 1.0), "{widths:?}");
        // ctrl-w J: pane 0 goes to the bottom, full width.
        assert!(t.move_to_edge(0, Dir::Down));
        assert_eq!(t.rect_of(0, AREA).unwrap().0, 0.0);
        assert_eq!(t.rect_of(0, AREA).unwrap().2, 1000.0);
        assert!(t.rect_of(0, AREA).unwrap().1 > 300.0);
        assert!(t.is_valid(3));
    }

    #[test]
    fn serde_round_trip() {
        let mut t = Node::Leaf(0);
        t.split(0, 1, Dir::Down);
        let s = serde_json::to_string(&t).unwrap();
        let back: Node = serde_json::from_str(&s).unwrap();
        assert_eq!(back, t);
        assert_eq!(Node::two(0.3).describe(), "row(0.30: 0, 1)");
    }

    #[test]
    fn drop_zones() {
        let r = (0.0, 0.0, 400.0, 400.0);
        assert_eq!(drop_zone(r, 200.0, 200.0), DropZone::Center);
        assert_eq!(drop_zone(r, 10.0, 200.0), DropZone::Edge(Dir::Left));
        assert_eq!(drop_zone(r, 390.0, 200.0), DropZone::Edge(Dir::Right));
        assert_eq!(drop_zone(r, 200.0, 20.0), DropZone::Edge(Dir::Up));
        assert_eq!(drop_zone(r, 200.0, 395.0), DropZone::Edge(Dir::Down));
        assert_eq!(zone_rect(r, DropZone::Edge(Dir::Right)), (200.0, 0.0, 400.0, 400.0));
    }
}
