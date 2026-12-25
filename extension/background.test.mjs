// node --test extension/background.test.mjs
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');
const { version: VERSION } = JSON.parse(read('src/manifest.chromium.json'));
const tick = (ms) => new Promise((done) => setTimeout(done, ms));

/** background.js in a pretend browser. `app` answers messages; time runs 100 times faster. */
function load(app, { firefox = false, greeted = Date.now(), version = VERSION, stored = {} } = {}) {
  const on = {}; // listeners by event name
  const event = (name) => ({ addListener: (f) => (on[name] = f) });
  // Every listener that asks for this kind of request hears of it.
  const requests = (name) => ({
    addListener: (f, { types }, extra) => {
      const before = on[name];
      on[name] = (d) => {
        const others = before?.(d);
        return types.includes(d.type) ? f(d) : others;
      };
      if (extra.includes('blocking')) on.received = f;
    },
  });
  const log = [];
  const session = { greeted };
  const act = (name) => async (x) => void log.push([name, typeof x === 'object' ? { ...x } : x]);
  const api = {
    runtime: {
      onMessage: event('message'),
      onInstalled: event('installed'),
      onStartup: event('startup'),
      getManifest: () => ({ version }),
      reload: () => void log.push('reload'),
      sendNativeMessage: async (_host, m) => (log.push(['tell', Object.keys(m)[0]]), app(m)),
    },
    storage: {
      local: { get: async () => ({ ...stored }), set: async (x) => void Object.assign(stored, x) },
      session: {
        get: async (key) => structuredClone({ [key]: session[key] }),
        set: async (x) => void Object.assign(session, structuredClone(x)),
        remove: async (keys) => void [keys].flat().forEach((k) => delete session[k]),
      },
    },
    webRequest: {
      onSendHeaders: requests('sent'),
      onHeadersReceived: requests('noted'),
    },
    downloads: { cancel: act('cancel'), erase: act('erase'), download: act('download') },
    contextMenus: { create() {}, onClicked: event('menu') },
    scripting: { executeScript: act('inject') },
    tabs: { query: async () => [{ id: 5 }], get: async () => ({ openerTabId: 1 }), remove: act('close tab'), onRemoved: event('tab closed') },
    // For https://files.example.com
    cookies: {
      getAll: async () => [
        { name: 'own', value: '1', domain: 'files.example.com', hostOnly: true },
        { name: 'site', value: '2', domain: '.example.com', hostOnly: false },
      ],
    },
  };
  if (!firefox) api.downloads.onDeterminingFilename = event('naming');
  const context = vm.createContext({
    chrome: api,
    navigator: { userAgent: 'Mozilla/5.0 Chrome/150 Edg/150' },
    Audio: class { canPlayType = (t) => (t === 'video/mp4' ? 'maybe' : ''); },
    setTimeout: (f, ms) => setTimeout(f, ms / 100),
    URL,
    atob,
  });
  vm.runInContext(read('src/background.js'), context);
  return { on, log, stored, session, context };
}

const url = 'https://files.example.com/a.zip';
const headers = [{ name: 'User-Agent', value: 'UA' }, { name: 'Cookie', value: 's=1' }];
const send = (b, more = {}) => b.on.sent({ url, requestId: '1', type: 'main_frame', method: 'GET', requestHeaders: headers, ...more });

/** One download in Chrome: what the browser saw happen, in order. */
async function chromeRun(app, { item = {}, request, before } = {}) {
  const b = load(app);
  before?.(b);
  if (request !== null) send(b, request);
  const held = b.on.naming(
    { id: 5, url, finalUrl: url, filename: 'C:\\x\\a.zip', totalBytes: 5e6, mime: 'application/zip', ...item },
    () => b.log.push('go on'),
  );
  await tick(200);
  return { held: !!held, log: b.log, ...b };
}

const DONE = [['tell', 'Offer'], ['cancel', 5], 'go on', ['erase', { id: 5 }]];

test('accepted: cancelled, let go and erased', async () => {
  let offered;
  const { log } = await chromeRun((m) => ((offered = m.Offer), { Accepted: { id: 0 } }));
  assert.deepEqual(log, DONE);
  assert.equal(offered.cookies, 's=1');
  assert.equal(offered.file_name, 'a.zip');
  assert.equal(offered.browser, 'edge');
});

