# Connecting browsers

Asked for on 2026-12-25: Settings > Browsers, "Connect", then the browser asks once, and that is all. It has to be the same for everybody who installs Swath.

Decided on 2026-12-25: nothing is published in the stores of Chrome or Firefox, so that Swath costs nobody anything. Exception, decided the same day: the Firefox add-on gets signed by Mozilla for self-distribution (not listed), because Firefox otherwise forgets it at every restart. The setup at the end of this page is therefore the way for good, not a stopgap. The sections "What the browsers allow" and "What it would take" only explain why "allow once" is not possible.

## Which browsers

Asked for on 2026-12-25: Swath shows exactly the browsers that are installed on that computer, and each of them can be connected. All of them stand in one table, `core/src/browsers.rs`; a new one needs a row there and nothing else.

Read in their own sources and documentation on 2026-12-25. Tried with the real browser: Chrome, Edge and Firefox only.

| Browser | Windows: its program | Windows: looks for `swath-host` below `HKCU\Software` | Mac: looks below `~/Library/Application Support` |
|---|---|---|---|
| Chrome | `Google\Chrome\Application\chrome.exe` | `Google\Chrome` | `Google/Chrome` |
| Edge | `Microsoft\Edge\Application\msedge.exe` | `Microsoft\Edge` | `Microsoft Edge` |
| Brave | `BraveSoftware\Brave-Browser\Application\brave.exe` | `Google\Chrome` [1] | `Google/Chrome` [2] |
| Vivaldi | `Vivaldi\Application\vivaldi.exe` | `Google\Chrome` [3] | `Vivaldi` [4] |
| Opera, Opera GX | `Programs\Opera\opera.exe`, `Programs\Opera GX\opera.exe` | `Google\Chrome` [5] | `Google/Chrome` [5] |
| Chromium | `Chromium\Application\chrome.exe` | `Google\Chrome`, after `Chromium` [1] | `Chromium` [6] |
| Firefox | `Mozilla Firefox\firefox.exe` | `Mozilla` [7] | `Mozilla` [7] |
| Zen | `Zen Browser\zen.exe` | `Mozilla` [8] | `Mozilla` [8] |
| Waterfox | `Waterfox\waterfox.exe` | `Mozilla` [9] | `Mozilla`, after `Waterfox` [9] |
| LibreWolf | `LibreWolf\librewolf.exe` | `Mozilla` [10] | `Mozilla`, after `LibreWolf` [10] |
| Floorp | `Ablaze Floorp\floorp.exe` | `Mozilla` [11] | `Mozilla` [11] |

1. Chromium, [launch_context_win.cc](https://raw.githubusercontent.com/chromium/chromium/main/chrome/browser/extensions/api/messaging/launch_context_win.cc): a build without Google's name looks below `Chromium` first, then below `Google\Chrome`. Brave changes nothing there.
2. Brave, [brave_main_delegate.cc](https://raw.githubusercontent.com/brave/brave-core/master/app/brave_main_delegate.cc), `PreSandboxStartup`: "to point to the default Chrome locations because that's where native apps will create them". It makes the folder itself.
3. Vivaldi 7.7, [launch_context_win.cc](https://raw.githubusercontent.com/ric2b/Vivaldi-browser/master/chromium/chrome/browser/extensions/api/messaging/launch_context_win.cc) in a copy of its published sources.
4. The same copy, [chrome_paths_mac.mm](https://raw.githubusercontent.com/ric2b/Vivaldi-browser/master/chromium/chrome/common/chrome_paths_mac.mm).
5. Opera, [Message passing](https://help.opera.com/en/extensions/message-passing/). It names `HKEY_LOCAL_MACHINE`; that `HKEY_CURRENT_USER` counts too follows from Chromium (1). It says nothing about Opera GX by itself.
6. Chromium, [chrome_paths_mac.mm](https://raw.githubusercontent.com/chromium/chromium/main/chrome/common/chrome_paths_mac.mm) and [chrome_paths.cc](https://raw.githubusercontent.com/chromium/chromium/main/chrome/common/chrome_paths.cc).
7. Firefox, [NativeManifests.sys.mjs](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/toolkit/components/extensions/NativeManifests.sys.mjs) and [nsXREDirProvider.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/toolkit/xre/nsXREDirProvider.cpp).
8. Zen, [its changes to Firefox](https://github.com/zen-browser/desktop/tree/dev/src/toolkit): none in these places.
9. Waterfox 6.7.10, the [same](https://raw.githubusercontent.com/BrowserWorks/Waterfox/6.7.10/toolkit/components/extensions/NativeManifests.sys.mjs) [two](https://raw.githubusercontent.com/BrowserWorks/Waterfox/6.7.10/toolkit/xre/nsXREDirProvider.cpp) files.
10. LibreWolf, [mozilla-dirs.patch](https://codeberg.org/librewolf/source/raw/branch/main/patches/mozilla-dirs.patch).
11. Floorp, the [same](https://raw.githubusercontent.com/Floorp-Projects/Floorp-runtime/nora-0.2.0/toolkit/components/extensions/NativeManifests.sys.mjs) [two](https://raw.githubusercontent.com/Floorp-Projects/Floorp-runtime/nora-0.2.0/toolkit/xre/nsXREDirProvider.cpp) files.

**How Swath finds them.** On Windows by `App Paths` in the registry, which the installers of Chromium and Firefox write, and else in the folder from the table, for one person (`%LOCALAPPDATA%`, also `Programs` in it) and for all (`%ProgramFiles%`, also the one for 32 bit). The folders come from [Chromium](https://raw.githubusercontent.com/chromium/chromium/main/chrome/installer/util/helper.cc) and [Brave](https://raw.githubusercontent.com/brave/brave-core/master/chromium_src/chrome/install_static/chromium_install_modes.h), from the installers of [Firefox](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/browser/installer/windows/nsis/installer.nsi) and [LibreWolf](https://codeberg.org/librewolf/bsys6/raw/branch/master/assets/setup.nsi), for Zen and Floorp from their entries in winget, and for Opera from what people write about it. On the Mac by the name of the app, as Homebrew has it, in the two folders `Applications`. A renamed or portable copy is not found. Swath tells only browsers that it has found.

**Who is asking.** To the extension Brave, Vivaldi, Opera and Chromium look like Chrome, and Zen, Waterfox, LibreWolf and Floorp look like Firefox. So `swath-host` looks which program has started it, passes over a `cmd.exe` between them, and puts the right name into the message. When it does not know that program, the name from the extension stays.

**The add-on for Firefox.** It wants Firefox 140 or newer, and these browsers count with the version of Firefox inside: Zen 1.28b has 162, Floorp 12.21.6 has 162, LibreWolf has 162, Waterfox 6.7.10 has 153. A signature from Mozilla is the most that Firefox's code asks for, and none of the four has changed that; Zen and LibreWolf are even built without the demand for one.

**Words in the setup window.** The switch "Developer mode" is at the top right in Chrome, in [Vivaldi](https://help.vivaldi.com/desktop/appearance-customization/extensions/), and, as people write in their forums, in Brave and Opera. [Opera](https://help.opera.com/en/extensions/basics/) describes "Load Unpacked" only, not that a folder can be dragged onto the page, so its third step does not promise "Drop to install".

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
| Chrome, Edge and those built on Chromium | Ctrl+V and Enter (address of the extensions page, copied by Connect); turn on Developer mode; drag "Swath for Chrome" from the setup window onto the page |
| Firefox and those built on it | With the signed add-on: press Add. Without it: press "Load Temporary Add-on"; paste the path of `manifest.json` and press Enter. Again after each restart of Firefox |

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
