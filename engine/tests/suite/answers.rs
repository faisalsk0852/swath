//! What `offer` accepts and refuses, file names, request headers, cookies.
use crate::{rig::*, server::*};
use std::{fs, net::TcpListener, thread, time::{Duration, Instant}};
use swath_engine::hooks;
use swath_core::*;

const WAIT: Duration = Duration::from_secs(10);
const SECRET: &str = "sid=s3cr3t-c00kie";

#[test]
fn offer_refuses_what_is_not_a_file() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(1000);
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let status = |c: u16| s.serve(&format!("/{c}"), &f, move |_, r| *r = Reply::status(c));
    let html = s.serve("/page", &f, |_, r| *r = Reply::html());
    let to_file = s.serve("/to-file", &f, |_, r| *r = Reply::redirect("file:///C:/Windows/win.ini"));
    let loops = s.serve("/loop", &f, |_, r| *r = Reply::redirect("/loop"));
    let huge = s.serve("/huge.bin", &f, |_, r| {
        // 1 PB: no disk has room for it.
        r.framing = Framing::Length(1 << 50);
        r.status = 200;
        r.unset("Content-Range");
        r.stall_after = 100;
    });
    for (url, want) in [
        (html, None),
        (status(404), Some(Why::NotFound)),
        (status(410), None),
        (status(403), None),
        (status(500), Some(Why::ServerError(500))),
        (status(503), Some(Why::ServerBusy)),
        (format!("http://127.0.0.1:{closed}/x.zip"), None),
        ("ftp://127.0.0.1/x.zip".into(), Some(Why::BadLink)),
        ("file:///C:/Windows/win.ini".into(), Some(Why::BadLink)),
        ("javascript:alert(1)".into(), Some(Why::BadLink)),
        ("not a link".into(), Some(Why::BadLink)),
        ("".into(), Some(Why::BadLink)),
        (to_file, None),
        (loops, None),
    ] {
        let got = rig.offer(request(&url), WAIT).expect_err(&url);
        assert!(want.is_none_or(|w| w == got), "{url}: {got:?}");
        assert!(rig.snapshot().downloads.is_empty(), "{url} is in the list");
    }
    // The size is known from the headers, so both an answer here and a failed entry are clear.
    match rig.offer(request(&huge), WAIT) {
        Err(why) => assert!(matches!(why, Why::DiskFull { .. }), "{why:?}"),
        Ok(id) => {
            rig.save(id, None);
            let d = rig.wait(id, 5.0, "disk full", |d| matches!(d.state, State::Failed(_)));
            assert!(matches!(d.state, State::Failed(Why::DiskFull { need }) if need > 1 << 49), "{d:?}");
        }
    }
    assert!(rig.files().is_empty(), "{:?}", rig.files());
}

#[test]
fn offer_gives_up_in_time_and_stays_out_of_the_list() {
    let (s, rig) = (Server::new(), Rig::new());
    let url = s.serve("/slow.bin", &File::new(5000), |_, r| r.delay = Duration::from_millis(2500));
    let t = Instant::now();
    assert!(rig.offer(request(&url), Duration::from_secs(1)).is_err());
    assert!(t.elapsed() < Duration::from_millis(1800), "{:?}", t.elapsed());
    // The late answer must not bring it back: the browser has the download now.
    thread::sleep(Duration::from_secs(3));
    assert!(rig.snapshot().downloads.is_empty());
    assert!(rig.files().is_empty(), "{:?}", rig.files());
}

