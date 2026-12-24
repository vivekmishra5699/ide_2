const { test, describe, it } = require('node:test');
const assert = require('node:assert');
const { add, divide } = require('./src/calc');

describe('math', () => {
  it('adds', () => {
    const sum = add(1, 2);
    assert.strictEqual(sum, 3);
  });

  it('divides', () => {
    assert.strictEqual(divide(6, 3), 2);
  });

  it('fails on purpose', () => {
    assert.strictEqual(add(1, 1), 3, 'one plus one');
  });

  describe('nested', () => {
    it('deep', () => {
      assert.ok(true);
    });
  });
});

test('top level', () => {
  assert.ok(add(2, 2) === 4);
});

test.skip('later', () => {});
