# Swath: build spec and plan

**Goal:** a calm, fast download manager for Windows 11. It fills the person's line (300 Mbps, 37.5 MB/s) whenever the server allows it, takes over downloads from Chrome, Edge, Firefox and browsers built on them, and sorts files into folders by type.

**Approved design:** drawn in Figma first. Pictures of it are in `design/`.

**Decided**
- Rust, very fast, any file type.
- Look: Zen Browser style, minimal and calm. Light, dark, and same as Windows.
- A click on a download in a browser brings the app window to the front.
- Left bar with real settings, a speed limit (for example 100 of 300 Mbps), up to 32 connections, back-off when a server refuses.
- Folders by type, like IDM: Compressed, Documents, Images, Music, Programs, Video, and everything else in Downloads.
- A finished download shows a check mark, never a bar.

## Ground rules

- Least code that does the whole job. No options, layers or wrappers that nobody asked for. Standard library and Windows first, then a crate that is already here. Adding a crate needs a reason in one line, and it must build without a C compiler.
- Mark a deliberate shortcut with `// shortcut: <the limit>, <when to upgrade>`.
- Never cut: checks at trust boundaries, error handling that prevents data loss, security, accessibility.
- Non-trivial logic leaves one small test.
- `core/src/types.rs` is shared by all crates. If you need a change there, make the smallest one, keep it compiling for the others, and say so in your report.
- Toolchain: `export PATH="$HOME/.cargo/bin:$PATH"`, then `cargo build -p <crate>`. Target is `x86_64-pc-windows-gnu`; there is no C compiler, no `windres` and no Visual Studio. `.cargo/config.toml` points at our own `dlltool`. All agents share one target folder, so a build may wait for a lock.
- Edit only your own files. Do not commit, do not install programs, do not write to the registry or to `%APPDATA%` from tests. `SWATH_DATA_DIR` overrides the data folder and `SWATH_PIPE` the pipe name; tests and manual runs must set both to throwaway values.
- Never log or save cookies.

## Parts

| Crate | Owns | Files |
|---|---|---|
| `swath-core` | shared types and settings | `core/` |
| `swath-engine` | download engine, videos of web pages (`docs/SITES.md`) | `engine/` |
| `swath-media` | video playlists, joining pieces (`docs/VIDEO.md`) | `media/` |
| `swath-link` | pipe between browser host and app, browser registration, `swath-host.exe`, extension | `link/`, `extension/` |
| `swath` | windows, tray, settings, notifications | `app/` |

## Engine (`engine/`)

```rust
#[derive(Clone)] pub struct Engine(/* Arc */);
impl Engine {
    /// Loads settings and the list from `data_dir`, starts its own runtime thread.
    /// `wake` is called when the snapshot changed, at most 10 times a second.
    pub fn start(data_dir: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> std::io::Result<Engine>;
    pub fn snapshot(&self) -> Arc<Snapshot>;
    pub fn settings(&self) -> Arc<Settings>;
    pub fn send(&self, c: Command);
    /// Makes the first request and waits for its headers (blocking, at most `wait`; the app passes 7 s, the host gives up at 9 s).
    /// Ok: the download is in the list with `saved: false`; it is already running when
    /// `start_before_save` is on. Err: nothing was added, the browser should carry on.
    pub fn offer(&self, r: Request, wait: Duration) -> Result<Id, Why>;
    /// For a link that opens a web page (`Why::WebPage`): looks for its video with yt-dlp, see docs/SITES.md.
    pub fn look(&self, page: &str) -> Id;
    pub fn looking(&self, id: Id) -> Option<Search>;
    pub fn forget(&self, id: Id);
    /// Stops connections and saves state. Blocks until done, at most 6 s.
    pub fn stop(&self);
}
```