/// Links that work once: the browser got the file, and we get a few words in its place.
#[test]
fn offer_refuses_another_file_than_the_browser_got() {
    let (s, rig) = (Server::new(), Rig::new());
    let zip = File::new(300_000);
    let once = |path: &str, kind: &'static str| {
        let small = File::new(2000);
        s.serve(path, &small, move |_, r| r.set("Content-Type", kind))
    };
    let browser = |url: &str, size, mime: &str| Request {
        size,
        mime: Some(mime.into()),
        browser: Some("chrome".into()),
        ..request(url)
    };
    for r in [
        browser(&once("/a.zip", "application/json"), Some(300_000), "application/zip"),
        browser(&once("/b.zip", "application/octet-stream"), Some(300_000), "application/zip"),
        browser(&once("/c.zip", "text/plain"), Some(0), "application/zip"),
    ] {
        assert!(rig.offer(r.clone(), WAIT).is_err(), "{}", r.url);
        assert!(rig.snapshot().downloads.is_empty() && rig.files().is_empty(), "{}", r.url);
    }
    // The second answer does not say how much it is, so nobody can tell.
    for kind in ["application/zip", "application/octet-stream", ""] {
        let url = s.serve("/d.zip", &File::new(22), move |_, r| {
            r.framing = Framing::Chunked;
            if kind.is_empty() { r.unset("Content-Type") } else { r.set("Content-Type", kind) }
            r.unset("Content-Range");
            r.status = 200;
        });
        assert!(rig.offer(browser(&url, Some(300_000), "application/zip"), WAIT).is_err(), "{kind}");
        assert!(rig.snapshot().downloads.is_empty() && rig.files().is_empty(), "{kind}");
    }
    let url = s.serve("/right.zip", &zip, |_, r| r.set("Content-Type", "application/zip"));
    let id = rig.offer(browser(&url, Some(300_000), "application/zip"), WAIT).unwrap();
    rig.save(id, None);
    rig.finish(id, 10.0, &zip);
}

/// The browser deletes its copy after a yes, and goes on with it when none came in time.
#[test]
fn a_yes_comes_in_time_and_is_kept() {
    use std::os::windows::fs::OpenOptionsExt;
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(3 * MB).rate(MB);
    let list = rig.data().join("downloads.json");
    let within = |url: &str, ms: u64| {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as u64;
        Request { until: Some(now + ms), browser: Some("chrome".into()), ..request(url) }
    };
    let nothing = || {
        until(5.0, "nothing left", || (rig.snapshot().downloads.is_empty() && rig.files().is_empty()).then_some(()));
    };
    // What is on disk at the moment of the yes is all that a power cut leaves.
    for n in 0..10 {
        let url = s.file(&format!("/{n}.bin"), &f);
        let id = rig.offer(within(&url, 5000), WAIT).unwrap();
        assert!(until(1.0, "a list", || fs::read_to_string(&list).ok()).contains(&url), "{url} is not in the list on disk");
        rig.send(Command::Cancel(id));
    }
    nothing();
    // The server took too long.
    let slow = s.serve("/slow.bin", &f, |_, r| r.delay = Duration::from_millis(600));
    assert!(rig.offer(within(&slow, 300), WAIT).is_err());
    nothing();
    // The disk took too long, or did not work at all.
    for (held, time) in [(300, 150), (4000, 10_000)] {
        let hold = fs::File::options().read(true).share_mode(1).open(&list).unwrap();
        let free = thread::spawn(move || {
            thread::sleep(Duration::from_millis(held));
            drop(hold);
        });
        assert!(rig.offer(within(&s.url("/1.bin"), time), WAIT).is_err(), "held for {held} ms");
        nothing();
        free.join().unwrap();
    }
    // And later it works again.
    assert!(rig.offer(within(&s.url("/1.bin"), 5000), WAIT).is_ok());
}

