/** A point or direction in the plane. */
export interface Vec2 {
  x: number;
  y: number;
}

/** Component-wise sum of two vectors. */
export function add(a: Vec2, b: Vec2): Vec2 {
  return { x: a.x + b.x, y: a.y + b.y };
}

/** `v` scaled by `k`. */
export function scale(v: Vec2, k: number): Vec2 {
  return { x: v.x * k, y: v.y * k };
}

/** Euclidean length. */
export function length(v: Vec2): number {
  return Math.hypot(v.x, v.y);
}

/** Distance between two points. */
export function distance(a: Vec2, b: Vec2): number {
  return length(add(a, scale(b, -1)));
}
