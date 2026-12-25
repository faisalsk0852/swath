// A server for the files in a folder: node files.mjs <folder> <file for the port>
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
const [folder, port] = process.argv.slice(2);
const types = { '.mp4': 'video/mp4', '.m3u8': 'application/vnd.apple.mpegurl', '.ts': 'video/mp2t' };
const server = http.createServer((q, r) => {
  const file = path.join(folder, path.basename(q.url));
  if (!fs.existsSync(file)) return r.writeHead(404).end();
  const all = fs.readFileSync(file), m = /^bytes=(\d+)-(\d*)$/.exec(q.headers.range ?? '');
  const from = m ? +m[1] : 0, to = m?.[2] ? Math.min(+m[2], all.length - 1) : all.length - 1;
  r.writeHead(m ? 206 : 200, { 'Content-Type': types[path.extname(file)], 'Content-Length': to - from + 1, 'Accept-Ranges': 'bytes', ETag: '"1"', ...(m && { 'Content-Range': `bytes ${from}-${to}/${all.length}` }) });
  r.end(all.subarray(from, to + 1));
});
server.listen(0, '127.0.0.1', () => fs.writeFileSync(port, String(server.address().port)));