test('cookies: hidden headers, only what the site of the page shares', async () => {
  let offered;
  const app = (m) => ((offered = m.Offer), { Accepted: { id: 1 } });
  const cookies = async (initiator) => {
    const request = { requestHeaders: [], initiator };
    const { log } = await chromeRun(app, { request, item: { referrer: 'https://example.com/p' } });
    assert.deepEqual(log, DONE);
    assert.equal(offered.referrer, 'https://example.com/p');
    assert.match(offered.user_agent, /Edg/);
    return offered.cookies;
  };
  assert.equal(await cookies('https://files.example.com'), 'own=1; site=2');
  assert.equal(await cookies('https://www.example.com'), 'site=2', 'the same site shares it');
  for (const other of ['https://example.org', 'https://notexample.com', 'https://a.files.example.com.evil.net', 'null', undefined])
    assert.equal(await cookies(other), undefined, String(other));
});

test('every other answer lets the browser finish, exactly once', async () => {
  const answers = {
    refused: () => 'Refused',
    nonsense: () => null,
    'no host': () => Promise.reject(new Error('native messaging host not found')),
    'no answer': () => new Promise(() => {}),
  };
  for (const [name, app] of Object.entries(answers)) {
    const { log, held } = await chromeRun(app);
    assert.ok(held, name);
    assert.deepEqual(log, [['tell', 'Offer'], 'go on'], name);
  }
});

test('a failing cancel still lets the download go', async () => {
  const { log } = await chromeRun(() => ({ Accepted: { id: 1 } }), {
    before: (b) => (b.context.chrome.downloads.cancel = async () => { throw new Error('gone'); }),
  }).catch((e) => assert.fail(e));
  assert.equal(log.at(-1), 'go on');
});

test('left to the browser without holding it', async () => {
  const cases = {
    post: { request: { method: 'POST' } },
    'nothing remembered': { request: null },
    'another extension': { item: { byExtensionId: 'x' } },
    blob: { item: { finalUrl: 'blob:https://example.com/1' } },
    data: { item: { finalUrl: 'data:text/plain,hi' } },
    alt: { before: (b) => b.on.message('alt') },
  };
  for (const [name, options] of Object.entries(cases)) {
    const { held, log } = await chromeRun(() => ({ Accepted: { id: 1 } }), options);
    assert.ok(!held, name);
    assert.deepEqual(log, [], name);
  }
});

test('settings are applied early, and asked again before a no', async () => {
  const rules = { catch: false, min_bytes: 0, skip_sites: [] };
  const off = (b) => (b.stored.rules = rules);
  const still = await chromeRun(() => ({ Rules: rules }), { before: off });
  assert.deepEqual(still.log, [['tell', 'Hello'], 'go on']);
  const now = { ...rules, catch: true };
  const on = await chromeRun((m) => (m.Hello ? { Rules: now } : { Accepted: { id: 1 } }), { before: off });
  assert.deepEqual(on.log, [['tell', 'Hello'], ...DONE]);
  assert.deepEqual(on.stored.rules, now);
  const closed = await chromeRun(() => Promise.reject(new Error('no app')), { before: off });
  assert.deepEqual(closed.log, [['tell', 'Hello'], 'go on']);
});

test('ruledOut', () => {
  const { ruledOut } = load().context;
  const rules = { catch: true, min_bytes: 1000, skip_sites: ['Example.org'] };
  const out = (address, size, more) => ruledOut(address, size, { ...rules, ...more });
  assert.ok(!out(url, 1000));
  assert.ok(!out(url, undefined), 'unknown size is offered');
  assert.ok(out(url, 999));
  assert.ok(out(url, 5000, { catch: false }));
  assert.ok(out('https://example.org/a', 5000) && out('https://cdn.example.org/a', 5000));
  assert.ok(!out('https://notexample.org/a', 5000));
});

test('Firefox: isFile', () => {
  const { isFile } = load(undefined, { firefox: true }).context;
  const file = (type, disposition, status = 200) =>
    isFile(status, (name) => ({ 'content-type': type, 'content-disposition': disposition })[name]);
  for (const type of ['application/zip', 'application/octet-stream', 'video/x-matroska', 'APPLICATION/X-ISO9660-IMAGE'])
    assert.ok(file(type), type);
  assert.ok(file('text/html', 'attachment; filename=a.html') && file('application/pdf', 'Attachment'));
  for (const type of ['text/html; charset=utf-8', 'application/pdf', 'application/json', 'application/xhtml+xml',
    'image/png', 'video/mp4', 'application/x-xpinstall', undefined])
    assert.ok(!file(type), type);
  assert.ok(!file('application/zip', 'attachment', 404) && !file('application/zip', undefined, 302));
});

