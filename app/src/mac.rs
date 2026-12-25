//! Every call into macOS. The same functions as in win.rs, and at the end what only the Mac has.
//! AppKit belongs to the main thread: on any other one these functions do nothing.
use crate::shared::Setup;
use block2::RcBlock;
use eframe::egui;
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, ffi, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyClass, AnyObject, Bool, Imp, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    ffi::{CStr, CString, c_void},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::{NonNull, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};

/// The `NSWindow`.
pub type HWND = *mut c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn AECreateDesc(kind: u32, data: *const c_void, size: isize, out: *mut c_void) -> i16;
    fn AEDeterminePermissionToAutomateTarget(target: *const c_void, class: u32, id: u32, ask: u8) -> i32;
}

/// Names of Apple events are four letters.
const fn code(letters: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*letters)
}

/// None on every other thread. Not before the event loop is there: winit wants to be the first to ask for it.
fn app() -> Option<Retained<NSApplication>> {
    MainThreadMarker::new().map(NSApplication::sharedApplication)
}

/// Runs `f` on the main thread, after what runs there now.
fn on_main(f: impl Fn() + Send + 'static) {
    unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&RcBlock::new(f)) };
}

/// A copy with its own data folder is a test run: it leaves the login items and the clipboard alone.
fn is_test() -> bool {
    cfg!(any(test, feature = "demo")) || std::env::var_os("SWATH_DATA_DIR").is_some()
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("SWATH_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| {
        std::env::home_dir().map_or_else(std::env::temp_dir, |h| h.join("Library/Application Support")).join("Swath")
    })
}

/// Local time of a moment: days since 1970 and minutes after midnight.
pub fn local_time(unix: u64) -> (i64, u16) {
    let mut there: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&(unix as libc::time_t), &mut there) };
    let s = unix as i64 + there.tm_gmtoff;
    (s.div_euclid(86_400), (s.rem_euclid(86_400) / 60) as u16)
}

/// Bytes this person may still write to the disk that holds `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    let dir = CString::new(path.ancestors().find(|d| d.is_dir())?.as_os_str().as_bytes()).ok()?;
    // Not `statvfs`, which counts in 32 bits here.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(dir.as_ptr(), &mut s) } == 0).then(|| s.f_bavail * u64::from(s.f_bsize))
}

// Files and folders

/// What the tests have opened or shown. They start no program.
#[cfg(test)]
pub static OPENED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(vec![]);

/// Opens a file with its own program. macOS asks before it runs a program from the internet:
/// the engine leaves the mark for that (`com.apple.quarantine`) on every finished file.
pub fn open(path: &Path) {
    #[cfg(test)]
    if OPENED.lock().map(|mut o| o.push(path.into())).is_ok() {
        return;
    }
    NSURL::from_file_path(path).inspect(|u| visit(u));
}

/// Opens a page in the browser.
pub fn browse(url: &str) {
    #[cfg(test)]
    if OPENED.lock().map(|mut o| o.push(url.into())).is_ok() {
        return;
    }
    NSURL::URLWithString(&NSString::from_str(url)).inspect(|u| visit(u));
}

/// Returns at once. When there is no program for it, macOS says so and lets the person choose one.
fn visit(url: &NSURL) {
    let how = NSWorkspaceOpenConfiguration::configuration();
    NSWorkspace::sharedWorkspace().openURL_configuration_completionHandler(url, &how, None);
}

/// "15.5"
pub fn version() -> String {
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    let patch = if v.patchVersion > 0 { format!(".{}", v.patchVersion) } else { String::new() };
    format!("{}.{}{patch}", v.majorVersion, v.minorVersion)
}

// Updates of Swath itself

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let t = text.trim();
    let pairs = t.is_ascii() && t.len() % 2 == 0;
    pairs.then(|| (0..t.len()).step_by(2).map(|i| u8::from_str_radix(&t[i..i + 2], 16).ok()).collect())?
}

/// Was this made with the key that belongs to `key`? Both are hexadecimal: ECDSA with P-256 and SHA-256.
pub fn is_signed(data: &[u8], signature: &[u8], key: &str) -> bool {
    use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
    let signature = std::str::from_utf8(signature).ok().and_then(from_hex).and_then(|s| Signature::from_slice(&s).ok());
    // 4: both numbers of the point follow.
    let key = from_hex(key).filter(|k| k.len() == 64).and_then(|k| VerifyingKey::from_sec1_bytes(&[&[4], &k[..]].concat()).ok());
    signature.zip(key).is_some_and(|(s, k)| k.verify(data, &s).is_ok())
}

