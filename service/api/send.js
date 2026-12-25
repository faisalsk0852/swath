// A problem or an idea, written in Swath. It becomes a public entry at GitHub; its files stay private.
import { randomBytes } from 'node:crypto';
import { No, answer, ending, limit, safe, title } from '../lib/check.js';
import { getPart, lastHour, putEntry, putFile } from '../lib/github.js';

const TEXT = 5000;
const FILES = 3;
const SIZE = 25_000_000;
const PARTS = 7;
const LABEL = { problem: 'bug', idea: 'enhancement' };

const isText = (s, most) => typeof s === 'string' && s.trim() !== '' && [...s].length <= most;

export function POST(request) {
  return answer(async () => {
    limit(request, 'send', 10);
    const body = await request.text();
    const r = body.length <= 100_000 ? JSON.parse(body) : null;
    const files = r?.files ?? [];
    const good =
      Object.hasOwn(LABEL, r?.kind) &&
      isText(r.text, TEXT) &&
      [r.swath, r.windows ?? r.macos].every((v) => /^[\d.]{1,40}$/.test(v)) &&
      Array.isArray(files) &&
      files.length <= FILES &&
      files.every((f) => Array.isArray(f) && f.length > 0 && f.length <= PARTS && f.every((id) => /^[0-9a-f]{40}$/.test(id)));
    if (!good) throw new No(400, 'Swath sent something that the server does not know. Look for an update.');
    const [head, words, last] = [title(r.text), `${safe(r.text)}\n\n`, await lastHour(30)];
    // The answer to the first try got lost, so the person has pressed "Try again".
    const same = last.find((e) => e.title === head && e.body?.startsWith(words));
    if (same) return { number: same.number, url: same.html_url };
    if (last.length === 30) throw new No(429, 'Many people write right now. Try again in an hour.');

    const whole = [];
    for (const parts of files) {
      const bytes = Buffer.concat(await Promise.all(parts.map(getPart)));
      const kind = ending(bytes);
      if (!kind) throw new No(415, 'Only pictures and videos can go along.');
      if (bytes.length > SIZE) throw new No(413, 'The file is too big.');
      whole.push([kind, bytes]);
    }
    const folder = `${new Date().toISOString().slice(0, 10)}-${randomBytes(6).toString('hex')}`;
    const links = [];
    for (const [i, [kind, bytes]] of whole.entries()) {
      const name = `${i + 1}.${kind}`;
      links.push(`[${name}](${await putFile(`${folder}/${name}`, bytes)})`);
    }
    const seen = links.length > 0 ? `Files, which only the owner can open: ${links.join(', ')}\n\n` : '';
    return putEntry(head, `${words}${seen}Sent with Swath ${r.swath} on ${r.windows ? `Windows ${r.windows}` : `macOS ${r.macos}`}.`, LABEL[r.kind]);
  });
}