test('Firefox: cancels only after the app has accepted', async () => {
  const run = async (app, more, responseHeaders = [{ name: 'Content-Type', value: 'application/zip' }]) => {
    const b = load(app, { firefox: true });
    send(b, more);
    const reply = await b.on.received({ requestId: '1', url, statusCode: 200, tabId: 3, responseHeaders });
    assert.equal(b.log.some(([what]) => what === 'close tab'), !!reply?.cancel);
    return reply?.cancel ?? false;
  };
  const yes = () => ({ Accepted: { id: 1 } });
  assert.equal(await run(yes), true);
  assert.equal(await run(() => 'Refused'), false);
  assert.equal(await run(() => new Promise(() => {})), false);
  assert.equal(await run(() => Promise.reject(new Error('no host'))), false);
  assert.equal(await run(yes, { method: 'POST' }), false);
  assert.equal(await run(yes, {}, [{ name: 'content-type', value: 'text/html' }]), false);
});

test('menu: offers the link, or lets the browser download it', async () => {
  const click = { linkUrl: url, pageUrl: 'https://www.example.com/page?q=1#top' };
  let offered;
  const good = load((m) => ((offered = m.Offer), { Accepted: { id: 1 } }));
  await good.on.menu(click, {});
  assert.deepEqual(good.log, [['tell', 'Offer']]);
  assert.equal(offered.cookies, 'site=2');
  assert.equal(offered.referrer, 'https://www.example.com/');
  await good.on.menu({ ...click, pageUrl: 'https://evil.net/' }, {});
  assert.equal(offered.cookies, undefined, 'never those of another site');
  const bad = load(() => Promise.reject(new Error('no host')));
  await bad.on.menu(click, {});
  assert.deepEqual(bad.log.at(-1), ['download', { url }]);
});

// ---- Videos

const FRAME = 'https://player.example.net/embed?v=1';
const sender = (more) => ({ frameId: 2, url: FRAME, tab: { id: 9, url: 'https://www.example.com/film', title: 'Harbour at dawn' }, ...more });
const ask = (b, message, from = sender()) => new Promise((done) => b.on.message(message, from, done));
const list = (b, address, more = {}) =>
  got(b, { url: address, type: 'xmlhttprequest', ...more });
/** A request of a page and its answer. */
let requests = 0;
const got = async (b, more) => {
  const d = { requestId: `r${++requests}`, method: 'GET', tabId: 9, frameId: 2, statusCode: 200, requestHeaders: headers, responseHeaders: [], ...more };
  await b.on.sent(d);
  await b.on.noted(d);
};
const type = (value) => ({ responseHeaders: [{ name: 'Content-Type', value }] });
const RULES = { catch: false, min_bytes: 1e9, skip_sites: [], video_button: true };

test('videos: the own file, or the lists of that frame since the page began', async () => {
  const b = load(() => ({ Rules: RULES }));
  const from = Date.now();
  await list(b, 'https://cdn.example.net/old.m3u8');
  await tick(20);
  const since = Date.now();
  await list(b, 'https://cdn.example.net/master.m3u8?t=1');
  await list(b, 'https://cdn.example.net/live?id=3', type('application/vnd.apple.mpegURL; charset=utf-8'));
  await list(b, 'https://cdn.example.net/x.mpd', { frameId: 0 });
  await list(b, 'https://cdn.example.net/x.mpd', { tabId: 1 });
  await list(b, 'https://cdn.example.net/gone.m3u8', { statusCode: 404 });
  await list(b, 'https://cdn.example.net/piece.ts', type('video/mp2t'));
  const newest = ['https://cdn.example.net/live?id=3', 'https://cdn.example.net/master.m3u8?t=1'];
  assert.deepEqual([...(await ask(b, { video: '', since }))], newest);
  assert.equal((await ask(b, { video: '', since: from })).length, 3);
  assert.deepEqual([...(await ask(b, { video: url, since }))], [url]);
  await list(b, newest[1]);
  assert.equal((await ask(b, { video: '', since }))[0], newest[1], 'loaded again is newest, and there once');
  for (let i = 0; i < 300; i++) await list(b, `https://cdn.example.net/${i}.m3u8`, { tabId: 1 });
  assert.equal((await ask(b, { video: '', since })).length, 2, 'another tab cannot push them out');
  assert.equal(b.session.lists1.length, 100, 'bounded');
  b.on['tab closed'](1);
  await tick(5);
  assert.equal(b.session.lists1, undefined);
  await list(b, 'https://cdn.example.net/ours.m3u8#swath');
  assert.equal((await ask(b, { video: '', since })).length, 2, 'what the button itself reads does not count');
});

