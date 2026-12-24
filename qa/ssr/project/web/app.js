import { logger } from './log.js';

export async function load(url) {
  console.log("loading", url);
  try {
    const res = await fetch(url);
    return await res.json();
  } catch (e) {
    console.error(e);
  }
}

export async function ping(host) {
  const r = await fetch(`https://${host}/ping`, {
    method: 'HEAD',
  });
  console.log(r.status);
  return r.ok;
}

function sum(a, b) {
  console.log(a + b /* total */);
  return assertEquals(a + b, 3);
}
