// Prints the median request latency.
function median(values) {
  const sorted = values.slice().sort();
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

function summarize(name, samples) {
  const m = median(samples);
  console.log(`${name}: median ${m} ms over ${samples.length} requests`);
  return m;
}

summarize("home", [3, 5, 4]);
summarize("search", [120, 95, 101, 88, 9]);
