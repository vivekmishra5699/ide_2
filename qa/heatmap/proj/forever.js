// Runs until stopped with Ctrl+C.
function spin() {
  let x = 0;
  for (let i = 0; i < 2e6; i++) {
    x += i % 3;
  }
  return x;
}

setInterval(() => {
  spin();
}, 5);
