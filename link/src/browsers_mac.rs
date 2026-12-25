//! Browsers on the Mac: found in the folders for apps, started by `open`, and told about the host
//! by a file in the folder that each of them has for that.
use super::{HOST, manifest};
use std::{
    env,
    ffi::{CStr, OsStr},
    fs, io, mem,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};
use swath_core::Browser;
pub use swath_core::by_app as browser_of;

/// The app of this browser.
/// shortcut: looks into two folders only. NSWorkspace knows the others too, but `swath-host` would
/// then load AppKit for every message; worth it when people have their browser somewhere else.
pub fn find(browser: &Browser) -> Option<PathBuf> {
    let app = format!("{}.app", browser.app);
    let folders = [Some(PathBuf::from("/Applications")), env::home_dir().map(|home| home.join("Applications"))];
    folders.into_iter().flatten().map(|folder| folder.join(&app)).find(|app| app.is_dir())
}

/// shortcut: waits for `open`, so that two calls keep their order. macOS asks about a browser that was
/// never started before, and may hold us that long; a thread of its own when somebody meets that.
pub fn start(browser: &Browser, args: &[&OsStr]) -> io::Result<()> {
    let done = open(&find(browser).ok_or(io::ErrorKind::NotFound)?, args).status()?;
    if done.success() { Ok(()) } else { Err(io::Error::other("macOS did not open the browser")) }
}

fn open(app: &Path, args: &[&OsStr]) -> Command {
    let mut open = Command::new("/usr/bin/open");
    open.arg("-a").arg(app);
    // An app that runs already never hears of arguments, only of addresses and files. A second copy of
    // Chrome or its like does: it hands them to the first one and ends.
    if args.first().is_some_and(|a| a.as_encoded_bytes().starts_with(b"-")) {
        open.args(["-n", "--args"]);
    }
    open.args(args);
    open
}

/// The process of this browser, and when it started. With several, the one that started first.
/// shortcut: a browser without a window counts too. One that has not loaded its extensions for that
/// reason looks as if it had lost ours; CGWindowListCopyWindowInfo tells, if that ever happens.
pub fn open_process(browser: &Browser) -> Option<(u32, SystemTime)> {
    let ours = processes().into_iter().filter_map(|id| Some((id, process(id)?)));
    let named = ours.filter(|(_, (program, _))| browser_of(program) == Some(browser));
    named.map(|(id, (_, started))| (id as u32, started)).min_by_key(|&(_, started)| started)
}

/// The program that has started this one.
pub fn above() -> impl Iterator<Item = String> {
    process(std::os::unix::process::parent_id() as i32).map(|p| p.0).into_iter()
}

fn processes() -> Vec<i32> {
    let mut ids = vec![0; 16_384]; // macOS allows fewer
    let count = unsafe { libc::proc_listallpids(ids.as_mut_ptr().cast(), size_of_val(&ids[..]) as i32) };
    ids.truncate(count.max(0) as usize);
    ids
}

/// The program with its path, and its start. None when it is not of this account.
fn process(id: i32) -> Option<(String, SystemTime)> {
    let mut about: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size = size_of_val(&about) as i32;
    let read = unsafe { libc::proc_pidinfo(id, libc::PROC_PIDTBSDINFO, 0, (&raw mut about).cast(), size) };
    if read != size || about.pbi_uid != unsafe { libc::geteuid() } {
        return None;
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length = unsafe { libc::proc_pidpath(id, path.as_mut_ptr().cast(), path.len() as u32) };
    let program = match path.get(..length.max(0) as usize) {
        Some(path) if !path.is_empty() => String::from_utf8_lossy(path).into_owned(),
        // The path is gone when the browser has replaced itself with a new version. This is the name, cut after 15 bytes.
        _ => unsafe { CStr::from_ptr(about.pbi_comm.as_ptr()) }.to_string_lossy().into_owned(),
    };
    let started = Duration::from_secs(about.pbi_start_tvsec) + Duration::from_micros(about.pbi_start_tvusec);
    Some((program, SystemTime::UNIX_EPOCH + started))
}

/// Nothing goes to the data folder here: the browsers look for the file itself, by its name.
pub fn register<'a>(host_exe: &Path, _data_dir: &Path, browsers: impl Iterator<Item = &'a Browser>) -> io::Result<()> {
    let home = env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    register_under(&home.join("Library/Application Support"), host_exe, browsers)
}

