// ten() burns 10% of the run, thirty() 30%, sixty() 60% (by construction).
function burn(ms) {
  const end = performance.now() + ms;
  let x = 0;
  while (performance.now() < end) {
    x += Math.sqrt(x + 1);
  }
  return x;
}

function ten() {
  return burn(30);
}

function thirty() {
  return burn(90);
}

function sixty() {
  return burn(180);
}

let t = 0;
for (let i = 0; i < 10; i++) {
  t += ten();
  t += thirty();
  t += sixty();
}
console.log("done", t > 0);
