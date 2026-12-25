// The "Download video" button on the video under the mouse. The page can see that a button is
// there, nothing else: it sits in a closed shadow root and the addresses stay in this file.
const api = globalThis.browser ?? chrome;
const HIDE_MS = 2_000;
const LABEL = 'Download video';
// Chrome and Edge tell whether something lies above the button, even if that lets clicks through. Not
// in a frame: there they also say so when the page outside only shrinks or tints the frame.
const TELLS = window === top && 'isVisible' in IntersectionObserverEntry.prototype;

const born = Date.now(); // lists of an earlier page in this frame do not count
const locked = new WeakSet(); // videos that turned out to be encrypted
const mouse = { x: 0, y: 0, timer: 0 };

let video; // what the button is on, undefined while it is hidden
let near; // what had the focus when the Tab key made the button show
let ui; // built on first use
let hiding;
let saying; // while the button says why it did not work
let busy = false;
let last = {}; // the last question to the extension

// ---- Which video

/** The video at this point, also below the player's own transparent layers and inside its shadow roots. */
function videoAt(x, y, root = document) {
  for (const el of root.elementsFromPoint(x, y)) {
    if (el.tagName === 'VIDEO') return el;
    const inner = el.shadowRoot && el.getRootNode() === root && videoAt(x, y, el.shadowRoot);
    if (inner) return inner;
  }
}

/** The video's own address, '' when a script feeds it, undefined when it is not for us. */
function source(v) {
  const { width, height } = v.getBoundingClientRect();
  // A MediaStream is a camera or a call. Twitch has something else in `srcObject`, for ordinary videos.
  if (width < 200 || height < 120 || v.mediaKeys || locked.has(v) || v.srcObject instanceof MediaStream || v.error) return;
  return /^https?:/.test(v.currentSrc) ? v.currentSrc : '';
}

/** What could be downloaded for this video, newest first; empty when nothing is known or allowed. */
async function candidates(v) {
  const src = source(v);
  // Which list belongs to a video shows only in its length.
  if (src === undefined || (!src && !(v.duration > 0))) return [];
  // Lists from before the extension was there, in a tab that was open already.
  const early = src ? [] : performance.getEntriesByType('resource').map((r) => r.name.split('#')[0]);
  const lists = early.filter((u) => /\.(m3u8|mpd)(\?|$)/i.test(u)).reverse().slice(0, 20);
  return (await api.runtime.sendMessage({ video: src, since: born, lists, length: v.duration })) ?? [];
}

// ---- Which list

