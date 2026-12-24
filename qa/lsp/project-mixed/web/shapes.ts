export class Square {
  constructor(public side: number) {}
  area(): number {
    return this.side * this.side;
  }
}

export function squareOf(n: number): Square {
  return new Square(n);
}