Rules:
- First request is the real GET with `Range: bytes=0-`. 206 with a valid `Content-Range` means parts work; 200 carries on as a single stream. HTTP/1.1 only, one TCP connection per part, `Accept-Encoding: identity`.
- A new file is halved again and again while a part has 16 MiB, up to `max_connections` parts, and all of them start at once. From there the connections double, and stop when a step adds under 10%. Under a speed limit, for a video in pieces and when a download carries on, that begins with one. On 429, 503 or refused connections: halve, or go down to as many as the server took when that is fewer, honour `Retry-After` (seconds or date), and remember the cap for that host while the app runs.
- An idle connection takes the back half of the part with the longest time left; both halves at least 1 MiB and time left over 3 s. Restart a connection below 0.3 of the mean for 5 s.
- Timeouts: connect 15 s, headers 30 s, no data 15 s.
- Data goes with positioned writes of up to 1 MiB into `<name>.swathpart` in the target folder: sparse, then `set_len`. Check free space first. On finish: flush, close, rename. Another drive: copy, then delete. Never overwrite an existing file unless `IfExists::Replace`; pick `name (1).ext` without a race.
- `carry_on`, for each download, on by default: a download that was running or waiting goes on by itself after a restart or a power cut. Off: it is paused at the next start. While at least one saved download has it on and is unfinished, `HKCU\...\RunOnce` starts `swath.exe --background` at the next sign-in; when none is left, the entry goes. The switch stands at the left edge of the button row in the progress window (Cancel and Pause side by side at the right), with the small label "Auto-resume" and a hint, no icon (Figma 4:371, decided 2026-12-25; a second check box in the capture window and a line of its own were too crowded), and as "Auto-resume after a power cut" in the menu of an unfinished download.
- Saved state: `settings.json` and `downloads.json`, written to a temporary file and renamed, at most every 2 s and on `stop`. Flush file data before recording progress. After a crash rewind each part by 1 MiB. A damaged JSON file is renamed to `*.bad` and never stops the start.
- Resume only with the same strong ETag, or the same Last-Modified and size. Send `If-Range`. A 200 for a middle range must never be written at that offset. No validator and no matching size: start again from zero.
- Validate every 206: start, end and total must be what was asked for. Never write past a part's end.
- File names: `filename*` over `filename` over the browser's name over the URL. Keep only the last path segment, drop control characters and `<>:"/\|?*`, trailing dots and spaces, reserved device names, and cap the length. The same cleaning applies to names from the app and the browser.
- Only `http` and `https`. Cookies go only to the host they came with, never to another host after a redirect, never from https to http.
- Speed limit: one shared token bucket for all connections, and one per download when it has its own limit. The total stays within 5% of the limit.
- `max_active` downloads run at once; the rest wait in order.
- Speed is a 1 s average. Time left uses speed smoothed over about 12 s and is `None` for the first 3 s.
- `Delete` uses the Windows Recycle Bin.

## Link (`link/`)

```rust
#[derive(Serialize, Deserialize)] pub enum ToApp { Show, Hello { browser: String }, Offer(Request) }
#[derive(Serialize, Deserialize)] pub enum FromApp {
    Ok,
    Rules { catch: bool, min_bytes: u64, skip_sites: Vec<String>, video_button: bool },
    Accepted { id: Id },
    Refused,
}
/// None: another Swath already owns the pipe.
/// `sent` hears whether each reply was written. False: what the reply promised must be undone.
pub fn serve(
    handler: impl Fn(ToApp) -> FromApp + Send + Sync + 'static,
    sent: impl Fn(FromApp, bool) + Send + Sync + 'static,
) -> std::io::Result<Option<Server>>;
pub fn call(m: &ToApp, wait: Duration) -> std::io::Result<FromApp>;
pub mod browsers {
    // `swath_core::BROWSERS` has a row for each browser, see BROWSERS.md.
    pub fn installed(browser: &Browser) -> bool;
    /// The browser that has started this program: the extension does not know Brave from Chrome.
    pub fn started_by() -> Option<&'static Browser>;
    /// Tells those of `browsers` that are installed where the host is. Safe to repeat.
    pub fn register(host_exe: &Path, data_dir: &Path, browsers: &[Browser]) -> std::io::Result<()>;
    pub fn extension_dir(browser: &Browser) -> PathBuf; // next to the running exe
}
```

