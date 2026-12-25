//! The browser starts this for one message: 4 bytes of length, then JSON, both ways.
use std::{
    env,
    io::{self, Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use swath_link::{FromApp, MAX_MESSAGE, ToApp, browsers::Browser, call, data_dir, state::note_hello};
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
    System::Threading::{CREATE_BREAKAWAY_FROM_JOB, DETACHED_PROCESS},
};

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
    let message = read()?;
    // The browser may have taken long to start us, and it gives up a fixed time after its question.
    let until = if let ToApp::Offer(r) = &message { r.until } else { None };
    let left = || {
        let ours = WAIT.saturating_sub(begun.elapsed());
        until.map_or(ours, |t| ours.min((UNIX_EPOCH + Duration::from_millis(t)).duration_since(SystemTime::now()).unwrap_or_default()))
    };
    match &message {
        ToApp::Offer(r) if !r.url.starts_with("http://") && !r.url.starts_with("https://") => {
            return Ok(FromApp::Refused);
        }
        ToApp::Hello { browser } => note(browser),
        _ => {}
    }
    if left().is_zero() {
        return Ok(FromApp::Refused); // the browser has the file already
    }
    let mut reply = call(&message, left());
    // A download is worth starting the app for; a browser that merely says hello is not.
    if missing(&reply) && !matches!(message, ToApp::Hello { .. }) {
        start_app()?;
        while missing(&reply) && begun.elapsed() < START_WAIT && !left().is_zero() {
            sleep(Duration::from_millis(30));
            reply = call(&message, left());
        }
    }
    if let (ToApp::Offer(r), Ok(FromApp::Accepted { .. })) = (&message, &reply) {
        note(r.browser.as_deref().unwrap_or_default());
    }
    reply
}

/// The extension in this browser works.
fn note(browser: &str) {
    if let Some(b) = Browser::ALL.into_iter().find(|b| b.id() == browser) {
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

fn start_app() -> io::Result<()> {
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