#[test]
fn file_names_stay_inside_the_folder() {
    let (s, rig) = (Server::new(), Rig::new());
    let long = format!("attachment; filename=\"{}.txt\"", "n".repeat(400));
    // (Content-Disposition, path, name from the browser, expected name; None: only the general rules)
    let cases: &[(&str, &str, Option<&str>, Option<&str>)] = &[
        ("", "/dir/plain.zip", None, Some("plain.zip")),
        ("", "/dir/my%20file.zip", None, Some("my file.zip")),
        ("", "/x%2F..%2F..%2Fup.zip", None, Some("up.zip")),
        ("", "/x%5C..%5C..%5Cback.zip", None, Some("back.zip")),
        ("", "/", None, None),
        ("", "/url.zip", Some("browser.zip"), Some("browser.zip")),
        ("", "/url2.zip", Some("..\\..\\..\\browser2.zip"), Some("browser2.zip")),
        ("", "/url3.zip", Some("C:\\Windows\\Temp\\browser3.zip"), Some("browser3.zip")),
        ("attachment; filename=simple.zip", "/a1", Some("browser.zip"), Some("simple.zip")),
        ("attachment; filename=\"with space.zip\"", "/a2", None, Some("with space.zip")),
        ("attachment; filename=\"x.pdf\"; filename*=UTF-8''na%C3%AFve%20file.pdf", "/a3", None, Some("naïve file.pdf")),
        ("attachment; filename*=UTF-8''first.pdf; filename=\"x.pdf\"", "/a4", None, Some("first.pdf")),
        ("attachment; filename=\"../../../evil1.exe\"", "/b1", None, Some("evil1.exe")),
        ("attachment; filename=\"..\\..\\..\\evil2.exe\"", "/b2", None, None),
        ("attachment; filename=\"..\\\\..\\\\..\\\\evil3.exe\"", "/b3", None, Some("evil3.exe")),
        ("attachment; filename=\"C:\\\\Windows\\\\Temp\\\\evil4.exe\"", "/b4", None, Some("evil4.exe")),
        ("attachment; filename*=UTF-8''..%2F..%2Fevil5.exe", "/b5", None, Some("evil5.exe")),
        ("attachment; filename*=UTF-8''..%5C..%5Cevil6.exe", "/b6", None, Some("evil6.exe")),
        ("attachment; filename=\"\\\\\\\\127.0.0.1\\\\share\\\\evil7.exe\"", "/b7", None, Some("evil7.exe")),
        ("attachment; filename=\"..\"", "/c1.zip", None, None),
        ("attachment; filename=\"\"", "/c2.zip", None, None),
        ("attachment; filename=\"trail. . .\"", "/c3", None, Some("trail")),
        ("attachment; filename=\"a<b>c|d?e*.txt\"", "/c4", None, None),
        ("attachment; filename=\"note.txt:stream.exe\"", "/c5", None, None),
        ("attachment; filename=\"CON\"", "/d1", None, None),
        ("attachment; filename=\"nul.txt\"", "/d2", None, None),
        ("attachment; filename=\"COM1.tar.gz\"", "/d3", None, None),
        ("attachment; filename=\"LPT9 .txt\"", "/d4", None, None),
        ("attachment; filename=\"con\"", "/d5", Some("aux.zip"), None),
        ("attachment; filename*=UTF-8''ab%0A%00%1Fc.txt", "/e1", None, Some("abc.txt")),
        ("attachment; filename*=UTF-8''%FF%FE%2F.txt", "/e2", None, None),
        (&long, "/e3", None, None),
    ];
    for &(header, path, browser, want) in cases {
        let f = File::new(3000);
        let h = header.to_string();
        let url = s.serve(path, &f, move |_, r| {
            if !h.is_empty() {
                r.set("Content-Disposition", &h);
            }
        });
        let r = Request { file_name: browser.map(Into::into), ..request(&url) };
        let id = rig.offer(r, WAIT).unwrap_or_else(|w| panic!("{header} {path}: {w:?}"));
        rig.save(id, None);
        good_name(&rig.finish(id, 10.0, &f), header, path);
        let d = rig.get(id).unwrap();
        if let Some(w) = want {
            assert_eq!(d.name, w, "{header} {path} {browser:?}");
        }
    }
    let d = rig.snapshot().downloads.iter().find(|d| d.name.starts_with("nnn")).cloned().unwrap();
    assert!(d.name.ends_with(".txt"), "the type is lost: {}", d.name);

    // Names typed in the capture window get the same cleaning.
    for (typed, want) in [("..\\..\\typed1.bin", Some("typed1.bin")), ("C:/typed2.bin", Some("typed2.bin")), ("PRN.bin", None)] {
        let f = File::new(3000);
        let id = rig.offer(request(&s.file("/typed", &f)), WAIT).unwrap();
        rig.save(id, Some(typed));
        let d = rig.finish(id, 10.0, &f);
        good_name(&d, typed, "");
        assert!(want.is_none_or(|w| w == d.name), "{typed}: {}", d.name);
    }
}

