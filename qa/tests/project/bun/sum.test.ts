import { describe, expect, test } from "bun:test";

describe("sum", () => {
  test("adds", () => {
    expect(1 + 2).toBe(3);
  });

  test("breaks", () => {
    const total: number = 1 + 1;
    expect(total).toBe(3);
  });
});
