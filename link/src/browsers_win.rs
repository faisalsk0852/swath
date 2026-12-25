//! Browsers on Windows: found and told about the host through the registry.
use super::{Browser, HOST, manifest};
use crate::owner::wide;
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

pub fn find(browser: Browser) -> Option<PathBuf> {
    let exe = ["chrome.exe", "msedge.exe", "firefox.exe"][browser as usize];
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
    let path = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().find_map(|root| read(root, &key, ""))?;
    Some(path.trim_matches('"').into())
}

pub fn start(browser: Browser, args: &[&OsStr]) -> io::Result<()> {
    let exe = find(browser).ok_or(io::ErrorKind::NotFound)?;
    Command::new(exe).args(args).spawn().map(drop)
}

/// The process that has a window of this browser, and when it started. Edge and Chrome often run
/// without a window; that does not count. With several, the one that started first.
pub fn open_process(browser: Browser) -> Option<(u32, SystemTime)> {
    let exe = find(browser)?;
    // Also used by other programs that are built on Chromium or on Firefox.
    let class = wide(["Chrome_WidgetWin_1", "Chrome_WidgetWin_1", "MozillaWindowClass"][browser as usize]);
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

/// Writes the host manifests to `data_dir` and the three HKCU keys.
pub fn register(host_exe: &Path, data_dir: &Path) -> io::Result<()> {
    register_under("Software", host_exe, data_dir)
}

fn register_under(root: &str, host_exe: &Path, data_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let (chromium, firefox) = (data_dir.join("host-chromium.json"), data_dir.join("host-firefox.json"));
    fs::write(&chromium, manifest(Browser::Chrome, host_exe))?;
    fs::write(&firefox, manifest(Browser::Firefox, host_exe))?;
    for (maker, manifest) in [(r"Google\Chrome", &chromium), (r"Microsoft\Edge", &chromium), ("Mozilla", &firefox)] {
        write(&format!(r"{root}\{maker}\NativeMessagingHosts\{HOST}"), "", manifest)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browsers::{CHROMIUM_ID, FIREFOX_ID};
    use serde_json::json;
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;

    /// A place in the registry and on disk that goes away again.
    struct Throwaway(String, PathBuf);
    impl Drop for Throwaway {
        fn drop(&mut self) {
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
            let _ = fs::remove_dir_all(&self.1);
        }
    }

    #[test]
    fn registers_all_three_twice() {
        let unique = format!("SwathTest-register-{}", std::process::id());
        let place = Throwaway(format!(r"Software\{unique}"), std::env::temp_dir().join(&unique));
        let Throwaway(root, dir) = &place;
        let host = Path::new(r"C:\Program Files\Swäth\swath-host.exe");
        register_under(root, Path::new("old.exe"), dir).unwrap();
        register_under(root, host, dir).unwrap();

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
}
