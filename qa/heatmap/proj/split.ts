// TypeScript through tsx: ten() 10%, thirty() 30%, sixty() 60%.
interface Budget {
  ms: number;
  label: string;
}

function burn(b: Budget): number {
  const end = performance.now() + b.ms;
  let x = 0;
  while (performance.now() < end) {
    x += Math.sqrt(x + 1);
  }
  return x;
}

function ten(): number {
  const b: Budget = { ms: 30, label: "ten" };
  return burn(b);
}

function thirty(): number {
  const b: Budget = { ms: 90, label: "thirty" };
  return burn(b);
}

function sixty(): number {
  const b: Budget = { ms: 180, label: "sixty" };
  return burn(b);
}

let total = 0;
for (let i = 0; i < 10; i++) {
  total += ten();
  total += thirty();
  total += sixty();
}
console.log("done", total > 0);