/// `ditto` keeps the links and rights inside an app, and with them its signature.
pub fn unpack(zip: &Path, to: &Path) -> io::Result<()> {
    match Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(zip).arg(to).output()?.status.success() {
        true => Ok(()),
        false => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// What another Swath prints for this argument, with a data folder and a pipe of its own. None: it does not
/// run, or says nothing in this time.
pub fn says(exe: &Path, argument: &str, data: &Path, wait: Duration) -> Option<String> {
    // The pipe is in the data folder here, and its whole path has to be short.
    let mut child = Command::new(exe).arg(argument).env("SWATH_DATA_DIR", data).env("SWATH_PIPE", "p").env_remove("SWATH_UPDATE_API").stdin(Stdio::null()).stdout(Stdio::piped()).spawn().ok()?;
    let end = Instant::now() + wait;
    loop {
        match child.try_wait().ok()? {
            Some(done) if !done.success() => return None,
            Some(_) => {
                let mut text = String::new();
                io::Read::read_to_string(&mut child.stdout.take()?, &mut text).ok()?;
                return Some(text.trim().to_owned());
            }
            None if Instant::now() > end => {
                _ = child.kill();
                _ = child.wait();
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
    // The disk may sleep, so another thread asks it.
    std::thread::spawn(move || {
        let is_there = path.exists();
        on_main(move || match NSURL::from_file_path(&path) {
            Some(url) if is_there => NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url])),
            _ => open(path.parent().unwrap_or(&path)),
        });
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
        _ = fs::write(test_clipboard(), text);
    }
    is_test()
}

/// Goes up with every copy, in all programs together.
pub fn clipboard_number() -> u32 {
    if is_test() {
        let changed = fs::metadata(test_clipboard()).and_then(|m| m.modified()).ok();
        return changed.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_millis() as u32);
    }
    NSPasteboard::generalPasteboard().changeCount() as u32
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Copying {
    Done,
    /// The clipboard did not take it.
    Locked,
    /// The file is not where it was.
    Gone,
}

pub const GONE: &str = "The file is no longer there. It was moved or deleted.";

/// Copies a file as Finder does, to paste it into a chat, a mail or a folder.
pub fn copy_file(path: &Path, wake: impl FnOnce() + Send + 'static) -> mpsc::Receiver<Copying> {
    let path = path.to_owned();
    copying(wake, move || {
        let full = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
        if !full.is_file() {
            return Copying::Gone;
        }
        let text = full.to_string_lossy();
        let done = copied_in_test(&text) || give(&NSPasteboard::generalPasteboard(), Some(&full), &text);
        if done { Copying::Done } else { Copying::Locked }
    })
}

/// Copies a text, and says whether that worked. `copy` is for where nothing depends on it.
pub fn copy_text(text: &str, wake: impl FnOnce() + Send + 'static) -> mpsc::Receiver<Copying> {
    let text = text.to_owned();
    copying(wake, move || {
        let done = copied_in_test(&text) || give(&NSPasteboard::generalPasteboard(), None, &text);
        if done { Copying::Done } else { Copying::Locked }
    })
}

/// On another thread, because the disk may sleep; `wake` runs after it.
fn copying(wake: impl FnOnce() + Send + 'static, how: impl FnOnce() -> Copying + Send + 'static) -> mpsc::Receiver<Copying> {
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        _ = tell.send(autoreleasepool(|_| how()));
        wake();
    });
    told
}

/// Empties a clipboard for one thing: a text, and before that the file it is the path of. The text is for programs
/// that take nothing else, such as a terminal.
fn give(to: &NSPasteboard, file: Option<&Path>, text: &str) -> bool {
    let item = NSPasteboardItem::new();
    if let Some(file) = file {
        let url = NSURL::from_file_path(file).and_then(|u| u.absoluteString());
        if !url.is_some_and(|u| item.setString_forType(&u, unsafe { NSPasteboardTypeFileURL })) {
            return false;
        }
    }
    item.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    to.clearContents();
    to.writeObjects(&NSArray::from_retained_slice(&[ProtocolObject::from_retained(item)]))
}

/// The text in the clipboard and the number of this copy. None: no text, a very long one, or the person does not
/// let Swath read it. May wait for the program that the text comes from.
pub fn clipboard() -> Option<(u32, String)> {
    const LONGEST: usize = 1 << 19; // letters
    if is_test() {
        return Some((clipboard_number(), fs::read_to_string(test_clipboard()).ok()?));
    }
    autoreleasepool(|_| {
        let from = NSPasteboard::generalPasteboard();
        let text = from.stringForType(unsafe { NSPasteboardTypeString }).filter(|t| t.length() <= LONGEST)?;
        Some((from.changeCount() as u32, text.to_string()))
    })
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

/// The dialog of macOS for a folder or a file. The windows behind it cannot be used until it closes. winit keeps
/// their events until then, because the dialog has a run loop mode of its own.
fn pick(start: Option<&Path>, files: Option<(&str, &str)>) -> Option<PathBuf> {
    // A network drive that does not answer holds whoever asks, so another thread asks.
    // Then, and for files, macOS chooses where the dialog starts.
    let start = start.map(Path::to_owned).and_then(|start| {
        let (tell, told) = mpsc::channel();
        // The folder of a rule is made with its first download, so start at the nearest one there is.
        std::thread::spawn(move || tell.send(start.ancestors().find(|d| d.is_dir()).map(Path::to_owned)));
        told.recv_timeout(Duration::from_millis(500)).ok().flatten()
    });
    let app = app()?;
    let dialog = NSOpenPanel::openPanel(app.mtm());
    dialog.setCanChooseFiles(files.is_some());
    dialog.setCanChooseDirectories(files.is_none());
    dialog.setCanCreateDirectories(files.is_none());
    if let Some((name, endings)) = files {
        let endings: Vec<_> = endings.split(';').map(|e| NSString::from_str(e.trim_start_matches("*."))).collect();
        // shortcut: old, but the new way needs one more crate, change it when macOS drops this.
        #[allow(deprecated)]
        dialog.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&endings)));
        dialog.setMessage(Some(&NSString::from_str(name)));
    }
    if let Some(url) = start.and_then(NSURL::from_directory_path) {
        dialog.setDirectoryURL(Some(&url));
    }
    let before = app.keyWindow();
    let answer = dialog.runModal();
    // By itself the keyboard goes to any window.
    before.inspect(|w| w.makeKeyWindow());
    if answer != NSModalResponseOK {
        return None;
    }
    dialog.URL()?.to_file_path()
}

/// Where this program is, for whoever has to find it later. macOS runs an app that was downloaded and never moved
/// from a place that goes away again.
pub fn lasting_exe() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    match exe.to_string_lossy().contains("/AppTranslocation/") {
        true => Err(io::Error::other("Move Swath to Applications first, then start it from there.")),
        false => Ok(exe),
    }
}

/// Opens a browser to connect it, after a press on "Connect". None: it asks the person the rest.
/// Some: they add the extension by hand, with the help of the setup window.
pub fn browser_setup(id: &'static str) -> io::Result<Option<Setup>> {
    let b = swath_core::browser(id).ok_or(io::ErrorKind::NotFound)?;
    let setup = |folder, paste| Some(Setup { browser: id, folder, paste, fresh: true, connected: false });
    #[cfg(feature = "demo")]
    return Ok(setup("/Applications/Swath.app/Contents/Resources/extension/chromium".into(), b.page.into()).filter(|_| !b.firefox));
    #[cfg(not(feature = "demo"))]
    {
        use swath_link::browsers::{Connect, connect, extension_dir, register};
        let dir = extension_dir(b);
        let host = lasting_exe()?.with_file_name("swath-host");
        if !dir.join("manifest.json").is_file() || !host.is_file() {
            return Err(io::Error::other("parts of Swath are missing. Install it again."));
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

/// The person drags `folder` out of the window `w`. Returns at once: see `drag_ended`.
pub fn drag_folder(w: HWND, folder: &Path) {
    // When it fails, there is still "Copy folder".
    ENDED.store(true, Relaxed);
    if cfg!(feature = "demo") {
        return;
    }
    let (Some(window), Some(app)) = (ns(w), app()) else { return };
    let (Some(view), Some(url)) = (window.contentView(), NSURL::from_directory_path(folder)) else { return };
    let at = window.mouseLocationOutsideOfEventStream();
    // A frame can come long after the movement that asked for it, and something else may have happened since then.
    let is_drag = |e: &Retained<NSEvent>| [NSEventType::LeftMouseDown, NSEventType::LeftMouseDragged].contains(&e.r#type());
    let made = || {
        let (kind, time) = (NSEventType::LeftMouseDragged, NSProcessInfo::processInfo().systemUptime());
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(kind, at, NSEventModifierFlags::empty(), time, window.windowNumber(), None, 0, 1, 1.0)
    };
    let event = app.currentEvent().filter(is_drag).or_else(made);
    let Some(event) = event.filter(|_| NSEvent::pressedMouseButtons() & 1 != 0) else { return };

    const SIDE: f64 = 64.0;
    let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), ProtocolObject::from_ref(&*url));
    let middle = view.convertPoint_fromView(at, None);
    let frame = NSRect::new(NSPoint::new(middle.x - SIDE / 2.0, middle.y - SIDE / 2.0), NSSize::new(SIDE, SIDE));
    let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&folder.to_string_lossy()));
    unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
    thread_local!(static FROM: OnceCell<Retained<DragSource>> = const { OnceCell::new() });
    ENDED.store(false, Relaxed);
    FROM.with(|from| {
        let from = from.get_or_init(|| {
            let new = DragSource::alloc(app.mtm()).set_ivars(());
            unsafe { msg_send![super(new), init] }
        });
        view.beginDraggingSessionWithItems_event_source(&NSArray::from_retained_slice(&[item]), &event, ProtocolObject::from_ref(&**from));
    });
}

