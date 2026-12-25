// What people send is public in the end and comes from anybody, so nothing in it may do more than be read.

/** An answer that is no. The person reads `message` in Swath. */
export class No extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

/** Runs one request. What goes wrong inside stays in the log. */
export async function answer(work) {
  try {
    return Response.json(await work());
  } catch (e) {
    if (e instanceof No) return Response.json({ error: e.message }, { status: e.status });
    console.error(e.message);
    return Response.json({ error: 'The server has a problem. Try again later.' }, { status: 502 });
  }
}

const seen = new Map();

/** At most `most` requests of one kind in an hour from one address. */
// shortcut: each running copy of the service counts for itself, use Vercel's firewall when somebody gets around it.
export function limit(request, kind, most) {
  const who = `${kind} ${request.headers.get('x-real-ip') ?? ''}`;
  const since = Date.now() - 3_600_000;
  if (seen.size > 10_000) seen.clear();
  const times = (seen.get(who) ?? []).filter((t) => t > since);
  if (times.length >= most) throw new No(429, 'That was a lot at once. Try again in an hour.');
  seen.set(who, [...times, Date.now()]);
}

/** Without signs that nobody sees, such as those that turn the direction of a text around. */
const plain = (s) => s.replace(/\r\n?/g, '\n').replace(/[\p{Cc}\p{Cf}]/gu, (c) => (c === '\n' ? c : c === '\u200d' || c === '\u200c' ? c : ' ')).trim();

/** For Markdown: no pictures, no mentions of people, no links to entries elsewhere. */
export function safe(text) {
  // GitHub looks for @name, #12 and GH-12 after Markdown, where a backslash is gone already.
  const words = (s) => s.replace(/[\\`*_{}[\]()<>#+\-!|~&]/g, '\\$&').replace(/[@#]|gh\\-(?=\d)/gi, '$&\u200b');
  const parts = plain(text).split(/((?:(?:https?|ftp):\/\/|www\.)[^\s`]+)/i);
  return parts.map((p, i) => (i % 2 ? `\`${p}\`` : words(p))).join('').replace(/^/gm, '> ');
}

export function title(text) {
  const line = plain(text).split('\n')[0].replace(/\s+/g, ' ');
  const cut = [...line].slice(0, 80).join('');
  return cut === line ? line : `${cut.replace(/\s\S*$/, '')}…`;
}

/** What a picture or video is by its first bytes, whatever its name says. */
export function ending(b) {
  const at = (from, text) => b.subarray(from, from + text.length).equals(Buffer.from(text, 'latin1'));
  if (at(0, '\x89PNG\r\n\x1a\n')) return 'png';
  if (at(0, '\xff\xd8\xff')) return 'jpg';
  if (at(0, 'GIF8')) return 'gif';
  if (at(0, 'RIFF') && at(8, 'WEBP')) return 'webp';
  if (at(4, 'ftyp')) return at(8, 'qt') ? 'mov' : 'mp4';
  if (at(0, '\x1a\x45\xdf\xa3')) return 'webm';
  return null;
}
