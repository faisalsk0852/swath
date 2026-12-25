//! Every call into Windows.
use crate::shared::Setup;
use eframe::egui;
use std::{
    ffi::{OsStr, OsString, c_void},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        Security::Cryptography::*,
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{Com::*, DataExchange::*, Memory::*, Power::SetSuspendState, Registry::*, Threading::{CREATE_NO_WINDOW, GetCurrentThreadId}, Time::*},
        UI::{HiDpi::*, Input::KeyboardAndMouse::{GetActiveWindow, GetAsyncKeyState, GetDoubleClickTime, VK_ESCAPE, VK_F4, VK_RETURN, VK_SPACE}, Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

pub use windows_sys::Win32::Foundation::HWND;

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// A copy with its own data folder is a test run: it leaves the registry and the clipboard alone.
fn is_test() -> bool {
    cfg!(any(test, feature = "demo")) || std::env::var_os("SWATH_DATA_DIR").is_some()
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("SWATH_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Swath")
    })
}

/// Local time of a moment: days since 1970 and minutes after midnight.
pub fn local_time(unix: u64) -> (i64, u16) {
    const TICKS: u64 = 10_000_000; // FILETIME counts 100 ns
    const TO_1970: u64 = 11_644_473_600; // from 1601
    let t = (unix + TO_1970) * TICKS;
    let mut f = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&f, &mut utc);
        SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local);
        SystemTimeToFileTime(&local, &mut f);
    }
    let s = (((f.dwHighDateTime as u64) << 32) + f.dwLowDateTime as u64) / TICKS;
    ((s / 86_400) as i64 - (TO_1970 / 86_400) as i64, (s % 86_400 / 60) as u16)
}

/// Bytes this person may still write to the drive that holds `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    let dir = path.ancestors().find(|d| d.is_dir())?;
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(wide(dir).as_ptr(), &mut free, null_mut(), null_mut()) != 0 }.then_some(free)
}

// Files and folders

/// Shell calls can take seconds (virus check, sleeping disk), so each gets a thread of its own.
fn shell(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || unsafe {
        CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        f();
        CoUninitialize();
    });
}

/// What the tests have opened or shown. They start no program.
#[cfg(test)]
pub static OPENED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(vec![]);

/// Opens a file with its own program. Windows asks before it runs a program from the internet:
/// the engine leaves the mark for that (`Zone.Identifier`) on every finished file.
pub fn open(path: &Path) {
    #[cfg(test)]
    if OPENED.lock().map(|mut o| o.push(path.into())).is_ok() {
        return;
    }
    let (file, dir, open_as) = (wide(path), wide(path.parent().unwrap_or(path)), wide("openas"));
    shell(move || {
        // No program for this type: let the person choose one.
        for verb in [null(), open_as.as_ptr()] {
            let mut i = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOASYNC as u32,
                lpVerb: verb,
                lpFile: file.as_ptr(),
                lpDirectory: dir.as_ptr(),
                nShow: SW_SHOWNORMAL as i32,
                ..Default::default()
            };
            if unsafe { ShellExecuteExW(&mut i) != 0 || GetLastError() != ERROR_NO_ASSOCIATION as u32 } {
                break;
            }
        }
    });
}

/// Opens a page in the browser.
pub fn browse(url: &str) {
    #[cfg(test)]
    if OPENED.lock().map(|mut o| o.push(url.into())).is_ok() {
        return;
    }
    let url = wide(url);
    shell(move || _ = unsafe { ShellExecuteW(null_mut(), null(), url.as_ptr(), null(), null(), SW_SHOWNORMAL) });
}

/// "10.0.26300"
pub fn version() -> String {
    let (key, name) = (wide("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"), wide("CurrentBuildNumber"));
    let (mut text, mut size) = ([0u16; 32], 64);
    let kind = RRF_RT_REG_SZ;
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), kind, null_mut(), text.as_mut_ptr().cast(), &mut size) };
    let build: String = text.iter().map_while(|c| char::from_u32(*c as u32)).filter(|c| c.is_ascii_digit()).collect();
    format!("10.0.{build}")
}

// Updates of Swath itself

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let t = text.trim();
    let pairs = t.is_ascii() && t.len() % 2 == 0;
    pairs.then(|| (0..t.len()).step_by(2).map(|i| u8::from_str_radix(&t[i..i + 2], 16).ok()).collect())?
}

/// Was this made with the key that belongs to `key`? Both are hexadecimal: ECDSA with P-256 and SHA-256.
pub fn is_signed(data: &[u8], signature: &[u8], key: &str) -> bool {
    let signature = std::str::from_utf8(signature).ok().and_then(from_hex).filter(|s| s.len() == 64);
    let (Some(signature), Some(key)) = (signature, from_hex(key).filter(|k| k.len() == 64)) else { return false };
    let Ok(length) = u32::try_from(data.len()) else { return false };
    let mut hash = [0u8; 32];
    // "ECS1", the length of one number, then both.
    let blob = [&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes()[..], &32u32.to_le_bytes(), &key].concat();
    let mut k = null_mut();
    unsafe {
        let hashed = BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, data.as_ptr(), length, hash.as_mut_ptr(), 32);
        if hashed != 0 || BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, null_mut(), BCRYPT_ECCPUBLIC_BLOB, &mut k, blob.as_ptr(), blob.len() as u32, 0) != 0 {
            return false;
        }
        let right = BCryptVerifySignature(k, null(), hash.as_ptr(), 32, signature.as_ptr(), 64, 0) == 0;
        BCryptDestroyKey(k);
        right
    }
}

