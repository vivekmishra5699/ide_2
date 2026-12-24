function add(a, b) {
  return a + b;
}

function divide(a, b) {
  if (b === 0) {
    throw new Error('divide by zero');
  }
  return a / b;
}

function unused(x) {
  return x * 2;
}

module.exports = { add, divide, unused };
