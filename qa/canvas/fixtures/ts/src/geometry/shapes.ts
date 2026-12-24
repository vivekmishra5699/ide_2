import { Vec2, distance, length } from "./vector";

export type Shape = Circle | Polygon;

export interface Circle {
  kind: "circle";
  center: Vec2;
  radius: number;
}

export interface Polygon {
  kind: "polygon";
  points: Vec2[];
}

/** Area of any shape. */
export function area(s: Shape): number {
  switch (s.kind) {
    case "circle":
      return Math.PI * s.radius * s.radius;
    case "polygon":
      return polygonArea(s.points);
  }
}

/** Shoelace formula. */
export function polygonArea(points: Vec2[]): number {
  let sum = 0;
  for (let i = 0; i < points.length; i++) {
    const a = points[i];
    const b = points[(i + 1) % points.length];
    sum += a.x * b.y - b.x * a.y;
  }
  return Math.abs(sum) / 2;
}

/** Length of the outline. */
export function perimeter(s: Shape): number {
  if (s.kind === "circle") {
    return 2 * Math.PI * s.radius;
  }
  let total = 0;
  for (let i = 0; i < s.points.length; i++) {
    total += distance(s.points[i], s.points[(i + 1) % s.points.length]);
  }
  return total;
}

export function farthestFromOrigin(points: Vec2[]): Vec2 | undefined {
  return points.reduce<Vec2 | undefined>((best, p) => (best === undefined || length(p) > length(best) ? p : best), undefined);
}
