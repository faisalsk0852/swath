//! Tells Chrome, Edge and Firefox where `swath-host` is and which extension may start it.
use serde_json::json;
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

// The same functions with the same names for each system.
#[cfg_attr(windows, path = "browsers_win.rs")]
#[cfg_attr(target_os = "macos", path = "browsers_mac.rs")]
mod system;

const HOST: &str = "app.swath.host";
/// Follows from `key` in `extension/src/manifest.chromium.json`; a test there compares them.
const CHROMIUM_ID: &str = "khonmmdpcfpplfncjcdghibmapkienfj";
const FIREFOX_ID: &str = "swath@swath.app";
/// Signed by Mozilla, next to the folder `firefox`. As long as it is missing, Firefox takes the
/// add-on only by hand and forgets it at its end.
const SIGNED_ADDON: &str = "swath.xpi";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Browser {
    Chrome,
    Edge,
    Firefox,
}

impl Browser {
    pub const ALL: [Browser; 3] = [Browser::Chrome, Browser::Edge, Browser::Firefox];

    /// As in `Request::browser` and `Settings::browsers_off`.
    pub fn id(self) -> &'static str {
        ["chrome", "edge", "firefox"][self as usize]
    }

    pub fn name(self) -> &'static str {
        ["Chrome", "Edge", "Firefox"][self as usize]
    }

    pub fn installed(self) -> bool {
        system::find(self).is_some()
    }

    /// The name of its page of extensions, which Chrome and Edge open only for the person.
    fn page(self) -> &'static str {
        ["chrome://extensions", "edge://extensions", "about:debugging#/runtime/this-firefox"][self as usize]
    }

    /// The process of this browser while it is open, and when it started.
    pub(crate) fn open_process(self) -> Option<(u32, SystemTime)> {
        system::open_process(self)
    }
}

/// What the person has to do after [`connect`].
#[derive(Debug, PartialEq)]
pub enum Connect {
    /// Only say yes: Firefox asks whether to add the signed add-on.
    Asked,
    /// Add the extension by hand. The browser is open.
    ByHand {
        /// To drag onto the page of extensions in Chrome and Edge.
        folder: PathBuf,
        /// What the person pastes first: in Chrome and Edge the address of that page, into the empty
        /// tab; in Firefox the path of the file, into the window of "Load Temporary Add-on". On the
        /// Mac that window takes a path only after Shift+Cmd+G.
        paste: String,
    },
}

/// Opens the browser for adding the extension. Only for a press on "Connect". `register` has to
/// come first, or the extension will not find Swath.
pub fn connect(browser: Browser) -> io::Result<Connect> {
    // On the Mac a browser runs on without a window. Opened once more, it makes one if it has none.
    let has_window = || cfg!(windows) && browser.open_process().is_some();
    connect_with(browser, extension_dir(browser), has_window, |args| system::start(browser, args))
}

fn connect_with(
    browser: Browser,
    folder: PathBuf,
    has_window: impl Fn() -> bool,
    start: impl Fn(&[&OsStr]) -> io::Result<()>,
) -> io::Result<Connect> {
    if browser != Browser::Firefox {
        // They do not open their page of extensions for a program, so the person pastes the address.
        // That works only in a window of its own: in the window with the tabs of the last time,
        // "about:blank" stays in the address bar and the paste goes behind it.
        if !has_window() {
            start(&[])?;
        }
        start(&["--new-window".as_ref(), "about:blank".as_ref()])?;
        return Ok(Connect::ByHand { folder, paste: browser.page().into() });
    }
    let signed = folder.with_file_name(SIGNED_ADDON);
    if signed.is_file() {
        start(&[signed.as_os_str()])?;
        return Ok(Connect::Asked);
    }
    start(&[browser.page().as_ref()])?;
    let paste = folder.join("manifest.json").display().to_string();
    Ok(Connect::ByHand { folder, paste })
}

/// Tells the three browsers where `host_exe` is, for this account only. Safe to repeat.
pub fn register(host_exe: &Path, data_dir: &Path) -> io::Result<()> {
    system::register(host_exe, data_dir)
}

/// What a browser wants to read about the host.
fn manifest(browser: Browser, host_exe: &Path) -> String {
    let (who, extension) = match browser {
        Browser::Firefox => ("allowed_extensions", FIREFOX_ID.into()),
        _ => ("allowed_origins", format!("chrome-extension://{CHROMIUM_ID}/")),
    };
    let json = json!({
        "name": HOST,
        "description": "Hands downloads to Swath",
        "path": host_exe.to_string_lossy(),
        "type": "stdio",
        who: [extension],
    });
    format!("{json:#}")
}

/// The folder a person loads into the browser.
pub fn extension_dir(browser: Browser) -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    extensions(&exe).join(if browser == Browser::Firefox { "firefox" } else { "chromium" })
}

/// Next to the running program. An app for the Mac has a folder of its own for what is no program.
fn extensions(exe: &Path) -> PathBuf {
    match exe.parent() {
        Some(programs) if programs.ends_with("Contents/MacOS") => programs.with_file_name("Resources").join("extension"),
        _ => exe.with_file_name("extension"),
    }
}

/// Is the add-on for Firefox signed? Then Firefox keeps it.
pub fn signed() -> bool {
    extension_dir(Browser::Firefox).with_file_name(SIGNED_ADDON).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs};

    #[test]
    fn finds_the_extension() {
        let place = |exe: &str| extensions(Path::new(exe));
        assert_eq!(place("/Applications/Swath.app/Contents/MacOS/swath"), Path::new("/Applications/Swath.app/Contents/Resources/extension"));
        assert_eq!(place("/target/debug/swath"), Path::new("/target/debug/extension"));
    }

    #[test]
    fn opens_the_browser_and_says_what_to_paste() {
        let dir = std::env::temp_dir().join(format!("swath-connect-{}", std::process::id()));
        let folder = dir.join("firefox");
        let started = RefCell::new(vec![]);
        let connect = |browser, has_window| {
            let start = |args: &[&OsStr]| {
                started.borrow_mut().push(args.join(OsStr::new(" ")).into_string().unwrap());
                Ok(())
            };
            connect_with(browser, folder.clone(), || has_window, start).unwrap()
        };
        let by_hand = |paste: &str| Connect::ByHand { folder: folder.clone(), paste: paste.into() };

        assert_eq!(connect(Browser::Chrome, true), by_hand("chrome://extensions"));
        assert_eq!(started.take(), ["--new-window about:blank"]);
        assert_eq!(connect(Browser::Edge, false), by_hand("edge://extensions"));
        assert_eq!(started.take(), ["", "--new-window about:blank"]);
        assert_eq!(connect(Browser::Firefox, false), by_hand(folder.join("manifest.json").to_str().unwrap()));
        assert_eq!(started.take(), ["about:debugging#/runtime/this-firefox"]);

        // From the day the signed file lies there, Firefox gets it.
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("swath.xpi"), "stand-in").unwrap();
        assert_eq!(connect(Browser::Firefox, false), Connect::Asked);
        assert_eq!(started.take(), [dir.join("swath.xpi").to_str().unwrap()]);
        fs::remove_dir_all(&dir).unwrap();

        let missing = |_: &[&OsStr]| Err(io::ErrorKind::NotFound.into());
        assert!(connect_with(Browser::Chrome, folder.clone(), || true, missing).is_err());
    }
}