static ENDED: AtomicBool = AtomicBool::new(false);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SwathDragSource"]
    struct DragSource;

    unsafe impl NSObjectProtocol for DragSource {}

    unsafe impl NSDraggingSource for DragSource {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn may(&self, _: &NSDraggingSession, _: NSDraggingContext) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _: &NSDraggingSession, _: NSPoint, _: NSDragOperation) {
            ENDED.store(true, Relaxed);
        }
    }
);

pub fn has_browser(id: &str) -> bool {
    #[cfg(feature = "demo")]
    return crate::demo::has_browser(id);
    #[cfg(not(feature = "demo"))]
    swath_core::browser(id).is_some_and(swath_link::browsers::installed)
}

/// Also at every start, because the app may have been moved.
#[cfg(not(feature = "demo"))]
pub fn register_browsers() -> io::Result<()> {
    if is_test() {
        return Ok(());
    }
    swath_link::browsers::register(&lasting_exe()?.with_file_name("swath-host"), &data_dir(), &swath_core::BROWSERS)
}

/// What macOS runs at a login. `SMAppService` is newer, but it knows an app by its signature, and one without a
/// certificate has another signature after each update.
fn agent(label: &str, exe: &str, bundle: Option<&str>) -> String {
    let safe = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
    // The name and the icon for the list "Login Items" in System Settings.
    let bundle = bundle.map_or(String::new(), |b| format!("\t<key>AssociatedBundleIdentifiers</key>\n\t<string>{}</string>\n", safe(b)));
    // Interactive: or macOS slows down its network and disk. AbandonProcessGroup: or an update dies with the old version.
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{}</string>
		<string>--background</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>AbandonProcessGroup</key>
	<true/>
{bundle}</dict>
</plist>
"#,
        safe(exe)
    )
}

pub fn start_with_windows(on: bool) {
    run_at_login("app.swath.login", on);
}

/// At the next login only: Swath takes this away by itself as soon as nothing is left to go on with.
pub fn start_once(on: bool) {
    if let Some(file) = run_at_login("app.swath.once", on) {
        // The power may be off before macOS writes it to the disk by itself.
        std::thread::spawn(move || file.sync_all());
    }
}

/// The new file, when there had to be one.
fn run_at_login(label: &str, on: bool) -> Option<fs::File> {
    let exe = lasting_exe().ok().filter(|_| !is_test())?;
    let dir = std::env::home_dir()?.join("Library/LaunchAgents");
    let file = dir.join(format!("{label}.plist"));
    if !on {
        _ = fs::remove_file(file);
        return None;
    }
    let bundle = NSBundle::mainBundle().bundleIdentifier().map(|b| b.to_string());
    let text = agent(label, &exe.to_string_lossy(), bundle.as_deref());
    // macOS may tell the person about each change of this file.
    if fs::read_to_string(&file).is_ok_and(|t| t == text) {
        return None;
    }
    _ = fs::create_dir_all(dir);
    fs::write(&file, text).ok()?;
    fs::File::open(file).ok()
}

// Windows

