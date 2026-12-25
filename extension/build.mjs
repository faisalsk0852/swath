// node extension/build.mjs: makes the two folders that people load into their browser.
// node extension/build.mjs firefox-sign: also makes sign/*.zip, the two files that Mozilla wants, see SIGNING.md.
import { execFileSync } from 'node:child_process';
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { crc32, deflateSync } from 'node:zlib';

const here = (path) => new URL(path, import.meta.url);

/** The mark: three rounded bars on a 16 unit square, dark ink on transparent. */
function icon(size) {
  const [INK, WIDTH, RADIUS, UNIT] = [[0x23, 0x24, 0x1f], 3.6, 1.2, size / 16];
  const bars = [[1, 7.5], [6.2, 14], [11.4, 5]]; // left edge, height; all stand on 15
  const rows = Buffer.alloc((size * 4 + 1) * size); // each row starts with filter 0
  for (let y = 0; y < size; y++)
    for (let x = 0; x < size; x++) {
      const [px, py] = [(x + 0.5) / UNIT, (y + 0.5) / UNIT];
      const cover = bars.map(([left, height]) => {
        const dx = Math.abs(px - left - WIDTH / 2) - WIDTH / 2 + RADIUS;
        const dy = Math.abs(py - 15 + height / 2) - height / 2 + RADIUS;
        const outside = Math.hypot(Math.max(dx, 0), Math.max(dy, 0)) + Math.min(Math.max(dx, dy), 0) - RADIUS;
        return Math.min(Math.max(0.5 - outside * UNIT, 0), 1);
      });
      rows.set([...INK, Math.round(255 * Math.max(...cover))], y * (size * 4 + 1) + 1 + x * 4);
    }
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    const [length, check] = [Buffer.alloc(4), Buffer.alloc(4)];
    length.writeUInt32BE(data.length);
    check.writeUInt32BE(crc32(body));
    return Buffer.concat([length, body, check]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(size, 0);
  header.writeUInt32BE(size, 4);
  header.set([8, 6], 8); // 8 bits, RGBA
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  return Buffer.concat([
    signature,
    chunk('IHDR', header),
    chunk('IDAT', deflateSync(rows)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

for (const target of ['chromium', 'firefox']) {
  rmSync(here(target), { recursive: true, force: true });
  mkdirSync(here(`${target}/icons`), { recursive: true });
  for (const file of ['background.js', 'alt.js', 'video.js']) cpSync(here(`src/${file}`), here(`${target}/${file}`));
  cpSync(here(`src/manifest.${target}.json`), here(`${target}/manifest.json`));
  for (const size of [16, 32, 48, 128]) writeFileSync(here(`${target}/icons/${size}.png`), icon(size));
}

if (process.argv[2] === 'firefox-sign') {
  const { version } = JSON.parse(readFileSync(here('src/manifest.firefox.json')));
  rmSync(here('sign'), { recursive: true, force: true });
  mkdirSync(here('sign'));
  // The tar of Windows writes zip files too.
  const zip = (name, folder, files) =>
    execFileSync('C:/Windows/System32/tar.exe', ['-a', '-cf', fileURLToPath(here(`sign/${name}.zip`)), '-C', fileURLToPath(here(folder)), ...files]);
  zip(`swath-firefox-${version}`, 'firefox', ['manifest.json', 'background.js', 'alt.js', 'video.js', 'icons']);
  zip(`swath-firefox-${version}-source`, '.', ['BUILD.md', 'build.mjs', 'src']);
}
