//! Tells Chrome, Edge and Firefox where `swath-host.exe` is and which extension may start it.
use crate::owner::wide;
use serde_json::json;
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
    time::{Duration, SystemTime},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HWND},
    System::{
        Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
        },
        Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    },
    UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId, IsWindowVisible},
};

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
        self.exe().is_some()
    }

    fn exe(self) -> Option<PathBuf> {
        let exe = ["chrome.exe", "msedge.exe", "firefox.exe"][self as usize];
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        let path = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().find_map(|root| read(root, &key, ""))?;
        Some(path.trim_matches('"').into())
    }

    /// The name of its page of extensions, which Chrome and Edge open only for the person.
    fn page(self) -> &'static str {
        ["chrome://extensions", "edge://extensions", "about:debugging#/runtime/this-firefox"][self as usize]
    }

    fn start(self, args: &[&OsStr]) -> io::Result<()> {
        let exe = self.exe().ok_or(io::ErrorKind::NotFound)?;
        Command::new(exe).args(args).spawn().map(drop)
    }

    /// The process that has a window of this browser, and when it started. Edge and Chrome often run
    /// without a window; that does not count. With several, the one that started first.
    pub(crate) fn open_process(self) -> Option<(u32, SystemTime)> {
        let exe = self.exe()?;
        // Also used by other programs that are built on Chromium or on Firefox.
        let class = wide(["Chrome_WidgetWin_1", "Chrome_WidgetWin_1", "MozillaWindowClass"][self as usize]);
        let (mut window, mut found) = (null_mut(), None);
        loop {
            window = unsafe { FindWindowExW(null_mut(), window, class.as_ptr(), null_mut()) };
            if window.is_null() {
                return found;
            }
            if unsafe { IsWindowVisible(window) } == 0 {
                continue;
            }
            let Some((id, path, started)) = process(window) else { continue };
            if path.file_name() == exe.file_name() && found.is_none_or(|(_, first)| started < first) {
                found = Some((id, started));
            }
        }
    }
}

/// The process that a window belongs to: its id, program and start.
fn process(window: HWND) -> Option<(u32, PathBuf, SystemTime)> {
    let (mut id, mut path, mut length) = (0, [0u16; 1024], 1024);
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    unsafe {
        GetWindowThreadProcessId(window, &mut id);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return None;
        }
        let known = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) != 0
            && GetProcessTimes(process, created, ended, kernel, user) != 0;
        CloseHandle(process);
        if !known {
            return None;
        }
    }
    let ticks = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    let since_1970 = ticks.checked_sub(116_444_736_000_000_000)?; // counts 100 ns from 1601
    let started = SystemTime::UNIX_EPOCH + Duration::from_nanos(since_1970 * 100);
    Some((id, String::from_utf16_lossy(&path[..length as usize]).into(), started))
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
        /// tab; in Firefox the path of the file, into the window of "Load Temporary Add-on".
        paste: String,
    },
}

/// Opens the browser for adding the extension. Only for a press on "Connect". `register` has to
/// come first, or the extension will not find Swath.
pub fn connect(browser: Browser) -> io::Result<Connect> {
    connect_with(browser, extension_dir(browser), || browser.open_process().is_some(), |args| browser.start(args))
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

/// A text under a key; the name "" is the key's default value.
fn read(root: HKEY, key: &str, name: &str) -> Option<String> {
    let (key, name, mut text, mut size) = (wide(key), wide(name), [0u16; 1024], 2048);
    let (kind, out) = (null_mut(), text.as_mut_ptr().cast());
    let error = unsafe { RegGetValueW(root, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, kind, out, &mut size) };
    (error == 0).then(|| String::from_utf16_lossy(&text[..(size as usize / 2).saturating_sub(1)]))
}

fn write(key: &str, name: &str, value: impl AsRef<OsStr>) -> io::Result<()> {
    let (key, name, value) = (wide(key), wide(name), wide(value));
    let (data, size) = (value.as_ptr().cast(), size_of_val(&value[..]) as u32);
    match unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, data, size) } {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

/// Writes the host manifests to `data_dir` and the three HKCU keys. Safe to repeat.
pub fn register(host_exe: &Path, data_dir: &Path) -> io::Result<()> {
    register_under("Software", host_exe, data_dir)
}

fn register_under(root: &str, host_exe: &Path, data_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let manifest = |file: &str, who: &str, extension: &str| {
        let path = data_dir.join(file);
        let json = json!({
            "name": HOST,
            "description": "Hands downloads to Swath",
            "path": host_exe.to_string_lossy(),
            "type": "stdio",
            who: [extension],
        });
        fs::write(&path, format!("{json:#}")).map(|_| path)
    };
    let origin = format!("chrome-extension://{CHROMIUM_ID}/");
    let chromium = manifest("host-chromium.json", "allowed_origins", &origin)?;
    let firefox = manifest("host-firefox.json", "allowed_extensions", FIREFOX_ID)?;
    for (maker, manifest) in [(r"Google\Chrome", &chromium), (r"Microsoft\Edge", &chromium), ("Mozilla", &firefox)] {
        write(&format!(r"{root}\{maker}\NativeMessagingHosts\{HOST}"), "", manifest)?;
    }
    Ok(())
}

/// The folder a person loads into the browser, next to the running exe.
pub fn extension_dir(browser: Browser) -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name("extension").join(if browser == Browser::Firefox { "firefox" } else { "chromium" })
}

/// Is the add-on for Firefox signed? Then Firefox keeps it.
pub fn signed() -> bool {
    extension_dir(Browser::Firefox).with_file_name(SIGNED_ADDON).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;

    struct Cleanup(String, PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
            let _ = fs::remove_dir_all(&self.1);
        }
    }

    /// A place in the registry and on disk that goes away again.
    fn throwaway(test: &str) -> (String, PathBuf, Cleanup) {
        let unique = format!("SwathTest-{test}-{}", std::process::id());
        let (root, dir) = (format!(r"Software\{unique}"), std::env::temp_dir().join(&unique));
        (root.clone(), dir.clone(), Cleanup(root, dir))
    }

    #[test]
    fn registers_all_three_twice() {
        let (root, dir, _cleanup) = throwaway("register");
        let host = Path::new(r"C:\Program Files\Swäth\swath-host.exe");
        register_under(&root, Path::new("old.exe"), &dir).unwrap();
        register_under(&root, host, &dir).unwrap();

        let origin = format!("chrome-extension://{CHROMIUM_ID}/");
        for (maker, who, extension) in [
            (r"Google\Chrome", "allowed_origins", origin.as_str()),
            (r"Microsoft\Edge", "allowed_origins", &origin),
            ("Mozilla", "allowed_extensions", FIREFOX_ID),
        ] {
            let key = format!(r"{root}\{maker}\NativeMessagingHosts\app.swath.host");
            let file = read(HKEY_CURRENT_USER, &key, "").unwrap();
            let json: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(json["name"], "app.swath.host");
            assert_eq!(json["type"], "stdio");
            assert_eq!(json["path"], host.to_str().unwrap());
            assert_eq!(json[who], json!([extension]));
        }
    }

    #[test]
    fn opens_the_browser_and_says_what_to_paste() {
        let (_root, dir, _cleanup) = throwaway("connect");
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

        let missing = |_: &[&OsStr]| Err(io::ErrorKind::NotFound.into());
        assert!(connect_with(Browser::Chrome, folder.clone(), || true, missing).is_err());
    }
}