test('videos: picture and sound in slices, without a list, as on Facebook', async () => {
  let offered;
  const b = load((m) => ((offered = m.Offer), m.Hello ? { Rules: RULES } : { Accepted: { id: 1 } }));
  const link = (id, seconds, tag, bitrate) =>
    `https://video.example.net/v.mp4?a=1&efg=${encodeURIComponent(btoa(JSON.stringify({ xpv_asset_id: id, duration_s: seconds, vencode_tag: tag, bitrate })))}&oe=2`;
  const [small, large, sound] = [link(7, 144, 'dash_vp9', 300), link(7, 144, 'dash_av1', 600), link(7, 144, 'dash_audio', 60)];
  const since = Date.now();
  const ask1 = (length) => ask(b, { video: '', since, length });
  await list(b, small + '&bytestart=0&byteend=9', type('video/mp4'));
  assert.equal((await ask1(144.2)).length, 0, 'no sound yet');
  await list(b, sound + '&bytestart=0&byteend=9', type('video/mp4'));
  await list(b, small.replace('v.mp4', 'mirror.mp4') + '&bytestart=0&byteend=9', type('video/mp4'));
  await list(b, small + '&bytestart=10&byteend=99', type('video/mp4'));
  assert.deepEqual([...(await ask1(144.2))], ['tracks:7']);
  assert.equal((await ask1(150)).length, 0, 'another video');
  assert.equal(await ask(b, { offer: 'tracks:7', since, height: 720 }), 'accepted');
  assert.equal(offered.url, small);
  assert.equal(offered.user_agent, 'UA');
  assert.match(offered.list, /mediaPresentationDuration="PT144S"/);
  assert.ok(offered.list.includes(`<Representation bandwidth="300" height="720"><BaseURL>${small.replaceAll('&', '&amp;')}</BaseURL>`));
  await list(b, large + '&bytestart=0&byteend=9', type('video/mp4'));
  await ask(b, { offer: 'tracks:7', since, height: 720 });
  assert.ok(!offered.list.includes('height') && offered.list.split('<Representation').length === 4, 'three files');
  await list(b, link(8, 144, 'dash_vp9', 300) + '&bytestart=0&byteend=9', type('video/mp4'));
  assert.equal((await ask1(144.2)).length, 0, 'two videos of that length: nobody knows which');
});

test('videos: no button where it may not be', async () => {
  const answer = async (rules, from, video = url) =>
    (await ask(load(() => ({ Rules: { ...RULES, ...rules } })), { video, since: 0 }, sender(from))).length > 0;
  assert.ok(await answer({}));
  assert.ok(!(await answer({ video_button: false })));
  assert.ok(!(await answer({ skip_sites: ['example.com'] })));
  assert.ok(!(await answer({ skip_sites: ['Example.net'] })));
  for (const host of ['www.youtube.com', 'www.youtube-nocookie.com', 'youtu.be', 'm.youtube.com.'])
    assert.ok(!(await answer({}, { url: `https://${host}/embed/x` })), host);
  assert.ok(!(await answer({}, {}, 'https://r1.googlevideo.com/videoplayback')));
  assert.ok(await answer({}, { url: 'https://notyoutube.com/' }));
  const stopped = load(() => Promise.reject(new Error('no app')));
  assert.equal((await ask(stopped, { video: url, since: 0 })).length, 1, 'known settings count while the app is closed');
});

test('videos: what is offered, and what the button hears', async () => {
  let offered;
  const good = load((m) => ((offered = m.Offer), { Accepted: { id: 1 } }));
  const since = Date.now();
  await list(good, 'https://cdn.example.net/m.m3u8');
  assert.equal(await ask(good, { offer: 'https://cdn.example.net/m.m3u8', since }), 'accepted');
  const { until, ...rest } = offered;
  assert.deepEqual(rest, {
    url: 'https://cdn.example.net/m.m3u8',
    referrer: undefined, // as the browser sent it: without one
    user_agent: 'UA',
    cookies: 's=1',
    file_name: 'Harbour at dawn',
    video: true,
    list: undefined, // the site has one
  });
  const reply = (app) => ask(load(app), { offer: url, since: 0 });
  assert.equal(await reply(() => 'Refused'), 'refused');
  assert.equal(await reply(() => Promise.reject(new Error('no host'))), 'missing');
  assert.equal(await reply(() => new Promise(() => {})), 'missing');
});

