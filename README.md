# Swath

A calm, fast download manager for Windows and Mac, written in Rust.

![The main window of Swath](design/main-light.png)

- Up to 32 connections for each file, and it backs off when a server wants fewer.
- Catches the downloads you click in Chrome, Edge, Firefox, Brave, Vivaldi, Opera, Opera GX, Chromium, Zen, Waterfox, LibreWolf and Floorp.
- "Download video" on videos in web pages, with a choice of qualities. Not on YouTube, and not for protected videos.
- Finds the video behind the address of a page on 1,800 sites, with the free helper [yt-dlp](https://github.com/yt-dlp/yt-dlp), which Swath gets when you first need it.
- Goes on after a pause, a restart or a power cut.
- Sorts files into folders by type, with a speed limit that can follow the clock.
- Light, dark, or as your computer is set.

## Get it

### Windows

1. Download `Swath-<version>.zip` from the latest release and unpack it to a folder that can stay where it is.
2. Start `swath.exe`. Windows may warn, because the program has no paid certificate: "More info", then "Run anyway".
3. Press "Connect your browser". In Firefox and the browsers built on it you press "Add" once; Chrome, Edge and the others need three short steps, which a small window shows. [START.md](docs/START.md) has them too.

### Mac

macOS 13 or later, Apple silicon or Intel. Open Terminal, paste this line and press Return:

```
curl -fsSL https://raw.githubusercontent.com/faisalsk0852/swath/main/tools/mac/install.sh | sh
```

It loads the newest version, checks it, and puts it into Applications. [START-MAC.md](docs/START-MAC.md) has the way without Terminal, and what macOS asks. Safari does not work with Swath.

Swath looks for a new version once a day and asks before it installs one. Every version is signed, and Swath refuses anything else.

## Build it

Windows 10 or 11 with [Rust](https://rustup.rs) (`x86_64-pc-windows-gnu`), [Node.js](https://nodejs.org) and Git Bash. No Visual Studio is needed.

```bash
bash tools/setup.sh     # once
bash tools/dist.sh      # builds dist/Swath
cargo test -p swath -p swath-core -p swath-media -p swath-link
cargo test -p swath-engine -- --test-threads 6
node --test extension/background.test.mjs service/service.test.mjs
```

On a Mac with Rust, Apple's command line tools and Node.js: `bash tools/mac/bundle.sh`.

| Folder | What is in it |
|---|---|
| `app` | Windows, tray icon, settings, updates |
| `engine` | Connections, resuming, the list on disk |
| `media` | Lists of streamed videos, joining into MP4 |
| `link` | From the browser to the app |
| `core` | Types that all of them share |
| `extension` | The browser extension |
| `service` | Takes feedback from the app to GitHub, see [FEEDBACK.md](docs/FEEDBACK.md) |
| `docs` | How it is meant to work: start with [SPEC.md](docs/SPEC.md) |

## Problems and ideas

Settings > About has a form for each, or open an issue here. Please leave out private links and file names: everything here is public.

- [Problems](https://github.com/faisalsk0852/swath/issues?q=is%3Aissue+label%3Abug)
- [Ideas](https://github.com/faisalsk0852/swath/issues?q=is%3Aissue+label%3Aenhancement)

An entry is closed when it is fixed or done.

## Licence

[MIT](LICENSE)
