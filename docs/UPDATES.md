# Updates

Design approved on 2026-12-25.

## What the person sees

- Settings gets a last page, "About": "Swath is up to date" with a green check mark, the version, and "Check for updates" as a quiet button, the same after an update beside "What's new". The green check mark stands for "up to date" and nothing else; round arrows while it checks or updates. Opening the page checks by itself when the last check is over an hour old. A switch "Check for updates by itself" (on, once a day), "Report a problem" and "Suggest an idea" (`FEEDBACK.md`). No entry about open source or the code.
- A newer version: "Swath 0.2.0 is available", "What's new" and "Update now". In the main window a quiet line "Update available" stands above the speed box and opens the pop-up "What's new". No pop-up comes by itself.
- "What's new": a pop-up with the text of the release (it comes along with the check), "Not now" and "Update now".
- "Update now": the page "About" shows progress and Cancel, no pop-up. In the main window the line above the speed box says "Updating, 42%". Then Swath closes and opens again by itself on that page, which says "Swath is up to date" with a check mark, and running downloads go on. Nothing is installed without that click.
- Something wrong: the old version stays and works, and the page says why, with "Try again".

## Approaches

1. **Swath fetches the new version itself from GitHub Releases (chosen: "Update now").** Free, no server.
2. Only a notice that opens the page of the new version. Less code, but everybody replaces files by hand.
3. An installer or the Microsoft Store. The store has rules against such programs, and an installer comes later (`LATER.md`).

## How it works

- `GET https://api.github.com/repos/<owner>/<name>/releases/latest`, once a day, when the page "About" opens, and on "Check for updates". Sent: the name and version of the program, nothing else.
- A release has `Swath-<version>.zip` and `Swath-<version>.zip.sig`. The signature (ECDSA P-256, checked with what Windows brings along) is made on the PC of the owner with a key that is never uploaded. A file without a right signature, or an older version, is refused. So somebody who takes over the GitHub account still cannot send a program to all users.
- Replacing (`app/src/update.rs`): the zip is unpacked into `swath-update` inside Swath's own folder. The new `swath.exe` has to open its window there, unseen and with a data folder of its own, and to name the promised version (`--try`), so a program that does not run on this PC, or an old one that was signed long ago, never gets in. Then every part moves to `old<n>` and the new one to its place; when one does not move, all go back. The new Swath starts, waits until the old one has ended, opens on "About", goes on with the downloads that ran, and removes `old<n>` after 20 s. Until then the old one watches without a window: when the new one ends with an error within 15 s, it puts itself back, starts again, and "About" says so.
- What stays: `update.json` in the data folder (last check, newest version, downloads to go on with).
- The browser extension: the answer to its hello (at the start of the browser, and again after an hour) has the version of Swath. When that is newer than its own, it loads itself again, once for each version, so nobody has to press the arrow in `chrome://extensions`. Pages that are open then need to be loaded again for the video button. Firefox gets a new version of the add-on from its own signed file, by hand.
- Feedback: see `FEEDBACK.md`. Until its service has an address in the program, the buttons open the forms at GitHub in the browser, with the version of Swath and Windows filled in.

## Making a version

1. Raise the version in `Cargo.toml`. When something in the extension has changed, give both manifests and `VERSION` in `background.js` the same number, and let Mozilla sign the add-on again (`extension/SIGNING.md`). Else it keeps its number.
2. `bash tools/dist.sh` (it also collects the licences of all libraries into `LICENSES.txt`), then `node tools/release.mjs`: packs and signs into `release/`, puts the same parts behind the setup program (`setup/`), and refuses when versions do not fit, the key is not the one in `update.rs`, or a program holds the name of this PC's user. It uploads nothing.
3. At GitHub: "Draft a new release", tag `v0.2.0`, all files in `release/`, and the news as a list with "- " in front of each line. That list is "What's new".

The key was made on 2026-12-25 and lies only on the PC of the owner, in `%USERPROFILE%\.swath-release\key.pem`; its public half is `KEY` in `app/src/update.rs`. Whoever loses the key cannot send updates to the people who have Swath, so keep a copy.
