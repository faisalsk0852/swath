// Alt held on a click: the browser keeps that download.
const FIREFOX = chrome.runtime.getURL('').startsWith('moz-');

addEventListener(
  'click',
  (e) => {
    if (!e.altKey || !e.isTrusted) return;
    chrome.runtime.sendMessage('alt');
    // Firefox itself does nothing on Alt+click on a link. `*|` is for links in SVG.
    const link = FIREFOX && e.composedPath()[0].closest?.('a[href], a[*|href]');
    if (link) setTimeout(follow, 0, e, link); // after the page, which may use the click for something
  },
  true,
);

/** Follows the link through one of our own, so that the page does not see a second click. */
function follow(e, link) {
  if (e.defaultPrevented) return;
  const ours = document.createElement('a');
  ours.href = new URL(link.href.baseVal ?? link.href, link.baseURI);
  for (const name of ['target', 'download', 'rel', 'referrerpolicy'])
    if (link.hasAttribute(name)) ours.setAttribute(name, link.getAttribute(name));
  if (ours.protocol !== 'javascript:') ours.click();
}