/// "Reduce motion" is off.
pub fn animations() -> bool {
    !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// Whether one of the keys that can answer a question is down at this moment.
pub fn is_down(key: egui::Key) -> bool {
    // From Events.h, where the names begin with kVK_.
    let codes: &[u16] = match key {
        egui::Key::Enter => &[0x24, 0x4C], // and the one of the number pad
        egui::Key::Space => &[0x31],
        egui::Key::Escape => &[0x35],
        egui::Key::F4 => &[0x76],
        _ => &[],
    };
    const ALL_KEYBOARDS: i32 = 0; // kCGEventSourceStateCombinedSessionState
    codes.iter().any(|c| unsafe { CGEventSourceKeyState(ALL_KEYBOARDS, *c) })
}

/// `w` has to be a window that is still open.
fn ns(w: HWND) -> Option<Retained<NSWindow>> {
    MainThreadMarker::new()?;
    unsafe { Retained::retain(w.cast()) }
}

/// Also while it is minimised, as on Windows, or while the person hides the whole app.
pub fn is_visible(w: HWND) -> bool {
    ns(w).is_some_and(|w| w.isVisible() || w.isMiniaturized()) || app().is_some_and(|a| a.isHidden())
}

pub fn hide(w: HWND) {
    ns(w).inspect(|w| w.orderOut(None));
}

pub fn is_minimised(w: HWND) -> bool {
    ns(w).is_some_and(|w| w.isMiniaturized())
}

pub fn is_in_front(w: HWND) -> bool {
    app().is_some_and(|a| a.isActive()) && ns(w).is_some_and(|w| w.isKeyWindow())
}

pub fn unminimise(w: HWND) {
    // On any other window it might count as "show".
    ns(w).filter(|w| w.isMiniaturized()).inspect(|w| w.deminiaturize(None));
}

/// How fast two clicks have to follow each other to be one double click.
pub fn double_click() -> Duration {
    Duration::from_secs_f64(NSEvent::doubleClickInterval())
}

/// Side of the icon in the menu bar in pixels: 18 points at double size. AppKit makes it smaller where it has to.
pub fn tray_icon_size() -> u32 {
    36
}

/// For the case that there is no window to say it in. Waits until the person has read it.
pub fn say(text: &str) {
    let Some(app) = app() else { return eprintln!("{text}") };
    let (what, more) = text.split_once("\n\n").unwrap_or((text, ""));
    let alert = NSAlert::new(app.mtm());
    alert.setMessageText(&NSString::from_str(what));
    alert.setInformativeText(&NSString::from_str(more));
    come_forward(&app);
    alert.runModal();
}

thread_local! {
    /// The program that Swath came in front of.
    static BEFORE: RefCell<Option<Retained<NSRunningApplication>>> = const { RefCell::new(None) };
}

/// Gives the keyboard back to that program. False: there is none any more.
fn step_back() -> bool {
    let Some(other) = BEFORE.take().filter(|o| !o.isTerminated()) else { return false };
    // Since macOS 14 the one in front has to say who comes next.
    if other.respondsToSelector(sel!(activateFromApplication:options:)) {
        other.activateFromApplication_options(&NSRunningApplication::currentApplication(), NSApplicationActivationOptions::empty())
    } else {
        other.activateWithOptions(NSApplicationActivationOptions::empty())
    }
}

/// macOS 14 has a new way for this, which waits for the program in front to let go.
fn come_forward(app: &NSApplication) {
    let front = NSWorkspace::sharedWorkspace().frontmostApplication();
    if let Some(other) = front.filter(|f| **f != *NSRunningApplication::currentApplication()) {
        BEFORE.set(Some(other));
    }
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
}

/// A window by the title it was made with: egui does not hand out windows of its viewports.
pub fn window(title: &str) -> Option<HWND> {
    let (all, name) = (app()?.windows(), NSString::from_str(title));
    // A closed window may stay in this list for a while, but winit has taken its delegate away.
    let open = || all.iter().filter(|w| w.delegate().is_some());
    let found = open().find(|w| w.identifier().is_some_and(|i| i == name)).or_else(|| open().find(|w| w.title() == name))?;
    // The title may change, this does not.
    found.setIdentifier(Some(&name));
    Some(Retained::as_ptr(&found).cast_mut().cast())
}

/// AppKit gives each window with a title bar its corners, its shadow and its edge. What is left are two habits of
/// winit's windows, for all of them at once.
pub fn dress(_w: HWND, _edge: egui::Color32) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let resize = set_content_size as unsafe extern "C-unwind" fn(&NSWindow, Sel, NSSize);
        teach(c"WinitWindow", sel!(setContentSize:), std::mem::transmute::<_, Imp>(resize), c"v@:{CGSize=dd}");
        let moves = moves_window as unsafe extern "C-unwind" fn(&NSView, Sel) -> Bool;
        teach(c"WinitView", sel!(mouseDownCanMoveWindow), std::mem::transmute::<_, Imp>(moves), c"B@:");
    });
}

/// Gives a class a method that it only has from its parent so far. Not by a class of our own on top: macOS has put
/// one there itself, to watch the window for winit.
unsafe fn teach(class: &CStr, method: Sel, how: Imp, types: &CStr) {
    let Some(class) = AnyClass::get(class) else { return };
    unsafe { ffi::class_addMethod((&raw const *class).cast_mut(), method, how, types.as_ptr()) };
}

/// Our content reaches below the title bar, where AppKit would move the window with everything that is dragged. egui
/// does that, and only where nothing else is.
unsafe extern "C-unwind" fn moves_window(_: &NSView, _: Sel) -> Bool {
    Bool::NO
}

/// Keeps a window off the screen although macOS counts it as shown.
pub fn cloak(w: HWND, on: bool) {
    if let Some(w) = ns(w) {
        w.setAlphaValue(if on { 0.0 } else { 1.0 });
        w.setIgnoresMouseEvents(on);
    }
}

/// For the small windows: they are on every desktop, so also on the one the person looks at. "Move to the active one"
/// is not enough, macOS does that only for a program that is in front.
pub fn keep_picture(w: HWND) {
    if let Some(w) = ns(w) {
        w.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
        BACK.get().inspect(|c| w.setBackgroundColor(Some(&color(*c))));
    }
}

/// By itself AppKit leaves the lower edge where it is, and the upper one moves.
unsafe extern "C-unwind" fn set_content_size(w: &NSWindow, _: Sel, size: NSSize) {
    let now = w.frame();
    let mut new = w.frameRectForContentRect(NSRect::new(NSPoint::ZERO, size));
    new.origin = NSPoint::new(now.origin.x, now.origin.y + now.size.height - new.size.height);
    let cover = |c: &mut Option<Cover>| Some(c.as_mut().filter(|c| c.window.cast_const() == (&raw const *w).cast())?.goal.replace(size.height));
    match COVER.with_borrow_mut(cover) {
        None => return w.setFrame_display(new, true),
        // It is asked for in each frame until it is there. A new start each time would never end.
        Some(before) if before == Some(size.height) => return,
        _ => {}
    }
    // The picture in `look` can grow, so the window may as well. Shorter than `LATE` in small_windows.rs.
    NSAnimationContext::beginGrouping();
    NSAnimationContext::currentContext().setDuration(0.13);
    w.animator().setFrame_display(new, true);
    NSAnimationContext::endGrouping();
}

thread_local! {
    /// See `background`.
    static BACK: Cell<Option<egui::Color32>> = const { Cell::new(None) };
    static COVER: RefCell<Option<Cover>> = const { RefCell::new(None) };
}

/// The still picture on a window, see `look`.
struct Cover {
    window: HWND,
    view: Retained<NSView>,
    /// The height that the window is on its way to.
    goal: Option<f64>,
}

fn color(c: egui::Color32) -> Retained<NSColor> {
    let [r, g, b, _] = c.to_array().map(|v| f64::from(v) / 255.0);
    NSColor::colorWithDeviceRed_green_blue_alpha(r, g, b, 1.0)
}

/// The colour of what a growing window shows until its next frame is there. Small windows get it in `keep_picture`.
pub fn background(w: HWND, c: egui::Color32) {
    BACK.set(Some(c));
    ns(w).inspect(|w| w.setBackgroundColor(Some(&color(c))));
}

/// Where the lower left corner of a window of this size goes, to be in the middle of `of` and inside `area`. The upper
/// edge counts more than the lower one.
fn middle(of: NSRect, area: NSRect, size: NSSize) -> NSPoint {
    let x = (of.mid().x - size.width / 2.0).min(area.max().x - size.width).max(area.min().x);
    let y = (of.mid().y - size.height / 2.0).max(area.min().y).min(area.max().y - size.height);
    NSPoint::new(x.round(), y.round())
}

