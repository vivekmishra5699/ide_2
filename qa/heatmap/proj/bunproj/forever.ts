// Runs under Bun until stopped with Ctrl+C.
function spin(n: number): number {
  let x = 0;
  for (let i = 0; i < n; i++) {
    x += i % 3;
  }
  return x;
}

setInterval(() => {
  spin(2_000_000);
}, 5);
