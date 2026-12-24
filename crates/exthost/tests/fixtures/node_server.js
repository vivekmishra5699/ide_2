// Run by tests/node_layer.rs: the HTTP server, timer handles, streaming
// TextDecoder and readline's async iterator, as real extensions use them
// (Claude Code starts a local server and reads its CLI line by line).
const http = require('http'), net = require('net');
const results = [];
const server = http.createServer((req, res) => {
  let body = '';
  req.on('data', (d) => (body += d));
  req.on('end', () => {
    if (req.url === '/json') { res.writeHead(200, { 'Content-Type': 'application/json' }); res.end(JSON.stringify({ method: req.method, body, ua: req.headers['x-test'] })); }
    else if (req.url === '/stream') { res.setHeader('Content-Type', 'text/plain'); res.write('one,'); setTimeout(() => { res.write('two,'); res.end('three'); }, 20); }
    else { res.statusCode = 404; res.end(); }
  });
});
server.on('upgrade', (req, socket, head) => { socket.write('HTTP/1.1 101 Switching Protocols\r\nUpgrade: test\r\nConnection: Upgrade\r\n\r\n'); socket.on('data', (d) => socket.write('echo:' + d)); });
const get = (opts, body) => new Promise((resolve, reject) => {
  const r = http.request(Object.assign({ host: '127.0.0.1', port: server.address().port }, opts), (res) => { let t = ''; res.on('data', (d) => (t += d)); res.on('end', () => resolve(res.statusCode + ' ' + t)); });
  r.on('error', reject); if (body) r.write(body); r.end();
});
server.listen(0, '127.0.0.1', async () => {
  try {
    console.log('listening', typeof server.address().port);
    console.log(await get({ path: '/json', method: 'POST', headers: { 'x-test': 'yes', 'content-length': 5 } }, 'hello'));
    console.log(await get({ path: '/stream' }));
    console.log(await get({ path: '/missing' }));
    await new Promise((resolve) => {
      const s = net.connect(server.address().port, '127.0.0.1', () => s.write('GET /ws HTTP/1.1\r\nHost: x\r\nUpgrade: test\r\nConnection: Upgrade\r\n\r\n'));
      let got = '';
      s.on('data', (d) => { got += d; if (got.includes('101') && !got.includes('echo')) s.write('ping'); if (got.includes('echo:ping')) { console.log('upgrade ok'); s.destroy(); resolve(); } });
    });
    const t = setTimeout(() => {}, 5); console.log('timer', typeof t.unref, typeof t.refresh, t.hasRef()); clearTimeout(t); clearTimeout(); clearImmediate(setImmediate(() => console.log('should not print')));
    const d = new TextDecoder(); const euro = new Uint8Array([0xe2, 0x82, 0xac]);
    console.log('decoder', JSON.stringify(d.decode(euro.subarray(0, 2), { stream: true }) + '|' + d.decode(euro.subarray(2), { stream: true }) + '|' + d.decode()));
    const rl = require('readline').createInterface({ input: require('stream').Readable.from(['a\nb', 'c\n', 'd']) }); const lines = []; for await (const l of rl) lines.push(l); console.log('lines', JSON.stringify(lines));
  } catch (e) { console.log('FAILED', e && e.stack); }
  server.close(() => console.log('closed'));
});
