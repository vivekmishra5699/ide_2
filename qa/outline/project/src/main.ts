import { Square, Circle, total, describe } from "./shapes";

function main(): void {
  const shapes = [new Square(2), new Circle(1)];
  console.log(total(shapes));
  for (const s of shapes) {
    console.log(describe(s));
  }
}

function helper(): number {
  return total([new Square(3)]);
}

main();
helper();
