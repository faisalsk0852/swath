// Makes a version of Swath ready for GitHub. Uploads nothing.
//   node tools/release.mjs key   makes the owner's key, once, and prints the half for app/src/update.rs
//   node tools/release.mjs       packs dist/Swath into release/ and signs it, and the Mac's files when they are in dist/
import { execFileSync } from 'node:child_process';
import { createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';

const root = join(import.meta.dirname, '..');
const read = (file) => readFileSync(join(root, file), 'utf8');
const KEY = process.env.SWATH_RELEASE_KEY ?? join(homedir(), '.swath-release', 'key.pem');

/** The public half as in update.rs: both numbers of the point, hexadecimal. */
function half(key) {
  const { x, y } = createPublicKey(key).export({ format: 'jwk' });
  return Buffer.concat([x, y].map((n) => Buffer.from(n, 'base64url'))).toString('hex');
}

/** Writes the signature beside a file. */
function seal(file) {
  const data = readFileSync(file);
  const signature = sign('sha256', data, { key, dsaEncoding: 'ieee-p1363' });
  if (!verify('sha256', data, { key: createPublicKey(key), dsaEncoding: 'ieee-p1363' }, signature)) throw Error('The signature is wrong.');
  writeFileSync(`${file}.sig`, signature.toString('hex') + '\n');
}

if (process.argv[2] === 'key') {
  if (existsSync(KEY)) throw Error(`There is a key already: ${KEY}. Everybody's Swath trusts only that one.`);
  mkdirSync(join(KEY, '..'), { recursive: true });
  const { privateKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
  writeFileSync(KEY, privateKey.export({ type: 'pkcs8', format: 'pem' }), { flag: 'wx', mode: 0o600 });
  console.log(`The key is in ${KEY}. Keep a copy in a safe place and never upload it.`);
  console.log(`Without it no update reaches the people who have Swath.\n\nKEY in app/src/update.rs, and key in tools/mac/install.sh:\n${half(privateKey)}`);
  process.exit();
}

/** The extension keeps its number while nothing in it changes, so that Mozilla need not sign it again. */
const fits = (manifest) => JSON.parse(manifest).version.localeCompare(version, 'en', { numeric: true }) <= 0;
const version = read('Cargo.toml').match(/^version = "([^"]+)"/m)[1];
for (const file of ['chromium', 'firefox'].map((b) => `dist/Swath/extension/${b}/manifest.json`))
  if (!fits(read(file))) throw Error(`${file} has a newer version than Cargo.toml.`);
const says = execFileSync(join(root, 'dist/Swath/swath.exe'), ['--version'], { encoding: 'utf8' }).trim();
if (says !== version) throw Error(`dist/Swath/swath.exe is version ${says}. Run tools/dist.sh first.`);
const name = process.env.USERNAME;
const SETUP = 'target/release/swath-setup.exe';
for (const file of ['dist/Swath/swath.exe', 'dist/Swath/swath-host.exe', SETUP])
  if (readFileSync(join(root, file)).includes(`\\Users\\${name}\\`)) throw Error(`${file} holds the name of this PC's user.`);

const key = createPrivateKey(readFileSync(KEY));
if (!process.env.SWATH_RELEASE_KEY && !read('app/src/update.rs').includes(half(key))) throw Error('KEY in app/src/update.rs belongs to another key.');
const out = join(root, 'release');
rmSync(out, { recursive: true, force: true });
mkdirSync(out);
const zip = join(out, `Swath-${version}.zip`);
// The tar of Windows writes zip files too. Only what belongs to a version, not what an update has left.
const parts = ['swath.exe', 'swath-host.exe', 'extension', 'START.md', 'LICENSES.txt'].map((p) => `Swath/${p}`);
execFileSync('C:/Windows/System32/tar.exe', ['-a', '-cf', zip, '-C', join(root, 'dist'), ...parts]);
seal(zip);

// The same parts behind the setup program, which setup/src/install.rs reads.
const inSwath = join(root, 'dist/Swath');
const files = parts.map((p) => p.slice('Swath/'.length)).flatMap((p) => (p !== 'extension' ? p : readdirSync(join(inSwath, p), { recursive: true, withFileTypes: true }).filter((e) => e.isFile()).map((e) => join(e.parentPath, e.name).slice(inSwath.length + 1).replaceAll('\\', '/'))));
const block = (data) => [Buffer.from(new Uint32Array([data.length]).buffer), data];
const packed = deflateSync(Buffer.concat(files.flatMap((f) => [...block(Buffer.from(f)), ...block(readFileSync(join(inSwath, f)))])), { level: 9 });
const setup = `Swath-${version}-setup.exe`;
writeFileSync(join(out, setup), Buffer.concat([readFileSync(join(root, SETUP)), packed, Buffer.from(new BigUint64Array([BigInt(packed.length)]).buffer), Buffer.from('SWATHPK1')]));

// Built on a Mac, see tools/mac/bundle.sh and dmg.sh. Only the zip needs a signature: updates and install.sh load it.
const [mac, dmg] = [`Swath-${version}-mac.zip`, `Swath-${version}.dmg`];
const forMac = existsSync(join(root, 'dist', mac));
if (forMac) {
  const inside = (path) => execFileSync('C:/Windows/System32/tar.exe', ['-xOf', join(root, 'dist', mac), `Swath.app/Contents/${path}`], { encoding: 'utf8' });
  if (!inside('Info.plist').includes(`<string>${version}</string>`)) throw Error(`dist/${mac} holds another version.`);
  for (const b of ['chromium', 'firefox'])
    if (!fits(inside(`Resources/extension/${b}/manifest.json`))) throw Error(`The extension for ${b} in dist/${mac} has a newer version.`);
  if (!process.env.SWATH_RELEASE_KEY && !read('tools/mac/install.sh').includes(`key='${half(key)}'`)) throw Error('key in tools/mac/install.sh belongs to another key.');
  copyFileSync(join(root, 'dist', mac), join(out, mac));
  seal(join(out, mac));
  if (existsSync(join(root, 'dist', dmg))) copyFileSync(join(root, 'dist', dmg), join(out, dmg));
}
console.log(`release/Swath-${version}.zip and .sig, and ${setup}, are ready${forMac ? ', and the files for the Mac' : ''}.
At GitHub: "Draft a new release", tag v${version}, all files in release/, and the news as a list with "- " in front of each line.`);
