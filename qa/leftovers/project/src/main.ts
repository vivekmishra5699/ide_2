import { Circle, Square, type Shape } from "./shapes";
import { formatPrice, TAX_RATE } from "./util";

const shapes: Shape[] = [new Circle(2), new Square(3)];
let total = 0;
for (const s of shapes) {
  total += s.area();
}
total = total * (1 + TAX_RATE);
console.log(formatPrice(total));

const count: number = "three";
missingFunction(total);
