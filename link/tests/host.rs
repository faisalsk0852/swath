//! Drives swath-host the way a browser does, through its stdio.
use std::{
    env::consts::EXE_SUFFIX,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const HOST: &str = env!("CARGO_BIN_EXE_swath-host");

fn ask(host: &Path, pipe: &str, len: u32, json: &str) -> String {
    ask_through(Command::new(host), host, pipe, len, json)
}

/// `browser` starts the host.
fn ask_through(mut browser: Command, host: &Path, pipe: &str, len: u32, json: &str) -> String {
    let mut child = browser
        .env("SWATH_PIPE", pipe)
        .env("SWATH_DATA_DIR", host.with_file_name("data"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(&len.to_ne_bytes()).unwrap();
    let _ = input.write_all(json.as_bytes()); // the host may have given up on the length already
    let mut out = vec![];
    // Reads to the end, so it hangs when a started app keeps our pipe open.
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    assert!(child.wait().unwrap().success());
    let len = u32::from_ne_bytes(out[..4].try_into().unwrap());
    assert_eq!(len as usize, out.len() - 4);
    String::from_utf8(out.split_off(4)).unwrap()
}

fn send(host: &Path, pipe: &str, json: &str) -> String {
    ask(host, pipe, json.len() as u32, json)
}

/// One of the programs in `examples`.
fn example(name: &str) -> PathBuf {
    Path::new(HOST).with_file_name("examples").join(format!("{name}{EXE_SUFFIX}"))
}

/// To the extension Brave looks like Chrome, and Zen like Firefox.
#[test]
fn corrects_the_name_that_the_extension_gives() {
    let pipe = format!("swath-name-{}", std::process::id());
    let dir = std::env::temp_dir().join(&pipe);
    fs::create_dir_all(&dir).unwrap();
    let host = dir.join(format!("swath-host{EXE_SUFFIX}"));
    fs::copy(HOST, &host).unwrap();
    // On the Mac the way between them is a file in the data folder.
    let mut app = Command::new(example("fake-app"))
        .env("SWATH_PIPE", &pipe)
        .env("SWATH_DATA_DIR", dir.join("data"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let send = |browser: &str, through: &[&str], json: &str| {
        let exe = dir.join(browser);
        if !exe.exists() {
            fs::copy(example("fake-browser"), &exe).unwrap();
        }
        let mut start = Command::new(exe);
        start.args(through).arg(&host);
        ask_through(start, &host, &pipe, json.len() as u32, json)
    };
    let (brave, zen) = if cfg!(windows) { ("brave.exe", "zen.exe") } else { ("Brave Browser", "zen") };
    let hello = |name: &str| format!(r#"{{"Hello":{{"browser":"{name}"}}}}"#);

    // The app may not be listening yet.
    let begun = Instant::now();
    while send(brave, &[], &hello("chrome")) == r#""Refused""# {
        assert!(begun.elapsed() < Duration::from_secs(5), "no answer from the app");
    }
    send(zen, &[], &hello("firefox"));
    send(if cfg!(windows) { "another.exe" } else { "another" }, &[], &hello("edge"));
    // As Chromium does it where it is not to start a host directly.
    let shell: &[&str] = if cfg!(windows) { &["cmd.exe", "/d", "/c"] } else { &[] };
    send(brave, shell, r#"{"Offer":{"url":"https://example.com/take.zip","browser":"chrome"}}"#);
    send(brave, &[], r#"{"Offer":{"url":"https://example.com/by-hand.zip"}}"#);
    send(brave, &[], r#""Show""#);

    let mut heard = String::new();
    app.stdout.take().unwrap().read_to_string(&mut heard).unwrap();
    app.wait().unwrap();
    for name in ["brave", "zen", "edge"] {
        assert!(heard.contains(&format!("Hello {{ browser: {name:?} }}")), "{name}: {heard}");
        assert!(dir.join("data").join(format!("hello-{name}")).is_file());
    }
    let offer = |file: &str| heard.lines().find(|l| l.contains(file)).unwrap();
    assert!(offer("take.zip").contains(r#"browser: Some("brave")"#), "{heard}");
    assert!(offer("by-hand.zip").contains("browser: None"), "the rules for caught downloads would apply: {heard}");
    assert!(!heard.contains("chrome") && !heard.contains("firefox"), "{heard}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn starts_the_app_and_answers_like_a_browser_expects() {
    let id = std::process::id();
    let pipe = format!("swath-test-{id}"); // short: it is twice in the path of the socket on the Mac
    let dir = std::env::temp_dir().join(&pipe);
    fs::create_dir_all(&dir).unwrap();
    let host = dir.join(format!("swath-host{EXE_SUFFIX}"));
    fs::copy(HOST, &host).unwrap();
    let offer = |url: &str| format!(r#"{{"Offer":{{"url":"{url}","browser":"chrome","cookies":"a=1"}}}}"#);

    // No app next to it: refused at once, never a hang.
    let begun = Instant::now();
    assert_eq!(send(&host, &pipe, &offer("https://example.com/take.zip")), r#""Refused""#);
    assert!(begun.elapsed() < Duration::from_secs(3));
    // The button on a video cannot say why, and unlike a file nobody else fetches the video. So the reason is noted.
    let video = offer("https://example.com/A-title.mp4").replace("}}", r#","video":true}}"#);
    assert_eq!(send(&host, &pipe, &video), r#""Refused""#);
    let noted = dir.join("data").join(swath_link::refused::FILE);
    let text = fs::read_to_string(&noted).unwrap();
    assert!(text.lines().count() == 1 && text.contains(" UTC, example.com: No answer from Swath: "), "{text}");
    fs::remove_file(noted).unwrap();

    fs::copy(example("fake-app"), dir.join(format!("swath{EXE_SUFFIX}"))).unwrap();

    // Hello does not start the app, but is noted. An offer starts it.
    assert_eq!(send(&host, &pipe, r#"{"Hello":{"browser":"chrome"}}"#), r#""Refused""#);
    assert!(dir.join("data").join("hello-chrome").is_file());
    assert_eq!(send(&host, &pipe, r#"{"Hello":{"browser":"../x"}}"#), r#""Refused""#);
    assert_eq!(fs::read_dir(dir.join("data")).unwrap().count(), 1);
    // By then the browser has given up waiting: starting the app would only make a second copy.
    let timed = |until: u128| offer("https://example.com/take.zip").replace("}}", &format!(r#","until":{until}}}}}"#));
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    assert_eq!(send(&host, &pipe, &timed(now() - 1)), r#""Refused""#);
    assert_eq!(send(&host, &pipe, r#"{"Hello":{"browser":"chrome"}}"#), r#""Refused""#, "the app was started");
    assert_eq!(send(&host, &pipe, &offer("https://example.com/take.zip")), r#"{"Accepted":{"id":1}}"#);
    assert_eq!(send(&host, &pipe, &timed(now() - 1)), r#""Refused""#);
    assert_eq!(send(&host, &pipe, &timed(now() + 8_000)), r#"{"Accepted":{"id":1}}"#);
    // A sign of life as good as a hello, which may have failed.
    let hello = dir.join("data").join("hello-chrome");
    fs::remove_file(&hello).unwrap();
    assert_eq!(send(&host, &pipe, &offer("https://example.com/other.zip")), r#""Refused""#);
    assert!(!hello.exists());
    assert_eq!(send(&host, &pipe, &offer("https://example.com/take.zip")), r#"{"Accepted":{"id":1}}"#);
    assert!(hello.is_file(), "an accepted offer was not noted");
    let hello = send(&host, &pipe, r#"{"Hello":{"browser":"chrome"}}"#);
    let rules = r#"{"Rules":{"catch":true,"min_bytes":1000,"skip_sites":["skipped.localhost"],"video_button":true,"version":"VERSION"}}"#;
    assert_eq!(hello, rules.replace("VERSION", env!("CARGO_PKG_VERSION")));

    // Bad input.
    assert_eq!(send(&host, &pipe, &offer("file:///C:/take.zip")), r#""Refused""#);
    assert_eq!(send(&host, &pipe, "take"), r#""Refused""#);
    assert_eq!(ask(&host, &pipe, u32::MAX, "{}"), r#""Refused""#);

    // The app outlived the host that started it; it ends now.
    assert_eq!(send(&host, &pipe, r#""Show""#), r#""Ok""#);
    let begun = Instant::now();
    while fs::remove_dir_all(&dir).is_err() {
        assert!(begun.elapsed() < Duration::from_secs(5), "the started app is still running");
        std::thread::sleep(Duration::from_millis(100));
    }
}