/** video.js without a page, for its pure parts. */
function loadVideo(fetch) {
  const context = vm.createContext({ chrome: {}, window: {}, top: {}, addEventListener() {}, document: { addEventListener() {} }, URL, fetch, AbortSignal, MediaStream: class {} });
  vm.runInContext(read('src/video.js'), context);
  return context;
}

test('pick: the master list of the video that plays', () => {
  const { pick } = loadVideo();
  const at = (name, ...lines) => ({ url: `https://cdn.example.net/${name}`, text: lines.join('\n') });
  const master = (name, ...qualities) => at(name, '#EXTM3U', ...qualities.flatMap((q) => ['#EXT-X-STREAM-INF:BANDWIDTH=1', q]));
  const pieces = (name, ...lengths) => at(name, '#EXTM3U', ...lengths.flatMap((l) => [`#EXTINF:${l},`, 'x.ts']));
  const film = [pieces('film/hi.m3u8', 10, 10, 2.5), master('film/m.m3u8', 'lo.m3u8', '/film/hi.m3u8')];
  const advert = [pieces('ad/a.m3u8', 6), master('ad/m.m3u8', 'https://cdn.example.net/ad/a.m3u8')];
  const best = (lists, length) => pick(lists, length)?.replace('https://cdn.example.net/', '');
  assert.equal(best(film, 22.4), 'film/m.m3u8');
  assert.equal(best([...advert, ...film], 22.4), 'film/m.m3u8', 'not the newest, but the one that plays');
  assert.equal(best([...advert, ...film], 6), 'ad/m.m3u8');
  assert.equal(best([film[0]], 22.4), 'film/hi.m3u8', 'a list without a master');
  const close = [pieces('next.m3u8', 23.4), ...film];
  assert.equal(best(close, 22.5), 'film/m.m3u8', 'the closest one');
  const sound = master('film/s.m3u8', 'lo.m3u8');
  sound.text += '\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",URI="en.m3u8"';
  assert.equal(best([pieces('film/en.m3u8', 22.5), sound], 22.5), 'film/s.m3u8', 'the sound of a film');
  const dash = at('a.mpd', '<?xml version="1.0"?><MPD maxSegmentDuration="PT4S" mediaPresentationDuration="PT1H2M3.5S">');
  assert.equal(best([...advert, dash], 3723.5), 'a.mpd');
  assert.equal(best([at('b.mpd', '<MPD minBufferTime="PT2S"><Period id="1" duration="PT12S">')], 12), 'b.mpd');
});

test('pick: no choice of another video when nothing has its length', () => {
  const { pick } = loadVideo();
  const one = { url: 'https://x.example/1.m3u8', text: '#EXTM3U\n#EXTINF:30,\na.ts' };
  const master = { url: 'https://x.example/m.m3u8', text: '#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n1.m3u8' };
  for (const length of [12, 1.5, NaN, Infinity]) assert.equal(pick([one, master], length), undefined, String(length));
  assert.equal(pick([{ url: one.url, text: '' }], 30), undefined, 'could not be read');
  assert.equal(pick([], 30), undefined);
});

test('pick: nothing when the list that fits may be the sound of one that cannot be read again', () => {
  const { pick } = loadVideo();
  const sound = { url: 'https://x.example/sound.m3u8', text: '#EXTM3U\n#EXTINF:30,\na.ts' };
  const picture = { url: 'https://x.example/picture.m3u8', text: '#EXTM3U\n#EXTINF:30,\nv.ts' };
  const master = { url: 'https://x.example/m.m3u8', text: '' };
  assert.equal(pick([sound, picture, master], 30), undefined);
  const tags = '#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",URI="sound.m3u8"\n#EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO="a"\npicture.m3u8';
  const other = { url: 'https://x.example/other.m3u8', text: '' };
  assert.equal(pick([sound, picture, { ...master, text: tags }, other], 30), master.url, 'its own master is there');
});

/** One click by a person on the button, which Chrome calls not visible; what comes of it. */
async function clickButton({ framed, opened = [] }) {
  const sent = [];
  let gone = false;
  const known = {}; // a layer that was open before the button
  const page = {};
  const context = vm.createContext({
    chrome: { runtime: { sendMessage: async (m) => (sent.push(m), m.offer ? 'accepted' : ['https://x.example/a.mp4']) } },
    window: page,
    top: framed ? {} : page,
    MediaStream: class {},
    IntersectionObserverEntry: class { get isVisible() { return false; } },
    addEventListener() {},
    removeEventListener() {},
    document: { addEventListener() {}, querySelectorAll: (what) => (what === '*' ? [] : [known, ...opened]) },
    setTimeout: () => 0,
    clearTimeout() {},
    given: {
      ui: { clear: false, below: new WeakSet([known]), button: {}, label: {}, host: { matches: () => true, remove: () => (gone = true) } },
      video: { currentSrc: 'https://x.example/a.mp4', getBoundingClientRect: () => ({ width: 640, height: 360 }) },
    },
  });
  vm.runInContext(read('src/video.js'), context);
  await vm.runInContext('({ ui, video } = given); download({ isTrusted: true })', context);
  return { offered: sent.some((m) => m.offer), gone };
}