- Pipe: `\\.\pipe\swath-<user name>`, first instance only, local machine only, current user only. Messages are one JSON line, at most 1 MiB.
- `swath-host.exe` is a console program that the browser starts. Native messaging framing on stdio. It starts `swath.exe --background` from its own folder when the pipe is missing (breakaway from job, no console), calls `AllowSetForegroundWindow` for the pipe's server process, then forwards one message and writes the reply.
- Extension: one `background.js`, two manifests (Chrome and Edge; Firefox), built into `extension/chromium` and `extension/firefox` by a small script. Fixed extension ID through `key`. The private key is not kept.
- Chrome and Edge: hold in `downloads.onDeterminingFilename`, offer, wait at most 10 s. Accepted: cancel and erase. Anything else: `suggest()` and the browser carries on. Firefox: blocking `webRequest.onHeadersReceived`, cancel only after acceptance.
- Leave to the browser: anything but GET, `blob:`, `data:`, files under `min_bytes`, sites in `skip_sites`, clicks with Alt held, and every failure.
- Right-click menu item on links: "Download with Swath". When the link opens a web page, Swath looks for its video (`docs/SITES.md`).

## App (`app/`)

- `eframe`/`egui`, own title bar, rounded window through DWM. Fonts load from `C:\Windows\Fonts`: `segoeui.ttf`, `seguisb.ttf`, `constan.ttf` (titles), `SegoeIcons.ttf` (icons). If one is missing, fall back and keep running.
- Windows: main (960×620, at least 720×440), capture (420 wide), add link, finished. Exact layout, text and spacing come from Figma.
- One process. A second start sends `Show` and exits. `--background` starts in the tray.
- Closing the main window keeps the app in the tray when `keep_running` is on.
- Capture window (and the finished notice in the same window): in the middle of the monitor the person works on, which is the one with the foreground window, else the one with the mouse pointer; on top, ignores clicks and keys for its first 500 ms. Enter saves; Cancel, Esc and the cross delete at once. The download already runs in the background, for every link and file type; no window shows that before the answer (no bar, percent, speed or question about it).
- Progress in the same window after Save or Download (Figma section 8, nodes 4:371 and 4:504): received and total size, parts bar, percent, speed, time left, Cancel and Pause or Resume. Title bar: minimise to tray, minimise, close. It is an ordinary window then, not on top. Closing it does not stop the download. Minimised to the tray, a click on the tray icon brings it back. Cancel asks once, because the file was wanted. When the file is complete the window shows the check mark. The newest download has the window; the others are in the main window.
- Finished: "Show in folder", "Copy", "Open". Copy puts the file itself into the clipboard (`CF_HDROP`, copy, never move) and its path as text, for programs that take no files, also as "Copy file" in the menu of finished files in the main window.
- Many links at once: "Add a link", the box on the first screen and Ctrl+V in the main window take a whole list, up to 1000 from the clipboard, also with other words between the links ("Part 1", "500 MB"). Only a word that looks like a link and is none (`a.org/2.rar`, `ftp://...`) stops it, because a file would be missing. By itself Swath offers only a copy that is nothing but links.
- "Download finished" has Minimise in its title bar (asked 2026-12-25); its taskbar button says "Finished." and the file name then, and the next finished file opens the window again. It stays, on top, until the person closes it (asked 2026-12-25; before, it went after 10 s). A new question or the progress of a newer download takes the window. With "Tell me when a file finishes" off it comes only when the pop-up of that download is open.
- A link in the clipboard: when the person opens Swath or comes back to it, "Add a link" opens by itself with the link filled in, once per copy. Not for links already in the list or copied from Swath. The clipboard is read only at that moment, and no server is asked before the answer. Settings > General, "Ask about links I copied" (`offer_copied`, on by default), switches it off; the clipboard is then not read at all for this.
- Bring to front: `SetForegroundWindow`; when Windows refuses, stay on top without focus and flash the taskbar.
- Empty screen (Figma section 11): a box to paste links into, with "Download", does in place what the window "Add a link" does. While no browser is connected, "Connect your browser" stands centred at the bottom as the main button, its text below it. The close button of the progress window has the hint "Close. The download goes on."
- "Connect" in Settings > Browsers opens the browser and a small setup window on top of it (Figma section 10): page address copied, extension folder to drag onto the page, check mark as soon as the extension reports in. Details in `docs/BROWSERS.md`.
- Light, Dark and System (same as Windows), changing live: a row at the bottom of the left bar in Settings, below the speed box (Figma section 9), no longer on page General. Windows animation setting off means no motion.
- Motion (soft). One curve everywhere, quick start and long soft end: cubic-bezier(0.165, 0.84, 0.44, 1). Motion answers something the person did or a change of state; nothing moves by itself or in a loop.
  - Press: a button, row button or switch shrinks to 98 % while held, 100 ms. Hover colours blend in 100 ms.
  - Switch: the knob slides over in 180 ms while the track colour blends; while held, the knob is a little wider (20 instead of 16) towards the side it will go to. Check box: the tick is drawn in 140 ms. Radio button: the dot grows from the middle, 140 ms. Choice rows and the theme row: the highlight slides from the old to the new choice, 180 ms.
  - Icons that change their meaning (pause and resume, copy and check mark) blend, the new one grows from 80 %, 140 ms. A finished download draws its check mark once.
  - Settings page change: the highlight slides to the new entry in 180 ms; the new page fades in and rises 6 px in 160 ms, the old one is gone at once.
  - Main window to Settings and back: content comes 12 px from the right, going back from the left, with a fade, 200 ms; the lists in the left bar fade; the speed box stays where it is.
  - Menus and drop-downs: fade and grow from 97 % at the place they belong to, 140 ms; closing 80 ms.
  - Pop-ups: content fades in and rises 8 px, 200 ms. From question to progress to check mark the old content fades out first (90 ms), then the new one comes, so that words never lie on top of each other; and in a window of another height a still picture of the empty pop-up stands behind it (`win::look`), it takes its new size out of sight, and fades in. A resize costs some 30 ms, so a window that grows step by step can never be smooth. Measured: 100 frames per second on the 100 Hz monitor.
  - List: a new row opens and a removed one closes in 180 ms; the parts bar and percent run smoothly between updates.
  - Theme change: colours blend in 200 ms.
  - A click works at once, also during a motion, and a motion that is interrupted goes on from where it is. No frames are drawn when nothing moves (idle CPU stays 0 %).
  - With "Animation effects" off in Windows everything changes at once.
