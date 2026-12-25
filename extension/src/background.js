// Hands downloads to Swath. The same file runs in Chrome, Edge and Firefox.
// A download must never be lost: unless the app has said "Accepted", the browser finishes it.
const api = globalThis.browser ?? chrome;
const FIREFOX = !api.downloads.onDeterminingFilename;
const BROWSER = FIREFOX ? 'firefox' : navigator.userAgent.includes('Edg/') ? 'edge' : 'chrome';

const VERSION = '0.1.3'; // as in the manifests
const HOLD_MS = 10_000; // Chrome lets a held download go after 15 s and stops an idle worker after 30 s
const ACCEPT_MS = 9_000; // Swath accepts nothing after this, so that its answer still gets here in time
const HELLO_MS = 1_000;
const ALT_MS = 5_000;
const DEFAULT_RULES = { catch: true, min_bytes: 1024 * 1024, skip_sites: [], video_button: true };
// Its terms do not allow downloads.
const YOUTUBE = ['youtube.com', 'youtube-nocookie.com', 'youtu.be', 'googlevideo.com'];

const WEB = ['http://*/*', 'https://*/*'];

// ---- What the browser sent for recent requests. In memory only: it holds cookies.
// shortcut: a stopped worker forgets this, so in Chrome and Edge a server that takes over 30 s
// to answer leaves its file to the browser; storage.session would keep it.
const sent = new Map();
let altAt = 0;

api.runtime.onMessage.addListener((message, sender, reply) => {
  if (message === 'alt') altAt = Date.now();
  if (message.video !== undefined) videos(message, sender).then(reply, () => reply([]));
  if (message.offer) offerVideo(message, sender).then(reply, () => reply('missing'));
  return message !== 'alt'; // the reply comes later
});

// Firefox tells us the request's id again later, Chrome only the address.
const keyOf = (d) => (FIREFOX ? d.requestId : d.url.split('#')[0]);

const SENT = FIREFOX ? ['requestHeaders'] : ['requestHeaders', 'extraHeaders'];

function asSent({ url, requestHeaders }) {
  const header = (name) => requestHeaders?.find((h) => h.name.toLowerCase() === name)?.value;
  return { url: url.split('#')[0], referrer: header('referer'), user_agent: header('user-agent'), cookies: header('cookie') };
}

api.webRequest.onSendHeaders.addListener(
  (d) => {
    const before = sent.get(keyOf(d));
    // Two requests for one address, one of them a POST: nobody can tell whose answer the file is.
    const again = !before || before.again || before.id === d.requestId;
    sent.delete(keyOf(d)); // so that it goes to the end of the line
    sent.set(keyOf(d), {
      id: d.requestId,
      again: d.method === 'GET' && again,
      at: Date.now(),
      page: d.initiator,
      request: { ...asSent(d), browser: BROWSER },
    });
    if (sent.size > 100) sent.delete(sent.keys().next().value);
  },
  // Chrome fetches <a download> links as "other".
  { urls: WEB, types: ['main_frame', 'sub_frame', 'other'] },
  SENT,
);

// ---- Decisions

/** Could Swath fetch the same file again, and does the person want that? `past` comes from `sent`. */
function takeable(past) {
  // Nothing remembered: a POST we did not see, or a file made by the page's own service worker.
  return past?.again && /^https?:/.test(past.request.url) && Math.abs(past.at - altAt) > ALT_MS;
}

function onSite(url, sites) {
  const host = '.' + new URL(url).hostname.replace(/\.$/, '');
  return sites.some((s) => host.endsWith('.' + s.toLowerCase()));
}

/** Do the person's settings leave this file to the browser? `size` is undefined when unknown. */
function ruledOut(url, size, rules) {
  return !rules.catch || size < rules.min_bytes || onSite(url, rules.skip_sites);
}

