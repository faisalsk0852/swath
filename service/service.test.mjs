// node --test service
import assert from 'node:assert/strict';
import { generateKeyPairSync, createHash, verify } from 'node:crypto';
import http from 'node:http';
import { after, test } from 'node:test';

/** Each app has its own key and may only do its own work. */
const apps = ['ENTRIES', 'FILES'].map((name, i) => ({ name, number: `7${i}`, ...generateKeyPairSync('rsa', { modulusLength: 2048 }) }));
const github = { blobs: new Map(), files: new Map(), entries: [], passes: 0, broken: false, races: 0, busy: false, asked: 0 };

const server = http.createServer(async (q, r) => {
  github.asked += 1;
  const chunks = [];
  for await (const c of q) chunks.push(c);
  const body = chunks.length > 0 ? JSON.parse(Buffer.concat(chunks)) : null;
  const say = (o, status = 200) => r.writeHead(status).end(Buffer.isBuffer(o) ? o : JSON.stringify(o));
  const bearer = q.headers.authorization.slice(7);
  const [path, query] = q.url.split('?');
  if (path === '/users/faisalsk0852/installation' || path.startsWith('/app/installations/')) {
    const [h, p, s] = bearer.split('.');
    const app = apps.find((a) => a.number === JSON.parse(Buffer.from(p, 'base64url')).iss);
    if (!verify('RSA-SHA256', Buffer.from(`${h}.${p}`), app.publicKey, Buffer.from(s, 'base64url'))) return say({}, 401);
    if (q.method === 'GET') return say({ id: `5${app.number}` });
    if (path !== `/app/installations/5${app.number}/access_tokens`) return say({}, 404);
    github.passes += 1;
    return say({ token: app.name, expires_at: new Date(Date.now() + 3_600_000).toISOString() });
  }
  if (bearer !== (path.startsWith('/repos/faisalsk0852/swath-files/') ? 'FILES' : 'ENTRIES')) return say({}, 403);
  if (github.broken) return say({ secret: 'inside' }, 500);
  if (github.busy) return r.writeHead(403, { 'retry-after': '1' }).end('{}');
  const blob = path.match(/^\/repos\/faisalsk0852\/swath-files\/git\/blobs(?:\/(\w+))?$/);
  if (blob && q.method === 'POST') {
    const bytes = Buffer.from(body.content, 'base64');
    const sha = createHash('sha1').update(bytes).digest('hex');
    github.blobs.set(sha, bytes);
    return say({ sha });
  }
  if (blob) return github.blobs.has(blob[1]) ? say(github.blobs.get(blob[1])) : say({}, 404);
  const file = path.match(/^\/repos\/faisalsk0852\/swath-files\/contents\/(.+)$/);
  if (file && github.races > 0) {
    github.races -= 1;
    return say({}, 409);
  }
  if (file) {
    github.files.set(file[1], Buffer.from(body.content, 'base64'));
    return say({ content: { html_url: `https://github.com/faisalsk0852/swath-files/blob/main/${file[1]}` } });
  }
  if (path === '/repos/faisalsk0852/swath/issues' && q.method === 'POST') {
    const number = github.entries.length + 1;
    github.entries.unshift({ ...body, number, html_url: `https://github.com/faisalsk0852/swath/issues/${number}`, created_at: new Date().toISOString() });
    return say(github.entries[0]);
  }
  if (path === '/repos/faisalsk0852/swath/issues') return say(github.entries.slice(0, Number(new URLSearchParams(query).get('per_page'))));
  say({}, 404);
});
await new Promise((done) => server.listen(0, '127.0.0.1', done));
after(() => server.close());
process.env.GITHUB_API = `http://127.0.0.1:${server.address().port}`;
for (const { name, number, privateKey } of apps) {
  process.env[`${name}_APP`] = number;
  // As it looks after a paste into one line.
  process.env[`${name}_KEY`] = privateKey.export({ type: 'pkcs1', format: 'pem' }).replace(/\n/g, '\\n');
}
const part = (await import('./api/part.js')).POST;
const send = (await import('./api/send.js')).POST;
console.error = () => {};

let guest = 0;
const post = async (to, body, ip = `10.0.0.${(guest += 1)}`) => {
  const r = await to(new Request('https://service.test/', { method: 'POST', body, headers: { 'x-real-ip': ip } }));
  return [r.status, await r.json()];
};
let nth = 0;
const report = (more) => JSON.stringify({ kind: 'problem', text: `It broke ${(nth += 1)}`, swath: '0.1.4', windows: '11', files: [], ...more });
const png = Buffer.concat([Buffer.from('\x89PNG\r\n\x1a\n', 'latin1'), Buffer.alloc(5_000_000, 7)]);
const upload = async (bytes) => {
  const ids = [];
  for (let i = 0; i < bytes.length; i += 4_000_000) ids.push((await post(part, bytes.subarray(i, i + 4_000_000)))[1].id);
  return ids;
};