test('click: a frame that the page shrinks or tints is no cover, a layer that opened above the button is', async () => {
  assert.deepEqual(await clickButton({ framed: true }), { offered: true, gone: true });
  assert.deepEqual(await clickButton({ framed: true, opened: [{}] }), { offered: false, gone: true });
  assert.deepEqual(await clickButton({ framed: false }), { offered: false, gone: false }, 'there Chrome is right');
});

test('source: a player that works in the background is no camera, and nothing for protected videos', () => {
  const context = loadVideo();
  const of = (v) => context.source({ getBoundingClientRect: () => ({ width: 640, height: 360 }), currentSrc: '', ...v });
  assert.equal(of({}), '');
  assert.equal(of({ mediaKeys: {} }), undefined, 'protected, as on Vimeo');
  assert.equal(of({ srcObject: {} }), '', 'Twitch hands over a MediaSource');
  assert.equal(of({ srcObject: new context.MediaStream() }), undefined, 'a camera');
  const v = { getBoundingClientRect: () => ({ width: 640, height: 360 }), currentSrc: '' };
  context.v = v;
  vm.runInContext('locked.add(v)', context);
  assert.equal(context.source(v), undefined, 'protected, as it turned out');
});

test('tabs that were open before: the scripts come, and so do the lists of that time', async () => {
  const b = load(() => ({ Rules: RULES }));
  const early = 'https://cdn.example.net/early.m3u8';
  await list(b, 'https://cdn.example.net/new.m3u8');
  const found = await ask(b, { video: '', since: 0, lists: [early, 'https://cdn.example.net/new.m3u8'] });
  assert.deepEqual([...found], ['https://cdn.example.net/new.m3u8', early]);
  await b.on.installed({ reason: 'install' });
  await b.on.installed({ reason: 'update' });
  const into = b.log.filter(([what]) => what === 'inject').map(([, x]) => [x.target.tabId, ...x.files]);
  assert.deepEqual(into, [[5, 'alt.js', 'video.js']]);
});

test('choose: reads the lists, also when there is only one, and what is in a master', async () => {
  const files = {
    '/1.m3u8': '#EXTM3U\n#EXTINF:30,\na.ts',
    '/m.m3u8': '#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nhidden',
    '/hidden': '#EXTM3U\n#EXTINF:12,\na.ts',
  };
  const read = [];
  const { choose } = loadVideo(async (u) => {
    read.push(u);
    const text = files[new URL(u).pathname];
    return { ok: !!text, text: async () => text };
  });
  const all = ['https://x.example/1.m3u8', 'https://x.example/m.m3u8'];
  assert.equal(await choose([all[0]], 12), undefined);
  assert.equal(await choose([all[0]], 30), all[0]);
  assert.equal(await choose(all, 12), all[1]);
  assert.equal(await choose(all, 50), undefined);
  assert.ok(read.every((u) => u.endsWith('#swath')), 'marked as our own');

  const strict = loadVideo(async (_u, { credentials }) => {
    if (credentials !== 'include') throw new TypeError('Failed to fetch');
    return { ok: true, text: async () => files['/1.m3u8'] };
  });
  assert.equal(await strict.choose([all[0]], 30), all[0], 'a list that needs the sign-in');
});

test('the app knows this extension by the ID that follows from the key', () => {
  const { key } = JSON.parse(read('src/manifest.chromium.json'));
  const hash = createHash('sha256').update(Buffer.from(key, 'base64')).digest('hex').slice(0, 32);
  const id = [...hash].map((digit) => String.fromCharCode(97 + parseInt(digit, 16))).join('');
  const rust = read('../link/src/browsers.rs');
  assert.ok(rust.includes(`"${id}"`));
  assert.ok(rust.includes(`"${JSON.parse(read('src/manifest.firefox.json')).browser_specific_settings.gecko.id}"`));
});