/// A command without a window of its own.
fn hidden(program: impl AsRef<OsStr>) -> Command {
    use std::os::windows::process::CommandExt;
    let mut c = Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

/// Windows brings a `tar` along that reads zip files.
pub fn unpack(zip: &Path, to: &Path) -> std::io::Result<()> {
    let tar = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or("C:/Windows".into()).join("System32/tar.exe");
    match hidden(tar).arg("-xf").arg(zip).arg("-C").arg(to).output()?.status.success() {
        true => Ok(()),
        false => Err(std::io::ErrorKind::InvalidData.into()),
    }
}

/// What another Swath prints for this argument, with a data folder and a pipe of its own. None: it does not
/// run, or says nothing in this time.
pub fn says(exe: &Path, argument: &str, data: &Path, wait: Duration) -> Option<String> {
    let pipe = format!("swath-trial-{}", std::process::id());
    let mut child = hidden(exe).arg(argument).env("SWATH_DATA_DIR", data).env("SWATH_PIPE", pipe).env_remove("SWATH_UPDATE_API").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).spawn().ok()?;
    let end = std::time::Instant::now() + wait;
    loop {
        match child.try_wait().ok()? {
            Some(done) if !done.success() => return None,
            Some(_) => {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut child.stdout.take()?, &mut text).ok()?;
                return Some(text.trim().to_owned());
            }
            None if std::time::Instant::now() > end => {
                _ = child.kill();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Opens the folder with the file selected, or only the folder when the file is gone.
pub fn show_in_folder(path: &Path) {
    #[cfg(test)]
    if OPENED.lock().map(|mut o| o.push(path.into())).is_ok() {
        return;
    }
    let path = path.to_owned();
    shell(move || unsafe {
        let item = ILCreateFromPathW(wide(&path).as_ptr());
        if item.is_null() {
            open(path.parent().unwrap_or(&path));
        } else {
            SHOpenFolderAndSelectItems(item, 0, null(), 0);
            ILFree(item);
        }
    });
}

pub fn copy(ctx: &egui::Context, text: &str) {
    ctx.copy_text(text.into());
}

/// The clipboard belongs to the person, so a test run has a file in its place: SWATH_CLIPBOARD=<file>.
fn test_clipboard() -> PathBuf {
    std::env::var_os("SWATH_CLIPBOARD").unwrap_or_default().into()
}

/// True in a test run, which keeps the text away from the real clipboard.
pub fn copied_in_test(text: &str) -> bool {
    if is_test() {
        _ = std::fs::write(test_clipboard(), text);
    }
    is_test()
}

/// Goes up with every copy, in all programs together.
pub fn clipboard_number() -> u32 {
    if is_test() {
        let changed = std::fs::metadata(test_clipboard()).and_then(|m| m.modified()).ok();
        return changed.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_millis() as u32);
    }
    unsafe { GetClipboardSequenceNumber() }
}

/// Takes the clipboard, which the others hold for a moment only. False: somebody does not let go of it.
fn open_clipboard() -> bool {
    (0..10).any(|n| {
        std::thread::sleep(Duration::from_millis(10 * n.min(1)));
        unsafe { OpenClipboard(null_mut()) != 0 }
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Copying {
    Done,
    /// Another program holds the clipboard.
    Locked,
    /// The file is not where it was.
    Gone,
}

pub const GONE: &str = "The file is no longer there. It was moved or deleted.";

/// What Explorer puts into the clipboard for one file: a DROPFILES header and a list of one path.
fn drop_files(path: &Path) -> Vec<u8> {
    const HEADER: [u32; 5] = [20, 0, 0, 0, 1]; // size of this header, no place (x, y, client area), wide letters
    let list = path.as_os_str().encode_wide().chain([0, 0]);
    HEADER.iter().flat_map(|n| n.to_le_bytes()).chain(list.flat_map(u16::to_le_bytes)).collect()
}

/// The path for programs that take only text, such as a terminal.
fn path_text(path: &Path) -> Vec<u8> {
    let quote = path.as_os_str().encode_wide().any(|c| c == u16::from(b' ')).then_some(u16::from(b'"'));
    let text = quote.into_iter().chain(path.as_os_str().encode_wide()).chain(quote).chain([0]);
    text.flat_map(u16::to_le_bytes).collect()
}

/// Copies a file as Explorer does, to paste it into a chat, a mail or a folder.
pub fn copy_file(path: &Path, wake: impl FnOnce() + Send + 'static) -> mpsc::Receiver<Copying> {
    let path = path.to_owned();
    copying(wake, move || {
        let full = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
        if !full.is_file() {
            return Copying::Gone;
        }
        if is_test() {
            _ = std::fs::write(test_clipboard(), path_text(&full));
            return Copying::Done;
        }
        if set_clipboard(|give| give_file(give, &full)) { Copying::Done } else { Copying::Locked }
    })
}

/// Copies a text, and says whether that worked. `copy` is for where nothing depends on it.
pub fn copy_text(text: &str, wake: impl FnOnce() + Send + 'static) -> mpsc::Receiver<Copying> {
    let text = text.to_owned();
    copying(wake, move || {
        let bytes: Vec<u8> = wide(&text).into_iter().flat_map(u16::to_le_bytes).collect();
        let done = copied_in_test(&text) || set_clipboard(|give| give(TEXT, &bytes));
        if done { Copying::Done } else { Copying::Locked }
    })
}

/// On another thread, because the disk may sleep and the clipboard may be taken; `wake` runs after it.
fn copying(wake: impl FnOnce() + Send + 'static, how: impl FnOnce() -> Copying + Send + 'static) -> mpsc::Receiver<Copying> {
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        _ = tell.send(how());
        wake();
    });
    told
}

const TEXT: u32 = 13; // CF_UNICODETEXT

/// Puts one format into the clipboard.
type Give<'a> = &'a dyn Fn(u32, &[u8]) -> bool;

fn give_file(give: Give, file: &Path) -> bool {
    const FILES: u32 = 15; // CF_HDROP
    const COPY: u32 = 1; // DROPEFFECT_COPY, or a paste into a folder might move the file
    let effect = unsafe { RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr()) };
    // The file comes first: programs that can take both mostly take the first.
    let done = give(FILES, &drop_files(file)) && give(effect, &COPY.to_le_bytes());
    // Take this line out if a chat pastes the path where it could have had the file.
    give(TEXT, &path_text(file));
    done
}

/// Empties the clipboard for what `fill` gives.
fn set_clipboard(fill: impl FnOnce(Give) -> bool) -> bool {
    let give = |format: u32, bytes: &[u8]| unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        let to = if block.is_null() { null_mut() } else { GlobalLock(block).cast::<u8>() };
        if to.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len());
        GlobalUnlock(block);
        // From here on it belongs to Windows, unless Windows refuses it.
        let taken = !SetClipboardData(format, block).is_null();
        if !taken {
            GlobalFree(block);
        }
        taken
    };
    if !open_clipboard() {
        return false;
    }
    unsafe {
        EmptyClipboard();
        let done = fill(&give);
        CloseClipboard();
        done
    }
}