#[track_caller]
fn good_name(d: &Download, header: &str, path: &str) {
    let n = &d.name;
    let why = format!("{header} {path}: {n:?}");
    assert!(!n.is_empty() && n.encode_utf16().count() <= 255, "{why}");
    assert!(!n.contains(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c)), "{why}");
    assert!(!n.ends_with(['.', ' ']), "{why}");
    let stem = n.split('.').next().unwrap().trim_end().to_uppercase();
    let numbered = stem.strip_prefix("COM").or(stem.strip_prefix("LPT")).is_some_and(|d| d.len() == 1 && d != "0");
    assert!(!["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) && !numbered, "reserved: {why}");
}

#[test]
fn requests_say_what_the_spec_says() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(20 * MB).rate(MB);
    let url = s.file("/f.bin", &f);
    let r = Request { referrer: Some(s.url("/from?x=1#top")), user_agent: Some("Test/1".into()), ..request(&url) };
    let id = rig.offer(r, WAIT).unwrap();
    rig.save(id, None);
    rig.finish(id, 25.0, &f);
    let hits = s.hits("/f.bin");
    assert_eq!(hits[0].req.header("range"), Some("bytes=0-"));
    assert!(hits.len() > 2, "no parts were made");
    for h in &hits {
        assert!(h.req.line.starts_with("GET ") && h.req.line.ends_with("HTTP/1.1"), "{}", h.req.line);
        assert_eq!(h.req.header("accept-encoding"), Some("identity"));
        assert_eq!(h.req.header("user-agent"), Some("Test/1"));
        assert_eq!(h.req.header("referer"), Some(&s.url("/from?x=1")[..]));
        if h.req.middle() {
            assert_eq!(h.req.header("if-range"), f.etag.as_deref(), "{:?}", h.req);
        }
    }
}

#[test]
fn packed_answers_are_saved_as_they_come() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(50_000);
    let url = s.serve("/a.tar.gz", &f, |_, r| r.set("Content-Encoding", "gzip"));
    rig.finish(rig.add(&url), 10.0, &f);
}

#[test]
fn cookies_stay_with_their_host_and_off_the_disk() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let f = File::new(12 * MB).rate(MB);
    let (port, cookie) = (s.port(), |h: &Hit| h.req.header("cookie").map(str::to_string));
    let ask = |url: String| Request { cookies: Some(SECRET.into()), ..request(&url) };

    s.file("/same.bin", &f);
    let same = rig.offer(ask(s.serve("/go-same", &f, |_, r| *r = Reply::redirect("/same.bin"))), WAIT).unwrap();
    s.file("/other.bin", &f);
    let away = format!("http://localhost:{port}/other.bin");
    let other = rig.offer(ask(s.serve("/go-other", &f, move |_, r| *r = Reply::redirect(&away))), WAIT).unwrap();
    rig.save(same, None);
    rig.save(other, None);

    let no_secret = |rig: &Rig, when: &str| {
        for p in files(&rig.root) {
            // The engine may be replacing a file right now.
            let Ok(b) = fs::read(&p) else { continue };
            assert!(!b.windows(12).any(|w| w == &SECRET.as_bytes()[4..16]), "cookie in {p:?} {when}");
        }
    };
    rig.wait(same, 10.0, "3 MB", |d| d.done > 3 * MB);
    // State is saved at most every 2 s.
    thread::sleep(Duration::from_millis(2300));
    no_secret(&rig, "while running");
    rig.finish(same, 25.0, &f);
    rig.finish(other, 25.0, &f);

    assert_eq!(cookie(&s.hits("/go-same")[0]).as_deref(), Some(SECRET));
    assert_eq!(cookie(&s.hits("/go-other")[0]).as_deref(), Some(SECRET));
    assert!(s.hits("/same.bin").iter().all(|h| cookie(h).as_deref() == Some(SECRET)), "cookie missing on its own host");
    assert!(s.hits("/other.bin").iter().all(|h| cookie(h).is_none()), "cookie went to another host");
    assert!(s.hits("/other.bin")[0].req.header("host").unwrap().starts_with("localhost"));

    // A fresh link on another host does not inherit them either.
    let third = rig.offer(ask(s.file("/third.bin", &f)), WAIT).unwrap();
    rig.save(third, None);
    rig.wait(third, 10.0, "1 MB", |d| d.done > MB);
    rig.send(Command::Pause(third));
    rig.wait(third, 5.0, "paused", |d| d.state == State::Paused);
    s.file("/fresh.bin", &f);
    rig.send(Command::NewLink { id: third, url: format!("http://localhost:{port}/fresh.bin") });
    rig.send(Command::Resume(third));
    rig.finish(third, 25.0, &f);
    assert!(s.hits("/fresh.bin").iter().all(|h| cookie(h).is_none()), "cookie went to the new link's host");

    rig.restart(|rig| no_secret(rig, "after stop"));
}

