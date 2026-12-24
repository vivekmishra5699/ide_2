export function check(x: number): void {
  assertEquals(x, 1);
  console.log("x is", x);
}

export async function get(u: string): Promise<Response> {
  return fetch(u);
}