/// The text in the clipboard and the number of this copy. None: no text, a very long one, or
/// another program does not let go of it. May wait for the program that the text comes from.
pub fn clipboard() -> Option<(u32, String)> {
    const LONGEST: usize = 1 << 20; // bytes
    if is_test() {
        return Some((clipboard_number(), std::fs::read_to_string(test_clipboard()).ok()?));
    }
    if !open_clipboard() {
        return None;
    }
    unsafe {
        let mut text = None;
        let block = GetClipboardData(TEXT);
        let size = if block.is_null() { 0 } else { GlobalSize(block) };
        let start = if (2..=LONGEST).contains(&size) { GlobalLock(block).cast::<u16>() } else { null_mut() };
        if !start.is_null() {
            let all = std::slice::from_raw_parts(start, size / 2);
            text = all.split(|c| *c == 0).next().map(String::from_utf16_lossy);
            GlobalUnlock(block);
        }
        // Asking for the text can be what makes the other program write it, and that counts as a copy.
        let number = GetClipboardSequenceNumber();
        CloseClipboard();
        Some((number, text?))
    }
}

pub fn pick_folder(start: &Path) -> Option<PathBuf> {
    pick(Some(start), None)
}

/// One file, of those whose names fit `endings` ("*.png;*.mp4"). A test run takes the next one of SWATH_PICK.
pub fn pick_file(name: &str, endings: &str) -> Option<PathBuf> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if is_test() && let Ok(files) = std::env::var("SWATH_PICK") {
        return files.split('|').nth(NEXT.fetch_add(1, Relaxed)).map(PathBuf::from);
    }
    pick(None, Some((name, endings)))
}

