import { start } from "../src/app.js";

test("cursor", () => {
  expect(start({ x: 1, y: 2, move() {} })).toBe(3);
});
