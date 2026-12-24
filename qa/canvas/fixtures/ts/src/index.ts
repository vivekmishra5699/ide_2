import { area, perimeter, Shape } from "./geometry/shapes";
import { formatMeasure, pad } from "./util/format";

const shapes: Shape[] = [
  { kind: "circle", center: { x: 0, y: 0 }, radius: 2 },
  { kind: "polygon", points: [{ x: 0, y: 0 }, { x: 4, y: 0 }, { x: 4, y: 3 }] },
];

export function report(list: Shape[]): string[] {
  return list.map((s) => {
    const a = formatMeasure(area(s), "m²");
    const p = formatMeasure(perimeter(s), "m");
    return `${pad(s.kind, 8)} area ${a}  perimeter ${p}`;
  });
}

for (const line of report(shapes)) {
  console.log(line);
}