/// The Windows dialog for a folder or a file. Runs on the window thread and keeps its messages going, so the
/// window behind it stays alive but cannot be used until the dialog closes.
fn pick(start: Option<&Path>, files: Option<(&str, &str)>) -> Option<PathBuf> {
    // windows-sys has no COM interfaces. These are the places of the few methods we need in
    // the function tables of IFileOpenDialog and IShellItem (shobjidl_core.h).
    const RELEASE: usize = 2;
    const SHOW: usize = 3;
    const SET_FILE_TYPES: usize = 4;
    const SET_OPTIONS: usize = 9;
    const GET_OPTIONS: usize = 10;
    const SET_FOLDER: usize = 12;
    const GET_RESULT: usize = 20;
    const GET_DISPLAY_NAME: usize = 5;
    const DIALOG: GUID = GUID::from_u128(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);
    const I_DIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
    const I_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
    const ON_DISK: u32 = 0x40; // FOS_FORCEFILESYSTEM
    const PICK_FOLDERS: u32 = 0x20;
    type Obj = *mut c_void;

    struct Com(Obj);
    impl Com {
        /// `F` must be the type of method number `n`.
        unsafe fn method<F: Copy>(&self, n: usize) -> F {
            unsafe { std::mem::transmute_copy(&*(*(self.0 as *const *const *const c_void)).add(n)) }
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe { self.method::<unsafe extern "system" fn(Obj) -> u32>(RELEASE)(self.0) };
        }
    }

    // A network drive that does not answer holds whoever asks for 20 s, so another thread asks.
    // Then, and for files, Windows chooses where the dialog starts.
    let start = start.map(Path::to_owned).and_then(|start| {
        let (tell, told) = mpsc::channel();
        // The folder of a rule is made with its first download, so start at the nearest one there is.
        std::thread::spawn(move || tell.send(start.ancestors().find(|d| d.is_dir()).map(Path::to_owned)));
        told.recv_timeout(Duration::from_millis(500)).ok().flatten()
    });

    unsafe {
        // winit has set this thread up for COM already; doing it again is harmless.
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let mut p = null_mut();
        if CoCreateInstance(&DIALOG, null_mut(), CLSCTX_INPROC_SERVER, &I_DIALOG, &mut p) < 0 {
            return None;
        }
        let dialog = Com(p);
        let mut options = 0;
        dialog.method::<unsafe extern "system" fn(Obj, *mut u32) -> HRESULT>(GET_OPTIONS)(dialog.0, &mut options);
        dialog.method::<unsafe extern "system" fn(Obj, u32) -> HRESULT>(SET_OPTIONS)(dialog.0, options | ON_DISK | if files.is_none() { PICK_FOLDERS } else { 0 });
        if let Some((name, endings)) = files {
            let (name, endings) = (wide(name), wide(endings));
            let kinds = [Common::COMDLG_FILTERSPEC { pszName: name.as_ptr(), pszSpec: endings.as_ptr() }];
            type SetTypes = unsafe extern "system" fn(Obj, u32, *const Common::COMDLG_FILTERSPEC) -> HRESULT;
            dialog.method::<SetTypes>(SET_FILE_TYPES)(dialog.0, 1, kinds.as_ptr());
        }
        if let Some(dir) = start {
            let mut p = null_mut();
            if SHCreateItemFromParsingName(wide(dir).as_ptr(), null_mut(), &I_ITEM, &mut p) >= 0 {
                let item = Com(p);
                dialog.method::<unsafe extern "system" fn(Obj, Obj) -> HRESULT>(SET_FOLDER)(dialog.0, item.0);
            }
        }
        if dialog.method::<unsafe extern "system" fn(Obj, HWND) -> HRESULT>(SHOW)(dialog.0, GetActiveWindow()) < 0 {
            return None; // Cancelled.
        }
        let mut p = null_mut();
        if dialog.method::<unsafe extern "system" fn(Obj, *mut Obj) -> HRESULT>(GET_RESULT)(dialog.0, &mut p) < 0 {
            return None;
        }
        let item = Com(p);
        let mut name: PWSTR = null_mut();
        let get = item.method::<unsafe extern "system" fn(Obj, i32, *mut PWSTR) -> HRESULT>(GET_DISPLAY_NAME);
        if get(item.0, SIGDN_FILESYSPATH, &mut name) < 0 {
            return None;
        }
        let len = (0..).take_while(|i| *name.add(*i) != 0).count();
        let path = OsString::from_wide(std::slice::from_raw_parts(name, len));
        CoTaskMemFree(name.cast());
        Some(path.into())
    }
}

/// Opens a browser to connect it, after a press on "Connect". None: it asks the person the rest.
/// Some: they add the extension by hand, with the help of the setup window.
pub fn browser_setup(id: &'static str) -> std::io::Result<Option<Setup>> {
    let b = swath_core::browser(id).ok_or(std::io::ErrorKind::NotFound)?;
    let setup = |folder, paste| Some(Setup { browser: id, folder, paste, fresh: true, connected: false });
    #[cfg(feature = "demo")]
    return Ok(setup(r"C:\Program Files\Swath\extension\chromium".into(), b.page.into()).filter(|_| !b.firefox));
    #[cfg(not(feature = "demo"))]
    {
        use swath_link::browsers::{Connect, connect, extension_dir, register};
        let dir = extension_dir(b);
        let host = std::env::current_exe()?.with_file_name("swath-host.exe");
        if !dir.join("manifest.json").is_file() || !host.is_file() {
            return Err(std::io::Error::other("parts of Swath are missing. Install it again."));
        }
        if is_test() {
            // No browser: it would open with the person's own profile.
            return Ok(setup(dir, b.page.into()));
        }
        // Only this one: another browser may have a folder that nobody is allowed to write to.
        register(&host, &data_dir(), std::slice::from_ref(b))?;
        Ok(match connect(b)? {
            Connect::Asked => None,
            Connect::ByHand { folder, paste } => setup(folder, paste),
        })
    }
}

/// The person drags `folder` out of the window `w`, whose thread this has to be, until they let go of it.
/// Hold no lock: Windows hands out messages meanwhile.
pub fn drag_folder(_w: HWND, _folder: &Path) {
    // When it fails, there is still "Copy folder".
    #[cfg(not(feature = "demo"))]
    {
        _ = swath_link::drag::drag_folder(_w, _folder);
    }
}

pub fn has_browser(id: &str) -> bool {
    #[cfg(feature = "demo")]
    return crate::demo::has_browser(id);
    #[cfg(not(feature = "demo"))]
    swath_core::browser(id).is_some_and(swath_link::browsers::installed)
}

