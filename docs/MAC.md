# Swath for the Mac

Design approved on 2026-12-25: the look of Windows with the ways of the Mac. It works on macOS 13 and later, on Apple silicon and Intel.

## How the code is split

- One program, one set of files. Only what talks to the system exists twice, and nobody else asks which system it is.
- `app/src/win.rs` and `app/src/mac.rs` have the same functions with the same names; `main.rs` takes one of them as `win`. `engine` and `link` do the same inside their own folders.
- Windows stays exactly as it is: the same behaviour, and all of its tests pass.
- Where the two have to look different (window buttons, fonts, symbols, words, shortcuts), a small `cfg!(target_os = "macos")` stands at that place.

## What only the Mac has, in `mac.rs`

These have no twin in `win.rs`, so calls to them stand behind `#[cfg(target_os = "macos")]`.

- `pub type HWND = *mut c_void;` is the `NSWindow`.
- `pub fn symbol(name: &str, points: f32, scale: f32, strong: bool) -> Option<egui::ColorImage>`: one of Apple's symbols as a white picture with transparency, made by `NSImage`.
- `pub fn place_buttons(w: HWND, left: f32, middle: f32)`: puts the red, yellow and green button of a window there, in points from its top left corner.
- `pub fn allow_buttons(w: HWND, minimise: bool, zoom: bool)`: greys out the ones a small window has no use for.
- `pub fn dock(share: Option<f32>, count: usize)`: the bar and the number on the icon in the Dock. None and 0: the plain icon. Call it all the time, it draws at most twice a second.
- `pub fn show_in_dock(on: bool)`: without a window Swath lives in the menu bar only.
- `pub fn on_reopen(f: impl Fn() + 'static)`: calls `f` when somebody clicks the icon in the Dock or starts Swath.app a second time, because macOS starts no second process then. Once, on the main thread, after the event loop runs.
- `pub fn minimise(w: HWND)` and `pub fn zoom(w: HWND)`: what the yellow and the green button do.
- `pub fn plain_menus()`: before the menu bar is made. Keeps AppKit from adding entries of its own to it (dictation, emoji, tabs).
- `pub fn drag_folder(w: HWND, folder: &Path)` is in both files, but returns at once on the Mac. `pub fn drag_ended() -> bool` is true once after the person has let go.
- `pub fn edit(action: &str)`: sends "cut:", "copy:", "paste:", "selectAll:", "undo:" or "redo:" to whatever has the keyboard, and ignores anything else. For macOS's own dialogs, while no window of Swath has the keyboard.
- `pub fn may_shut_down()`: when the person chooses "Shut down" for the time when all is done. macOS asks them once whether Swath may, and later nobody is there to answer.
- `pub fn lasting_exe() -> io::Result<PathBuf>`: where the program is. An error with a sentence for the person when macOS runs it from a place that goes away again (App Translocation).

## Words

| Windows | Mac |
|---|---|
| Start with Windows, as soon as you sign in | Open at login, as soon as you log in |
| Find the app beside the clock. | Find Swath in the menu bar. |
| Show in folder | Show in Finder |
| Delete file, Recycle Bin | Move to Trash, Trash |
| Programs (exe, msi) | Apps (dmg, pkg) |
| Ctrl | ⌘ |
| Enter | Return |
| Hold Alt | Hold Option (⌥) |
| C: has 412 GB free. | This Mac has 412 GB free. |
| Minimise to tray | To the menu bar |

## Installing without Apple's signature

Swath has no paid certificate, so macOS stops it once after a download with a browser.

- One line in Terminal: `tools/mac/install.sh`, loaded with `curl`. Files that Terminal loads get no mark, so macOS asks nothing.
- Or drag Swath into Applications, then once `xattr -dr com.apple.quarantine /Applications/Swath.app`.

## What macOS forbids

- Since version 27 the folders of other apps in `~/Library/Application Support` are protected, also when the app is not installed. The four folders `NativeMessagingHosts` of Chrome, Edge, Brave and Firefox are the exception. So Swath tells only those browsers about itself that are installed.
- Most of the others look into one of these four: Brave, Opera and Opera GX into Chrome's, and Zen, Waterfox, LibreWolf and Floorp into Firefox's ([BROWSERS.md](BROWSERS.md) has the sources; [AdGuard](https://adguard.com/kb/adguard-for-mac/solving-problems/browser-assistant-macos-27/) says the same about Opera and Zen). Only Vivaldi and Chromium have a folder of their own, and macOS may refuse it. "Connect" then says so in the row of that browser, and all others work.

## Not in it

Safari: an extension for it has to be an app of its own, made with Xcode.
