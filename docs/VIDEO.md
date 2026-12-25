# Video from websites

Approved on 2026-12-25. Figma page "Zen design", section "7 Video from websites"; pictures `design/video-*.png` and `design/settings-browsers-video-light.png`. Ground rules are in `SPEC.md`.

**What the person sees**
1. The mouse is over a video: a small "Download video" button shows in its top right corner.
2. A click opens the capture window with the qualities, best first, and "Sound only". The best one is already downloading in the background; the window does not show that.
3. "Download" carries on, "Cancel" deletes at once, another quality starts that one instead.
4. The file is one MP4 (or M4A for sound only) and is sorted by type: Video, or Music for sound only.

**When there is no button.** On YouTube, on protected videos (Vimeo now protects free videos too) and on videos under 200 x 120 points. Tabs that were open before the browser was connected do get it (Chrome and Edge since 0.1.1, Firefox by itself). After an update of the extension, a tab that is open has to be loaded again. The address of the page in "Add a link" often works where the button does not, see `SITES.md`.

**Checked on real websites (2026-12-25, extension 0.1.1, test profile).** Button shows: Twitch recordings, TED, Facebook (public video, not signed in), W3Schools, the demo pages of hls.js and dash.js. The whole way to a playing file: one Twitch recording, 1080p with sound. Not reachable for the test: Reddit, X, TikTok, Instagram and Dailymotion turned the test browser away.

**Facebook (extension 0.1.2).** Its newer videos come as two whole files, picture and sound, slice by slice (`bytestart` and `byteend` in the link) and without a list. The links tell in `efg` which files belong together, how long they last and their bit rate. The extension keeps those links, and when exactly one video of the frame has the length of the one that plays, it writes a DASH list and sends it along (`Request::list`, kept in `Stream::list` for a restart). Only the qualities that the player has loaded are offered. The picture is often VP9 or AV1, which goes into MP4 as it is; some players and WhatsApp may not show that. Checked: one public video of NASA, 144 s, 720p, the whole way to a file that plays with sound. Not checked: signed in, reels, Instagram.

**Never**
- Encrypted or copy-protected media: any `EXT-X-KEY` or `EXT-X-SESSION-KEY` with a method other than `NONE`, any DASH `ContentProtection`, any page video with `mediaKeys`. Say "This video is copy-protected, so it can't be downloaded." No keys are ever fetched.
- YouTube (`youtube.com`, `youtube-nocookie.com`, `youtu.be`, `googlevideo.com` and the others in `swath_core::is_youtube`): no button there, and the app refuses these hosts, and mirrors that pass YouTube's files on, for `video` requests. Its terms do not allow downloads.
- Live streams (no `EXT-X-ENDLIST`, or DASH `type="dynamic"`): "This is a live video. It can be downloaded once it has ended."

**Limits of the first version:** H.264 or H.265 with AAC, because these fit into MP4 without re-encoding. Other formats are left out of the choices; when nothing is left, say so. No subtitles.

**When it did not work.** The page only says "Swath can't download this video", or a window tells how Swath looks for the video on the page itself (`SITES.md`) and finds none. Why is in `refused-videos.txt` in the data folder: `~/Library/Application Support/Swath` on the Mac, `%APPDATA%\Swath` on Windows. It keeps the last 20, each with the time (UTC), the host of the link, the reason and how long that took; never the rest of the link or the title of the page (`link/src/refused.rs`).
- "Connection dropped" within a second: the server hung up. After 7 s: it was too slow.
- "TLS 1.3": the server speaks nothing older, and on the Mac Swath uses Apple's Secure Transport, which ends at 1.2. None of 85 well-known hosts for video was like that (2026-12-25).
- "No answer from Swath": `swath-host` did not reach the app, or not in time.
- "Its page": what came of looking there, after the reason of the link itself. "yt-dlp is not here": the person closed the window that asked for it. While the window is open, and when it is closed during the look, there is no line.
- No new line after a click, and no window: nobody asked Swath. The extension itself found no list that surely belongs to the video.