/// Also at every start, because the app may have been moved.
#[cfg(not(feature = "demo"))]
pub fn register_browsers() -> std::io::Result<()> {
    if is_test() {
        return Ok(());
    }
    swath_link::browsers::register(&std::env::current_exe()?.with_file_name("swath-host.exe"), &data_dir(), &swath_core::BROWSERS)
}

/// What Windows runs at a sign-in.
fn run_value(exe: &Path) -> String {
    format!("\"{}\" --background", exe.display())
}

pub fn start_with_windows(on: bool) {
    run_at_sign_in("Run", on);
}

/// At the next sign-in only: Windows takes this entry out when it runs it.
pub fn start_once(on: bool) {
    if run_at_sign_in("RunOnce", on) && on {
        // Windows writes the registry to the disk some seconds later, and the power may be off by then.
        std::thread::spawn(|| unsafe { RegFlushKey(HKEY_CURRENT_USER) });
    }
}

/// False: nothing was done.
fn run_at_sign_in(list: &str, on: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    if is_test() {
        return false;
    }
    let (key, name) = (wide(format!(r"Software\Microsoft\Windows\CurrentVersion\{list}")), wide("Swath"));
    unsafe {
        if on {
            let v = wide(run_value(&exe));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ as u32,
                v.as_ptr().cast(),
                (v.len() * 2) as u32,
            );
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
        }
    }
    true
}

// Windows

/// "Show animations in Windows".
pub fn animations() -> bool {
    let mut on: BOOL = 1;
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
    on != 0
}

/// Whether one of the keys that can answer a question is down at this moment.
pub fn is_down(key: egui::Key) -> bool {
    let code = match key {
        egui::Key::Enter => VK_RETURN,
        egui::Key::Space => VK_SPACE,
        egui::Key::Escape => VK_ESCAPE,
        egui::Key::F4 => VK_F4,
        _ => return false,
    };
    unsafe { GetAsyncKeyState(code as i32) < 0 }
}

pub fn is_visible(w: HWND) -> bool {
    unsafe { IsWindowVisible(w) != 0 }
}

pub fn hide(w: HWND) {
    unsafe { ShowWindow(w, SW_HIDE) };
}

pub fn is_minimised(w: HWND) -> bool {
    unsafe { IsIconic(w) != 0 }
}

pub fn is_in_front(w: HWND) -> bool {
    unsafe { GetForegroundWindow() == w }
}

/// Without the keyboard.
pub fn unminimise(w: HWND) {
    unsafe { ShowWindow(w, SW_SHOWNOACTIVATE) };
}

/// How fast two clicks have to follow each other to be one double click.
pub fn double_click() -> Duration {
    Duration::from_millis(unsafe { GetDoubleClickTime() }.into())
}

/// Side of the tray icon in pixels, which follows the display scale.
pub fn tray_icon_size() -> u32 {
    unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32
}

/// For the case that there is no window to say it in. Waits until the person has read it.
pub fn say(text: &str) {
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), wide("Swath").as_ptr(), MB_ICONWARNING) };
}

/// A window of this thread by the title it was made with: egui does not hand out handles of child windows.
pub fn window(title: &str) -> Option<HWND> {
    unsafe extern "system" fn each(w: HWND, find: LPARAM) -> BOOL {
        let (title, found) = unsafe { &mut *(find as *mut (Vec<u16>, HWND)) };
        let mut text = [0u16; 64];
        let n = unsafe { GetWindowTextW(w, text.as_mut_ptr(), text.len() as i32) };
        if text[..n as usize] == title[..title.len() - 1] || unsafe { !GetPropW(w, title.as_ptr()).is_null() } {
            *found = w;
            return 0;
        }
        1
    }
    let mut find: (Vec<u16>, HWND) = (wide(title), null_mut());
    unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(each), &raw mut find as LPARAM) };
    let found = (!find.1.is_null()).then_some(find.1)?;
    // The title may change, this does not.
    unsafe { SetPropW(found, find.0.as_ptr(), found) };
    Some(found)
}

/// Rounded corners, shadow and a thin edge, drawn by Windows 11. Older versions ignore it.
pub fn dress(w: HWND, edge: egui::Color32) {
    let set = |what: i32, v: u32| unsafe {
        DwmSetWindowAttribute(w, what as u32, (&raw const v).cast(), 4);
    };
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND as u32);
    set(DWMWA_BORDER_COLOR, u32::from_le_bytes([edge.r(), edge.g(), edge.b(), 0]));
}

/// Keeps a window off the screen although Windows counts it as shown.
pub fn cloak(w: HWND, on: bool) {
    let v: BOOL = on.into();
    unsafe { DwmSetWindowAttribute(w, DWMWA_CLOAK as u32, (&raw const v).cast(), 4) };
}

/// Windows wipes a window whenever its size changes, and that is on the screen until the next frame is
/// there: a window that grows step by step would flicker. This wipes only what is new.
pub fn keep_picture(w: HWND) {
    unsafe { SetWindowSubclass(w, Some(wipe_new), 1, 0) };
}

