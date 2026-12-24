export interface Point {
  x: number;
  y: number;
}

export function distance(a: Point, b: Point): number {
  const dx = a.x - b.x;
  const dy = a.y - b.y;
  return Math.sqrt(dx * dx + dy * dy);
}

export function area(width: number, height: number): number {
  return width * height;
}

export class Circle {
  constructor(public center: Point, public radius: number) {}

  area(): number {
    return Math.PI * this.radius * this.radius;
  }

  contains(p: Point): boolean {
    return distance(this.center, p) <= this.radius;
  }
}

export function perimeter(points: Point[]): number {
  let total = 0;
  for (let i = 0; i < points.length; i++) {
    const next = points[(i + 1) % points.length];
    total += distance(points[i], next);
  }
  return total;
}
