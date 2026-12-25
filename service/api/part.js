// One part of a picture or video. Vercel takes 4.5 MB in one request, so Swath sends 4 MB at a time.
import { No, answer, limit } from '../lib/check.js';
import { putPart } from '../lib/github.js';

const MOST = 4_000_000;

export function POST(request) {
  return answer(async () => {
    limit(request, 'part', 100);
    if (Number(request.headers.get('content-length')) > MOST) throw new No(413, 'The file is too big.');
    const bytes = await request.arrayBuffer();
    if (bytes.byteLength === 0 || bytes.byteLength > MOST) throw new No(413, 'The file is too big.');
    return { id: await putPart(bytes) };
  });
}