/// Puts a window of this size in points in the middle of the window `over`, or else of the screen the person works
/// on. True when it was there with that size already.
pub fn put(w: HWND, width: f32, height: f32, over: Option<HWND>) -> bool {
    let (Some(window), Some(mtm)) = (ns(w), MainThreadMarker::new()) else { return true };
    let over = over.filter(|o| is_visible(*o) && !is_minimised(*o)).and_then(ns);
    // "Main" is the one with the window that has the keyboard, in whatever program.
    let screen = over.as_ref().map_or_else(|| NSScreen::mainScreen(mtm), |o| o.screen());
    let Some(area) = screen.map(|s| s.visibleFrame()) else { return true };
    let size = window.frameRectForContentRect(NSRect::new(NSPoint::ZERO, NSSize::new(width.into(), height.into()))).size;
    let (at, now) = (middle(over.map_or(area, |o| o.frame()), area, size), window.frame());
    let is = |a: f64, b: f64| (a - b).abs() <= 1.0;
    let there = is(now.origin.x, at.x) && is(now.origin.y, at.y) && is(now.size.width, size.width) && is(now.size.height, size.height);
    if !there {
        window.setFrameOrigin(at);
    }
    there
}

/// Moves a window up if it would hang over the lower edge of the screen with this height in points.
pub fn make_room(w: HWND, height: f32) {
    let Some(w) = ns(w) else { return };
    let Some(area) = w.screen().map(|s| s.visibleFrame()) else { return };
    let (now, needs) = (w.frame(), w.frameRectForContentRect(NSRect::new(NSPoint::ZERO, NSSize::new(1.0, height.into()))).size.height);
    let top = now.max().y.max(area.min().y + needs).min(area.max().y);
    if top > now.max().y {
        w.setFrameTopLeftPoint(NSPoint::new(now.min().x, top));
    }
}

/// Only Windows needs this.
pub fn draw_layered(_w: HWND) {}

/// Shows a still picture in place of the window's content, less of it the more `solid` that is. The picture grows with
/// the window: its middle has only lines that look the same. One window at a time has such a picture.
/// Windows fades the window itself for this. Here the buttons, the shadow and the edge can stay.
pub fn look(w: HWND, solid: f32, behind: Option<(&egui::ColorImage, f32)>, _edge: egui::Color32) {
    let Some(window) = ns(w) else { return };
    COVER.with_borrow_mut(|cover| {
        let mine = cover.as_ref().is_some_and(|c| c.window == w);
        if behind.is_some() != mine && (mine || behind.is_some()) && let Some(old) = cover.take() {
            old.view.removeFromSuperview();
        }
        let Some((image, _)) = behind else { return };
        if cover.is_none() {
            *cover = still(&window, image).map(|view| Cover { window: w, view, goal: None });
        }
        cover.as_ref().inspect(|c| c.view.setAlphaValue(1.0 - f64::from(solid)));
    });
}

/// A view on top of the whole content, not to be seen yet.
fn still(w: &NSWindow, image: &egui::ColorImage) -> Option<Retained<NSView>> {
    /// Points above and below what may stretch: the title line and the round corners of the canvas.
    const EDGE: f64 = 60.0;
    let (below, [width, height]) = (w.contentView()?, image.resolution());
    let picture = bitmap(width, height)?;
    for (y, row) in image.pixels().chunks_exact(width).enumerate() {
        let bytes: Vec<u8> = row.iter().flat_map(|p| p.to_array()).collect();
        unsafe { picture.bitmapData().add(y * picture.bytesPerRow() as usize).copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    }
    // The window's pixels go to the screen as they are, so the same colours here must not be turned into others.
    let screen = w.screen().and_then(|s| s.colorSpace());
    let picture = screen.and_then(|s| picture.bitmapImageRepByRetaggingWithColorSpace(&s)).unwrap_or(picture);
    let bounds = below.bounds();
    let scale = width as f64 / bounds.size.width;
    let all = NSImage::initWithSize(NSImage::alloc(), NSSize::new(bounds.size.width, height as f64 / scale));
    all.addRepresentation(&picture);

    let view = NSView::initWithFrame(NSView::alloc(w.mtm()), bounds);
    view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    view.setWantsLayer(true);
    // Or AppKit draws the empty view in place of the picture.
    view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::Never);
    let layer = view.layer()?;
    let edge = (EDGE * scale / height as f64).min(0.49);
    layer.setContentsScale(scale);
    layer.setContentsCenter(NSRect::new(NSPoint::new(0.0, edge), NSSize::new(1.0, 1.0 - 2.0 * edge)));
    unsafe { layer.setContents(Some(&all)) };
    view.setAlphaValue(0.0);
    below.addSubview(&view);
    Some(view)
}

/// Room for a picture, four bytes for each pixel: red, green, blue and how solid it is.
fn bitmap(width: usize, height: usize) -> Option<Retained<NSBitmapImageRep>> {
    let (new, space) = (NSBitmapImageRep::alloc(), unsafe { NSDeviceRGBColorSpace });
    unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            new, null_mut(), width as isize, height as isize, 8, 4, true, false, space, width as isize * 4, 32,
        )
    }
}

/// Above the other windows, without the keyboard and without staying there.
pub fn raise(w: HWND) {
    ns(w).inspect(|w| w.orderFrontRegardless());
}

/// The text in the menu "Window" and below a minimised window. `window` still finds it by the old title.
pub fn set_title(w: HWND, title: &str) {
    let Some(w) = ns(w) else { return };
    w.setTitle(&NSString::from_str(title));
    // AppKit lays out the title bar anew, and its own places would be seen until our next frame.
    keep_buttons(&w);
}

/// Brings a window to the front with the keyboard. When macOS refuses, the window still comes above the others,
/// without the keyboard. The answer is about this moment: macOS may give the keyboard a little later.
pub fn to_front(w: HWND, stay_on_top: bool) -> bool {
    let (Some(app), Some(window)) = (app(), ns(w)) else { return false };
    if window.isMiniaturized() {
        window.deminiaturize(None);
    }
    come_forward(&app);
    window.makeKeyAndOrderFront(None);
    window.orderFrontRegardless();
    if stay_on_top {
        window.setLevel(NSFloatingWindowLevel);
    }
    is_in_front(w)
}