/// `had`: width and height that have a picture already.
unsafe extern "system" fn wipe_new(w: HWND, message: u32, a: WPARAM, b: LPARAM, id: usize, had: usize) -> LRESULT {
    unsafe {
        // Not only when Windows asks for it: before that, the new part shows what is behind the window.
        if message == WM_SIZE || message == WM_ERASEBKGND {
            let mut now = RECT::default();
            GetClientRect(w, &mut now);
            let on = if message == WM_SIZE { GetDC(w) } else { a as HDC };
            let brush = GetClassLongPtrW(w, GCLP_HBRBACKGROUND) as HBRUSH;
            let (width, height) = ((had >> 32) as i32, had as u32 as i32);
            for new in [RECT { top: height, ..now }, RECT { left: width, ..now }] {
                FillRect(on, &new, brush);
            }
            SetWindowSubclass(w, Some(wipe_new), id, (now.right as usize) << 32 | now.bottom as usize);
            if message == WM_ERASEBKGND {
                return 1;
            }
            ReleaseDC(w, on);
        }
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(w, Some(wipe_new), id);
        }
        DefSubclassProc(w, message, a, b)
    }
}

/// The colour of what a growing window shows until its next frame is there, instead of black.
/// One for all windows, because winit makes them of one class.
pub fn background(w: HWND, c: egui::Color32) {
    unsafe {
        let brush = CreateSolidBrush(u32::from_le_bytes([c.r(), c.g(), c.b(), 0]));
        DeleteObject(SetClassLongPtrW(w, GCLP_HBRBACKGROUND, brush as isize) as _);
    }
}

/// The window in front of all others.
struct Front {
    ours: bool,
    minimised: bool,
    class: String,
    monitor: HMONITOR,
}

/// The monitor that the person works on: the one with the program in front, because after a click in
/// a browser the mouse may have moved on. The desktop and the taskbar say nothing, nor does Swath.
fn work_monitor(front: Option<Front>, pointer: HMONITOR) -> HMONITOR {
    const SHELL: [&str; 4] = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];
    match front {
        Some(f) if !f.ours && !f.minimised && !SHELL.contains(&f.class.as_str()) => f.monitor,
        _ => pointer,
    }
}

fn front() -> Option<Front> {
    unsafe {
        let w = GetForegroundWindow();
        if w.is_null() {
            return None;
        }
        let (mut process, mut class) = (0, [0u16; 64]);
        GetWindowThreadProcessId(w, &mut process);
        let n = GetClassNameW(w, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
        Some(Front {
            ours: process == std::process::id(),
            minimised: is_minimised(w),
            class: String::from_utf16_lossy(&class[..n]),
            monitor: MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST),
        })
    }
}

/// Top left corner for a window of this size in the middle of `of`, kept inside `area`.
fn middle(of: RECT, area: RECT, (width, height): (i32, i32)) -> (i32, i32) {
    let (x, y) = ((of.left + of.right - width) / 2, (of.top + of.bottom - height) / 2);
    (x.min(area.right - width).max(area.left), y.min(area.bottom - height).max(area.top))
}

/// The part of a monitor that windows can use, and pixels per point there.
fn work_area(monitor: HMONITOR) -> Option<(RECT, f32)> {
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let (mut dpi, mut same) = (96, 96);
    unsafe {
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        (GetMonitorInfoW(monitor, &mut m) != 0).then_some((m.rcWork, dpi as f32 / 96.0))
    }
}

fn rect(w: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe { GetWindowRect(w, &mut r) };
    r
}

fn move_to(w: HWND, x: i32, y: i32) {
    unsafe { SetWindowPos(w, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
}

/// Puts a window of this size in points in the middle of the window `over`, or else of the monitor
/// the person works on. True when it was there with that size already: on another monitor Windows
/// may change the size first, so call it until then.
pub fn put(w: HWND, width: f32, height: f32, over: Option<HWND>) -> bool {
    let over = over.filter(|o| is_visible(*o) && !is_minimised(*o));
    let monitor = match over {
        Some(o) => unsafe { MonitorFromWindow(o, MONITOR_DEFAULTTONEAREST) },
        None => unsafe {
            let mut p = POINT::default();
            GetCursorPos(&mut p);
            work_monitor(front(), MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST))
        },
    };
    let Some((area, scale)) = work_area(monitor) else { return true };
    let size = ((width * scale).round() as i32, (height * scale).round() as i32);
    let (x, y) = middle(over.map_or(area, rect), area, size);
    let now = rect(w);
    // The size is rounded in more than one place.
    let is = |a: i32, b: i32| (a - b).abs() <= 2;
    let there = is(now.left, x) && is(now.top, y) && is(now.right - now.left, size.0) && is(now.bottom - now.top, size.1);
    if !there {
        move_to(w, x, y);
    }
    there
}

/// Moves a window up if it would hang over the lower edge of the screen with this height in points.
pub fn make_room(w: HWND, height: f32) {
    let Some((area, scale)) = work_area(unsafe { MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST) }) else { return };
    let now = rect(w);
    let top = now.top.min(area.bottom - (height * scale).round() as i32).max(area.top);
    if top < now.top {
        move_to(w, now.left, top);
    }
}

/// winit makes a window that lets clicks through a layered one, and Windows draws such a window only
/// after this.
pub fn draw_layered(w: HWND) {
    unsafe {
        if GetWindowLongW(w, GWL_EXSTYLE) as u32 & WS_EX_LAYERED != 0 {
            SetLayeredWindowAttributes(w, 0, 255, LWA_ALPHA);
        }
    }
}