/// The browser goes on with its own copy when the answer comes too late, so many offers share one save.
#[test]
fn two_hundred_offers_on_a_slow_disk() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_active = 3));
    let f = File::new(200_000);
    let urls: Vec<String> = (0..200).map(|n| s.file(&format!("/{n}.bin"), &f)).collect();
    hooks::SLOW_SAVE.lock().unwrap().push((rig.data(), Duration::from_millis(100)));
    let t = Instant::now();
    let list = rig.data().join("downloads.json");
    thread::scope(|x| {
        for url in &urls {
            let (rig, list) = (&rig, &list);
            x.spawn(move || {
                let r = Request { browser: Some("chrome".into()), size: Some(200_000), ..request(url) };
                let r = rig.offer(r, Duration::from_secs(7));
                assert!(r.is_ok(), "{url}: {r:?} after {:?}", t.elapsed());
                // Between two renames there is no list for a moment.
                let text = until(1.0, "a list", || fs::read_to_string(list).ok());
                assert!(text.contains(&format!("{url}\"")), "{url} is not on the disk yet");
            });
        }
    });
    let took = t.elapsed();
    hooks::SLOW_SAVE.lock().unwrap().retain(|r| r.0 != rig.data());
    println!("200 offers in {took:.1?}, with 100 ms for each save");
    assert_eq!(rig.snapshot().downloads.len(), 200);
    assert!(took < Duration::from_secs(5), "{took:?}");
}

/// Firefox names a file only after its link.
#[test]
fn the_type_gives_an_ending() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(1000);
    for (path, given, ours, theirs, name) in [
        ("/f/known", None, "application/zip", "application/zip", "known.zip"),
        ("/f/known", Some("known"), "Application/ZIP; x=1", "", "known.zip"),
        ("/f/theirs", None, "application/octet-stream", "application/pdf", "theirs.pdf"),
        ("/f/a.dat", None, "application/zip", "application/zip", "a.dat"),
        ("/f/unknown", None, "application/x-something", "", "unknown"),
        // Never something that runs
        ("/f/program", None, "application/x-msdownload", "application/x-msdownload", "program"),
    ] {
        let url = s.serve(path, &f, move |_, r| r.set("Content-Type", ours));
        let r = Request { mime: Some(theirs.into()), file_name: given.map(Into::into), ..request(&url) };
        let id = rig.offer(Request { browser: Some("firefox".into()), ..r }, WAIT).unwrap();
        assert_eq!(rig.get(id).unwrap().name, name, "{path} {ours} {theirs}");
        rig.send(Command::Cancel(id));
    }
}
