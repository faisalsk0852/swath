//! Videos of web pages, found by yt-dlp: docs/SITES.md. A small program stands in for it (`src/bin/stand-in.rs`),
//! and our server for GitHub.
use crate::{rig::*, server::*};
use sha2::{Digest, Sha256};
use std::{
    fs,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};
use swath_core::*;
use swath_engine::hooks;
use swath_media::clips;

const PAGE: &str = "https://example.org/watch/1";
const FILE: &str = if cfg!(target_os = "macos") { "/yt-dlp_macos" } else { "/yt-dlp.exe" };
const SUMS: &str = "/SHA2-256SUMS";

/// `version`: one byte at the end, which changes nothing but the sum.
fn program(version: u8) -> Vec<u8> {
    static ALL: OnceLock<Vec<u8>> = OnceLock::new();
    let mut p = ALL.get_or_init(|| fs::read(env!("CARGO_BIN_EXE_stand-in")).unwrap()).clone();
    p.push(version);
    p
}

fn sums(program: &[u8]) -> String {
    let sum: String = Sha256::digest(program).iter().map(|b| format!("{b:02x}")).collect();
    format!("{}  yt-dlp\n{sum}  {}\n", "0".repeat(64), &FILE[1..])
}

fn publish(s: &Server, version: u8, rate: u64) {
    let p = program(version);
    s.file(SUMS, &File::of(sums(&p)));
    s.file(FILE, &File::of(p).rate(rate));
}

/// `think`: seconds that the program may have for a page.
fn rig_with(s: &Server, think: f64) -> Rig {
    let rig = Rig::new();
    hooks::HELPER.lock().unwrap().push((rig.data(), s.url(""), Duration::from_secs_f64(think)));
    rig
}

/// With the program in its place.
fn ready(s: &Server, think: f64) -> Rig {
    publish(s, b'1', NEVER);
    let rig = rig_with(s, think);
    let id = rig.look(PAGE);
    say(&rig, "crash");
    rig.get_helper();
    ended(&rig, id);
    rig.forget(id);
    _ = fs::remove_file(rig.data().join("asked"));
    rig
}

fn say(rig: &Rig, what: &str) {
    fs::write(rig.data().join("say"), what).unwrap();
}

/// The words that each start of the program got.
fn asked(rig: &Rig) -> Vec<Vec<String>> {
    let all = fs::read_to_string(rig.data().join("asked")).unwrap_or_default();
    all.split_terminator("\n\n").map(|a| a.lines().map(Into::into).collect()).collect()
}

#[track_caller]
fn ended(rig: &Rig, id: Id) -> Search {
    until(20.0, "an end", || rig.looking(id).filter(|l| matches!(l, Search::Found(_) | Search::Nothing(_))))
}

#[track_caller]
fn why(rig: &Rig, page: &str) -> Why {
    let id = rig.look(page);
    let Search::Nothing(why) = ended(rig, id) else { panic!("found something") };
    rig.forget(id);
    why
}

/// Neither programs nor what they unpack.
#[track_caller]
fn tidy(rig: &Rig) {
    let left = || files(&rig.data().join("helper")).into_iter().filter(|f| !f.to_string_lossy().contains("yt-dlp")).collect::<Vec<_>>();
    until(3.0, "no leftovers", || left().is_empty().then_some(()));
}