/// Makes a window see-through, or shows a still picture right behind it, at the same place. One window at a time
/// has such a picture. `edge`: the colour of its border.
pub fn look(w: HWND, solid: f32, behind: Option<(&egui::ColorImage, f32)>, edge: egui::Color32) {
    thread_local!(static COVER: std::cell::RefCell<Option<(HWND, HWND, HBITMAP)>> = const { std::cell::RefCell::new(None) });
    COVER.with_borrow_mut(|cover| unsafe {
        let mine = cover.is_some_and(|c| c.0 == w);
        if behind.is_some() != mine && (mine || behind.is_some()) && let Some((_, old, picture)) = cover.take() {
            DestroyWindow(old);
            DeleteObject(picture as _);
        }
        let Some((image, how)) = behind else { return };
        if cover.is_none() {
            let mut at = POINT::default();
            ClientToScreen(w, &mut at);
            let [width, height] = image.resolution().map(|n| n as i32);
            let pixels: Vec<u8> = image.pixels().iter().flat_map(|p| [p.b(), p.g(), p.r(), 0]).collect();
            let picture = CreateBitmap(width, height, 1, 32, pixels.as_ptr().cast());
            // The class for text and pictures in dialogs: it paints itself. No button on the taskbar.
            let extra = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            const SS_BITMAP: u32 = 14;
            let class = wide("STATIC");
            let new = CreateWindowExW(extra, class.as_ptr(), null(), WS_POPUP | SS_BITMAP, at.x, at.y, width, height, null_mut(), null_mut(), null_mut(), null());
            SendMessageW(new, STM_SETIMAGE, IMAGE_BITMAP as WPARAM, picture as LPARAM);
            let still: BOOL = 1;
            DwmSetWindowAttribute(new, DWMWA_TRANSITIONS_FORCEDISABLED as u32, (&raw const still).cast(), 4);
            dress(new, edge);
            see_through(new, how);
            SetWindowPos(new, w, at.x, at.y, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            // It has to be there before the window in front of it goes, and by itself it may paint later than that.
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, ..Default::default() };
            let on = GetDC(new);
            SetDIBitsToDevice(on, 0, 0, width as u32, height as u32, 0, 0, 0, height as u32, pixels.as_ptr().cast(), &info, DIB_RGB_COLORS);
            ReleaseDC(new, on);
            GdiFlush();
            DwmFlush();
            *cover = Some((w, new, picture));
        }
        see_through(cover.unwrap().1, how);
    });
    see_through(w, solid);
}

fn see_through(w: HWND, solid: f32) {
    unsafe {
        let style = GetWindowLongPtrW(w, GWL_EXSTYLE);
        if style as u32 & WS_EX_LAYERED == 0 {
            if solid >= 1.0 {
                return;
            }
            SetWindowLongPtrW(w, GWL_EXSTYLE, style | WS_EX_LAYERED as isize);
        }
        SetLayeredWindowAttributes(w, 0, (solid * 255.0).round() as u8, LWA_ALPHA);
    }
}

/// Above the other windows, without the keyboard and without staying there.
pub fn raise(w: HWND) {
    let still = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    unsafe {
        SetWindowPos(w, HWND_TOPMOST, 0, 0, 0, 0, still);
        SetWindowPos(w, HWND_NOTOPMOST, 0, 0, 0, 0, still);
    }
}

/// The text on the taskbar button. `window` still finds it by the old title.
pub fn set_title(w: HWND, title: &str) {
    unsafe { SetWindowTextW(w, wide(title).as_ptr()) };
}

/// Brings a window to the front with the keyboard. When Windows refuses, the window still
/// comes above the others, without the keyboard, and its taskbar button flashes.
pub fn to_front(w: HWND, stay_on_top: bool) -> bool {
    unsafe {
        if is_minimised(w) {
            ShowWindow(w, SW_RESTORE);
        }
        SetForegroundWindow(w);
        // The return value says "yes" in some cases where only the taskbar flashed.
        if GetForegroundWindow() == w {
            return true;
        }
        raise(w);
        if stay_on_top {
            SetWindowPos(w, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        FlashWindowEx(&FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd: w,
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 3,
            dwTimeout: 0,
        });
        false
    }
}

/// Place of the main window as text: left, top, right, bottom, maximised.
pub fn placement(w: HWND) -> String {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(w, &mut p) };
    let r = p.rcNormalPosition;
    let max = p.showCmd == SW_SHOWMAXIMIZED as u32 || p.flags & WPF_RESTORETOMAXIMIZED != 0;
    format!("{} {} {} {} {}", r.left, r.top, r.right, r.bottom, max as u8)
}

/// Puts a hidden window back where `placement` found it. True when it was maximised.
/// Windows moves it onto a screen when its monitor is gone.
pub fn place(w: HWND, saved: &str) -> bool {
    let n: Vec<i32> = saved.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    let [left, top, right, bottom, max] = n[..] else { return false };
    if right - left < 100 || bottom - top < 100 {
        return false;
    }
    let p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        showCmd: SW_HIDE as u32,
        rcNormalPosition: RECT { left, top, right, bottom },
        ..Default::default()
    };
    unsafe { SetWindowPlacement(w, &p) };
    max == 1
}