/// Place of the main window as text, in AppKit's own words: the window, then its screen.
// shortcut: one that fills the screen comes back at its first size, keep the size from before when somebody misses it.
pub fn placement(w: HWND) -> String {
    let normal = ns(w).filter(|w| !w.styleMask().contains(NSWindowStyleMask::FullScreen));
    normal.map_or(String::new(), |w| w.stringWithSavedFrame().to_string())
}

/// Puts a hidden window back where `placement` found it. AppKit moves it onto a screen when its own is gone.
/// Always false: a zoomed window is an ordinary one of that size here.
pub fn place(w: HWND, saved: &str) -> bool {
    let n: Vec<f64> = saved.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    if n.len() == 8 && n[2] >= 100.0 && n[3] >= 100.0 {
        ns(w).inspect(|w| w.setFrameFromString(&NSString::from_str(saved)));
    }
    false
}

// Sleep and shut down

/// The only place that sleeps or shuts down the computer. Never call it from a test.
pub fn sleep_or_shut_down(shut_down: bool) {
    if is_test() {
        return println!("test run, not done: {}", if shut_down { "shut down" } else { "sleep" });
    }
    std::thread::spawn(move || {
        if !shut_down {
            _ = Command::new("/usr/bin/pmset").arg("sleepnow").status();
        } else if !ask_system_to_shut_down() {
            // The same question by another way, with a permission of its own.
            _ = Command::new("/usr/bin/osascript").args(["-e", r#"tell application "System Events" to shut down"#]).status();
        }
    });
}

/// Apple's way for programs (QA1134): the process of the login window ends all programs, and one with unsaved work
/// can still stop it.
fn ask_system_to_shut_down() -> bool {
    const SYSTEM: [u32; 2] = [0, 1]; // kSystemProcess
    autoreleasepool(|_| {
        let data: *const c_void = SYSTEM.as_ptr().cast();
        let to: Option<Retained<NSAppleEventDescriptor>> = unsafe { msg_send![NSAppleEventDescriptor::alloc(), initWithDescriptorType: code(b"psn "), bytes: data, length: 8usize] };
        // -1 and 0: the answer and the transaction get no numbers.
        let event: Retained<NSAppleEventDescriptor> = unsafe {
            msg_send![NSAppleEventDescriptor::class(), appleEventWithEventClass: code(b"aevt"), eventID: code(b"shut"), targetDescriptor: to.as_deref(), returnID: -1i16, transactionID: 0i32]
        };
        event.sendEventWithOptions_timeout_error(NSAppleEventSendOptions::DefaultOptions, 30.0).is_ok()
    })
}

// What only the Mac has

/// Call it when the person chooses "Shut down when all is done". macOS asks them once whether Swath may do that, and
/// when all is done nobody is there to answer.
pub fn may_shut_down() {
    if is_test() {
        return;
    }
    std::thread::spawn(|| unsafe {
        const TO: &[u8] = b"com.apple.loginwindow";
        let mut target = [0u64; 2]; // an AEDesc, which is smaller
        if AECreateDesc(code(b"bund"), TO.as_ptr().cast(), TO.len() as isize, target.as_mut_ptr().cast()) == 0 {
            AEDeterminePermissionToAutomateTarget(target.as_ptr().cast(), code(b"aevt"), code(b"shut"), 1);
        }
    });
}

/// One of Apple's symbols as a white picture with transparency. `scale`: pixels per point.
pub fn symbol(name: &str, points: f32, scale: f32, strong: bool) -> Option<egui::ColorImage> {
    autoreleasepool(|_| {
        let weight = unsafe { if strong { NSFontWeightSemibold } else { NSFontWeightRegular } };
        let how = NSImageSymbolConfiguration::configurationWithPointSize_weight(points.into(), weight);
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?.imageWithSymbolConfiguration(&how)?;
        let (wide, high) = (image.size().width * f64::from(scale), image.size().height * f64::from(scale));
        let (width, height) = (wide.ceil() as usize, high.ceil() as usize);
        let picture = bitmap(width, height)?;
        let to = NSGraphicsContext::graphicsContextWithBitmapImageRep(&picture)?;
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&to));
        let at = NSPoint::new((width as f64 - wide) / 2.0, (height as f64 - high) / 2.0);
        image.drawInRect(NSRect::new(at, NSSize::new(wide, high)));
        to.flushGraphics();
        NSGraphicsContext::restoreGraphicsState_class();
        // It is black, and only how solid each pixel is counts.
        let bytes = unsafe { std::slice::from_raw_parts(picture.bitmapData(), picture.bytesPerRow() as usize * height) };
        let rows = bytes.chunks_exact(picture.bytesPerRow() as usize);
        let pixels = rows.flat_map(|row| row[..width * 4].chunks_exact(4)).map(|p| egui::Color32::from_white_alpha(p[3])).collect();
        Some(egui::ColorImage::new([width, height], pixels))
    })
}

thread_local! {
    /// Where the buttons of each window belong: the left edge of the first one, and their middle.
    static BUTTONS: RefCell<HashMap<HWND, (f64, f64)>> = RefCell::default();
}

/// Puts the red, yellow and green button there, in points from the top left corner of the window. AppKit puts them back
/// with each new size, so this stays on guard. Cheap enough for every frame.
pub fn place_buttons(w: HWND, left: f32, middle: f32) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let Some(window) = ns(w) else { return };
    let at = (left.into(), middle.into());
    BUTTONS.with_borrow_mut(|b| b.insert(w, at));
    move_buttons(&window, at);
    ONCE.call_once(|| {
        let again = RcBlock::new(|n: NonNull<NSNotification>| {
            let Some(w) = unsafe { n.as_ref() }.object().and_then(|o| o.downcast::<NSWindow>().ok()) else { return };
            keep_buttons(&w);
        });
        for what in unsafe { [NSWindowDidResizeNotification, NSWindowDidBecomeKeyNotification, NSWindowDidResignKeyNotification, NSWindowDidExitFullScreenNotification] } {
            unsafe { NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(Some(what), None, None, &again) };
        }
    });
}

fn keep_buttons(w: &NSWindow) {
    let at = BUTTONS.with_borrow(|b| b.get(&(&raw const *w).cast_mut().cast()).copied());
    at.inspect(|at| move_buttons(w, *at));
}

fn buttons(w: &NSWindow) -> [Option<Retained<NSButton>>; 3] {
    [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton].map(|b| w.standardWindowButton(b))
}