fn one_file(s: &Server) -> (File, String) {
    let f = File::new(3 * MB);
    let url = s.serve("/v.mp4", &f, |_, r| r.set("Content-Type", "video/mp4"));
    (f, format!(r#"answer\n{{"title": "A talk: 1/2", "webpage_url": "{PAGE}", "formats": [{{"url": "{url}", "ext": "mp4", "protocol": "https"}}]}}"#).replace("\\n", "\n"))
}

#[test]
fn the_first_time_somebody_is_asked() {
    let s = Server::new();
    publish(&s, b'1', program(b'1').len() as u64);
    let (f, answer) = one_file(&s);
    let rig = rig_with(&s, 10.0);
    say(&rig, &answer);
    let (id, other) = (rig.look(PAGE), rig.look("https://example.org/watch/2"));
    thread::sleep(Duration::from_millis(300));
    assert_eq!((rig.looking(id), rig.helper()), (Some(Search::NeedsHelper(None)), None));
    assert!(s.hits(SUMS).is_empty() && s.hits(FILE).is_empty(), "nobody has said yes");

    rig.get_helper();
    rig.get_helper();
    let size = program(b'1').len() as u64;
    until(5.0, "half of it", || matches!(rig.looking(id), Some(Search::Getting(n, all)) if n > size / 3 && n < size && all == size).then_some(()));
    until(5.0, "looks", || (rig.looking(id) == Some(Search::Looking)).then_some(()));
    let Search::Found(d) = ended(&rig, id) else { panic!("{:?}", rig.looking(id)) };
    assert!(matches!(ended(&rig, other), Search::Found(_)));
    assert_eq!((s.hits(SUMS).len(), s.hits(FILE).len()), (1, 1));
    assert_eq!(rig.helper(), Some(size));
    let new = rig.get(d).unwrap();
    assert_eq!((new.name.as_str(), new.saved, new.size), ("A talk 1-2.mp4", false, Some(f.size)));
    assert_eq!((new.host.as_str(), rig.page(id).as_deref()), ("example.org", Some(PAGE)));
    rig.save(d, None);
    rig.finish(d, 10.0, &f);

    let words = &asked(&rig)[0];
    let (page, rest) = words.split_last().unwrap();
    assert!([PAGE, "https://example.org/watch/2"].contains(&page.as_str()) && rest.last().unwrap() == "--", "{words:?}");
    assert!(words.windows(2).any(|w| w == ["--use-extractors", "default,-.*youtube.*"]) && words.contains(&"--ignore-config".into()));
    assert!(!words.iter().any(|w| w.contains("cookie") || w.contains("password") || w.contains("netrc")));
    tidy(&rig);
    // Nobody is asked again, not even after a restart.
    let mut rig = rig;
    rig.restart(|_| {});
    let id = rig.look(PAGE);
    assert_eq!(rig.looking(id), Some(Search::Looking));
    assert!(matches!(ended(&rig, id), Search::Found(_)));
    assert_eq!(s.hits(FILE).len(), 1);
}

#[test]
fn a_wrong_file_never_runs() {
    let good = program(b'1');
    let other = sums(b"other");
    for (what, list, file) in [
        ("another sum", Some(other.clone()), good.clone()),
        ("cut short", Some(sums(&good)), good[..good.len() / 2].to_vec()),
        ("no sum for it", Some(other.replace(&FILE[1..], "else")), good.clone()),
        ("a page", Some("<html>".into()), good.clone()),
        ("no list", None, good.clone()),
    ] {
        let s = Server::new();
        if let Some(l) = list {
            s.file(SUMS, &File::of(l));
        }
        s.file(FILE, &File::of(file));
        let rig = rig_with(&s, 10.0);
        say(&rig, "crash");
        let id = rig.look(PAGE);
        rig.get_helper();
        let why = until(10.0, what, || match rig.looking(id) {
            Some(Search::NeedsHelper(Some(why))) => Some(why),
            _ => None,
        });
        assert!(why == Why::NotFound || matches!(&why, Why::Other(w) if w.contains("damaged")), "{what}: {why:?}");
        assert!(asked(&rig).is_empty() && rig.helper().is_none(), "{what}");
        assert!(files(&rig.data().join("helper")).is_empty(), "{what}");
        // Tried again, and this time it is right.
        publish(&s, b'1', NEVER);
        rig.get_helper();
        ended(&rig, id);
        assert_eq!(asked(&rig).len(), 1);
        // Damaged since then
        let exe = files(&rig.data().join("helper")).into_iter().find(|f| f.to_string_lossy().contains("yt-dlp-")).unwrap();
        let mut data = fs::read(&exe).unwrap();
        *data.last_mut().unwrap() = b'x';
        fs::write(&exe, data).unwrap();
        let id = rig.look(PAGE);
        until(5.0, "asks again", || (rig.looking(id) == Some(Search::NeedsHelper(None))).then_some(()));
        assert_eq!((asked(&rig).len(), rig.helper()), (1, None));
    }
}

#[test]
fn cancel_while_it_is_loaded() {
    let s = Server::new();
    publish(&s, b'1', program(b'1').len() as u64 / 10);
    let rig = rig_with(&s, 10.0);
    say(&rig, "crash");
    let id = rig.look(PAGE);
    rig.get_helper();
    until(5.0, "some bytes", || matches!(rig.looking(id), Some(Search::Getting(1.., _))).then_some(()));
    rig.forget(id);
    assert_eq!(rig.looking(id), None);
    until(2.0, "hung up", || (s.live(FILE) == 0).then_some(()));
    until(2.0, "nothing of it is left", || files(&rig.data().join("helper")).is_empty().then_some(()));
    let id = rig.look(PAGE);
    until(2.0, "asks as if for the first time", || (rig.looking(id) == Some(Search::NeedsHelper(None))).then_some(()));
}

#[test]
fn every_kind_of_bad_answer() {
    let s = Server::new();
    let rig = ready(&s, 10.0);
    s.serve("/page", &File::new(1000), |_, r| *r = Reply::html());
    s.serve("/no.mp4", &File::new(1000), |_, r| *r = Reply::status(403));
    let format = |more: String| format!("answer\n{{\"formats\": [{{\"ext\": \"mp4\", {more}}}]}}");
    let url = |path: &str| format(format!("\"url\": \"{}\"", s.url(path)));
    for (what, wanted) in [
        ("crash".into(), Err("can't read")),
        ("answer\n".into(), Err("can't read")),
        ("answer\n<html>".into(), Err("can't read")),
        ("endless".into(), Err("can't read")),
        ("answer\nnull".into(), Ok(Why::NoVideo)),
        ("answer\n{\"formats\": []}".into(), Ok(Why::NoVideo)),
        (url("/page"), Ok(Why::NoVideo)),
        (url("/no.mp4"), Err("keeps this video")),
        (format("\"url\": \"file:///C:/Windows/win.ini\"".into()), Ok(Why::NoVideo)),
        (format("\"url\": \"https://a.org/x.mp4\", \"has_drm\": true".into()), Ok(Why::Protected)),
        (format("\"url\": \"https://rr1---sn-a.googlevideo.com/videoplayback?itag=22\"".into()), Ok(Why::YouTube)),
        ("error\nERROR: [a] 1: This video is DRM protected".into(), Ok(Why::Protected)),
        ("error\nERROR: Unsupported URL: https://example.org/watch/1".into(), Ok(Why::NoVideo)),
        ("error\nERROR: No suitable extractor (Youtube) found for URL https://www.youtube.com/v/a".into(), Ok(Why::YouTube)),
        ("error\nERROR: [a] 1: Use --cookies or --username and --password".into(), Err("sign in")),
        (format!("error\n{}", "x".repeat(1 << 20)), Err("can't read")),
    ] {
        let what: String = what;
        say(&rig, &what);
        let (got, short) = (why(&rig, PAGE), what.chars().take(80).collect::<String>());
        match wanted {
            Ok(w) => assert_eq!(got, w, "{short}"),
            Err(word) => assert!(matches!(&got, Why::Other(w) if w.contains(word)), "{short}: {got:?}"),
        }
    }
    assert!(rig.snapshot().downloads.is_empty() && rig.files().is_empty());
    tidy(&rig);
}

/// Neither the program nor a server hears of these, and what leads there on the way is not loaded.
#[test]
fn not_from_youtube() {
    let s = Server::new();
    let rig = ready(&s, 10.0);
    let (_, good) = one_file(&s);
    say(&rig, &good);
    for page in [
        "https://www.youtube.com/watch?v=a",
        "https://youtu.be/a",
        "https://music.youtube.com/watch?v=a",
        "https://www.youtube.com/shorts/a",
        "https://web.archive.org/web/2016/https://www.youtube.com/watch?v=a",
        "https://www.google.com/url?q=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3Da",
    ] {
        assert_eq!(why(&rig, page), Why::YouTube, "{page}");
    }
    assert!(asked(&rig).is_empty() && s.hits("/v.mp4").is_empty());
    // A link that leads there
    let to = |path: &str, to: &str| {
        let to = to.to_owned();
        s.serve(path, &File::new(1), move |_, r| *r = Reply::redirect(&to))
    };
    assert_eq!(rig.offer(request(&to("/short", "/videoplayback?itag=22")), Duration::from_secs(5)), Err(Why::NotFound));
    s.serve("/videoplayback", &File::new(1000), |_, r| r.set("Content-Type", "video/mp4"));
    let file = |url: String| format!("answer\n{{\"formats\": [{{\"ext\": \"mp4\", \"url\": \"{url}\"}}]}}");
    for (path, there) in [("/a.mp4", "/videoplayback?itag=22"), ("/b.mp4", "https://rr1---sn-a.googlevideo.com/x"), ("/c.mp4", "https://youtu.be/a")] {
        say(&rig, &file(to(path, there)));
        assert_eq!(why(&rig, PAGE), Why::YouTube, "{there}");
    }
    assert!(s.hits("/videoplayback").is_empty());
    s.serve("/watch", &File::new(1000), |_, r| *r = Reply::html());
    assert_eq!(rig.offer(request(&s.url("/watch")), Duration::from_secs(5)), Err(Why::WebPage));
}

/// The number that the program's own child writes, as long as it lives.
fn beat(rig: &Rig) -> String {
    fs::read_to_string(rig.data().join("alive")).unwrap_or_default()
}

#[track_caller]
fn dead(rig: &Rig) {
    thread::sleep(Duration::from_millis(100));
    let last = beat(rig);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(beat(rig), last, "it still runs");
    tidy(rig);
}

#[test]
fn too_slow_and_nobody_waits_any_more() {
    let s = Server::new();
    let mut rig = ready(&s, 5.0);
    say(&rig, "slow");
    let t = Instant::now();
    let late = why(&rig, PAGE);
    println!("given up after {:.1?}", t.elapsed());
    assert!(matches!(&late, Why::Other(w) if w.contains("too long")), "{late:?}");
    dead(&rig);

    let runs = |rig: &Rig| {
        _ = fs::remove_file(rig.data().join("alive"));
        let id = rig.look(PAGE);
        until(4.0, "it runs", || (!beat(rig).is_empty()).then_some(()));
        id
    };
    let id = runs(&rig);
    rig.forget(id);
    dead(&rig);
    // Swath ends.
    runs(&rig);
    rig.restart(dead);
}

/// Many at once: they wait in line, and none is lost.
#[test]
fn many_pages() {
    let s = Server::new();
    let rig = ready(&s, 20.0);
    say(&rig, &one_file(&s).1);
    let all: Vec<Id> = (0..12).map(|n| rig.look(&format!("https://example.org/{n}"))).collect();
    let gone = all[11];
    rig.forget(gone);
    assert!(all[..11].iter().all(|id| matches!(ended(&rig, *id), Search::Found(_))));
    assert_eq!(asked(&rig).len(), 11);
}

#[test]
fn a_newer_version() {
    let s = Server::new();
    let rig = ready(&s, 10.0);
    let record = rig.data().join("helper").join("yt-dlp.json");
    let since = |rig: &mut Rig, secs: u64| {
        rig.restart(|_| {
            let mut r: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
            r["checked"] = (now() - secs).into();
            fs::write(&record, r.to_string()).unwrap();
        });
    };
    let mut rig = rig;
    fs::write(rig.data().join("say2"), one_file(&s).1).unwrap();
    say(&rig, "error\nERROR: [a] 1: Unable to extract title");
    publish(&s, b'2', NEVER);
    let before = (s.hits(SUMS).len(), s.hits(FILE).len());
    // Asked only a moment ago
    why(&rig, PAGE);
    assert_eq!((s.hits(SUMS).len(), asked(&rig).len()), (before.0, 1));
    // The page did not work: the new one is tried at once.
    since(&mut rig, 2 * 3600);
    let id = rig.look(PAGE);
    assert!(matches!(ended(&rig, id), Search::Found(_)), "{:?}", rig.looking(id));
    assert_eq!((s.hits(SUMS).len(), s.hits(FILE).len(), asked(&rig).len()), (before.0 + 1, before.1 + 1, 3));
    until(3.0, "only one", || (files(&rig.data().join("helper")).iter().filter(|f| f.to_string_lossy().contains("yt-dlp-")).count() == 1).then_some(()));
    // There is none: one try is enough.
    fs::write(rig.data().join("say2"), "crash").unwrap();
    since(&mut rig, 2 * 3600);
    why(&rig, PAGE);
    assert_eq!((s.hits(SUMS).len(), s.hits(FILE).len(), asked(&rig).len()), (before.0 + 2, before.1 + 1, 4));

    // It works, but a week has gone. The answer does not wait for that.
    fs::write(rig.data().join("say2"), one_file(&s).1).unwrap();
    since(&mut rig, 6 * 24 * 3600);
    let id = rig.look(PAGE);
    ended(&rig, id);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(s.hits(SUMS).len(), before.0 + 2);
    // Our server counts anew from here.
    publish(&s, b'3', NEVER);
    since(&mut rig, 8 * 24 * 3600);
    let id = rig.look(PAGE);
    assert!(matches!(ended(&rig, id), Search::Found(_)));
    until(5.0, "the new one", || (s.hits(FILE).len() == 1).then_some(()));
    // One that arrives damaged changes nothing.
    until(5.0, "written down", || fs::read_to_string(&record).ok().filter(|r| r.contains(&sums(&program(b'3'))[73..89])));
    s.file(FILE, &File::of("other"));
    s.file(SUMS, &File::of(sums(b"another")));
    since(&mut rig, 8 * 24 * 3600);
    let id = rig.look(PAGE);
    ended(&rig, id);
    until(5.0, "loaded", || (s.hits(FILE).len() == 1).then_some(()));
    // And is not loaded again for the next page.
    why(&rig, PAGE);
    thread::sleep(Duration::from_millis(300));
    assert_eq!((s.hits(FILE).len(), rig.helper()), (1, Some(program(b'3').len() as u64)));
}

#[test]
fn removed_again() {
    let s = Server::new();
    let rig = ready(&s, 10.0);
    rig.remove_helper();
    assert_eq!(rig.helper(), None);
    assert!(!rig.data().join("helper").exists());
    let id = rig.look(PAGE);
    assert_eq!(rig.looking(id), Some(Search::NeedsHelper(None)));
}

/// Picture and sound that are a file each, and a list.
#[test]
fn from_the_answer_to_one_video() {
    let s = Server::new();
    let rig = ready(&s, 10.0);
    let track = |n: usize| clips::mp4_pieces(&[n]).concat();
    let (picture, sound) = (s.file("/p.mp4", &File::of(track(0))), s.file("/s.m4a", &File::of(track(1))));
    let list = s.file("/all.m3u8", &File::of("#EXTM3U\n#EXT-X-ENDLIST\n"));
    let file = |url: &str, ext: &str, codecs: [&str; 2], more: &str| {
        format!(r#"{{"url": "{url}", "protocol": "https", "ext": "{ext}", "vcodec": "{}", "acodec": "{}"{more}}}"#, codecs[0], codecs[1])
    };
    let answer = |all: &[String]| format!("answer\n{{\"title\": \"Harbour at dawn\", \"duration\": 5, \"formats\": [{}]}}", all.join(","));
    let apart = [file(&sound, "m4a", ["none", "mp4a.40.2"], ""), file(&picture, "mp4", ["avc1.64001f", "none"], ", \"width\": 640, \"height\": 360")];
    say(&rig, &answer(&apart));
    let id = rig.look(PAGE);
    let Search::Found(d) = ended(&rig, id) else { panic!("{:?}", rig.looking(id)) };
    let new = rig.get(d).unwrap();
    assert_eq!(new.name, "Harbour at dawn.mp4");
    assert_eq!(new.choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["360p", "Sound only"]);
    rig.save(d, None);
    let d = rig.wait(d, 20.0, "finished", |d| d.state == State::Finished);
    assert!(fs::metadata(d.path()).unwrap().len() > 1000);
    // The list is empty, so the whole file has to do.
    let whole = File::new(MB);
    let url = s.serve("/w.mp4", &whole, |_, r| r.set("Content-Type", "video/mp4"));
    let all = [file(&url, "mp4", ["avc1", "mp4a"], ""), format!(r#"{{"url": "{list}", "protocol": "m3u8_native", "ext": "mp4"}}"#)];
    say(&rig, &answer(&all));
    let id = rig.look(PAGE);
    let Search::Found(d) = ended(&rig, id) else { panic!("{:?}", rig.looking(id)) };
    rig.save(d, None);
    rig.finish(d, 10.0, &whole);
}

/// The real program and real websites, from the address to a file that Windows' own player can read:
/// `SWATH_PAGES="https://... https://..." cargo test -p swath-engine --test suite -- real_pages --ignored --nocapture`
#[test]
#[ignore = "needs the internet"]
#[cfg(windows)]
fn real_pages() {
    let rig = Rig::new();
    for page in std::env::var("SWATH_PAGES").unwrap().split_whitespace() {
        println!("\n{page}");
        let t = Instant::now();
        let link = rig.offer(request(page), Duration::from_secs(30));
        println!("  the link by itself after {:.1?}: {link:?}", t.elapsed());
        if link != Err(Why::WebPage) {
            continue;
        }
        let (t, id) = (Instant::now(), rig.look(page));
        if matches!(rig.looking(id), Some(Search::NeedsHelper(_))) {
            rig.get_helper();
            until(120.0, "the helper", || (!matches!(rig.looking(id), Some(Search::Getting(..)))).then_some(()));
            println!("  yt-dlp after {:.1?}: {:?} bytes, {:?}", t.elapsed(), rig.helper(), rig.looking(id));
        }
        let t = Instant::now();
        let end = until(150.0, "an end", || rig.looking(id).filter(|l| !matches!(l, Search::Looking)));
        println!("  {end:?} after {:.1?}", t.elapsed());
        let Search::Found(d) = end else { continue };
        let new = rig.get(d).unwrap();
        println!("  {:?}, {:?} bytes, {:?}", new.name, new.size, new.choices.iter().map(|c| (c.label.as_str(), c.size.unwrap_or(0) / 1_000_000)).collect::<Vec<_>>());
        // The smallest picture will do.
        if let Some(n) = new.choices.iter().rposition(|c| c.label != "Sound only") {
            rig.send(Command::Choose { id: d, choice: n });
        }
        rig.save(d, None);
        let t = Instant::now();
        let got = rig.wait(d, 600.0, "finished", |d| matches!(d.state, State::Finished | State::Failed(_)));
        println!("  {:?} after {:.1?}, {} bytes", got.state, t.elapsed(), got.done);
        if got.state == State::Finished {
            for (what, kind) in [("picture", clips::PICTURE), ("sound", clips::SOUND)] {
                let read = std::panic::catch_unwind(|| {
                    let (reader, n) = clips::open_stream(&got.path(), kind);
                    clips::samples(&reader, n).len()
                });
                println!("  {what}: {:?} samples", read.ok());
            }
            fs::remove_file(got.path()).unwrap();
        }
    }
}
