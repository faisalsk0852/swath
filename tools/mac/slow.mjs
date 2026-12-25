// A server with one file that comes slowly, under any name but "nothing": node slow.mjs <file for the port>
import http from 'node:http';
import fs from 'node:fs';
const size = 400e6, block = Buffer.alloc(16384, 7);
const server = http.createServer((q, r) => {
  if (q.url.includes('nothing')) return r.writeHead(404).end();
  const m = /^bytes=(\d+)-(\d*)$/.exec(q.headers.range ?? '');
  const from = m ? +m[1] : 0, to = m?.[2] ? Math.min(+m[2], size - 1) : size - 1;
  r.writeHead(m ? 206 : 200, { 'Content-Type': 'application/zip', 'Content-Length': to - from + 1, 'Accept-Ranges': 'bytes', ETag: '"1"', ...(m && { 'Content-Range': `bytes ${from}-${to}/${size}` }) });
  let left = to - from + 1;
  const timer = setInterval(() => {
    const n = Math.min(left, block.length);
    r.write(block.subarray(0, n));
    if ((left -= n) === 0) { clearInterval(timer); r.end(); }
  }, 16);
  r.on('close', () => clearInterval(timer));
});
server.listen(0, '127.0.0.1', () => fs.writeFileSync(process.argv[2], String(server.address().port)));