- Every control works with the keyboard, has a visible focus ring and an accessible name.
- Repaint only when something changed. Idle in the tray uses no measurable CPU.

Colours (light, dark):

| Token | Light | Dark |
|---|---|---|
| shell | #DFE0D8 | #1C1D1A |
| shell_tone | #D2D3CA | #2C2D29 |
| raised | #F6F6F2 | #393B35 |
| canvas | #FAFAF7 | #272824 |
| canvas_tone | #EFEFEA | #31332E |
| line | #CDCEC5 | #3A3C36 |
| outline | #7E8077 | #82847A |
| text | #23241F | #E6E5DA |
| text_2 | #565850 | #A9AAA0 |
| track | #D6D7CE | #43453E |
| moss | #3F6B52 | #9CC7A8 |
| waiting | #7D4F0C | #DDB06A |
| failed | #A8382B | #F0968A |

Words for states:

| State | Words |
|---|---|
| Waiting | Waiting, next in line. Saving to Documents |
| Connecting | Connecting to example.com |
| Downloading | 3.6 of 5.8 GB, saving to Compressed |
| Paused | Paused at 41% |
| Retrying, ServerBusy | Server asked us to wait. Trying again in 0:42 |
| Retrying, Dropped | Connection dropped. Trying again in 0:05 |
| Retrying, Offline | You're offline. Downloads carry on when the connection is back. |
| Failed, LinkExpired | Link expired. The 41% you have is kept. |
| Failed, NotFound | The file is no longer on the server. |
| Failed, FileChanged | The file on the server has changed. Start again to get the new one. |
| Failed, DiskFull | Not enough space. This file needs 2.1 GB more. |
| Checking | Checking the file |
| Finished | 1.2 GB in Video |

## Done means

1. A 1 GB file from a local server that slows each connection to 1.2 MB/s reaches at least 90% of 32 × 1.2 MB/s, and its SHA-256 matches.
2. One fast connection is not slower than `curl` by more than 5% on the same file.
3. Kill the process mid-download, start again, finish: SHA-256 matches.
4. A server that ignores ranges, changes the file mid-way, drops connections, sends 429 or 503, omits the length or lies in `Content-Range` never produces a wrong file that is marked finished.
5. A 100 Mbps limit holds within 5% over 20 s.
6. A download clicked in Chrome opens the capture window; refusing or closing the app lets Chrome finish it.
7. Every screen matches its Figma frame in light and dark.
