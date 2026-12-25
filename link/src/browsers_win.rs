//! Browsers on Windows: found and told about the host through the registry.
use super::{HOST, manifest};
use crate::owner::wide;
use std::{
    collections::HashMap,
    env,
    ffi::OsStr,
    fs, io, iter,
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
    time::{Duration, SystemTime},
};
pub use swath_core::by_exe as browser_of;
use swath_core::{Browser, browser};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        },
        Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
        },
        Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    },
    UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId, IsWindowVisible},
};

pub fn find(browser: &Browser) -> Option<PathBuf> {
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{}", browser.exe);
    let noted = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().filter_map(|root| read(root, &key, ""));
    // Where an installer puts a browser for one person, and for all.
    let bases = [("LOCALAPPDATA", ""), ("LOCALAPPDATA", "Programs"), ("ProgramFiles", ""), ("ProgramFiles(x86)", "")];
    let bases = bases.into_iter().filter_map(|(base, below)| Some(Path::new(&env::var_os(base)?).join(below)));
    first(browser, noted.map(|path| path.trim_matches('"').into()), bases)
}

/// `noted`: what the registry says. Not every installer leaves a note there, one may outlive its browser, and it may
/// be about Chromium where we look for Chrome, because their programs have the same name.
fn first(
    browser: &Browser,
    noted: impl Iterator<Item = PathBuf>,
    bases: impl Iterator<Item = PathBuf>,
) -> Option<PathBuf> {
    let usual = bases.map(|base| base.join(browser.folder).join(browser.exe));
    noted.chain(usual).find(|exe| browser_of(&exe.to_string_lossy()) == Some(browser) && exe.is_file())
}

pub fn start(browser: &Browser, args: &[&OsStr]) -> io::Result<()> {
    let exe = find(browser).ok_or(io::ErrorKind::NotFound)?;
    Command::new(exe).args(args).spawn().map(drop)
}

/// The process that has a window of this browser, and when it started. Edge and Chrome often run
/// without a window; that does not count. With several, the one that started first.
pub fn open_process(browser: &Browser) -> Option<(u32, SystemTime)> {
    // Also used by other programs that are built on Chromium or on Firefox.
    let class = wide(if browser.firefox { "MozillaWindowClass" } else { "Chrome_WidgetWin_1" });
    let (mut window, mut found) = (null_mut(), None);
    loop {
        window = unsafe { FindWindowExW(null_mut(), window, class.as_ptr(), null_mut()) };
        if window.is_null() {
            return found;
        }
        if unsafe { IsWindowVisible(window) } == 0 {
            continue;
        }
        let mut id = 0;
        unsafe { GetWindowThreadProcessId(window, &mut id) };
        let Some((program, started)) = process(id) else { continue };
        if browser_of(&program) == Some(browser) && found.is_none_or(|(_, first)| started < first) {
            found = Some((id, started));
        }
    }
}

/// The programs above this one, the nearest first. Each with its path, or only its name when Windows says no more.
pub fn above() -> impl Iterator<Item = String> {
    // Each process with the one above it, and its name.
    let mut all = HashMap::new();
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        let mut one = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list, &mut one);
        while more != 0 {
            let name = one.szExeFile.split(|c| *c == 0).next().unwrap_or_default();
            all.insert(one.th32ProcessID, (one.th32ParentProcessID, String::from_utf16_lossy(name)));
            more = Process32NextW(list, &mut one);
        }
        CloseHandle(list);
    }
    let mut id = std::process::id();
    iter::from_fn(move || {
        id = all.remove(&id)?.0;
        let name = all.get(&id)?.1.clone();
        Some(process(id).map_or(name, |p| p.0))
    })
}

