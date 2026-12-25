# Getting the Firefox add-on signed

Firefox keeps only add-ons that Mozilla has signed. The signature costs nothing and gives no page in Mozilla's store. Chrome and Edge need none of this: people load the folder themselves, see `docs/BROWSERS.md`.

`node extension/build.mjs firefox-sign` makes the two files in `extension/sign/`:

- `swath-firefox-<version>.zip`: the add-on, for the upload form.
- `swath-firefox-<version>-source.zip`: the sources and `BUILD.md`, for the question about source code.

Version 0.1.3 was signed on 2026-12-25 and lies in `extension/swath.xpi`; `tools/dist.sh` takes it along. Mozilla's check had one warning, about Firefox for Android, which does not apply. Tested in Firefox: it asks once, keeps the add-on after a new start, and Swath gets downloads and videos.

## At addons.mozilla.org, with the person's own account

1. Developer Hub > "Submit a New Add-on". For the distribution choose "On your own".
2. Upload `swath-firefox-<version>.zip` and wait for the check. Compatible with: Firefox, not Firefox for Android.
3. "Do you need to submit source code?" Yes: upload `swath-firefox-<version>-source.zip`.
4. Paste the notes below into the field for the reviewer.
5. After the signature download the `.xpi` file, call it `swath.xpi` and put it into `extension`, next to the folder `firefox`; in the finished app that is `extension\swath.xpi` next to `swath.exe`, and on the Mac `Swath.app/Contents/Resources/extension/swath.xpi`. Nothing else has to be changed: when the file is there, "Connect" opens it with Firefox, which asks once.

The names of the steps may differ a little on the page.

## Notes for the reviewer

> Swath is a download manager for Windows. This add-on hands downloads to the Swath app on the same PC through native messaging. Without the app every download stays with Firefox.
>
> **How to try it without the app:** click any download. The add-on asks for the native application "app.swath.host", gets no answer, and Firefox saves the file as usual.
>
> **What is sent, to whom and when.** Everything goes only to the native application on the same PC. No server of ours exists, and the add-on makes no connections of its own, with one exception: after a click on "Download video" it reads the playlists that the page has already loaded, from the same addresses, and the first playlist named inside one of them, to compare the length with the video.
> - When a download is about to be saved and the person's settings do not leave it to Firefox: its address, the referring address, the browser's user agent, the size and type of the file, and the cookies that Firefox itself has just sent with that very request. A download that a page starts by itself, such as "your download starts in five seconds", counts as well.
> - When the person chooses "Download with Swath" on a link or clicks "Download video": the same, for that link or video. For a video also the title of the tab, as a name for the file. The cookies are those that Firefox sent for it. If no request was seen, only cookies that the site of the page itself shares are used, never those of another site.
> - When Firefox starts, and when the settings may have changed since: the word "firefox", to ask the app for its settings.
>
> **Cookies** go to the app because a file behind a sign-in cannot be fetched without them. The app sends them only to the host of the file and does not save them. The add-on keeps the headers of recent requests in memory, and those of videos and playlists in `storage.session`, until the tab or Firefox is closed.
>
> **Data collection permissions:** `browsingActivity` for the addresses, `websiteContent` for the cookies, the title and the type of the file, and `authenticationInfo` because a cookie can hold a sign-in.
>
> **Private windows:** `incognito` is `not_allowed`.
>
> **Remote code:** none. No `eval`, no `innerHTML`. The sources are not minified; `BUILD.md` in the source file says how to build.

## Why each permission

| Permission | Why we need it |
|---|---|
| All websites (`http://*/*`, `https://*/*`) | A download can start on any site. Without access to the site, the browser does not tell us which request a download belongs to. It also lets us show the "Download video" button on a video. |
| `webRequest` | Shows how the browser asked for a file: address, page it came from, browser name, cookies. Swath repeats that request. It also shows that a download is the answer to a sent form, which we leave to the browser, and it notices the playlist of a video. |
| `webRequestBlocking` | Holds a download until Swath has taken it. |
| `downloads` | Gives a link back to the browser when Swath cannot take it. |
| `cookies` | Files behind a sign-in, when no request was seen: links from the right-click menu, and videos that Firefox still had from an earlier page. |
| `nativeMessaging` | The only way to talk to the Swath app. |
| `contextMenus` | "Download with Swath" in the right-click menu of a link. |
| `storage` | Remembers the settings from the app (smallest size, sites to skip) and, until the browser closes, the videos and playlists of open pages. |

## Each new version

Every change to the add-on needs a new signature:

1. Raise the number in `src/manifest.firefox.json`, `src/manifest.chromium.json` and `VERSION` in `src/background.js`. Mozilla takes each number only once. `node --test extension/background.test.mjs` fails when the three differ.
2. `node extension/build.mjs firefox-sign`, upload both files as a new version of the same add-on, and put the new `swath.xpi` in the place of the old one.
3. Firefox does not notice the new file by itself. The person presses "Connect" once more and confirms; until then the old add-on goes on working, so the app has to understand its messages.

An update that leaves the add-on as it is needs no signature. Keep the ID `swath@swath.app` for good: with another one Firefox sees a second add-on.

## What may cause questions

The video button. YouTube and encrypted videos are excluded. If Mozilla refuses it, take `video.js` out of the manifest and the code after `"Download video" on videos in pages` out of `background.js`.

## Other browsers

None is in `Browser`, because none documents where it reads an extension from. None is installed here, so nothing below was tried.

| Browser | Reads the connection to the app from |
|---|---|
| Opera | The place of Chrome, says its own documentation (it names `HKEY_LOCAL_MACHINE`; we write to `HKEY_CURRENT_USER`) |
| Brave | Not documented for Windows. Chromium's code, which Brave builds on, reads the place of Chrome |
| Vivaldi | Not documented; as Brave |
| Zen | Not documented; Firefox reads the place of Mozilla |

`register` already writes the places of Chrome and Mozilla. So in these browsers an extension loaded by hand has a good chance to work without any change.

Sources: [Mozilla, signing](https://extensionworkshop.com/documentation/publish/submitting-an-add-on/), [Mozilla, data](https://extensionworkshop.com/documentation/develop/firefox-builtin-data-consent/), [Mozilla, connection](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_manifests), [Opera](https://help.opera.com/en/extensions/message-passing/), [Chromium, connection](https://raw.githubusercontent.com/chromium/chromium/main/chrome/browser/extensions/api/messaging/launch_context_win.cc)
