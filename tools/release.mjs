// Makes a version of Swath ready for GitHub. Uploads nothing.
//   node tools/release.mjs key   makes the owner's key, once, and prints the half for app/src/update.rs
//   node tools/release.mjs       packs dist/Swath into release/ and signs it
import { execFileSync } from 'node:child_process';
import { createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

const root = join(import.meta.dirname, '..');
const read = (file) => readFileSync(join(root, file), 'utf8');
const KEY = process.env.SWATH_RELEASE_KEY ?? join(homedir(), '.swath-release', 'key.pem');

/** The public half as in update.rs: both numbers of the point, hexadecimal. */
function half(key) {
  const { x, y } = createPublicKey(key).export({ format: 'jwk' });
  return Buffer.concat([x, y].map((n) => Buffer.from(n, 'base64url'))).toString('hex');
}

if (process.argv[2] === 'key') {
  if (existsSync(KEY)) throw Error(`There is a key already: ${KEY}. Everybody's Swath trusts only that one.`);
  mkdirSync(join(KEY, '..'), { recursive: true });
  const { privateKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
  writeFileSync(KEY, privateKey.export({ type: 'pkcs8', format: 'pem' }), { flag: 'wx', mode: 0o600 });
  console.log(`The key is in ${KEY}. Keep a copy in a safe place and never upload it.`);
  console.log(`Without it no update reaches the people who have Swath.\n\nKEY in app/src/update.rs:\n${half(privateKey)}`);
  process.exit();
}

const version = read('Cargo.toml').match(/^version = "([^"]+)"/m)[1];
for (const file of ['chromium', 'firefox'].map((b) => `dist/Swath/extension/${b}/manifest.json`))
  if (JSON.parse(read(file)).version !== version) throw Error(`${file} has another version than Cargo.toml.`);
const says = execFileSync(join(root, 'dist/Swath/swath.exe'), ['--version'], { encoding: 'utf8' }).trim();
if (says !== version) throw Error(`dist/Swath/swath.exe is version ${says}. Run tools/dist.sh first.`);
const name = process.env.USERNAME;
for (const file of ['swath.exe', 'swath-host.exe'])
  if (readFileSync(join(root, 'dist/Swath', file)).includes(`\\Users\\${name}\\`)) throw Error(`${file} holds the name of this PC's user.`);

const key = createPrivateKey(readFileSync(KEY));
if (!process.env.SWATH_RELEASE_KEY && !read('app/src/update.rs').includes(half(key))) throw Error('KEY in app/src/update.rs belongs to another key.');
const out = join(root, 'release');
rmSync(out, { recursive: true, force: true });
mkdirSync(out);
const zip = join(out, `Swath-${version}.zip`);
// The tar of Windows writes zip files too. Only what belongs to a version, not what an update has left.
const parts = ['swath.exe', 'swath-host.exe', 'extension', 'START.md', 'LICENSES.txt'].map((p) => `Swath/${p}`);
execFileSync('C:/Windows/System32/tar.exe', ['-a', '-cf', zip, '-C', join(root, 'dist'), ...parts]);
const data = readFileSync(zip);
const signature = sign('sha256', data, { key, dsaEncoding: 'ieee-p1363' });
if (!verify('sha256', data, { key: createPublicKey(key), dsaEncoding: 'ieee-p1363' }, signature)) throw Error('The signature is wrong.');
writeFileSync(`${zip}.sig`, signature.toString('hex') + '\n');
console.log(`release/Swath-${version}.zip and .sig are ready.
At GitHub: "Draft a new release", tag v${version}, both files, and the news as a list with "- " in front of each line.`);