test('says hello once per start of the extension, not of the worker', async () => {
  const rules = { catch: false, min_bytes: 1, skip_sites: [], video_button: true };
  const first = load(() => ({ Rules: rules }), { greeted: false });
  await tick(50);
  assert.deepEqual(first.log, [['tell', 'Hello']]);
  assert.deepEqual(first.stored.rules, rules);
  const again = load(() => ({ Rules: rules }));
  await tick(50);
  assert.deepEqual(again.log, []);
});

test('a hello that failed is said again after the next message that gets through', async () => {
  let there = false;
  const app = (m) => {
    if (!there) throw new Error('no host');
    return m.Hello ? { Rules: { catch: true, min_bytes: 1, skip_sites: [], video_button: true } } : { Accepted: { id: 1 } };
  };
  const b = load(app, { greeted: false });
  const said = async () => {
    b.log.length = 0;
    send(b);
    b.on.naming({ id: 5, url, finalUrl: url, filename: 'a.zip', totalBytes: 5e6 }, () => {});
    await tick(100);
    return b.log.filter(([what]) => what === 'tell').map(([, message]) => message);
  };
  await tick(50);
  assert.ok(!b.session.greeted, 'nobody has heard it');
  assert.deepEqual(await said(), ['Offer'], 'still nobody there');
  there = true;
  assert.deepEqual(await said(), ['Offer', 'Hello']);
  assert.deepEqual(await said(), ['Offer']);
});

test('a link that works once: what the browser got goes along', async () => {
  let offered;
  const app = (m) => ((offered = m.Offer), 'Refused');
  await chromeRun(app);
  assert.deepEqual([offered.size, offered.mime], [5e6, 'application/zip']);
  for (const totalBytes of [-1, 0]) {
    await chromeRun(app, { item: { totalBytes, mime: '' } });
    assert.deepEqual([offered.size, offered.mime], [undefined, undefined], 'unknown');
  }
  const firefox = async (...headers) => {
    const b = load(app, { firefox: true });
    send(b);
    const responseHeaders = headers.map(([name, value]) => ({ name, value }));
    await b.on.received({ requestId: '1', url, statusCode: 200, tabId: 3, responseHeaders });
    return [offered.size, offered.mime];
  };
  const zip = ['Content-Type', 'Application/ZIP; x=1'];
  assert.deepEqual(await firefox(zip, ['Content-Length', '3000000']), [3e6, 'application/zip']);
  assert.deepEqual(await firefox(zip), [undefined, 'application/zip']);
  const packed = await firefox(zip, ['Content-Length', '3000000'], ['Content-Encoding', 'gzip']);
  assert.deepEqual(packed, [undefined, 'application/zip'], 'the size on the way is not the size of the file');
});

test('two copies: every offer says until when it counts, from the start of the wait', async () => {
  const untils = [];
  const rules = { catch: false, min_bytes: 0, skip_sites: [] };
  // The settings are asked first; that time is part of the wait.
  const app = async (m) => (m.Hello ? (await tick(8), { Rules: { ...rules, catch: true } }) : (untils.push(m.Offer.until), 'Refused'));
  const begun = Date.now();
  await chromeRun(app, { before: (b) => (b.stored.rules = rules) });
  const b = load(app);
  await b.on.menu({ linkUrl: url, pageUrl: url }, {});
  await ask(b, { offer: url, since: 0 });
  assert.equal(untils.length, 3);
  assert.ok(untils[0] - begun >= 9_000 && untils[0] - begun < 9_008, `${untils[0] - begun}`);
  for (const until of untils) assert.ok(Math.abs(until - begun - 9_000) < 1_000);
});

test('same address, first POST, then GET: nobody knows whose answer it is', async () => {
  const yes = () => ({ Accepted: { id: 1 } });
  const post = (id) => (b) => send(b, { method: 'POST', requestId: id });
  const mixed = await chromeRun(yes, { before: post('0') });
  assert.deepEqual([mixed.held, mixed.log], [false, []]);
  const redirected = await chromeRun(yes, { before: post('1') });
  assert.deepEqual(redirected.log, DONE, 'one request: the POST was answered with a redirect');
});

test('cookies of a video: those of its own request, in its own frame, on this page', async () => {
  let offered;
  const b = load((m) => ((offered = m.Offer), 'Refused'));
  const film = 'https://cdn.example.net/film.mp4';
  const cookies = async (more, address = film) => (await ask(b, { offer: address, since: 0, ...more }), offered.cookies);
  assert.equal(await cookies(), undefined, 'no request seen: nothing of another site');
  await ask(b, { offer: url, since: 0 }, sender({ url: 'https://www.example.com/film' }));
  assert.equal(offered.cookies, 'site=2', 'no request seen, for Firefox still had the video: what the site shares');
  await got(b, { url: film, type: 'media', frameId: 0 });
  await got(b, { url: film, type: 'media', tabId: 1 });
  assert.equal(await cookies(), undefined);
  await got(b, { url: film, type: 'media', statusCode: 206 });
  assert.equal(await cookies(), 's=1');
  assert.equal(await cookies({}, film + '#t=10'), 's=1');
  assert.equal(await cookies({ since: Date.now() + 1 }), undefined, 'an earlier page');
  await got(b, { url: film, type: 'media', requestHeaders: [headers[0]] });
  assert.equal(await cookies(), undefined, 'the browser sent none');
});

