use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, exit},
    time::Duration,
};
use swath_link::{ToApp, call, data_dir};
use windows::{
    Win32::{
        Foundation::ERROR_FILE_NOT_FOUND,
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile},
            Registry::{HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegSetKeyValueW},
        },
        UI::{
            Shell::{IShellLinkW, ShellLink},
            WindowsAndMessaging::{
                IDRETRY, IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_RETRYCANCEL, MB_YESNO,
                MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW,
            },
        },
    },
    core::{HSTRING, Interface, PCWSTR, Result as Win},
};

/// Behind the program: the packed parts, their length, and this.
const END: &[u8; 8] = b"SWATHPK1";
const UNINSTALL: &str = "uninstall.exe";
const QUIT_FIRST: &str = "Swath is open. Please quit it first: right-click its icon beside the clock and choose Quit. Then press Retry.";

pub fn run() {
    let quiet = env::args().any(|a| a == "--quiet");
    let done = env::current_exe().and_then(fs::read).and_then(|exe| match split(&exe) {
        Some((program, parts)) => install(program, parts, quiet),
        None => uninstall(quiet),
    });
    if let Err(e) = done {
        ask(&e.to_string(), MB_ICONWARNING, quiet);
        exit(1);
    }
}

/// The program itself, and the parts behind it.
fn split(exe: &[u8]) -> Option<(&[u8], &[u8])> {
    let (rest, len) = exe.strip_suffix(END)?.split_last_chunk::<8>()?;
    rest.split_at_checked(rest.len().checked_sub(u64::from_le_bytes(*len) as usize)?)
}

/// The files of a version: for each the length of its path, the path, the length of the file, the file.
fn unpack(parts: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let all = miniz_oxide::inflate::decompress_to_vec_zlib(parts).ok()?;
    let (mut rest, mut files) = (&all[..], vec![]);
    let next = |rest: &mut &[u8]| {
        let (len, after) = rest.split_first_chunk::<4>()?;
        let (block, after) = after.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        *rest = after;
        Some(block.to_vec())
    };
    while !rest.is_empty() {
        files.push((String::from_utf8(next(&mut rest)?).ok()?, next(&mut rest)?));
    }
    Some(files)
}

fn install(program: &[u8], parts: &[u8], quiet: bool) -> io::Result<()> {
    let files = unpack(parts).ok_or_else(not_whole)?;
    wait_until_closed(quiet)?;
    let dir = folder("LOCALAPPDATA")?.join("Programs").join("Swath");
    let (new, old) = (dir.with_file_name("Swath.new"), dir.with_file_name("Swath.old"));
    let _ = (fs::remove_dir_all(&new), fs::remove_dir_all(&old));
    for (path, data) in files {
        let file = new.join(path);
        fs::create_dir_all(file.parent().unwrap_or(&new))?;
        fs::write(file, data)?;
    }
    fs::write(new.join(UNINSTALL), program)?;
    // The old version goes only when the new one is whole, and comes back when that fails.
    let had = dir.exists();
    if had {
        fs::rename(&dir, &old).map_err(|e| io::Error::new(e.kind(), format!("The folder of Swath is in use: {}\n\n{e}", dir.display())))?;
    }
    if let Err(e) = fs::rename(&new, &dir) {
        if had {
            fs::rename(&old, &dir)?;
        }
        return Err(e);
    }
    let _ = fs::remove_dir_all(&old);
    let exe = dir.join("swath.exe");
    list_as_installed(&dir, &exe).and_then(|()| shortcut(&exe)).map_err(|e| io::Error::other(e.message()))?;
    // It registers itself with the browsers and shows how to connect them.
    if !quiet {
        Command::new(exe).current_dir(&dir).spawn()?;
    }
    Ok(())
}

fn uninstall(quiet: bool) -> io::Result<()> {
    let exe = env::current_exe()?;
    // Also what is left of the setup when its download broke off.
    if exe.file_name().is_none_or(|n| n != UNINSTALL) {
        return Err(not_whole());
    }
    let dir = exe.parent().ok_or_else(not_whole)?;
    let question = "Remove Swath from this PC?\n\nThe files you have downloaded stay where they are.";
    if !quiet && ask(question, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2, quiet) != IDYES {
        return Ok(());
    }
    wait_until_closed(quiet)?;
    let root = software();
    for browser in &swath_core::BROWSERS {
        delete_key(&format!(r"{root}\{}\NativeMessagingHosts\app.swath.host", browser.key));
    }
    for list in ["Run", "RunOnce"] {
        let key = HSTRING::from(format!(r"{root}\Microsoft\Windows\CurrentVersion\{list}"));
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &HSTRING::from("Swath")) };
    }
    delete_key(&uninstall_key());
    let _ = fs::remove_file(link()?);
    // A running program cannot be deleted, but it can be moved out of the way.
    // shortcut: this small copy stays in the folder for temporary files until Windows clears that.
    let _ = fs::rename(&exe, env::temp_dir().join(format!("swath-uninstall-{}.exe", std::process::id())));
    fs::remove_dir_all(dir)?;
    let kept = format!("Swath is removed. Your settings and the list of downloads stay in\n{}", data_dir().display());
    ask(&kept, MB_ICONINFORMATION, quiet);
    Ok(())
}