/// One browser that fails does not stop the others. The error names the folder.
fn register_under<'a>(root: &Path, host_exe: &Path, browsers: impl Iterator<Item = &'a Browser>) -> io::Result<()> {
    let mut result = Ok(());
    for browser in browsers {
        let folder = root.join(browser.place).join("NativeMessagingHosts");
        let write = || fs::write(folder.join(format!("{HOST}.json")), manifest(browser, host_exe));
        // Tried first, because the folder is mostly there already.
        if let Err(e) = write().or_else(|_| fs::create_dir_all(&folder).and_then(|()| write())) {
            result = Err(io::Error::new(e.kind(), format!("macOS does not let Swath write to {}: {e}", folder.display())));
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

    #[test]
    fn registers_all_of_them_twice() {
        let root = env::temp_dir().join(format!("swath-register-{}", std::process::id()));
        let host = Path::new("/Applications/Swäth.app/Contents/MacOS/swath-host");
        register_under(&root, Path::new("/old"), BROWSERS.iter()).unwrap();
        register_under(&root, host, BROWSERS.iter()).unwrap();

        let origin = format!("chrome-extension://{CHROMIUM_ID}/");
        for (file, who, extension) in [
            ("Google/Chrome/NativeMessagingHosts/app.swath.host.json", "allowed_origins", origin.as_str()),
            ("Microsoft Edge/NativeMessagingHosts/app.swath.host.json", "allowed_origins", &origin),
            ("Vivaldi/NativeMessagingHosts/app.swath.host.json", "allowed_origins", &origin),
            ("Mozilla/NativeMessagingHosts/app.swath.host.json", "allowed_extensions", FIREFOX_ID),
        ] {
            let json: serde_json::Value = serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap();
            assert_eq!(json["name"], "app.swath.host");
            assert_eq!(json["type"], "stdio");
            assert_eq!(json["path"], host.to_str().unwrap());
            assert_eq!(json[who], json!([extension]));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn one_browser_does_not_stop_the_others() {
        let root = env::temp_dir().join(format!("swath-refused-{}", std::process::id()));
        fs::create_dir_all(root.join("Mozilla")).unwrap();
        // Stands in for a folder that macOS protects.
        fs::write(root.join("Microsoft Edge"), "no folder").unwrap();
        let error = register_under(&root, Path::new("/host"), BROWSERS.iter()).unwrap_err().to_string();
        assert!(error.contains("Microsoft Edge/NativeMessagingHosts"), "{error}");
        for there in ["Google/Chrome", "Vivaldi", "Chromium", "Mozilla"] {
            assert!(root.join(there).join("NativeMessagingHosts/app.swath.host.json").is_file(), "{there}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_options_need_a_second_copy() {
        let args = |args: &[&str]| {
            let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
            let open = open(Path::new("/Applications/X.app"), &args);
            open.get_args().map(|a| a.to_str().unwrap().to_owned()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(args(&[]), "-a /Applications/X.app");
        assert_eq!(args(&["about:debugging"]), "-a /Applications/X.app about:debugging");
        assert_eq!(args(&["--new-window", "about:blank"]), "-a /Applications/X.app -n --args --new-window about:blank");
    }

    #[test]
    fn finds_this_process_and_its_start() {
        let me = std::process::id() as i32;
        assert!(processes().contains(&me));
        let (program, started) = process(me).unwrap();
        assert_eq!(Path::new(&program).file_name(), env::current_exe().unwrap().file_name());
        assert_eq!(above().count(), 1, "cargo, or whoever runs the tests");
        assert!(started.elapsed().unwrap() < Duration::from_secs(3600));
        assert_eq!(process(1), None, "not of this account");
    }
}