fn move_buttons(w: &NSWindow, (left, middle): (f64, f64)) {
    // There they are in a bar of their own that comes with the mouse.
    if w.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let [Some(close), Some(minimise), Some(zoom)] = buttons(w) else { return };
    let apart = minimise.frame().origin.x - close.frame().origin.x;
    // Outside of the title bar they could not be pressed, so it gets as high as they need it.
    let Some(bar) = (unsafe { close.superview().and_then(|v| v.superview()) }) else { return };
    let (now, height) = (bar.frame(), middle * 2.0);
    let new = NSRect::new(NSPoint::new(now.origin.x, w.frame().size.height - height), NSSize::new(now.size.width, height));
    if now != new {
        bar.setFrame(new);
    }
    for (i, b) in [close, minimise, zoom].iter().enumerate() {
        let (now, new) = (b.frame(), NSPoint::new(left + i as f64 * apart, middle - b.frame().size.height / 2.0));
        if now.origin != new {
            b.setFrameOrigin(new);
        }
    }
}

/// Greys out the buttons that a small window has no use for.
pub fn allow_buttons(w: HWND, minimise: bool, zoom: bool) {
    let Some(w) = ns(w) else { return };
    let [_, yellow, green] = buttons(&w);
    for (b, on) in [(yellow, minimise), (green, zoom)] {
        b.filter(|b| b.isEnabled() != on).inspect(|b| b.setEnabled(on));
    }
}

thread_local! {
    /// What the icon in the Dock shows: percent and number, and since when.
    static DOCK: Cell<(Option<i32>, usize, Option<Instant>)> = const { Cell::new((None, 0, None)) };
}

/// The bar and the number on the icon in the Dock. None and 0: the plain icon. Call it all the time, not only when
/// something has changed: it leaves out what comes too fast.
pub fn dock(share: Option<f32>, count: usize) {
    let Some(app) = app() else { return };
    let percent = share.map(|s| (s.clamp(0.0, 1.0) * 100.0).round() as i32);
    let (before, number, at) = DOCK.get();
    let same_kind = percent.is_some() == before.is_some() && number == count;
    if same_kind && (percent == before || at.is_some_and(|t| t.elapsed() < Duration::from_millis(500))) {
        return;
    }
    DOCK.set((percent, count, Some(Instant::now())));
    let tile = app.dockTile();
    tile.setBadgeLabel((count > 0).then(|| NSString::from_str(&count.to_string())).as_deref());
    let view = percent.zip(app.applicationIconImage()).map(|(percent, icon)| {
        let draw = RcBlock::new(move |all: NSRect| {
            icon.drawInRect(all);
            let (side, share) = (all.size.width, f64::from(percent) / 100.0);
            let bar = |inset: f64, share: f64, c: Retained<NSColor>| {
                let (height, left) = (side * 0.1 - inset * 2.0, side * 0.12 + inset);
                let width = ((side - left * 2.0) * share).max(height);
                let r = NSRect::new(NSPoint::new(left, side * 0.14 + inset), NSSize::new(width, height));
                c.setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, height / 2.0, height / 2.0).fill();
            };
            bar(0.0, 1.0, NSColor::colorWithDeviceRed_green_blue_alpha(0.0, 0.0, 0.0, 0.65));
            bar(side * 0.02, share, NSColor::whiteColor());
            Bool::YES
        });
        let view = NSImageView::imageViewWithImage(&NSImage::imageWithSize_flipped_drawingHandler(tile.size(), false, &draw), app.mtm());
        view.setFrame(NSRect::new(NSPoint::ZERO, tile.size()));
        view
    });
    tile.setContentView(view.as_deref().map(|v| &***v));
    tile.display();
}

/// Without a window Swath lives in the menu bar only. Call `dock` after it.
pub fn show_in_dock(on: bool) {
    let Some(app) = app() else { return };
    let policy = if on { NSApplicationActivationPolicy::Regular } else { NSApplicationActivationPolicy::Accessory };
    if app.activationPolicy() != policy {
        // On the way out of the Dock macOS hides the app, with every window that lets it.
        app.windows().iter().for_each(|w| w.setCanHide(on));
        app.setActivationPolicy(policy);
        // A new icon has to be drawn again.
        DOCK.set((None, 0, None));
    }
}

thread_local! {
    /// Swath is out of the Dock for a small window.
    static AWAY: Cell<bool> = const { Cell::new(false) };
}

/// Whether macOS shows any of this window at the moment. Also true while the person hides the whole app, who wants that.
pub fn is_seen(w: HWND) -> bool {
    let seen = |w: Retained<NSWindow>| w.occlusionState().contains(NSWindowOcclusionState::Visible);
    ns(w).is_some_and(seen) || app().is_some_and(|a| a.isHidden())
}

/// Beside another program that fills the screen, macOS shows only windows of programs that are not in the Dock, and only
/// those made after that. False: Swath was not in it.
pub fn leave_dock() -> bool {
    if app().is_none_or(|a| a.activationPolicy() != NSApplicationActivationPolicy::Regular) {
        return false;
    }
    show_in_dock(false);
    AWAY.set(true);
    true
}

/// Back into the Dock when the small windows have gone. True as long as that is still to come: while Swath is in front
/// macOS would go to the desktop of the main window, away from what the person looks at.
pub fn come_back(small: bool, main: HWND, open: bool) -> bool {
    let Some(app) = app().filter(|_| AWAY.get() && !small) else { return AWAY.get() };
    if open && app.isActive() && !ns(main).is_some_and(|w| w.isOnActiveSpace()) {
        if !step_back() {
            app.deactivate();
        }
        return true;
    }
    AWAY.set(false);
    if open {
        show_in_dock(true);
    }
    false
}

/// Calls `f` when somebody clicks the icon in the Dock, or starts Swath once more: macOS makes no second process then.
/// Call it once, when the event loop runs. AppKit has put its own answer in place by then, and this takes its place.
pub fn on_reopen(f: impl Fn() + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // A browser that starts Swath in the background can get this event through in place of `--background`.
    let quiet = std::env::args().any(|a| a == "--background").then(|| Instant::now() + Duration::from_secs(3));
    let f: Box<dyn Fn()> = Box::new(move || {
        if quiet.is_none_or(|end| Instant::now() > end) {
            f();
        }
    });
    let this = Reopen::alloc(mtm).set_ivars(f);
    let this: Retained<Reopen> = unsafe { msg_send![super(this), init] };
    let all = NSAppleEventManager::sharedAppleEventManager();
    let _: () = unsafe { msg_send![&all, setEventHandler: &*this, andSelector: sel!(reopen:reply:), forEventClass: code(b"aevt"), andEventID: code(b"rapp")] };
    // The manager does not keep it.
    std::mem::forget(this);
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SwathReopen"]
    #[ivars = Box<dyn Fn()>]
    struct Reopen;

    impl Reopen {
        #[unsafe(method(reopen:reply:))]
        fn reopen(&self, _: &AnyObject, _: &AnyObject) {
            self.ivars()();
        }
    }
);