Seen on 2026-12-25, on Windows: Dailymotion's player, also inside other sites such as Euronews, gets the button, and then its server says 403. It does that to every request that writes `accept`, `accept-encoding` or `user-agent` in small letters, as our HTTP library does. Not changed: it looks like a rule against programs, and whether Swath should pass it is the owner's decision.

`tools/mac/video.sh` offers a file and a list to a built Swath in the same way as the extension, on a Mac.

## Shared types

`Request::video`, `Download::choices`, `Download::choice`, `Command::Choose`, `Why::Protected`, `Settings::video_button`, `FromApp::Rules::video_button`.

`Request::url` of a video request is either a normal media file, which downloads like any file, or an HLS or DASH playlist. `file_name` is the page title without an ending. `browser` is `None`, because the person asked for it, so the rules for catching do not apply.

## `swath-media` (`media/`): no network, no engine

```rust
pub enum Error { NotMedia, Protected, Live, Unsupported(String), Io(std::io::Error) }
pub struct Quality { pub label: String, pub bits_per_second: Option<u64>, pub sound_only: bool, pub tracks: Vec<Track> }
/// A track that still needs its own playlist, or the pieces themselves.
pub enum Track { Playlist(String), Pieces(Pieces) }
/// In playing order; the header piece, if there is one, comes first.
pub struct Pieces { pub seconds: f64, pub list: Vec<Piece> }
pub struct Piece { pub url: String, pub range: Option<(u64, u64)> } // start, end (exclusive)

/// Best first, "Sound only" last. An HLS list without variants gives one quality.
pub fn qualities(url: &str, body: &[u8]) -> Result<Vec<Quality>, Error>;
/// The pieces of one HLS track.
pub fn pieces(url: &str, body: &[u8]) -> Result<Pieces, Error>;
/// Each input is one track: its pieces, one after the other. Writes MP4 or M4A without re-encoding.
pub fn join(tracks: &[PathBuf], out: &Path) -> Result<(), Error>;
```

Added while building (2026-12-25):

- `join_unless(stop, tracks, out)` is `join` with a way to stop it. An `out` ending in `.m4a` means sound only. The feature `clips` makes test videos for other crates; only that uses Windows' Media Foundation.
- `Pieces::marks` carries breaks of the clock (`EXT-X-DISCONTINUITY`) and DASH `presentationTimeOffset`; the engine writes them next to the pieces.
- Reading and writing is our own code (`mp4.rs`, `ts.rs`). Nothing is re-encoded, and Windows N works as well. Media Foundation was dropped, because it crashed on a protected header, lost pieces without a word and waited for no reason.
- Protected media is also recognised in the pieces themselves (`encv`, `enca`, `sinf`, `pssh`, `senc`, `seig`, scrambled MPEG-TS), whatever the list says.
- Sound that overlaps at a piece border is dropped, holes are filled with silence. After a hole it can be off by up to 16 ms (32 ms with HE-AAC). A clock jump that the list does not announce stays as a pause when it is under 10 s.
- When a list has no separate sound, "Sound only" downloads the smallest variant and keeps its sound. Extra labels: "Original" (HLS list without variants) and "2.4 Mbps" (no picture size given).
- Refused with a reason: several DASH periods, an HLS header piece that changes, HLS variables, a sound format that changes midway, several pictures in one MPEG-TS packet, more than 48 hours.
- Caps: 200,000 pieces per track, 32 MiB per list, 40 qualities.
- Joining an hour of video (1 GB) takes 3 to 6 s, up to 17 s with separate sound on a busy disk.
- Not checked: real websites, a disk that is really full.

## Engine

- `offer` with `video: true` whose answer is a playlist becomes a download with `choices`. It starts the best quality when `start_before_save` is on, else on `Save`.
- Pieces are downloaded in parallel within `max_connections`, the shared speed limit and the per-host cap, each to its own file in a folder `<name>.swathpart`, first under a temporary name and renamed when complete. Resume keeps complete pieces.
- `size` is an estimate (bits per second times length) until all pieces are known. `parts` shows eight equal stretches of the pieces.
- `State::Checking` covers joining. On finish the piece folder is deleted. `Choose` drops the pieces of the other quality.
- Every piece URL and every playlist URL goes through the same rules as other requests: http and https only, cookies only to their host.
