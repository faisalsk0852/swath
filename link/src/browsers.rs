//! Tells the browsers where `swath-host` is and which extension may start it.
use serde_json::json;
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};
use swath_core::Browser;

// The same functions with the same names for each system.
#[cfg_attr(windows, path = "browsers_win.rs")]
#[cfg_attr(target_os = "macos", path = "browsers_mac.rs")]
mod system;

const HOST: &str = "app.swath.host";
/// Follows from `key` in `extension/src/manifest.chromium.json`; a test there compares them.
const CHROMIUM_ID: &str = "khonmmdpcfpplfncjcdghibmapkienfj";
const FIREFOX_ID: &str = "swath@swath.app";
/// Signed by Mozilla, next to the folder `firefox`. As long as it is missing, Firefox takes the
/// add-on only by hand and forgets it at its end. The browsers that are built on it do the same.
const SIGNED_ADDON: &str = "swath.xpi";

pub fn installed(browser: &Browser) -> bool {
    system::find(browser).is_some()
}

/// The process of this browser while it is open, and when it started.
pub(crate) fn open_process(browser: &Browser) -> Option<(u32, SystemTime)> {
    system::open_process(browser)
}

/// The browser that has started this program. The extension cannot tell: to it Brave, Vivaldi and Opera look like
/// Chrome, and Zen and its like look like Firefox. None: a program that is not in the table.
pub fn started_by() -> Option<&'static Browser> {
    who(system::above())
}

/// `above`: the programs above this one, the nearest first.
fn who(mut above: impl Iterator<Item = String>) -> Option<&'static Browser> {
    // Chromium may start a host through cmd.exe. Nothing else is skipped: a browser that is not in the table may
    // itself have been started by one that is.
    let is_shell = |p: &str| p.rsplit('\\').next().is_some_and(|name| name.eq_ignore_ascii_case("cmd.exe"));
    system::browser_of(&above.find(|p| !is_shell(p))?)
}

/// What the person has to do after [`connect`].
#[derive(Debug, PartialEq)]
pub enum Connect {
    /// Only say yes: Firefox asks whether to add the signed add-on.
    Asked,
    /// Add the extension by hand. The browser is open.
    ByHand {
        /// To drag onto the page of extensions in Chrome and its like.
        folder: PathBuf,
        /// What the person pastes first: in Chrome and its like the address of that page, into the empty
        /// tab; in Firefox and its like the path of the file, into the window of "Load Temporary Add-on".
        /// On the Mac that window takes a path only after Shift+Cmd+G.
        paste: String,
    },
}

/// Opens the browser for adding the extension. Only for a press on "Connect". `register` has to
/// come first, or the extension will not find Swath.
pub fn connect(browser: &Browser) -> io::Result<Connect> {
    // On the Mac a browser runs on without a window. Opened once more, it makes one if it has none.
    let has_window = || cfg!(windows) && open_process(browser).is_some();
    connect_with(browser, extension_dir(browser), has_window, |args| system::start(browser, args))
}

fn connect_with(
    browser: &Browser,
    folder: PathBuf,
    has_window: impl Fn() -> bool,
    start: impl Fn(&[&OsStr]) -> io::Result<()>,
) -> io::Result<Connect> {
    if !browser.firefox {
        // They do not open their page of extensions for a program, so the person pastes the address.
        // That works only in a window of its own: in the window with the tabs of the last time,
        // "about:blank" stays in the address bar and the paste goes behind it.
        if !has_window() {
            start(&[])?;
        }
        start(&["--new-window".as_ref(), "about:blank".as_ref()])?;
        return Ok(Connect::ByHand { folder, paste: browser.page.into() });
    }
    let signed = folder.with_file_name(SIGNED_ADDON);
    if signed.is_file() {
        start(&[signed.as_os_str()])?;
        return Ok(Connect::Asked);
    }
    start(&[browser.page.as_ref()])?;
    let paste = folder.join("manifest.json").display().to_string();
    Ok(Connect::ByHand { folder, paste })
}

/// Tells those of `browsers` that are installed where `host_exe` is, for this account only. Safe to repeat. One that
/// is installed later has its turn at the next start of Swath, or with "Connect". One that fails does not stop the others.
pub fn register(host_exe: &Path, data_dir: &Path, browsers: &[Browser]) -> io::Result<()> {
    system::register(host_exe, data_dir, browsers.iter().filter(|b| installed(b)))
}

/// What a browser wants to read about the host.
fn manifest(browser: &Browser, host_exe: &Path) -> String {
    let (who, extension) = match browser.firefox {
        true => ("allowed_extensions", FIREFOX_ID.into()),
        false => ("allowed_origins", format!("chrome-extension://{CHROMIUM_ID}/")),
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
pub fn extension_dir(browser: &Browser) -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    extensions(&exe).join(if browser.firefox { "firefox" } else { "chromium" })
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
    extensions(&std::env::current_exe().unwrap_or_default()).join(SIGNED_ADDON).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs};
    use swath_core::browser;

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
        let connect = |id, has_window| {
            let start = |args: &[&OsStr]| {
                started.borrow_mut().push(args.join(OsStr::new(" ")).into_string().unwrap());
                Ok(())
            };
            connect_with(browser(id).unwrap(), folder.clone(), || has_window, start).unwrap()
        };
        let by_hand = |paste: &str| Connect::ByHand { folder: folder.clone(), paste: paste.into() };

        assert_eq!(connect("chrome", true), by_hand("chrome://extensions"));
        assert_eq!(started.take(), ["--new-window about:blank"]);
        assert_eq!(connect("edge", false), by_hand("edge://extensions"));
        assert_eq!(started.take(), ["", "--new-window about:blank"]);
        assert_eq!(connect("opera-gx", true), by_hand("opera://extensions"));
        assert_eq!(started.take(), ["--new-window about:blank"]);
        assert_eq!(connect("firefox", false), by_hand(folder.join("manifest.json").to_str().unwrap()));
        assert_eq!(started.take(), ["about:debugging#/runtime/this-firefox"]);

        // From the day the signed file lies there, Firefox gets it.
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("swath.xpi"), "stand-in").unwrap();
        for id in ["firefox", "zen"] {
            assert_eq!(connect(id, false), Connect::Asked);
            assert_eq!(started.take(), [dir.join("swath.xpi").to_str().unwrap()]);
        }
        fs::remove_dir_all(&dir).unwrap();

        let missing = |_: &[&OsStr]| Err(io::ErrorKind::NotFound.into());
        assert!(connect_with(browser("chrome").unwrap(), folder.clone(), || true, missing).is_err());
    }

    #[test]
    fn the_browser_is_the_nearest_program_above() {
        let who = |above: &[&str]| who(above.iter().map(|p| (*p).into())).map(|b| b.id);
        let shell = r"C:\Windows\System32\cmd.exe";
        let brave = if cfg!(windows) { r"C:\Brave\brave.exe" } else { "Brave Browser" };
        assert_eq!(who(&[brave, "explorer.exe"]), Some("brave"));
        assert_eq!(who(&[shell, brave]), Some("brave"));
        assert_eq!(who(&["another browser", brave]), None, "Brave has only opened the other one");
        assert_eq!(who(&[shell]), None);
        assert_eq!(who(&[]), None);
        assert_eq!(started_by(), None, "no browser runs the tests");
    }
}
