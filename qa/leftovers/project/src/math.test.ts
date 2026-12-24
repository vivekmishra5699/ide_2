import { test } from "node:test";

test("adds", () => { const n = missingHelper(1);
  return n + 2;
});

function twice() { return missingHelper(2) +
  missingHelper(3);
}

export const sum = (a: number, b: number) => a + b + twice();