/** May there be a button? `urls`: the page, the frame and the video itself. */
function videoAllowed(urls, rules) {
  return rules.video_button !== false && !urls.some((u) => onSite(u, [...YOUTUBE, ...rules.skip_sites]));
}

/** An HLS or DASH list, by its type or its ending. */
function isList(url, type = '') {
  return /mpegurl|dash\+xml/i.test(type) || /\.(m3u8|mpd)$/i.test(new URL(url).pathname);
}

/** 'application/zip' from 'Application/ZIP; charset=x'. */
const bareType = (type = '') => type.split(';')[0].trim().toLowerCase();

/** Firefox only: will the browser save this answer instead of showing it? */
function isFile(status, header) {
  if (status !== 200) return false;
  if (/^\s*attachment/i.test(header('content-disposition') ?? '')) return true;
  const type = bareType(header('content-type'));
  if (/^(audio|video)\//.test(type)) return !new Audio().canPlayType(type);
  // Shown, run or installed by Firefox itself.
  return /^application\//.test(type) && !/json|xml|javascript|ecmascript|pdf|xpinstall|mpegurl/.test(type);
}

// ---- Talking to the app

const within = (ms, promise) => Promise.race([promise, new Promise((done) => setTimeout(done, ms))]);
async function tell(message) {
  const answer = await api.runtime.sendNativeMessage('app.swath.host', message);
  // Only an answer shows that the hello was heard. If it was not, now is a good time for another.
  if (message.Hello) await api.storage.session.set({ greeted: Date.now() });
  else greet();
  return answer;
}

const cachedRules = async () => (await api.storage.local.get('rules')).rules ?? DEFAULT_RULES;
let rulesAt = 0;

async function freshRules() {
  rulesAt = Date.now();
  const { Rules: rules } = await tell({ Hello: { browser: BROWSER } });
  if (rules) await api.storage.local.set({ rules });
  if (rules?.version) follow(rules.version).catch(() => {});
  return rules;
}

/** Swath has been updated, and with it the folder that Chrome has this extension from. */
async function follow(version) {
  const newer = version.localeCompare(VERSION, 'en', { numeric: true }) > 0;
  const { followed } = await api.storage.local.get('followed');
  // Firefox has a file of its own that Mozilla has signed. Never twice for the same version.
  if (FIREFOX || !newer || followed === version) return;
  await api.storage.local.set({ followed: version });
  api.runtime.reload();
}

/**
 * The cookies for `url` that the site of `page` shares, never those of another site: a page could
 * otherwise have the person's sign-in used where the browser itself would not send it.
 */
async function shared(url, page, storeId) {
  const host = URL.parse(page ?? '')?.hostname;
  if (!host) return;
  const jar = await api.cookies.getAll({ url, storeId });
  // Browsers refuse cookies for whole endings such as .co.uk, so what covers both hosts is one site.
  const ours = jar.filter((c) => (c.hostOnly ? c.domain === host : `.${host}`.endsWith(c.domain)));
  return ours.map((c) => `${c.name}=${c.value}`).join('; ') || undefined;
}

/** Adds what we have not seen: links from the menu, and <a download> links, whose headers Chrome hides. */
async function complete(request, page, storeId) {
  if (request.user_agent) return request;
  return { ...request, user_agent: navigator.userAgent, cookies: await shared(request.url, page, storeId) };
}

async function offer({ request, page }, until) {
  const out = (rules) => ruledOut(request.url, request.size, rules);
  if (out(await cachedRules())) {
    // The settings may have changed since. The app checks them itself, so only a "no" needs asking.
    const fresh = await within(HELLO_MS, freshRules());
    if (!fresh || out(fresh)) return false;
  }
  return !!(await tell({ Offer: { ...(await complete(request, page)), until } }))?.Accepted;
}

/** True only when the app has taken the download. Never fails, never takes longer than HOLD_MS. */
const taken = (past) => within(HOLD_MS, offer(past, Date.now() + ACCEPT_MS)).then(Boolean, () => false);

// After an update of Swath, Chrome and Edge go on with the old worker next to the new manifest and the
// new video.js, also after a restart of the browser. Loading the extension again gives the new one.
api.storage.local
  .get('reloaded')
  .then(async ({ reloaded }) => {
    const { version } = api.runtime.getManifest();
    if (version === VERSION || version === reloaded) return;
    await api.storage.local.set({ reloaded: version }); // never twice for the same version
    api.runtime.reload();
  })
  .catch(() => {});

// Says hello once whenever the extension starts: with the browser, when it is added and when it is
// switched on again. storage.session is empty then, and not when only the worker starts again.
// From this the app knows whether the extension is still there.
async function greet() {
  try {
    // Again after an hour: Swath may have been updated meanwhile.
    if (!(Date.now() - (await api.storage.session.get('greeted')).greeted < 3_600_000)) await freshRules();
  } catch {
    // Swath is not installed, or not connected to this browser yet.
  }
}
greet();
// Chrome puts video.js only into pages that load from now on, Firefox also into those that are open.
// shortcut: after an update an open page keeps the old one, which hears nothing, until it is loaded again.
api.runtime.onInstalled.addListener(async ({ reason }) => {
  if (FIREFOX || reason !== 'install') return;
  for (const { id: tabId } of await api.tabs.query({ url: WEB }))
    api.scripting.executeScript({ target: { tabId, allFrames: true }, files: ['alt.js', 'video.js'] }).catch(() => {});
});
// Without this Chrome does not start the worker with the browser.
api.runtime.onStartup.addListener(() => {});

// ---- Chrome and Edge

api.downloads.onDeterminingFilename?.addListener((item, suggest) => {
  const past = sent.get(keyOf({ url: item.finalUrl || item.url }));
  // Another extension waits for its own download; ours are the ones the app has refused.
  if (item.byExtensionId || !takeable(past)) return;
  const request = {
    ...past.request,
    referrer: past.request.user_agent ? past.request.referrer : item.referrer || undefined,
    file_name: item.filename.split(/[\\/]/).pop(),
    // A link may work only once. From these Swath sees whether it got the same file.
    size: item.totalBytes > 0 ? item.totalBytes : undefined,
    mime: item.mime || undefined,
  };
  taken({ request, page: past.page }).then(async (yes) => {
    const gone = yes && (await api.downloads.cancel(item.id).then(() => true, () => false));
    suggest();
    if (gone) api.downloads.erase({ id: item.id });
  });
  return true; // suggest() comes later
});

// ---- Firefox

/** Firefox closes a tab that was opened only for a download, but not when we cancel the download. */
async function closeBlank(id) {
  const tab = await api.tabs.get(id);
  // We may read the address of every web page, so no address means that it is still blank.
  if (!tab.url && tab.openerTabId !== undefined) await api.tabs.remove(id);
}

if (FIREFOX) {
  api.webRequest.onHeadersReceived.addListener(
    (d) => {
      const past = sent.get(d.requestId);
      const header = (name) => d.responseHeaders.find((h) => h.name.toLowerCase() === name)?.value;
      if (!isFile(d.statusCode, header) || !takeable(past)) return;
      // Of a packed answer this would be the size on the way, not the size of the file.
      const size = header('content-encoding') ? undefined : Number(header('content-length')) || undefined;
      const mime = bareType(header('content-type')) || undefined;
      return taken({ request: { ...past.request, size, mime } }).then(async (cancel) => {
        if (cancel) await closeBlank(d.tabId).catch(() => {});
        return { cancel };
      });
    },
    { urls: WEB, types: ['main_frame', 'sub_frame'] },
    ['blocking', 'responseHeaders'],
  );
}

// ---- "Download with Swath" on links

api.contextMenus.create(
  {
    id: 'swath',
    title: 'Download with Swath',
    contexts: ['link'],
    targetUrlPatterns: WEB,
  },
  () => api.runtime.lastError, // Chrome still has it from the last time the worker ran
);

/** What the browser itself would send by default when following the link. */
function referrerFor(page, link) {
  if (!/^https?:/.test(page ?? '')) return;
  const [from, to] = [new URL(page), new URL(link)];
  if (from.origin === to.origin) return page.split('#')[0];
  return from.protocol === 'https:' && to.protocol === 'http:' ? undefined : from.origin + '/';
}

api.contextMenus.onClicked.addListener(async ({ linkUrl: url, frameUrl, pageUrl }, tab) => {
  const until = Date.now() + ACCEPT_MS;
  const page = frameUrl ?? pageUrl;
  // No `browser`: asked for by hand, so the rules for caught downloads do not apply.
  const request = complete({ url, referrer: referrerFor(page, url) }, page, tab?.cookieStoreId);
  const reply = await within(HOLD_MS, request.then((r) => tell({ Offer: { ...r, until } }))).catch(() => {});
  if (!reply?.Accepted) api.downloads.download({ url });
});

// ---- "Download video" on videos in pages, see video.js

// The videos and lists that the pages of a tab have loaded, newest first, with what the browser sent
// for them. storage.session is memory too, but it outlives the worker, which Chrome stops while a
// video simply plays.
let writing = Promise.resolve();

function remember(kind, most, d, request) {
  if (d.tabId < 0 || d.url.length > 8_000) return;
  const key = kind + d.tabId;
  const entry = { ...request, frame: d.frameId, at: Date.now() };
  writing = writing
    .then(async () => {
      const { [key]: old = [] } = await api.storage.session.get(key);
      const others = old.filter((o) => o.url !== entry.url || o.frame !== entry.frame);
      await api.storage.session.set({ [key]: [entry, ...others].slice(0, most) });
    })
    .catch(() => {}); // more than this storage takes
  return writing;
}

/** What this frame has loaded since its page began. */
async function known(kind, { tab, frameId }, since) {
  await writing;
  const { [kind + tab.id]: all = [] } = await api.storage.session.get(kind + tab.id);
  return all.filter((x) => x.frame === frameId && x.at >= since);
}

api.tabs.onRemoved.addListener((id) => api.storage.session.remove(['files', 'lists', 'tracks'].map((kind) => kind + id)));

const pending = new Map(); // requests whose answer may turn out to be a list

api.webRequest.onSendHeaders.addListener(
  (d) => {
    if (d.type === 'media') remember('files', 20, d, asSent(d));
    pending.set(d.requestId, asSent(d));
    if (pending.size > 500) pending.delete(pending.keys().next().value);
  },
  { urls: WEB, types: ['xmlhttprequest', 'media'] },
  SENT,
);

api.webRequest.onHeadersReceived.addListener(
  (d) => {
    const request = pending.get(d.requestId) ?? asSent(d);
    pending.delete(d.requestId);
    if (d.url.endsWith('#swath')) return; // video.js reads the lists again
    const type = d.responseHeaders?.find((h) => h.name.toLowerCase() === 'content-type')?.value;
    if (![200, 206].includes(d.statusCode)) return;
    if (isList(d.url, type)) remember('lists', 100, d, request);
    const url = d.url.replace(/&byte(start|end)=\d+/g, '');
    if (url !== d.url && assetOf(url)) remember('tracks', 60, d, { ...request, url });
  },
  { urls: WEB, types: ['xmlhttprequest', 'media'] },
  ['responseHeaders'],
);

/**
 * Facebook sends the picture and the sound of a video as two whole files, slice by slice and without a list.
 * Its links tell which files belong together: { id, seconds, bitrate, sound }.
 */
function assetOf(link) {
  try {
    const about = JSON.parse(atob(new URL(link).searchParams.get('efg')));
    const { xpv_asset_id: id, duration_s: seconds, bitrate, vencode_tag: tag } = about;
    return id && seconds && bitrate ? { id, seconds, bitrate, sound: /audio/.test(tag) } : undefined;
  } catch {
    // Not one of these links.
  }
}

/** The files of the videos of this frame that `fits`. Undefined unless it is one video, with picture and sound. */
async function tracks(sender, since, fits) {
  const all = (await known('tracks', sender, since)).map((t) => ({ ...t, ...assetOf(t.url) })).filter(fits);
  // One quality can come from several servers.
  const first = (t, n) => all.findIndex((x) => x.sound === t.sound && x.bitrate === t.bitrate) === n;
  const [pictures, sound] = [all.filter((t, n) => !t.sound && first(t, n)), all.find((t) => t.sound)];
  if (new Set(all.map((t) => t.id)).size === 1 && pictures.length && sound) return { pictures, sound };
}

/** The DASH list that the site does not have. shortcut: only the qualities that its player has loaded so far. */
function listOf({ pictures, sound }, height) {
  const tall = pictures.length === 1 && height > 0 ? ` height="${height}"` : ''; // else nobody knows which is which
  const file = (kind, { url, bitrate }, more = '') =>
    `<AdaptationSet mimeType="${kind}/mp4"><Representation bandwidth="${+bitrate}"${more}>` +
    `<BaseURL>${url.replaceAll('&', '&amp;').replaceAll('<', '&lt;')}</BaseURL></Representation></AdaptationSet>`;
  const sets = [...pictures.map((p) => file('video', p, tall)), file('audio', sound)];
  return `<MPD type="static" mediaPresentationDuration="PT${+sound.seconds}S"><Period>${sets.join('')}</Period></MPD>`;
}

/** What the button could download: the video's own file, else the lists of its frame since that page began. */
async function videos({ video, since, lists = [], length }, sender) {
  const { tab, url } = sender;
  let found = video ? [video] : [...new Set([...(await known('lists', sender, since)).map((l) => l.url), ...lists])];
  if (!found.length) {
    const whole = await tracks(sender, since, (t) => Math.abs(t.seconds - length) <= 1);
    if (whole) found = ['tracks:' + whole.sound.id];
  }
  if (!found.length) return [];
  // Only the app knows whether the settings have changed, and asking starts a process.
  const fresh = Date.now() - rulesAt > 30_000 && (await within(300, freshRules()).catch(() => {}));
  const rules = fresh || (await cachedRules());
  return found.filter((u) => videoAllowed([tab.url ?? url, url, u], rules)).slice(0, 20);
}

/** 'accepted', 'refused', or 'missing' when there is no Swath to ask. */
async function offerVideo({ offer, since, height }, sender) {
  const until = Date.now() + ACCEPT_MS;
  const made = offer.startsWith('tracks:') && (await tracks(sender, since, (t) => 'tracks:' + t.id === offer));
  if (offer.startsWith('tracks:') && !made) return 'refused';
  const list = made ? listOf(made, height) : undefined;
  const url = made ? made.pictures[0].url : offer.split('#')[0];
  const kinds = await Promise.all(['files', 'lists', 'tracks'].map((kind) => known(kind, sender, since)));
  const all = kinds.flat();
  // Firefox makes no request for a video that it still has from an earlier page.
  const unseen = () => complete({ url, referrer: referrerFor(sender.url, url) }, sender.url, sender.tab.cookieStoreId);
  const { referrer, user_agent, cookies } = all.find((x) => x.url === url) ?? (await unseen());
  // Half an emoji, where a site has cut its title, would make the whole message unreadable.
  const Offer = { url, referrer, user_agent, cookies, file_name: sender.tab.title?.toWellFormed(), video: true, list, until };
  const reply = await within(HOLD_MS, tell({ Offer }));
  return !reply ? 'missing' : reply.Accepted ? 'accepted' : 'refused';
}