/// Into the Dock, as the yellow button does.
pub fn minimise(w: HWND) {
    ns(w).inspect(|w| w.performMiniaturize(None));
}

/// To the size that fits and back, as the green button does with Option held.
pub fn zoom(w: HWND) {
    ns(w).inspect(|w| w.performZoom(None));
}

/// Call it before the menu bar is made. Without it AppKit adds entries of its own: dictation, emoji, tabs.
pub fn plain_menus() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let (keys, yes) = ([ns_string!("NSDisabledDictationMenuItem"), ns_string!("NSDisabledCharacterPaletteMenuItem")], NSNumber::new_bool(true));
    let all = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &[&**yes, &**yes]);
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&all) };
    NSWindow::setAllowsAutomaticWindowTabbing(false, mtm);
}

/// True once after the person has let go of what `drag_folder` gave them, or when there was nothing to drag.
pub fn drag_ended() -> bool {
    ENDED.swap(false, Relaxed)
}

/// Sends one of the six commands of the menu "Edit" to whatever has the keyboard, for macOS's own dialogs.
pub fn edit(action: &str) {
    let all = [sel!(cut:), sel!(copy:), sel!(paste:), sel!(selectAll:), sel!(undo:), sel!(redo:)];
    if let (Some(app), Some(what)) = (app(), all.into_iter().find(|s| s.name().to_bytes() == action.as_bytes())) {
        unsafe { app.sendAction_to_from(what, None, None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_runs_at_a_login() {
        let text = agent("app.swath.login", "/Applications/My <apps> & more/Swath.app/Contents/MacOS/swath", Some("app.swath"));
        assert!(text.contains("<string>/Applications/My &lt;apps> &amp; more/Swath.app/Contents/MacOS/swath</string>\n\t\t<string>--background</string>"), "{text}");
        assert!(text.contains("<string>app.swath</string>\n</dict>\n</plist>\n"), "{text}");
        assert!(agent("x", "/swath", None).contains("<true/>\n</dict>"));
        let file = std::env::temp_dir().join(format!("swath-agent-{}.plist", std::process::id()));
        fs::write(&file, text).unwrap();
        assert!(Command::new("/usr/bin/plutil").arg("-lint").arg(&file).output().unwrap().status.success());
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn small_windows_stay_on_the_screen() {
        let rect = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        // To the right of the main screen, and higher than it.
        let area = rect(1440.0, 300.0, 1920.0, 1055.0);
        assert_eq!(middle(area, area, NSSize::new(420.0, 262.0)), NSPoint::new(2190.0, 697.0));
        // Over a window that hangs over the edge, and with more than there is room for: the title line stays.
        assert_eq!(middle(rect(3200.0, 0.0, 900.0, 600.0), area, NSSize::new(420.0, 262.0)), NSPoint::new(2940.0, 300.0));
        assert_eq!(middle(area, area, NSSize::new(420.0, 2000.0)), NSPoint::new(2190.0, -645.0));
    }

    /// The clipboard belongs to the person, but anybody can have one of their own.
    #[test]
    fn a_copied_file_is_there_as_file_and_as_text() {
        let own = NSPasteboard::pasteboardWithUniqueName();
        let file = "/Users/me/My files/रिपोर्ट.pdf";
        assert!(give(&own, Some(Path::new(file)), file));
        let read = |kind| own.stringForType(kind).unwrap().to_string();
        assert!(read(unsafe { NSPasteboardTypeFileURL }).starts_with("file:///Users/me/My%20files/%E0%A4%B0"));
        assert_eq!(read(unsafe { NSPasteboardTypeString }), file);
        assert!(give(&own, None, "words") && read(unsafe { NSPasteboardTypeString }) == "words");
        assert!(own.stringForType(unsafe { NSPasteboardTypeFileURL }).is_none());
    }

    #[test]
    fn copying_a_missing_file_opens_nothing() {
        let file = std::env::temp_dir().join(format!("swath-missing-{}.zip", std::process::id()));
        assert_eq!(copy_file(&file, || {}).recv(), Ok(Copying::Gone));
        assert!(!OPENED.lock().unwrap().contains(&file));
    }

    /// Made as in tools/release.mjs, with a key that nobody has kept.
    #[test]
    fn only_the_owners_signature_counts() {
        const KEY: &str = "02ebc02ec7f5061cd0bf91635a8f913a49ef6ffa04dc3960d668d07f0cd4f03dfe912836a26e502797f305d9ee01a05bd814e0a8ac920b9d9a7900f93258fd55";
        const SIGNATURE: &str = "816792e5cbbfbe0446d4a13fbd7b4374c77af5743fa9e415e2df47d124d6d8f7a02b78e07844568dd37131dc56ac60e2233de8bcc4b3d3b664df2b8fb3f95690\n";
        assert!(is_signed(b"Swath", SIGNATURE.as_bytes(), KEY));
        assert!(!is_signed(b"swath", SIGNATURE.as_bytes(), KEY));
        assert!(!is_signed(b"Swath", &SIGNATURE.as_bytes()[2..], KEY) && !is_signed(b"Swath", b"", KEY));
        assert!(!is_signed(b"Swath", SIGNATURE.as_bytes(), "") && !is_signed(b"Swath", SIGNATURE.as_bytes(), &KEY.replace('0', "1")));
    }

    #[test]
    fn symbols_have_a_shape() {
        let image = symbol("trash", 14.0, 2.0, false).unwrap();
        let solid = image.pixels().iter().filter(|p| p.a() > 0).count();
        assert!(solid > 50 && solid < image.pixels().len(), "{solid} of {:?}", image.resolution());
        assert!(symbol("no such symbol", 14.0, 2.0, false).is_none());
    }

    #[test]
    fn local_time_is_within_a_day_of_utc() {
        let t = 1_766_620_800; // 2025-12-25 00:00 UTC
        let (day, minute) = local_time(t);
        let away = day * 1440 + minute as i64 - t as i64 / 60;
        assert!(away.abs() <= 14 * 60 && away % 15 == 0, "{away}");
    }

    #[test]
    fn knows_the_disk_and_the_system() {
        assert!(free_space(Path::new("/Users/nobody/no such folder")).is_some_and(|b| b > 0));
        assert!(version().split('.').next().is_some_and(|v| v.parse::<u32>().is_ok_and(|v| v >= 13)), "{}", version());
    }
}
