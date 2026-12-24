function tally(items) {
  let total = 0;
  for (let i = 0; i < items.length; i++) {
    const n = items[i];
    total += n;
  }
  return total;
}

const box = { v: 42, items: [1, 2, 3] };
const t = tally([3, 5, 7, 9, 11]);
console.log("total", t, box.v);
console.log("args", process.argv.slice(2).join(","), "greeting", process.env.GREETING);