/** Seconds of video in an HLS list of pieces or a DASH list; 0 for a master list, which does not say. */
function seconds(text) {
  const [, h = 0, m = 0, s = 0] =
    text.match(/(?:mediaPresentationDuration|\sduration)="PT(?:(\d+)H)?(?:(\d+)M)?(?:([\d.]+)S)?"/) ?? [];
  const pieces = [...text.matchAll(/^#EXTINF:([\d.]+)/gm)];
  return h * 3600 + m * 60 + +s + pieces.reduce((sum, [, length]) => sum + +length, 0);
}

/** The addresses of the lists in a master list. */
function inside({ url, text }) {
  if (!text.includes('#EXT-X-STREAM-INF')) return [];
  const pictures = text.split(/\r?\n/).filter((line) => /^[^#\s]/.test(line));
  const sounds = [...text.matchAll(/^#EXT-X-MEDIA:.*URI="([^"]+)"/gm)].map(([, uri]) => uri);
  return [...pictures, ...sounds].map((address) => URL.parse(address.trim(), url)?.href).filter(Boolean);
}

/**
 * The list with all qualities of the video that plays, which lasts `length` seconds. Undefined when
 * no list fits, or when that is not certain: a page often still has those of other videos.
 * `lists` are { url, text }, newest first; `text` is empty when it could not be read.
 */
function pick(lists, length) {
  const off = (l) => Math.round(Math.abs(seconds(l.text) - length) * 10); // tenths of a second
  const [best] = lists.filter((l) => seconds(l.text) && off(l) < 20).sort((a, b) => off(a) - off(b));
  const master = best && lists.find((l) => inside(l).includes(best.url));
  // A list that cannot be read may be the master of the best one, which then may be the sound alone.
  return master?.url ?? (lists.every((l) => l.text) ? best?.url : undefined);
}

async function choose(urls, length) {
  // The player has just loaded these, so they come from the browser's cache where it may keep them.
  const read = async (url) => {
    // A server allows other sites to read a list either with cookies or without.
    for (const credentials of ['same-origin', 'include'])
      try {
        const signal = AbortSignal.timeout(3_000);
        // The mark tells our own requests from those of the page; it is not sent to the server.
        const answer = await fetch(url + '#swath', { cache: 'force-cache', credentials, signal });
        if (answer.ok) return { url, text: await answer.text() };
      } catch {
        // Not allowed this way.
      }
    return { url, text: '' };
  };
  const lists = await Promise.all(urls.map(read));
  const found = pick(lists, length);
  if (found) return found;
  // What a master list names may have gone unnoticed, for lack of a type and an ending that say so.
  const more = new Set(lists.flatMap((l) => inside(l).slice(0, 1)));
  return pick([...(await Promise.all([...more].map(read))), ...lists], length);
}

// ---- The button. Measures and colours: Figma, "7 Video from websites".

const STYLE = `
button {
  display: flex; align-items: center; gap: 8px; box-sizing: border-box; height: 36px; margin: 0;
  padding: 0 14px 0 12px; border: 0; border-radius: 8px; background: #dfe0d8; color: #23241f;
  font: 600 14px/20px "Segoe UI Semibold", "Segoe UI", system-ui, sans-serif; white-space: nowrap; cursor: pointer;
}
button:hover { background: #d2d3ca }
button:focus-visible { outline: 2px solid #23241f; box-shadow: 0 0 0 4px #dfe0d8 }
button[aria-busy=true] { opacity: .6; cursor: default }
svg { fill: currentColor }
@media (prefers-color-scheme: dark) {
  button { background: #1c1d1a; color: #e6e5da }
  button:hover { background: #2c2d29 }
  button:focus-visible { outline-color: #e6e5da; box-shadow: 0 0 0 4px #1c1d1a }
}`;

function build() {
  const make = (tag, attributes, ...children) => {
    const svg = tag === 'svg' || tag === 'rect';
    const el = svg ? document.createElementNS('http://www.w3.org/2000/svg', tag) : document.createElement(tag);
    for (const [name, value] of Object.entries(attributes)) el.setAttribute(name, value);
    el.append(...children);
    return el;
  };
  const bar = (x, y, height) => make('rect', { x, y, height, width: 3.12, rx: 1.56 });
  const mark = make('svg', { width: 12, height: 12, 'aria-hidden': true }, bar(0, 5.4, 6.6), bar(4.44, 0, 12), bar(8.88, 7.8, 4.2));
  const label = make('span', { 'aria-live': 'polite' }, LABEL);
  const button = make('button', { type: 'button' }, mark, label);
  // A popover is above everything else, also in fullscreen, whatever the page's own layers are.
  const host = make('div', { popover: 'manual' });
  const root = host.attachShadow({ mode: 'closed' });
  root.append(button);
  const styles = new CSSStyleSheet(); // not a <style>: Firefox lets the page's policy block that
  styles.replaceSync(STYLE);
  root.adoptedStyleSheets = [styles];
  button.addEventListener('click', download);
  // A page could hide the button and get a click for it in another way. Any change to it takes it away.
  const watch = new MutationObserver(hide);
  watch.observe(host, { attributes: true, attributeFilter: ['style', 'popover'] });
  const made = { host, button, label, watch };
  if (TELLS)
    new IntersectionObserver((seen) => (made.clear = seen.at(-1).isVisible), { trackVisibility: true, delay: 100 }).observe(button);
  host.addEventListener('mousedown', (e) => e.preventDefault()); // only the keyboard moves the focus here
  // The player should not pause, or take the space bar, because of our button.
  for (const type of ['pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click', 'dblclick', 'keydown', 'keyup'])
    host.addEventListener(type, (e) => e.stopPropagation());
  return made;
}

/** Puts the button 12 px inside the visible top right corner of the video. */
function place() {
  const { top, right, bottom, left } = video.getBoundingClientRect();
  const { clientWidth, clientHeight } = document.documentElement;
  if (!video.isConnected || bottom < 60 || top > clientHeight - 60 || right < 60 || left > clientWidth - 60) return hide();
  const inset = `${Math.max(top, 0) + 12}px ${clientWidth - Math.min(right, clientWidth) + 12}px auto auto`;
  // Inline and important, because the page's own styles reach this element.
  ui.host.style.cssText = `all: initial !important; position: fixed !important; inset: ${inset} !important`;
  ui.watch.takeRecords(); // this change was ours
}

/** Only what is inside a fullscreen element or an open dialog can be clicked, also when that is in a shadow root. */
function layerOf(v) {
  let el = v;
  while (el && !el.matches?.(':fullscreen, dialog[open]')) el = el.assignedSlot ?? el.parentNode ?? el.host;
  return el ?? document.documentElement;
}

/**
 * What the page has in the browser's top layer, also in closed shadow roots. Nothing else can be above the button.
 * shortcut: goes through the whole document, 0.1 s for 60,000 elements in Firefox and up to 0.6 s in a
 * frame in Edge. If that is ever felt, look only at elements that can have a shadow root.
 */
function layers(root = document) {
  const inner = [];
  for (const el of root.querySelectorAll('*')) {
    // Firefox has it on every element, Chrome as a function that takes nothing but HTML elements.
    const html = el.namespaceURI === 'http://www.w3.org/1999/xhtml';
    const shadow = el.openOrClosedShadowRoot ?? (html ? api.dom?.openOrClosedShadowRoot(el) : null);
    if (shadow) inner.push(...layers(shadow));
  }
  return [...root.querySelectorAll(':popover-open, :modal'), ...inner];
}

function hide() {
  clearTimeout(hiding);
  removeEventListener('scroll', place, true);
  removeEventListener('resize', place);
  ui?.host.remove();
  video = near = undefined;
}

/** Hides the button 2 s after the last sign of interest. Players hide their own controls the same way. */
function hideSoon() {
  clearTimeout(hiding);
  hiding = setTimeout(() => {
    const focused = ui.host.getRootNode().activeElement === ui.host || (near && near === document.activeElement);
    const wanted = focused || ui.button.matches(':hover');
    if (busy || saying || wanted) hideSoon();
    else hide();
  }, HIDE_MS);
}

function say(words) {
  clearTimeout(saying);
  ui.label.textContent = words;
  saying = words === LABEL ? 0 : setTimeout(say, 4_000, LABEL);
}

async function show(v, focused) {
  if (v !== video) {
    const parent = layerOf(v);
    if (parent === v || busy || (last.video === v && Date.now() - last.at < 1_000)) return;
    last = { video: v, at: Date.now() };
    const found = await candidates(v).catch(() => []); // the extension was updated or removed
    if (!found.length || last.video !== v || video === v || busy) return;
    hide();
    ui ??= build();
    say(LABEL);
    [video, near] = [v, focused];
    parent.append(ui.host);
    ui.host.showPopover({ source: focused ?? v }); // makes it the next stop for the Tab key
    if (!TELLS) ui.below = new WeakSet(layers());
    addEventListener('scroll', place, { capture: true, passive: true });
    addEventListener('resize', place);
  }
  place();
  if (video) hideSoon();
}

async function download(e) {
  if (!e.isTrusted || busy) return; // a page cannot start downloads by itself
  // shortcut: this misses a layer that was open before the button and was opened anew since, and all
  // that the page outside does to a frame: lay something over it or make it transparent.
  if (!TELLS && layers().some((el) => !ui.below.has(el))) return hide();
  busy = true;
  ui.button.ariaBusy = 'true';
  const v = video;
  let answer;
  try {
    // Asked again, because the player may have loaded more since.
    const found = (ui.clear || !TELLS) && ui.host.matches(':popover-open') ? await candidates(v) : [];
    const known = source(v) || found[0]?.startsWith('tracks:'); // nothing to choose from
    const url = known ? found[0] : await choose(found, v.duration);
    answer = url ? await api.runtime.sendMessage({ offer: url, since: born, height: v.videoHeight }) : 'refused';
  } catch {
    // The extension was updated or removed under the page.
  }
  busy = false;
  ui.button.ariaBusy = null;
  if (answer === 'accepted') return hide();
  say(answer === 'refused' ? "Swath can't download this video" : "Swath isn't running");
  hideSoon();
}

// ---- One look at the video under the pointer, at most twelve times a second and only while it moves.

addEventListener(
  'pointermove',
  (e) => {
    if (!e.isTrusted) return;
    [mouse.x, mouse.y] = [e.clientX, e.clientY];
    mouse.timer ||= setTimeout(() => {
      mouse.timer = 0;
      const v = videoAt(mouse.x, mouse.y);
      if (v) show(v);
    }, 80);
  },
  { capture: true, passive: true },
);

// The Tab key has moved the focus to a video or to a control on it. Not `focusin`: Firefox keeps
// that to itself for a video's own controls.
addEventListener(
  'keyup',
  ({ key, isTrusted }) => {
    const focused = document.activeElement;
    if (key !== 'Tab' || !isTrusted || !focused || focused === document.body || focused === ui?.host) return;
    const { x, y, width, height } = focused.getBoundingClientRect();
    const v = videoAt(x + width / 2, y + height / 2);
    if (v) show(v, focused);
  },
  true,
);

addEventListener(
  'encrypted',
  ({ target }) => {
    locked.add(target);
    if (target === video) hide();
  },
  true,
);

// Something new may lie above the button. The next move of the mouse shows it on top again.
document.addEventListener('fullscreenchange', hide);
addEventListener('beforetoggle', ({ target, newState }) => newState === 'open' && target !== ui?.host && hide(), true);