fn not_whole() -> io::Error {
    io::Error::other("This file is not complete. Please download it again.")
}

fn wait_until_closed(quiet: bool) -> io::Result<()> {
    while !matches!(call(&ToApp::Show, Duration::from_secs(2)), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        if ask(QUIT_FIRST, MB_RETRYCANCEL | MB_ICONINFORMATION, quiet) != IDRETRY {
            exit(1);
        }
    }
    Ok(())
}

fn ask(text: &str, how: MESSAGEBOX_STYLE, quiet: bool) -> MESSAGEBOX_RESULT {
    if quiet {
        return MESSAGEBOX_RESULT(0);
    }
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("Swath"), how) }
}

fn folder(name: &str) -> io::Result<PathBuf> {
    env::var_os(name).map(PathBuf::from).ok_or_else(|| io::Error::other(format!("Windows does not say where {name} is.")))
}

fn link() -> io::Result<PathBuf> {
    Ok(folder("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs\Swath.lnk"))
}

/// The entry in the Start menu.
fn shortcut(exe: &Path) -> Win<()> {
    let link = link()?;
    fs::create_dir_all(link.parent().unwrap_or(&link))?;
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let entry: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        entry.SetPath(&HSTRING::from(exe))?;
        entry.SetDescription(&HSTRING::from("Download manager"))?;
        entry.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_path()), true)
    }
}

/// Everything goes under a place of its own in a test, which has a data folder of its own too.
fn software() -> String {
    let test = env::var("SWATH_SETUP_TEST").ok().filter(|_| env::var_os("SWATH_DATA_DIR").is_some());
    test.map_or("Software".into(), |name| format!(r"Software\{name}"))
}

fn uninstall_key() -> String {
    format!(r"{}\Microsoft\Windows\CurrentVersion\Uninstall\Swath", software())
}

/// Settings > Apps of Windows. Without a version: Swath updates itself, and the number here would stay behind.
fn list_as_installed(dir: &Path, exe: &Path) -> Win<()> {
    let key = HSTRING::from(uninstall_key());
    let text = |name: &str, value: String| {
        let value = HSTRING::from(value);
        let size = (value.len() as u32 + 1) * 2;
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, &HSTRING::from(name), REG_SZ.0, Some(PCWSTR(value.as_ptr()).0.cast()), size) }.ok()
    };
    let yes = |name: &str| unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, &HSTRING::from(name), REG_DWORD.0, Some((&raw const *&1u32).cast()), 4) }.ok();
    let uninstall = format!("\"{}\"", dir.join(UNINSTALL).display());
    text("DisplayName", "Swath".into())?;
    text("DisplayIcon", exe.display().to_string())?;
    text("InstallLocation", dir.display().to_string())?;
    text("QuietUninstallString", format!("{uninstall} --quiet"))?;
    text("UninstallString", uninstall)?;
    text("URLInfoAbout", "https://github.com/faisalsk0852/swath".into())?;
    yes("NoModify")?;
    yes("NoRepair")
}

fn delete_key(key: &str) {
    let gone = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) };
    debug_assert!(gone.is_ok() || gone == ERROR_FILE_NOT_FOUND, "{key}: {gone:?}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut all = vec![];
        for (path, data) in files {
            for block in [path.as_bytes(), data] {
                all.extend((block.len() as u32).to_le_bytes());
                all.extend(block);
            }
        }
        miniz_oxide::deflate::compress_to_vec_zlib(&all, 6)
    }

    #[test]
    fn finds_its_parts_and_notices_damage() {
        let parts = packed(&[("swath.exe", b"program"), ("extension/a/b.js", b"")]);
        let mut exe = [&b"MZ itself"[..], &parts, &(parts.len() as u64).to_le_bytes(), END].concat();
        let (program, behind) = split(&exe).unwrap();
        assert_eq!(program, b"MZ itself");
        assert_eq!(unpack(behind).unwrap(), [("swath.exe".to_owned(), b"program".to_vec()), ("extension/a/b.js".to_owned(), vec![])]);
        // The copy that stays behind, and a download that broke off.
        assert!(split(program).is_none() && split(&exe[..exe.len() - 1]).is_none());
        exe[20] ^= 1;
        assert!(split(&exe).and_then(|(_, p)| unpack(p)).is_none());
        // A length that leads out of the file.
        assert!(split(&[&[0xff; 8][..], END].concat()).is_none());
    }
}
