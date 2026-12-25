//! The browser starts this for one message: 4 bytes of length, then JSON, both ways.
use std::{
    env,
    io::{self, Read, Write},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use swath_core::{Request, browser};
use swath_link::{FromApp, MAX_MESSAGE, ToApp, browsers::started_by, call, data_dir, refused, state::note_hello};

/// An offer brings its own limit, `Request::until`; this one is for everything else.
const WAIT: Duration = Duration::from_secs(9);
const START_WAIT: Duration = Duration::from_secs(6);

fn main() -> io::Result<()> {
    // Whatever goes wrong, "Refused" makes the browser finish the file itself.
    let reply = serde_json::to_vec(&answer().unwrap_or(FromApp::Refused))?;
    let mut out = io::stdout().lock();
    out.write_all(&(reply.len() as u32).to_ne_bytes())?;
    out.write_all(&reply)?;
    out.flush()
}

fn answer() -> io::Result<FromApp> {
    let begun = Instant::now();
    let mut message = read()?;
    // Without a name the person has asked for it by hand, and that stays so.
    if let ToApp::Hello { browser } | ToApp::Offer(Request { browser: Some(browser), .. }) = &mut message
        && let Some(b) = started_by()
    {
        *browser = b.id.into();
    }
    let reply = pass_on(&message, begun);
    // When the app itself says no, it knows why and has noted it.
    if let (ToApp::Offer(r), Err(e)) = (&message, &reply)
        && r.video
    {
        let why = format!("No answer from Swath: {e}. After {:.1} s.", begun.elapsed().as_secs_f32());
        let _ = refused::note(&r.url, &why, &data_dir());
    }
    reply
}

fn pass_on(message: &ToApp, begun: Instant) -> io::Result<FromApp> {
    // The browser may have taken long to start us, and it gives up a fixed time after its question.
    let until = if let ToApp::Offer(r) = message { r.until } else { None };
    let left = || {
        let ours = WAIT.saturating_sub(begun.elapsed());
        until.map_or(ours, |t| ours.min((UNIX_EPOCH + Duration::from_millis(t)).duration_since(SystemTime::now()).unwrap_or_default()))
    };
    match message {
        ToApp::Offer(r) if !r.url.starts_with("http://") && !r.url.starts_with("https://") => {
            return Ok(FromApp::Refused);
        }
        ToApp::Hello { browser } => note(browser),
        _ => {}
    }
    if left().is_zero() {
        return Err(io::ErrorKind::TimedOut.into()); // the browser has the file already
    }
    let mut reply = call(message, left());
    // A download is worth starting the app for; a browser that merely says hello is not.
    if missing(&reply) && !matches!(message, ToApp::Hello { .. }) {
        start_app()?;
        while missing(&reply) && begun.elapsed() < START_WAIT && !left().is_zero() {
            sleep(Duration::from_millis(30));
            reply = call(message, left());
        }
    }
    if let (ToApp::Offer(r), Ok(FromApp::Accepted { .. })) = (message, &reply) {
        note(r.browser.as_deref().unwrap_or_default());
    }
    reply
}

/// The extension in this browser works.
fn note(id: &str) {
    if let Some(b) = browser(id) {
        let _ = note_hello(b, &data_dir()); // the answer matters more
    }
}

fn missing(reply: &io::Result<FromApp>) -> bool {
    reply.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn read() -> io::Result<ToApp> {
    let mut input = io::stdin().lock();
    let mut len = [0; 4];
    input.read_exact(&mut len)?;
    let len = u32::from_ne_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut json = vec![0; len];
    input.read_exact(&mut json)?;
    Ok(serde_json::from_slice(&json)?)
}

#[cfg(windows)]
fn start_app() -> io::Result<()> {
    use std::os::windows::{io::AsRawHandle, process::CommandExt};
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
        System::Threading::{CREATE_BREAKAWAY_FROM_JOB, DETACHED_PROCESS},
    };
    // The app must not hold on to our pipes, or the browser waits for them to close.
    for h in [io::stdin().as_raw_handle(), io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
    }
    let app = env::current_exe()?.with_file_name("swath.exe");
    let start = |flags| {
        Command::new(&app)
            .arg("--background")
            // Our folder is the browser's; staying in it would block the browser's updates.
            .current_dir(app.parent().unwrap())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | flags)
            .spawn()
    };
    // Firefox ends everything in the host's job, so the app has to leave it where that is allowed.
    start(CREATE_BREAKAWAY_FROM_JOB).or_else(|_| start(0)).map(drop)
}

#[cfg(target_os = "macos")]
fn start_app() -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let app = env::current_exe()?.with_file_name("swath");
    // Swath.app/Contents/MacOS/swath
    let bundle = app.ancestors().nth(3).filter(|b| b.extension().is_some_and(|e| e == "app"));
    let mut start = match bundle {
        // Through macOS, which then knows it as the one app it is, and not as a part of the browser.
        Some(bundle) if env::var_os("SWATH_DATA_DIR").is_none() => {
            let mut open = Command::new("/usr/bin/open");
            open.arg("-g").arg("-a").arg(bundle).arg("--args");
            open
        }
        // A test run has to keep its variables, and outside of a bundle there is nothing to open.
        _ => Command::new(&app),
    };
    start
        .arg("--background")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Firefox may end the whole group of the host.
        .process_group(0)
        .spawn()
        .map(drop)
}
