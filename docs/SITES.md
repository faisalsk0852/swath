# Videos from more sites

Approved on 2026-12-25 (Figma, "Videos from 1,800 more sites"). How a video itself is loaded is in `VIDEO.md`.

Many sites show a video without handing over an address that Swath could load. The free program [yt-dlp](https://github.com/yt-dlp/yt-dlp) knows how some 1,800 of them do it. Swath asks it one question, "what is on this page?", and loads the video itself, with its own connections. yt-dlp is not part of Swath: it is a program of its own under its own licence, it comes from its makers' page at GitHub, and only after a person has pressed "Get it". So nothing about it is in `LICENSES.txt`.

## What the person sees

1. The address of a page in "Add a link", or "Download with Swath" in the browser's menu. The first time: "This page needs a helper", with "Get it". Swath then shows how much of it has arrived, and goes on by itself. Nobody is asked again.
2. "Looking for the video", for some 5 to 15 seconds.
3. The window with the qualities, "from vimeo.com" in its title.
4. Or a reason, in the same place: no video, from YouTube, copy-protected, wants a sign-in, does not answer, and so on (`words::look`).

With several links, a page that needs the helper does not hold up the others: "Download" takes those, and the page stays with its question. The button on a video does the same as a second try when the usual way has found nothing. When this finds none either, both reasons go into `refused-videos.txt`, see `VIDEO.md`. Settings > Browsers says whether the helper is there, and removes it.

## How it works

| What | Where |
|---|---|
| Getting, checking, renewing and running it; the states | `engine/src/helper.rs` |
| Reading its answer | `engine/src/answer.rs` |
| A program that ends with Swath, SHA-256 | `os::Tree`, `os::sha256` |
| States for the windows | `Search` in `core/src/types.rs` |
| The windows | `AddLink` in `app/src/small_windows.rs`, `Link::offer` and `page_of` in `app/src/shell.rs` |
| A stand-in for it, for the tests | `engine/src/bin/stand-in.rs`, `engine/tests/suite/sites.rs` |

- `Engine::offer` says `Why::WebPage`, and whoever asked calls `Engine::look`. That returns at once; `looking` tells how it goes, `forget` ends it.
- The browser gives up after 9 s, and yt-dlp can need longer. So Swath answers "accepted" at once and shows the window that waits. A browser that did not hear the answer in time downloads for itself, and the look ends.
- From the answer, in this order: picture and sound that are a whole MP4 each, as a DASH list that we write; up to four HLS or DASH lists, for a video often lies on several servers; the best whole file. The first that works is taken. A separate picture in VP9 or AV1 comes last, for many players do not show it in MP4.
- Several videos on one page: the first.

**The file.** `releases/latest/download/yt-dlp.exe` (24 MB, on the Mac `yt-dlp_macos`, 38 MB) into the folder `helper` of the data folder. It is compared with `SHA2-256SUMS` of the same release before it is written there, and again before each start. The sum stands for the version, so GitHub's list of versions, which answers only 60 times an hour, is not needed. A newer one is looked for once a week, after a page that worked, and when a page did not work and the last look is over an hour ago; then the page gets one more try. One that arrives damaged changes nothing, and the next try is an hour later.

**Running it.** At most two at a time, one minute each, an answer of at most 16 MB. No window. Everything it starts ends with it, when the person cancels and when Swath ends, on Windows also when Swath is killed. It unpacks itself (30 MB) into a folder inside `helper`, which goes after each run.

**What it gets.** The address of the page, without a name and password in it, as the last word after `--`, and nothing else from outside. No cookies, no sign-in, no settings of a yt-dlp that the person has.

**What its answer may do.** Only http and https addresses of at most 8,000 signs. The title becomes a file name and is cleaned like every other. Nothing in it reaches a command line.

## Never

- **YouTube.** Its terms do not allow downloads. Every part of yt-dlp for it is off (`--use-extractors default,-.*youtube.*`), also the one for archived videos. For an address of YouTube, or one that has such an address inside, it is not even started. When its answer names a page, a file, a list or a player of YouTube, all of it is refused, and so is every redirect to there, also through mirrors that pass YouTube's files on. The list of sites is `swath_core::is_youtube`, for the engine and the app; the extension has its own.
- **Copy-protected videos**: `has_drm` in the answer, also "maybe", and all that `VIDEO.md` says about lists and pieces.
- **Live videos**, as in `VIDEO.md`.

## How long it takes

Measured on 2026-12-25 on a busy PC: 3 to 8 s from its start to its end without any page, 5 to 20 s with one. Unpacking is 0.8 s of that, seen from when its second process starts. The release also has an unpacked version. It was not tried: it could save little more than that, and it is 142 files that could not each be checked before a start. So Swath takes the single file.

## Not done

- Sites that want a sign-in (Vimeo, Reddit and others by now), and sites that send Swath an error instead of a page (New York Times) or of the video (Dailymotion, whose server turns away requests with header names in small letters, as our library writes them).
- An address that ends in `.html` is still saved as the page that it is.
- The second try for the button works only where the browser tells the video's server the whole address of the page, which it does within one site. The extension could send that address in its next version.
- Picture and sound apart in WebM. Videos in several parts. Playlists.
- After a restart the links of a video can have expired. Look for the page again then.
- Only read, not run: everything here on a Mac.

`SWATH_PAGES="https://..." cargo test -p swath-engine --test suite -- real_pages --ignored --nocapture` tries real pages.
