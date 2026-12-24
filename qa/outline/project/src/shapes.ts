// Shapes for the outline QA.
export const UNIT = 1;
let created = 0;

export interface Shape {
  name: string;
  area(): number;
}

export enum Color {
  Red,
  Green = 2,
}

export type Id = string;

export class Square implements Shape {
  name = "square";
  constructor(private side: number) {
    created += 1;
  }
  area(): number {
    return this.side * this.side;
  }
  scale(by: number): Square {
    return new Square(this.side * by);
  }
}

export class Circle implements Shape {
  name = "circle";
  constructor(private r: number) {}
  area(): number {
    const pi = 3.14159;
    return pi * this.r * this.r;
  }
}

export function total(shapes: Shape[]): number {
  const add = (a: number, b: number) => a + b;
  return shapes.map((s) => s.area()).reduce(add, 0);
}

export function describe(s: Shape): string {
  const label: number = s.name;
  return `${label}: ${s.area()}`;
}

export function largest(shapes: Shape[]): Shape | undefined {
  let best: Shape | undefined;
  for (const s of shapes) {
    if (!best || s.area() > best.area()) {
      best = s;
    }
  }
  return best;
}