test('half an emoji in a title does not spoil the message', async () => {
  let offered;
  const b = load((m) => ((offered = m.Offer), 'Refused'));
  const tab = { id: 9, url: FRAME, title: 'Dawn \ud83c' };
  await ask(b, { offer: url, since: 0 }, sender({ tab }));
  assert.equal(offered.file_name, 'Dawn \ufffd');
});

/** One Alt+click on `link`, seen by alt.js; what was followed. */
async function altClick(link, { origin = 'moz-extension://x/', prevented = false } = {}) {
  let heard;
  const followed = [];
  const anchor = () => ({
    set href(x) { this.address = String(x); },
    get protocol() { return new URL(this.address).protocol; },
    setAttribute(name, value) { this[name] = value; },
    click() { followed.push(this.address, this.target); },
  });
  const context = vm.createContext({
    chrome: { runtime: { getURL: () => origin, sendMessage: () => {} } },
    addEventListener: (_type, f) => (heard = f),
    document: { createElement: anchor },
    setTimeout,
    URL,
  });
  vm.runInContext(read('src/alt.js'), context);
  const event = { altKey: true, isTrusted: true, defaultPrevented: false, target: link, composedPath: () => [{ closest: () => link }] };
  event.preventDefault = event.stopImmediatePropagation = () => assert.fail('the page has to get the real click');
  heard(event);
  event.defaultPrevented = prevented; // by the page, which hears of it later
  await tick(5);
  return followed;
}

test('Alt+click in Firefox: the page gets the real click, then the link is followed', async () => {
  const attributes = { target: '_blank' };
  const link = (href) => ({
    href,
    baseURI: 'https://example.com/a/',
    hasAttribute: (n) => n in attributes,
    getAttribute: (n) => attributes[n],
    click: () => assert.fail('a click without Alt'),
  });
  assert.deepEqual(await altClick(link('https://example.com/b.zip')), ['https://example.com/b.zip', '_blank']);
  assert.deepEqual(await altClick(link({ baseVal: 'b.zip' })), ['https://example.com/a/b.zip', '_blank'], 'in SVG');
  assert.deepEqual(await altClick(link('https://example.com/b.zip'), { prevented: true }), [], 'the page used it');
  assert.deepEqual(await altClick(link('javascript:alert(1)')), []);
  assert.deepEqual(await altClick(link('https://example.com/b.zip'), { origin: 'chrome-extension://x/' }), []);
});

test('manifests: web pages only, and the frames that pages write themselves', () => {
  for (const name of ['chromium', 'firefox']) {
    const text = read(`src/manifest.${name}.json`);
    assert.ok(!text.includes('<all_urls>'), name);
    const [scripts] = JSON.parse(text).content_scripts;
    assert.ok(scripts.match_about_blank && scripts.all_frames, name);
  }
});

test('Swath has been updated while the browser runs: the extension loads itself again, once', async () => {
  const at = async (version, stored = {}, options = {}) => {
    const { log } = load(() => ({ Rules: { ...RULES, version } }), { greeted: false, stored, ...options });
    await tick(5);
    return log.filter((l) => l === 'reload').length;
  };
  const stored = {};
  assert.equal(await at('99.0.0', stored), 1);
  assert.equal(await at('99.0.0', stored), 0, 'its folder is another one');
  assert.equal(await at(VERSION), 0);
  assert.equal(await at('0.0.9'), 0);
  assert.equal(await at('99.0.0', {}, { firefox: true }), 0);
});

test('after an update of Swath: the old worker of Chrome gives way to the new one, once', async () => {
  assert.equal(JSON.parse(read('src/manifest.firefox.json')).version, VERSION);
  const stored = {};
  const logs = [];
  for (const version of [VERSION, '9.0', '9.0', '9.1']) {
    const { log } = load(() => 'Refused', { version, stored });
    await tick(5);
    logs.push(log);
  }
  assert.deepEqual(logs, [[], ['reload'], [], ['reload']]);
});