// Sleep and shut down

/// The only place that sleeps or shuts down the computer. Never call it from a test.
pub fn sleep_or_shut_down(shut_down: bool) {
    if is_test() {
        return println!("test run, not done: {}", if shut_down { "shut down" } else { "sleep" });
    }
    if shut_down {
        // Without /f, so a program with unsaved work can still stop it.
        let system = std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into());
        _ = Command::new(Path::new(&system).join("System32\\shutdown.exe")).args(["/s", "/t", "0"]).spawn();
    } else {
        std::thread::spawn(|| unsafe { SetSuspendState(0, 0, 0) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_value_is_quoted() {
        assert_eq!(run_value(Path::new(r"C:\My apps\swath.exe")), r#""C:\My apps\swath.exe" --background"#);
    }

    #[test]
    fn small_windows_open_where_the_person_works() {
        let (left, right) = (1 as HMONITOR, 2 as HMONITOR);
        let front = |class: &str| Front { ours: false, minimised: false, class: class.into(), monitor: left };
        assert_eq!(work_monitor(Some(front("Chrome_WidgetWin_1")), right), left, "the mouse has moved on");
        assert_eq!(work_monitor(Some(Front { ours: true, ..front("eframe") }), right), right);
        assert_eq!(work_monitor(Some(Front { minimised: true, ..front("Notepad") }), right), right);
        for class in ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            assert_eq!(work_monitor(Some(front(class)), right), right, "{class}");
        }
        assert_eq!(work_monitor(None, right), right);
    }

    #[test]
    fn small_windows_stay_on_the_screen() {
        let area = RECT { left: 1920, top: 348, right: 3840, bottom: 1368 };
        assert_eq!(middle(area, area, (525, 328)), (2617, 694));
        // Over a window that hangs over the edge, and with more than there is room for.
        let over = RECT { left: 3500, top: 1200, right: 4500, bottom: 1900 };
        assert_eq!(middle(over, area, (525, 328)), (3315, 1040));
        assert_eq!(middle(area, area, (525, 2000)), (2617, 348));
    }

    #[test]
    fn a_copied_file_reads_as_from_explorer() {
        let long = format!(r"C:\{}\end.zip", "folder\\".repeat(60));
        for path in [r"C:\My files\a b.pdf", "D:\\वार्षिक रिपोर्ट २०२५.pdf", &long] {
            let bytes = drop_files(Path::new(path));
            assert_eq!(bytes[..20], [20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
            let text: Vec<u16> = bytes[20..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            assert_eq!(String::from_utf16(&text).unwrap(), format!("{path}\0\0"));

            let text: Vec<u16> = path_text(Path::new(path)).chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let quote = if path.contains(' ') { "\"" } else { "" };
            assert_eq!(String::from_utf16(&text).unwrap(), format!("{quote}{path}{quote}\0"));
        }
        assert!(long.len() > 260);
    }

    /// The clipboard belongs to the person, but every window station has one of its own.
    #[test]
    fn a_copied_file_is_there_as_file_and_as_text() {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn CreateWindowStationW(name: *const u16, flags: u32, access: u32, security: *const u8) -> HWND;
            fn GetProcessWindowStation() -> HWND;
            fn SetProcessWindowStation(station: HWND) -> BOOL;
        }
        let read = |format| unsafe {
            let block = GetClipboardData(format);
            assert!(!block.is_null(), "format {format}");
            let bytes = std::slice::from_raw_parts(GlobalLock(block).cast::<u8>(), GlobalSize(block)).to_vec();
            GlobalUnlock(block);
            bytes
        };
        let file = Path::new("D:\\My files\\रिपोर्ट.pdf");
        unsafe {
            let (before, own) = (GetProcessWindowStation(), CreateWindowStationW(null(), 0, 0x37F, null()));
            assert!(!own.is_null() && SetProcessWindowStation(own) != 0 && GetProcessWindowStation() == own);
            let done = set_clipboard(|give| give_file(give, file));
            let opened = OpenClipboard(null_mut()) != 0;
            let first = EnumClipboardFormats(0);
            let effect = RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr());
            let all = [15, effect, 13].map(read);
            CloseClipboard();
            SetProcessWindowStation(before);
            assert!(done && opened);
            assert_eq!(first, 15, "the file comes first");
            // Windows may round the size of a block up.
            for (have, want) in all.iter().zip([drop_files(file), vec![1, 0, 0, 0], path_text(file)]) {
                assert_eq!(have[..want.len()], want);
            }
        }
    }

    #[test]
    fn copying_a_missing_file_opens_nothing() {
        let file = std::env::temp_dir().join(format!("swath-missing-{}.zip", std::process::id()));
        assert_eq!(copy_file(&file, || {}).recv(), Ok(Copying::Gone));
        assert!(!OPENED.lock().unwrap().contains(&file), "Windows would say so behind our window");
    }

    #[test]
    fn local_time_is_within_a_day_of_utc() {
        let t = 1_766_620_800; // 2025-12-25 00:00 UTC
        let (day, minute) = local_time(t);
        let away = day * 1440 + minute as i64 - t as i64 / 60;
        assert!(away.abs() <= 14 * 60 && away % 15 == 0, "{away}");
    }
}
