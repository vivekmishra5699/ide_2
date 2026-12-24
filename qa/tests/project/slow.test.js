const { test } = require('node:test');

test('takes a while', async () => {
  await new Promise((r) => setTimeout(r, 20000));
});
