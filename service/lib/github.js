// What the service does at GitHub, as two GitHub Apps of the owner. One may only write entries for Swath, the
// other only files into the private repository: a single one could also change the code of Swath and its
// releases. Their numbers and keys are in ENTRIES_APP, ENTRIES_KEY, FILES_APP and FILES_KEY, and stay here.
import { createSign } from 'node:crypto';

const OWNER = 'faisalsk0852';
const ENTRIES = `/repos/${OWNER}/swath/issues`;
/** Private, so only the owner sees what people attach. */
const FILES = `/repos/${OWNER}/swath-files`;

/** Until when GitHub wants to hear nothing. It shuts out apps that go on asking. */
let quiet = 0;

async function ask(path, token, { method = 'GET', body, accept = 'application/vnd.github+json' } = {}) {
  if (quiet > Date.now()) throw new Error('GitHub asked for a pause');
  const r = await fetch((process.env.GITHUB_API ?? 'https://api.github.com') + path, {
    method,
    headers: { accept, authorization: `Bearer ${token}`, 'user-agent': 'swath-feedback' },
    body: body && JSON.stringify(body),
    signal: AbortSignal.timeout(50_000),
  });
  if (r.status === 403 || r.status === 429) quiet = Date.now() + 1000 * (Number(r.headers.get('retry-after')) || 60);
  if (!r.ok) throw Object.assign(new Error(`GitHub says ${r.status} to ${method} ${path.split('?')[0]}`), { status: r.status });
  return r;
}

const passes = {};

/** GitHub gives a pass for an hour to whoever can sign with the key of the app. */
async function token(app) {
  if (passes[app]?.ends > Date.now() + 120_000) return passes[app].token;
  const now = Math.floor(Date.now() / 1000);
  const part = (o) => Buffer.from(JSON.stringify(o)).toString('base64url');
  const head = `${part({ alg: 'RS256', typ: 'JWT' })}.${part({ iat: now - 60, exp: now + 540, iss: process.env[`${app}_APP`] })}`;
  const key = process.env[`${app}_KEY`].replace(/\\n/g, '\n');
  const signed = `${head}.${createSign('RSA-SHA256').update(head).sign(key, 'base64url')}`;
  const { id } = await (await ask(`/users/${OWNER}/installation`, signed)).json();
  const given = await (await ask(`/app/installations/${id}/access_tokens`, signed, { method: 'POST' })).json();
  passes[app] = { token: given.token, ends: Date.parse(given.expires_at) };
  return given.token;
}

const files = async (path, options) => ask(FILES + path, await token('FILES'), options);
const entries = async (path, options) => ask(ENTRIES + path, await token('ENTRIES'), options);

/** Keeps a part of a file, outside of every folder until `putFile`. An empty repository takes none: it needs a first file. */
export async function putPart(bytes) {
  const body = { content: Buffer.from(bytes).toString('base64'), encoding: 'base64' };
  return (await (await files('/git/blobs', { method: 'POST', body })).json()).sha;
}

export async function getPart(id) {
  return Buffer.from(await (await files(`/git/blobs/${id}`, { accept: 'application/vnd.github.raw+json' })).arrayBuffer());
}

/** Returns the address of the file, which only the owner can open. */
export async function putFile(name, bytes) {
  const body = { message: 'Feedback', content: bytes.toString('base64') };
  for (let left = 4; ; left -= 1) {
    try {
      return (await (await files(`/contents/${name}`, { method: 'PUT', body })).json()).content.html_url;
    } catch (e) {
      // 409: another report put its file there at the same moment.
      if (e.status !== 409 || left === 0) throw e;
      await new Promise((done) => setTimeout(done, 500 + Math.random() * 1500));
    }
  }
}

export async function putEntry(title, body, label) {
  const made = await (await entries('', { method: 'POST', body: { title, body, labels: [label] } })).json();
  return { number: made.number, url: made.html_url };
}

/** The entries of the last hour, from all people together, at most `most`. */
export async function lastHour(most) {
  const last = await (await entries(`?state=all&sort=created&direction=desc&per_page=${most}`)).json();
  return last.filter((e) => Date.parse(e.created_at) > Date.now() - 3_600_000);
}
