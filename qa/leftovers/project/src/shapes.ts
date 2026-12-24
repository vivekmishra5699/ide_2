export interface Shape {
  area(): number;
  name: string;
}

export class Circle implements Shape {
  name = "circle";
  constructor(public radius: number) {}
  area(): number {
    return Math.PI * this.radius * this.radius;
  }
}

export class Square implements Shape {
  name = "square";
  constructor(public side: number) {}
  area(): number {
    return this.side * this.side;
  }
}

export type Shapes = Shape[];