/// The program of a process, with its path, and its start.
fn process(id: u32) -> Option<(String, SystemTime)> {
    let (mut path, mut length) = ([0u16; 1024], 1024);
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    unsafe {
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
    Some((String::from_utf16_lossy(&path[..length as usize]), started))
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

/// Writes the host manifests to `data_dir`, and a key in HKCU for each of these browsers.
pub fn register<'a>(host_exe: &Path, data_dir: &Path, browsers: impl Iterator<Item = &'a Browser>) -> io::Result<()> {
    register_under("Software", host_exe, data_dir, browsers)
}

fn register_under<'a>(
    root: &str,
    host_exe: &Path,
    data_dir: &Path,
    browsers: impl Iterator<Item = &'a Browser>,
) -> io::Result<()> {
    fs::create_dir_all(data_dir)?;
    // Both every time: a key from before, for a browser that we do not find, still leads here.
    let file = |browser: &Browser| data_dir.join(if browser.firefox { "host-firefox.json" } else { "host-chromium.json" });
    for one in ["chrome", "firefox"].into_iter().filter_map(browser) {
        fs::write(file(one), manifest(one, host_exe))?;
    }
    let mut result = Ok(());
    for browser in browsers {
        let key = format!(r"{root}\{}\NativeMessagingHosts\{HOST}", browser.key);
        if let Err(e) = write(&key, "", file(browser)) {
            result = Err(e);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browsers::{CHROMIUM_ID, FIREFOX_ID};
    use serde_json::json;
    use swath_core::BROWSERS;
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;

    /// A place in the registry and on disk that goes away again.
    struct Throwaway(String, PathBuf);
    impl Drop for Throwaway {
        fn drop(&mut self) {
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
            let _ = fs::remove_dir_all(&self.1);
        }
    }

    fn throwaway(name: &str) -> Throwaway {
        let unique = format!("SwathTest-{name}-{}", std::process::id());
        Throwaway(format!(r"Software\{unique}"), env::temp_dir().join(&unique))
    }

    #[test]
    fn finds_a_browser_that_is_there() {
        let Throwaway(_, dir) = &throwaway("find");
        let install = |path: &str| {
            let exe = dir.join(path);
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, "stand-in").unwrap();
            exe
        };
        let find = |id: &str, noted: &[&PathBuf]| {
            let bases = ["mine", "mine/Programs", "all"].map(|base| dir.join(base));
            first(browser(id).unwrap(), noted.iter().map(|p| (*p).clone()), bases.into_iter())
        };
        assert_eq!(find("brave", &[]), None);
        // The browser is gone, its note in the registry is not.
        assert_eq!(find("brave", &[&dir.join("brave.exe")]), None);

        let brave = install(r"all\BraveSoftware\Brave-Browser\Application\brave.exe");
        assert_eq!(find("brave", &[]), Some(brave));
        let gx = install(r"mine\Programs\Opera GX\opera.exe");
        assert_eq!(find("opera-gx", &[]), Some(gx));
        assert_eq!(find("opera", &[]), None);
        // The registry knows about a folder that the person chose.
        let zen = install(r"elsewhere\zen.exe");
        assert_eq!(find("zen", &[&zen]), Some(zen));
        // One note for both, and it is about Chromium.
        let chromium = install(r"mine\Chromium\Application\chrome.exe");
        assert_eq!(find("chromium", &[&chromium]), Some(chromium.clone()));
        assert_eq!(find("chrome", &[&chromium]), None);
        let chrome = install(r"all\Google\Chrome\Application\chrome.exe");
        assert_eq!(find("chrome", &[&chromium]), Some(chrome));
    }

    #[test]
    fn knows_the_program_above() {
        // cargo, or whoever runs the tests.
        let above: Vec<_> = above().collect();
        assert!(above.first().is_some_and(|p| p.to_lowercase().ends_with(".exe")), "{above:?}");
        let (program, started) = process(std::process::id()).unwrap();
        assert_eq!(Path::new(&program), env::current_exe().unwrap());
        assert!(started.elapsed().unwrap() < Duration::from_secs(3600));
    }

    #[test]
    fn tells_only_the_browsers_that_are_there() {
        let place = throwaway("some");
        let Throwaway(root, dir) = &place;
        register_under(root, Path::new("host.exe"), dir, ["brave", "zen"].into_iter().filter_map(browser)).unwrap();
        let told = |key| read(HKEY_CURRENT_USER, &format!(r"{root}\{key}\NativeMessagingHosts\{HOST}"), "").is_some();
        assert!(told(r"Google\Chrome") && told("Mozilla"), "where Brave and Zen look");
        assert!(!told(r"Microsoft\Edge"));
    }

    #[test]
    fn registers_all_of_them_twice() {
        let place = throwaway("register");
        let Throwaway(root, dir) = &place;
        let host = Path::new(r"C:\Program Files\Swäth\swath-host.exe");
        register_under(root, Path::new("old.exe"), dir, BROWSERS.iter()).unwrap();
        register_under(root, host, dir, BROWSERS.iter()).unwrap();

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