test('a problem and an idea come to their own lists, and files stay private', async () => {
  const [status, made] = await post(send, report({ files: [await upload(png)] }));
  assert.deepEqual([status, made], [200, { number: 1, url: 'https://github.com/faisalsk0852/swath/issues/1' }]);
  const [entry] = github.entries;
  assert.deepEqual([entry.title, entry.labels], ['It broke 1', ['bug']]);
  const [[name, bytes]] = github.files;
  assert.match(name, /^\d{4}-\d\d-\d\d-[0-9a-f]{12}\/1\.png$/);
  assert.ok(bytes.equals(png), 'the parts do not make the file');
  assert.equal(entry.body, `> It broke 1\n\nFiles, which only the owner can open: [1.png](https://github.com/faisalsk0852/swath-files/blob/main/${name})\n\nSent with Swath 0.1.4 on Windows 11.`);
  assert.equal((await post(send, report({ kind: 'idea' })))[0], 200);
  assert.deepEqual(github.entries[0].labels, ['enhancement']);
  assert.equal(github.passes, 2, 'a pass is good for an hour');
});

test('a text can only be read', async () => {
  const text = 'Hi @octocat see #12 and a/b#3\r\n![x](https://a.org/x.png) <img src=x>\n# Big\nhttps://github.com/a/b/issues/1 `code`\u202egnp';
  assert.equal((await post(send, report({ text })))[0], 200);
  const { title, body } = github.entries[0];
  assert.equal(title, 'Hi @octocat see #12 and a/b#3');
  const lines = body.split('\n');
  assert.equal(lines[0], '> Hi @\u200boctocat see \\#\u200b12 and a/b\\#\u200b3');
  assert.equal(lines[1], '> \\!\\[x\\]\\(`https://a.org/x.png)` \\<img src=x\\>');
  assert.equal(lines[2], '> \\#\u200b Big');
  assert.equal(lines[3], '> `https://github.com/a/b/issues/1` \\`code\\` gnp');
  await post(send, report({ text: 'GH-12 gh-12 ftp://a.org/x www.a.org' }));
  assert.equal(github.entries[0].body.split('\n')[0], '> GH\\-\u200b12 gh\\-\u200b12 `ftp://a.org/x` `www.a.org`');
  await post(send, report({ text: 'word '.repeat(40) }));
  assert.match(github.entries[0].title, /^(word ){15}word…$/);
  await post(send, report({ text: 'ভিডিও নামছে না 😀' }));
  assert.equal(github.entries[0].title, 'ভিডিও নামছে না 😀');
});

test('refuses what is no feedback', async () => {
  const before = github.entries.length;
  const [exe] = await upload(Buffer.from('MZ this is a program'));
  for (const [body, status] of [
    [report({ files: [[exe]] }), 415],
    [report({ text: ' \n' }), 400],
    [report({ text: 'x'.repeat(5001) }), 400],
    [report({ kind: 'toString' }), 400],
    [report({ swath: '1](https://bad.org)' }), 400],
    [report({ windows: 'www.bad.org' }), 400],
    [report({ files: [[exe], [exe], [exe], [exe]] }), 400],
    [report({ files: [['../../swath']] }), 400],
    [report({ files: 'no' }), 400],
    ['null', 400],
    ['x'.repeat(100_001), 400],
  ]) {
    assert.equal((await post(send, body))[0], status, body.slice(0, 90));
  }
  assert.equal((await post(part, Buffer.alloc(4_000_001)))[0], 413);
  assert.equal((await post(part, ''))[0], 413);
  assert.equal(github.entries.length, before);
});

test('two reports at the same moment both arrive', async () => {
  const id = await upload(png.subarray(0, 100));
  github.races = 2;
  const before = github.files.size;
  assert.equal((await post(send, report({ files: [id] })))[0], 200);
  assert.deepEqual([github.races, github.files.size], [0, before + 1]);
});

test('leaves GitHub alone for as long as it asks', async () => {
  github.busy = true;
  assert.equal((await post(send, report()))[0], 502);
  github.busy = false;
  const before = github.asked;
  assert.equal((await post(send, report()))[0], 502);
  assert.equal(github.asked, before);
  await new Promise((done) => setTimeout(done, 1100));
  assert.equal((await post(send, report()))[0], 200);
});

test('a Mac says so', async () => {
  assert.equal((await post(send, report({ windows: undefined, macos: '15.5' })))[0], 200);
  assert.match(github.entries[0].body, /Sent with Swath 0\.1\.4 on macOS 15\.5\.$/);
  assert.equal((await post(send, report({ windows: undefined })))[0], 400);
});

test('the same report twice is one entry', async () => {
  const [again, before] = [report({ text: 'It broke\nagain' }), github.entries.length];
  const first = await post(send, again);
  assert.deepEqual(await post(send, again), first);
  assert.equal(github.entries.length, before + 1);
  assert.equal((await post(send, report({ text: 'It broke' })))[1].number, before + 2);
});

test('says nothing about what goes wrong inside', async () => {
  github.broken = true;
  assert.deepEqual(await post(send, report()), [502, { error: 'The server has a problem. Try again later.' }]);
  github.broken = false;
  assert.equal((await post(send, '{'))[0], 502);
});

test('one person or many cannot flood the page', async () => {
  for (let i = 0; i < 10; i += 1) assert.equal((await post(send, report(), '10.1.1.1'))[0], 200);
  assert.equal((await post(send, report(), '10.1.1.1'))[0], 429);
  while (github.entries.length < 30) assert.equal((await post(send, report()))[0], 200);
  assert.deepEqual(await post(send, report()), [429, { error: 'Many people write right now. Try again in an hour.' }]);
  github.entries.at(-1).created_at = new Date(Date.now() - 7_200_000).toISOString();
  assert.equal((await post(send, report()))[0], 200);
});
