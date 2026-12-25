# Connecting browsers

Asked for on 2026-12-25: Settings > Browsers, "Connect", then the browser asks once, and that is all. It has to be the same for everybody who installs Swath.

Decided on 2026-12-25: nothing is published in the stores of Chrome or Firefox, so that Swath costs nobody anything. Exception, decided the same day: the Firefox add-on gets signed by Mozilla for self-distribution (not listed), because Firefox otherwise forgets it at every restart. The setup at the end of this page is therefore the way for good, not a stopgap. The next two sections only explain why "allow once" is not possible.

## What the browsers allow (official pages, read on 2026-12-25)

| Browser | Without loading by hand | Needs first |
|---|---|---|
| Chrome | Registry key `HKLM\Software\Wow6432Node\Google\Chrome\Extensions\<id>`, `update_url` = `https://clients2.google.com/service/update2/crx`. Chrome then asks the person to enable the extension. Files or servers of our own are not allowed on Windows. | Extension in the Chrome Web Store |
| Edge | The same under `...\Microsoft\Edge\Extensions\<id>`; the Chrome Web Store address is allowed here too. | The same store entry |
| Firefox | Opening a signed add-on file with Firefox; the person chooses Add. No store page needed. | Signature from Mozilla |

Only `HKEY_LOCAL_MACHINE` is documented, which needs the Windows administrator question once. Whether `HKEY_CURRENT_USER` works, and whether the browser asks at once or at its next start, has to be tried with the published extension.
Second way for Chrome and Edge if that is not good enough: open the store page of the extension in that browser; the person chooses "Add".
Not used: company policies that force an extension in. They are meant for managed PCs, and the browser would call the PC managed.

Sources: <https://developer.chrome.com/docs/extensions/how-to/distribute/install-extensions>, <https://learn.microsoft.com/en-us/microsoft-edge/extensions/developer-guide/alternate-distribution-options>, <https://extensionworkshop.com/documentation/publish/install-self-distributed/>, <https://developer.chrome.com/docs/webstore/review-process>

## What it would take

The person has to do these themselves: a developer account at the Chrome Web Store (one-time fee) and one at Mozilla, and accept their terms. The Chrome review takes days, sometimes weeks; our permissions (all sites, downloads, cookies, webRequest) make it longer. A video download button may be a reason for refusal.
The store gives the extension its own ID. Then `CHROMIUM_ID`, `key` in the manifest and the host manifest change together.

## The way we take: a short setup (Figma section 10, approved on 2026-12-25)

"Connect" opens the browser and a small window of Swath that stays on top.

| Browser | What the person does, once |
|---|---|
| Chrome, Edge | Ctrl+V and Enter (address of the extensions page, copied by Connect); turn on Developer mode; drag "Swath for Chrome" from the setup window onto the page |
| Firefox | Press "Load Temporary Add-on"; paste the path of `manifest.json` and press Enter. Again after each restart of Firefox |

Tried on 2026-12-25 with the installed browsers, throwaway profiles and a real OLE drag (`CF_HDROP` with the folder) on a hidden desktop:

- Chrome and Edge open no `chrome://extensions` or `edge://extensions` from the command line: with `--new-window`, `--app`, `about:extensions`, `chrome://settings/extensions` and `microsoft-edge:` a new tab appears instead.
- With Developer mode on, dropping the folder loads the extension in both, with the ID `khonmmdpcfpplfncjcdghibmapkienfj`. With it off, the browser opens a new tab with the files of the folder instead; the person closes it and drags again.
- Chrome takes the drop anywhere on the page. Edge takes it only in the upper part, down to the end of the list, and in the left column; below that it opens the tab with the files. Where it is right, both say "Drop to install".
- In an Edge window narrower than about 1000 px, Developer mode is behind the ☰ button.
- It is still there and enabled after a restart. Turning Developer mode off disables it in both.
- Edge may ask at a start "Turn off developer mode?", with "Turn off" preselected. That would turn Swath off; "Not now" is right. After "Not now" the question did not come back in the next six starts. Without an answer it came again. Chrome did not ask in seven starts.
- Firefox opens `about:debugging#/runtime/this-firefox` from the command line, also when it is already running.
- The file dialogs take a pasted path: "Load unpacked" the folder (the first Enter closes the suggestions, the second one or "Select Folder" loads it), "Load Temporary Add-on" the path of `manifest.json` (one Enter).

## After an update of Swath, or when its folder is moved

Tried in Chrome and Edge:

- **Update in the same folder:** the browser goes on with the old extension until its next start, so the app has to understand the messages of the version before. After the start it takes the new files by itself. Chrome and Edge would keep the old background script even then; the extension notices this by its version number and loads itself again. So every change to the extension needs a new version number.
- **Folder moved or renamed:** at its next start the browser drops the extension without a message; it is no longer in the list. Settings then says so (`swath_link::state`), and the person connects again. When the folder is back in its old place, the extension is back as well.
- Not tried: Firefox with the signed add-on. It should keep its own copy, so that moving does not matter.

## Each new version of the Firefox add-on

It needs a new signature. Steps: `extension/SIGNING.md`, "Each new version". In short: raise the version number in three places, `node extension/build.mjs firefox-sign`, upload both files, put the signed file at `extension/swath.xpi`, and the person presses "Connect" once more.
