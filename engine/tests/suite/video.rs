//! Videos that come in pieces: docs/VIDEO.md. On Windows the video is real, so that joining it is real too; on the
//! Mac it is noise under the right headers.
use crate::{rig::*, server::*};
use std::{
    fs,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};
use swath_core::*;
use swath_engine::hooks;
#[cfg(not(windows))]
use swath_media::clips::contents as content;
use swath_media::{self as media, clips};

const KB: usize = 1000;
const WAIT: Duration = Duration::from_secs(10);

/// The clip as `count` pieces of about `size` bytes. MPEG-TS can be cut anywhere between two
/// packets, and players skip empty ones, so pieces can be as many and as large as a test likes.
fn cut(count: usize, size: usize) -> Vec<Vec<u8>> {
    static CLIP: OnceLock<Vec<u8>> = OnceLock::new();
    let clip = CLIP.get_or_init(|| clips::ts_pieces().concat());
    let packets: Vec<&[u8]> = clip.chunks(188).collect();
    let piece = |n: usize| {
        let mut p = packets[n * packets.len() / count..(n + 1) * packets.len() / count].concat();
        while p.len() + 188 <= size {
            p.extend([0x47, 0x1F, 0xFF, 0x10]);
            p.extend([0xFF; 184]);
        }
        p
    };
    (0..count).map(piece).collect()
}

fn list(names: impl Iterator<Item = String>) -> String {
    let pieces: String = names.map(|n| format!("#EXTINF:0.500,\n{n}\n")).collect();
    format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n{pieces}#EXT-X-ENDLIST\n")
}

/// Serves one quality in `dir` and returns the path of its list.
fn quality(s: &Server, dir: &str, pieces: &[Vec<u8>], rate: u64) -> String {
    quality_with(s, dir, pieces, rate, |_, _| {})
}

fn quality_with(
    s: &Server,
    dir: &str,
    pieces: &[Vec<u8>],
    rate: u64,
    tweak: impl Fn(&Req, &mut Reply) + Send + Sync + 'static,
) -> String {
    let tweak = Arc::new(tweak);
    for (n, p) in pieces.iter().enumerate() {
        let tweak = tweak.clone();
        s.serve(&format!("{dir}/{n}.ts"), &File::of(p.clone()).rate(rate), move |q, r| tweak(q, r));
    }
    s.file(&format!("{dir}/list.m3u8"), &File::of(list((0..pieces.len()).map(|n| format!("{n}.ts")))));
    format!("{dir}/list.m3u8")
}

/// The list of qualities, with links relative to its own address.
fn site(s: &Server, high: &[Vec<u8>], low: &[Vec<u8>], rate: u64) -> String {
    quality(s, "/v/high", high, rate);
    quality(s, "/v/low", low, rate);
    let one = |bits: u32, size: &str, to: &str| {
        format!("#EXT-X-STREAM-INF:BANDWIDTH={bits},RESOLUTION={size},CODECS=\"avc1.64001f,mp4a.40.2\"\n{to}\n")
    };
    let all = one(1_000_000, "1280x720", "low/list.m3u8?q=1") + &one(4_000_000, "1920x1080", "../v/high/list.m3u8");
    s.file("/v/all.m3u8", &File::of(format!("#EXTM3U\n{all}")))
}

fn video(url: &str) -> Request {
    let (referrer, cookies) = (Some("http://127.0.0.1/page".into()), Some("a=1".into()));
    Request { url: url.into(), video: true, file_name: Some("A talk: 1/2".into()), referrer, cookies, ..Default::default() }
}

#[track_caller]
fn offer(rig: &Rig, url: &str) -> Id {
    rig.offer(video(url), WAIT).unwrap_or_else(|w| panic!("{url}: {w:?}"))
}

/// How often each piece was asked for.
fn asked(s: &Server, dir: &str, count: usize) -> Vec<usize> {
    (0..count).map(|n| s.hits(&format!("{dir}/{n}.ts")).len()).collect()
}

/// All pictures and all sound of a video, as far as it has them.
#[cfg(windows)]
fn content(video: &Path) -> Vec<Vec<Vec<u8>>> {
    let sound_only = video.extension().is_some_and(|e| e == "m4a");
    let kinds = [clips::PICTURE, clips::SOUND].into_iter().skip(sound_only as usize);
    let read = |kind| {
        let (reader, n) = clips::open_stream(video, kind);
        clips::samples(&reader, n).into_iter().map(|s| s.data).collect()
    };
    kinds.map(read).collect()
}

/// What joining the pieces gives without the engine.
fn right(tracks: &[Vec<Vec<u8>>], ending: &str) -> Vec<Vec<Vec<u8>>> {
    let dir = new_root();
    fs::create_dir_all(&dir).unwrap();
    let files: Vec<_> = (0..tracks.len()).map(|n| dir.join(format!("{n}"))).collect();
    files.iter().zip(tracks).for_each(|(f, t)| fs::write(f, t.concat()).unwrap());
    let out = dir.join(format!("out.{ending}"));
    media::join(&files, &out).unwrap();
    let all = content(&out);
    fs::remove_dir_all(dir).unwrap();
    assert!(all.iter().all(|a| a.len() > 100), "a test that compares nothing");
    all
}

/// The pieces that are there so far are exactly those of the server. Returns how many bytes.
#[track_caller]
fn pieces_right(rig: &Rig, pieces: &[Vec<u8>]) -> u64 {
    let name = |f: &Path| f.file_name().unwrap().to_string_lossy().into_owned();
    let all: Vec<_> = rig.files().into_iter().filter(|f| name(f).starts_with("0-") && !name(f).ends_with(".tmp")).collect();
    let check = |f: &PathBuf| {
        let n: usize = name(f)[2..].parse().unwrap();
        assert!(fs::read(f).unwrap() == pieces[n], "piece {n} is wrong");
        pieces[n].len() as u64
    };
    all.iter().map(check).sum()
}

/// Waits for the end and compares the file. Nothing else may be left.
#[track_caller]
fn finish(rig: &Rig, id: Id, tracks: &[Vec<Vec<u8>>]) -> Download {
    let d = rig.wait(id, 40.0, "finished", |d| {
        assert!(!matches!(d.state, State::Failed(_)), "failed: {d:#?}");
        d.state == State::Finished
    });
    let ending = d.name.rsplit('.').next().unwrap();
    assert!(content(&d.path()) == right(tracks, ending), "another video: {d:#?}");
    let len = fs::metadata(d.path()).unwrap().len();
    assert_eq!((d.size, d.done), (Some(len), len));
    let left = |f: String| f.contains("swathpart");
    until(5.0, "pieces deleted", || (!folders(&rig.dl()).into_iter().any(left)).then_some(()));
    d
}

fn folders(dir: &Path) -> Vec<String> {
    let all = fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().is_dir());
    all.flat_map(|e| [vec![e.file_name().to_string_lossy().into_owned()], folders(&e.path())].concat()).collect()
}

/// Nothing at all in the target folder, not even an empty one.
#[track_caller]
fn nothing_left(rig: &Rig) {
    until(5.0, "nothing left", || (rig.files().is_empty() && folders(&rig.dl()).is_empty()).then_some(()));
}

fn joined(rig: &Rig) -> bool {
    rig.files().iter().any(|f| f.ends_with("joined.mp4"))
}

#[test]
fn starts_with_the_best_quality_and_waits_for_the_answer() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.sort_into_folders = true));
    let (high, low) = (cut(12, 200 * KB), cut(12, 60 * KB));
    let id = offer(&rig, &site(&s, &high, &low, 2 * MB));
    let d = rig.get(id).unwrap();
    let labels: Vec<_> = d.choices.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["1080p", "720p", "Sound only"], "{d:#?}");
    // 6 seconds
    assert_eq!((d.choice, d.choices[1].size, d.saved), (0, Some(750_000), false));
    assert_eq!((d.name.as_str(), d.dir.clone()), ("A talk 1-2.mp4", rig.dl().join("Video")));
    // Everything may happen before the answer, but the file has no name yet.
    let d = rig.wait(id, 20.0, "joined", |d| d.state == State::Checking && joined(&rig));
    thread::sleep(Duration::from_millis(300));
    assert!(!d.path().exists() && !rig.get(id).unwrap().saved);
    rig.send(Command::Save { id, dir: d.dir.clone(), name: None });
    let d = finish(&rig, id, &[high]);
    assert_eq!(d.path(), rig.dl().join("Video").join("A talk 1-2.mp4"));
    // The mark of files from the internet
    let marked = if cfg!(windows) {
        fs::read_to_string(format!("{}:Zone.Identifier", d.path().display())).unwrap().contains("ZoneId=3")
    } else {
        process::Command::new("xattr").args(["-p", "com.apple.quarantine"]).arg(d.path()).status().unwrap().success()
    };
    assert!(marked);
    assert_eq!(asked(&s, "/v/high", 12), [1; 12]);
    assert_eq!(asked(&s, "/v/low", 12), [0; 12]);
    let hit = &s.hits("/v/high/3.ts")[0].req;
    assert_eq!((hit.header("referer"), hit.header("cookie")), (Some("http://127.0.0.1/"), Some("a=1")));
}

#[test]
fn picture_and_sound_apart_with_header_and_ranges() {
    let (s, rig) = (Server::new(), Rig::new());
    let (picture, sound) = (clips::mp4_pieces(&[0]), clips::mp4_pieces(&[1]));
    // Each track is one file, and its pieces are ranges of it.
    let track = |name: &str, pieces: &[Vec<u8>]| {
        s.file(&format!("/{name}.mp4"), &File::of(pieces.concat()));
        let mut at = pieces[0].len();
        let mut l = format!("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:9\n#EXT-X-MAP:URI=\"{name}.mp4\",BYTERANGE=\"{at}@0\"\n");
        for p in &pieces[1..] {
            l += &format!("#EXTINF:1.0,\n#EXT-X-BYTERANGE:{}@{at}\n{name}.mp4\n", p.len());
            at += p.len();
        }
        s.file(&format!("/{name}.m3u8"), &File::of(l + "#EXT-X-ENDLIST\n"));
    };
    track("picture", &picture);
    track("sound", &sound);
    let all = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"English\",DEFAULT=YES,URI=\"sound.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,CODECS=\"avc1.64001f,mp4a.40.2\",AUDIO=\"a\"\npicture.m3u8\n";
    let id = offer(&rig, &s.file("/all.m3u8", &File::of(all)));
    rig.save(id, Some("Mine.mov"));
    let d = finish(&rig, id, &[picture, sound.clone()]);
    assert_eq!((d.name.as_str(), d.choices.len()), ("Mine.mov.mp4", 2));

    let id = offer(&rig, &s.url("/all.m3u8"));
    rig.send(Command::Choose { id, choice: 1 });
    rig.save(id, None);
    assert_eq!(finish(&rig, id, &[sound]).name, "A talk 1-2.m4a");
}

const ONE_FILE: &str = r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT5S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011">
<Period><AdaptationSet mimeType="video/mp4"><Representation id="1" bandwidth="900000" width="640" height="360" codecs="avc1.64001f,mp4a.40.2">
<BaseURL>whole.mp4</BaseURL><SegmentBase indexRange="800-900"><Initialization range="0-799"/></SegmentBase></Representation></AdaptationSet></Period></MPD>"#;

/// The clip as one file. Empty boxes full of `fill` between its pieces make it large.
fn one_file(fill: u8) -> Vec<u8> {
    let mut all = vec![];
    for p in clips::mp4_pieces(&[0, 1]) {
        all.extend(p);
        all.extend((5 * MB as u32).to_be_bytes());
        all.extend(b"free");
        all.resize(all.len() + 5 * MB as usize - 8, fill);
    }
    all
}

/// The film is another one from some moment on. The two are never mixed. As with ordinary files, one that has
/// only just begun starts again by itself.
#[test]
fn a_film_that_changes_midway() {
    let films = [one_file(0), one_file(1)];
    let (tag, date) = (Some("\"one\""), Some("Sat, 10 Oct 2026 10:00:00 GMT"));
    // What the server tells about the first and about the second film, and whether nobody is there meanwhile.
    for (what, one, two, apart) in [
        ("tags, running", (tag, None), (Some("\"two\""), None), false),
        ("dates, running", (None, date), (None, Some("Sun, 11 Oct 2026 10:00:00 GMT")), false),
        ("tags, paused", (tag, date), (Some("\"two\""), date), true),
        ("nothing, paused", (None, None), (None, None), true),
    ] {
        let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_connections = 2));
        let film = |n: usize, (tag, date)| File::of(films[n].clone()).rate(8 * MB).validators(tag, date);
        s.file("/a/whole.mp4", &film(0, one));
        let id = offer(&rig, &s.file("/a/list.mpd", &File::of(ONE_FILE)));
        rig.save(id, None);
        rig.wait(id, 20.0, "some ranges", |d| d.done > 10 * MB);
        if apart {
            rig.send(Command::Pause(id));
            rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
            rig.restart(|_| {});
        }
        s.replace("/a/whole.mp4", &film(1, two));
        rig.send(Command::Resume(id));
        if apart {
            let d = rig.wait(id, 20.0, what, |d| matches!(d.state, State::Finished | State::Failed(_)));
            assert_eq!(d.state, State::Failed(Why::FileChanged), "{what}");
            // The person decides to take the new one.
            rig.send(Command::Resume(id));
            rig.wait(id, 5.0, "again", |d| !matches!(d.state, State::Failed(_)));
        }
        finish(&rig, id, &[vec![films[1].clone()]]);
    }
}

/// Two computers behind one name, each with its own idea of the same film.
#[test]
fn mirrors_that_do_not_agree() {
    let film = one_file(0);
    let date = |k| format!("Wed, 21 Oct 2026 07:28:0{k} GMT");
    for (what, tags, dates) in [
        ("other tags", ["\"a\"", "\"b\""], None),
        ("other tags, same date", ["\"a\"", "\"b\""], Some([date(0), date(0)])),
        ("weak tags", ["W/\"a\"", "W/\"b\""], None),
        ("no tags, other dates", ["", ""], Some([date(0), date(1)])),
        ("only one has a tag", ["\"a\"", ""], None),
    ] {
        let (s, rig) = (Server::new(), Rig::new());
        let f = File::of(film.clone()).rate(10 * MB);
        let theirs = f.clone();
        s.serve("/a/whole.mp4", &f, move |q, r| {
            let k = q.n % 2;
            let tag = Some(tags[k]).filter(|t| !t.is_empty());
            *r = theirs.clone().validators(tag, dates.as_ref().map(|d| d[k].as_str())).reply(q);
        });
        let id = offer(&rig, &s.file("/a/list.mpd", &File::of(ONE_FILE)));
        rig.save(id, None);
        finish(&rig, id, &[vec![film.clone()]]);
        println!("{what}: {} requests", s.hits("/a/whole.mp4").len());
    }
}

/// The same film all the time, on a server that tells nothing about it.
#[test]
fn a_film_without_any_marks_carries_on() {
    let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_connections = 2));
    let film = one_file(0);
    s.file("/a/whole.mp4", &File::of(film.clone()).rate(8 * MB).validators(None, None));
    let id = offer(&rig, &s.file("/a/list.mpd", &File::of(ONE_FILE)));
    rig.save(id, None);
    rig.wait(id, 20.0, "some ranges", |d| d.done > 10 * MB);
    rig.restart(|_| {});
    finish(&rig, id, &[vec![film.clone()]]);
    // Two pieces were not complete, and one was compared.
    let (sent, size) = (s.sent("/a/whole.mp4"), film.len() as u64);
    assert!(sent < size + 14 * MB, "{sent} sent for {size}");
}

/// DASH with one large file.
#[test]
fn a_whole_file_is_fetched_in_ranges() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_connections = 8));
    let mut whole = clips::mp4_pieces(&[0, 1]).concat();
    // An empty box at the end makes it large.
    whole.extend((20 * MB as u32).to_be_bytes());
    whole.extend(b"free");
    whole.resize(whole.len() + 20 * MB as usize - 8, 0);
    let f = File::of(whole.clone()).rate(4 * MB);
    s.file("/a/whole.mp4", &f);
    let id = offer(&rig, &s.file("/a/list.mpd", &File::of(ONE_FILE)));
    let d = rig.wait(id, 5.0, "size", |d| d.done > 0);
    assert_eq!(d.size, Some(f.size), "{d:#?}");
    rig.save(id, None);
    finish(&rig, id, &[vec![whole]]);
    let hits = s.hits("/a/whole.mp4");
    let most = hits.iter().map(|h| h.req.live).max().unwrap();
    // One to learn the size, then 4 MiB each.
    assert!(hits.len() == 6 && most >= 3, "{} requests, {most} at a time", hits.len());
}

/// Facebook gives its player no list, so the extension writes one. Nobody else has it after a restart.
#[test]
fn a_list_that_came_with_the_request() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let track = |n: usize| clips::mp4_pieces(&[n]).concat();
    let (picture, sound) = (track(0), track(1));
    let rate = picture.len() as u64 / 2;
    let set = |kind: &str, url: String| {
        format!("<AdaptationSet mimeType=\"{kind}/mp4\"><Representation bandwidth=\"9\"><BaseURL>{url}</BaseURL></Representation></AdaptationSet>")
    };
    let first = s.file("/picture.mp4", &File::of(picture.clone()).rate(rate));
    let second = s.file("/sound.mp4", &File::of(sound.clone()).rate(rate));
    let sets = set("video", first.clone()) + &set("audio", second);
    let list = format!("<MPD type=\"static\" mediaPresentationDuration=\"PT5S\"><Period>{sets}</Period></MPD>");
    let id = rig.offer(Request { list: Some(list.clone()), ..video(&first) }, WAIT).unwrap();
    rig.save(id, None);
    rig.send(Command::Pause(id));
    rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    rig.restart(|_| {});
    assert_eq!(rig.get(id).unwrap().choices.len(), 2);
    rig.send(Command::Resume(id));
    finish(&rig, id, &[vec![picture], vec![sound]]);

    // The rules for links count for those in it too.
    let bad = list.replace(&first, "https://r1.googlevideo.com/a.mp4");
    let why = rig.offer(Request { list: Some(bad), ..video(&first) }, WAIT).unwrap_err();
    assert!(matches!(&why, Why::Other(w) if w.contains("YouTube")), "{why:?}");
}

#[test]
fn refuses_what_it_should() {
    let (s, rig) = (Server::new(), Rig::new());
    quality(&s, "/v", &cut(4, 0), NEVER);
    let good = list((0..4).map(|n| format!("{n}.ts")));
    let why = |path: &str, body: &str| rig.offer(video(&s.file(path, &File::of(body))), WAIT).unwrap_err();
    s.file("/key", &File::new(16));
    let second = "#EXTINF:0.500,\n1.ts";
    let locked = good.replace(second, &format!("#EXT-X-KEY:METHOD=AES-128,URI=\"/key\"\n{second}"));
    assert_eq!(why("/v/locked.m3u8", &locked), Why::Protected);
    // The same behind a list of qualities, where the first list does not tell.
    let to = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=640x360,CODECS=\"avc1.64001f,mp4a.40.2\"\nlocked.m3u8\n";
    assert_eq!(why("/v/all.m3u8", to), Why::Protected);
    let live = why("/v/live.m3u8", &good.replace("#EXT-X-ENDLIST\n", ""));
    assert!(matches!(&live, Why::Other(w) if w.contains("live video")), "{live:?}");
    for bad in ["file:///C:/Windows/win.ini", "ftp://127.0.0.1/a.ts", "data:video/mp2t;base64,R0A=", "javascript:1"] {
        let r = why("/v/bad.m3u8", &good.replace("2.ts", bad));
        assert!(matches!(r, Why::BadLink | Why::Other(_)), "{bad}: {r:?}");
    }
    let tube = |w: Why| assert!(matches!(&w, Why::Other(w) if w.contains("YouTube")), "{w:?}");
    tube(why("/v/tube.m3u8", &good.replace("2.ts", "https://r1.googlevideo.com/2.ts")));
    tube(rig.offer(video("https://www.youtube.com/watch?v=1"), WAIT).unwrap_err());
    let to_tube = s.serve("/tube.mp4", &File::new(1), |_, r| *r = Reply::redirect("https://youtu.be/1"));
    tube(rig.offer(video(&to_tube), WAIT).unwrap_err());

    assert!(rig.snapshot().downloads.is_empty());
    assert_eq!(asked(&s, "/v", 4), [0; 4]);
    assert!(s.hits("/key").is_empty());
    nothing_left(&rig);
}

/// Neither a list that can be used nor a video.
#[test]
fn words_are_not_a_video() {
    let (s, rig) = (Server::new(), Rig::new());
    let smooth = "<?xml version=\"1.0\"?><SmoothStreamingMedia MajorVersion=\"2\" Duration=\"100\"></SmoothStreamingMedia>";
    let wide: Vec<u8> = "\u{feff}".encode_utf16().chain(smooth.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    let long = "{\"error\": \"no\"}\n".repeat(200_000);
    for (path, kind, body) in [
        ("/e.m3u8", "application/vnd.apple.mpegurl", b"#EXTM3U\n#EXT-X-ENDLIST\n".as_slice()),
        ("/t.m3u8", "application/vnd.apple.mpegurl", b"#EXTM3U\n#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=100,URI=\"i.m3u8\"\n"),
        ("/x.ism/Manifest", "text/xml", smooth.as_bytes()),
        ("/y.ism/Manifest", "text/xml", &wide),
        ("/play", "application/json", b"{\"error\":\"not allowed in your country\"}"),
        ("/long", "application/octet-stream", long.as_bytes()),
        ("/words", "text/plain", "Dieses Video ist nicht verfügbar.".as_bytes()),
        ("/none", "application/octet-stream", b""),
    ] {
        let url = s.serve(path, &File::of(body), move |_, r| r.set("Content-Type", kind));
        let r = rig.offer(video(&url), WAIT);
        assert!(matches!(&r, Err(Why::Other(_))), "{path}: {r:?}");
    }
    assert!(rig.snapshot().downloads.is_empty());
    nothing_left(&rig);
}

/// Where a list says that the clock starts anew, `join` has to hear of it, also after a restart.
#[test]
fn breaks_in_the_clock_are_kept() {
    let (s, mut rig) = (Server::new(), Rig::new());
    // Whole ones, for a break never comes in the middle of a picture.
    let pieces = clips::ts_pieces();
    let plain = quality(&s, "/v", &pieces, MB / 10);
    let text = list((0..5).map(|n| format!("{n}.ts")));
    let broken = text.replace("#EXTINF:0.500,\n3.ts", "#EXT-X-DISCONTINUITY\n#EXTINF:0.500,\n3.ts");
    s.file(&plain, &File::of(broken));
    let id = offer(&rig, &s.url(&plain));
    let before = || {
        let all: serde_json::Value = serde_json::from_slice(&fs::read(rig.data().join("downloads.json")).ok()?).ok()?;
        all["downloads"][0]["stream"]["marks"][0].as_array()?.iter().map(|m| m[0].as_u64()).collect::<Option<Vec<_>>>()
    };
    assert_eq!(until(5.0, "written down", || before().filter(|b| !b.is_empty())), [3]);
    rig.restart(|_| {});
    rig.save(id, None);
    finish(&rig, id, &[pieces]);
}

/// Wherever a list can name an address, and wherever a server can send us on.
#[test]
fn only_http_and_https() {
    let (s, rig) = (Server::new(), Rig::new());
    let pieces = cut(4, 0);
    let good = quality(&s, "/v", &pieces, NEVER);
    let text = list((0..4).map(|n| format!("{n}.ts")));
    let variant = |bits: u32, more: &str, to: &str| {
        format!("#EXT-X-STREAM-INF:BANDWIDTH={bits},CODECS=\"avc1.64001f,mp4a.40.2\"{more}\n{to}\n")
    };
    let sound = |to: &str| {
        let group = "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"x\",DEFAULT=YES,URI=";
        format!("#EXTM3U\n{group}\"{to}\"\n{}", variant(2_000_000, ",AUDIO=\"a\"", "list.m3u8"))
    };
    let mpd = |to: &str| {
        format!(
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT5S"><Period>
            <AdaptationSet mimeType="video/mp4"><Representation id="1" bandwidth="1000000" width="640" height="360" codecs="avc1.64001f">
            <BaseURL>{to}</BaseURL><SegmentBase indexRange="100-199"><Initialization range="0-99"/></SegmentBase>
            </Representation></AdaptationSet></Period></MPD>"#
        )
    };
    let refused = |what: &str, url: &str| {
        let r = rig.offer(video(url), WAIT);
        assert!(matches!(r, Err(Why::BadLink | Why::Other(_))), "{what}: {r:?}");
    };
    for bad in ["file:///C:/Windows/win.ini", "ftp://127.0.0.1/a.ts", "data:video/mp2t;base64,R0A=", "javascript:1"] {
        refused(bad, bad);
        for (what, body) in [
            ("a piece", text.replace("2.ts", bad)),
            ("the header", text.replacen("#EXTINF", &format!("#EXT-X-MAP:URI=\"{bad}\"\n#EXTINF"), 1)),
            ("a quality", format!("#EXTM3U\n{}", variant(2_000_000, "", bad))),
            ("the sound", sound(bad)),
            ("a DASH file", mpd(bad)),
        ] {
            refused(&format!("{what}: {bad}"), &s.file("/v/bad", &File::of(body)));
        }
        let bad = bad.to_string();
        let on = s.serve("/v/on.m3u8", &File::new(1), move |_, r| *r = Reply::redirect(&bad));
        refused("the list, sent on", &on);
        let body = format!("#EXTM3U\n{}", variant(2_000_000, "", "on.m3u8"));
        refused("a quality, sent on", &s.file("/v/to-on.m3u8", &File::of(body)));
        refused("the sound, sent on", &s.file("/v/sound.m3u8", &File::of(sound("on.m3u8"))));
    }
    assert!(rig.snapshot().downloads.is_empty());
    assert_eq!(asked(&s, "/v", 4), [0; 4]);
    nothing_left(&rig);

    // What only shows later: a piece that is sent on, and a quality that is chosen.
    let bad = "file:///C:/Windows/win.ini";
    s.serve("/v/2.ts", &File::new(1), move |_, r| *r = Reply::redirect(bad));
    let two = format!("#EXTM3U\n{}{}", variant(2_000_000, ",RESOLUTION=1280x720", "ok/list.m3u8"), variant(900_000, ",RESOLUTION=640x360", bad));
    quality(&s, "/v/ok", &pieces, MB / 10);
    for (url, choose) in [(s.url(&good), false), (s.file("/v/two.m3u8", &File::of(two)), true)] {
        let id = offer(&rig, &url);
        rig.save(id, None);
        if choose {
            rig.send(Command::Choose { id, choice: 1 });
        }
        rig.wait(id, 10.0, "refused", |d| d.state == State::Failed(Why::BadLink));
        rig.send(Command::Cancel(id));
        until(5.0, "gone", || (rig.get(id).is_none() && rig.files().is_empty()).then_some(()));
    }
}

/// The button is also on videos that are one ordinary file.
#[test]
fn an_ordinary_file_goes_the_normal_way() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(5 * MB);
    for (path, kind, name) in [
        ("/watch/play", "video/webm; x=1", "A talk 1-2.webm"),
        ("/watch/a.mov", "application/octet-stream", "A talk 1-2.mov"),
        ("/watch/b", "text/plain", "A talk 1-2.mp4"),
        ("/watch/tiny", "application/octet-stream", "A talk 1-2.mp4"),
    ] {
        let f = if path.ends_with("tiny") { File::new(500) } else { f.clone() };
        let id = offer(&rig, &s.serve(path, &f, move |_, r| r.set("Content-Type", kind)));
        rig.save(id, None);
        let d = rig.finish(id, 10.0, &f);
        assert_eq!((d.name.as_str(), d.choices.len()), (name, 0));
        fs::remove_file(d.path()).unwrap();
    }
}

#[test]
fn another_quality_at_any_moment() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.sort_into_folders = true));
    let (high, low) = (cut(10, 300 * KB), cut(10, 100 * KB));
    let url = site(&s, &high, &low, 600_000);
    let low = std::slice::from_ref(&low);
    // While it runs
    let id = offer(&rig, &url);
    rig.wait(id, 10.0, "running", |d| d.done > 600_000);
    rig.send(Command::Choose { id, choice: 1 });
    rig.wait(id, 1.0, "720p", |d| d.choice == 1 && d.name.ends_with(".mp4") && d.size.is_some_and(|s| s < 1_500_000));
    rig.send(Command::Save { id, dir: rig.dl().join("Video"), name: None });
    let d = finish(&rig, id, low);
    fs::remove_file(d.path()).unwrap();
    // While it is paused: it stays paused.
    let id = offer(&rig, &url);
    rig.wait(id, 10.0, "running", |d| d.done > 300_000);
    rig.send(Command::Pause(id));
    rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    rig.send(Command::Choose { id, choice: 1 });
    rig.wait(id, 1.0, "720p", |d| d.choice == 1 && d.done == 0 && d.state == State::Paused);
    until(5.0, "old pieces deleted", || rig.files().is_empty().then_some(()));
    rig.send(Command::Resume(id));
    // Everything is there, only the answer is missing. Then a few in a row, sound only at last.
    rig.wait(id, 20.0, "joined", |d| d.state == State::Checking && joined(&rig));
    for choice in [0, 1, 0, 2] {
        rig.send(Command::Choose { id, choice });
    }
    let d = rig.wait(id, 2.0, "sound", |d| d.choice == 2);
    assert_eq!((d.name.as_str(), d.dir.clone()), ("A talk 1-2.m4a", rig.dl().join("Music")));
    rig.send(Command::Save { id, dir: d.dir, name: None });
    let d = finish(&rig, id, low);
    assert_eq!(d.path(), rig.dl().join("Music").join("A talk 1-2.m4a"));
    fs::remove_file(d.path()).unwrap();
    // A folder that the person chose stays.
    let mine = rig.dl().join("mine");
    let id = offer(&rig, &url);
    rig.send(Command::Move { id, dir: mine.clone() });
    rig.send(Command::Choose { id, choice: 2 });
    rig.wait(id, 2.0, "sound", |d| d.choice == 2 && d.dir == mine);
    // Nonsense does nothing.
    rig.send(Command::Choose { id, choice: 7 });
    rig.send(Command::Cancel(id));
    until(5.0, "gone", || rig.get(id).is_none().then_some(()));
    until(5.0, "nothing left", || rig.files().is_empty().then_some(()));
}

#[test]
fn pause_restart_and_crash_keep_complete_pieces() {
    let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_connections = 4));
    let pieces = cut(30, 100 * KB);
    let url = s.url(&quality(&s, "/v", &pieces, 200 * KB as u64));
    let id = offer(&rig, &url);
    rig.save(id, None);
    rig.wait(id, 10.0, "5 pieces", |d| d.done > 500 * KB as u64);
    rig.send(Command::Pause(id));
    rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    let d = rig.get(id).unwrap();
    assert!(d.done > 0 && pieces_right(&rig, &pieces) == d.done, "{}", d.done);
    let list = rig.data().join("downloads.json");
    rig.restart(|_| {});
    let after = rig.get(id).unwrap();
    assert_eq!((after.done, after.state.clone(), after.choices.len()), (d.done, State::Paused, d.choices.len()));
    assert!(after.size.is_some() && after.can_resume == Some(true));
    rig.send(Command::Resume(id));
    rig.wait(id, 10.0, "15 pieces", |d| d.done > 1500 * KB as u64);
    // What a crash at this moment would leave.
    let now = until(1.0, "the list", || fs::read(&list).ok());
    rig.restart(|_| fs::write(&list, now).unwrap());
    assert!(rig.get(id).unwrap().done > 1000 * KB as u64);
    assert!(pieces_right(&rig, &pieces) > 1000 * KB as u64);
    // The list is written every 2 seconds, so it may not know yet that this one was resumed.
    rig.send(Command::Resume(id));
    finish(&rig, id, std::slice::from_ref(&pieces));
    let asked = asked(&s, "/v", 30);
    // At most what 4 connections were busy with, twice.
    assert!(asked.iter().map(|n| n - 1).sum::<usize>() <= 8, "{asked:?}");
}

#[test]
fn a_video_that_may_not_go_on_by_itself() {
    let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_connections = 4));
    let pieces = cut(20, 100 * KB);
    let id = offer(&rig, &s.url(&quality(&s, "/v", &pieces, 200 * KB as u64)));
    rig.save(id, None);
    rig.send(Command::CarryOn { id, on: false });
    rig.wait(id, 10.0, "6 pieces", |d| d.done > 600 * KB as u64);
    rig.restart(|_| {});
    let asks = || asked(&s, "/v", 20).iter().sum::<usize>();
    // What was asked before the end may still be on its way.
    thread::sleep(Duration::from_millis(500));
    let before = asks();
    thread::sleep(Duration::from_millis(500));
    let (d, after) = (rig.get(id).unwrap(), asks());
    assert!(d.state == State::Paused && !d.carry_on && after == before, "{before} {after} {d:#?}");
    assert!(d.done > 0 && pieces_right(&rig, &pieces) == d.done);
    rig.send(Command::Resume(id));
    finish(&rig, id, std::slice::from_ref(&pieces));
    assert!(asks() <= 20 + 4);
    // Everything is there and joined, only the answer is missing. That needs no permission.
    let id = offer(&rig, &s.url(&quality(&s, "/w", &pieces, NEVER)));
    rig.send(Command::CarryOn { id, on: false });
    rig.wait(id, 20.0, "joined", |d| d.state == State::Checking && joined(&rig));
    rig.restart(|_| {});
    rig.wait(id, 5.0, "still joined", |d| d.state == State::Checking && !d.saved);
    rig.save(id, Some("Second"));
    finish(&rig, id, std::slice::from_ref(&pieces));
    assert_eq!(asked(&s, "/w", 20), [1; 20]);
}

/// Every list has a new key in its links, and a key is good for a few requests only.
#[test]
fn links_that_expire() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_connections = 4));
    let pieces = cut(24, 50 * KB);
    // (the key of the last list, requests with it)
    let key = Arc::new(Mutex::new((0, 0)));
    let k = key.clone();
    quality_with(&s, "/v", &pieces, NEVER, move |q, r| {
        let theirs = q.line.split("key=").nth(1).and_then(|k| k.split(' ').next()?.parse::<usize>().ok());
        let mut k = k.lock().unwrap();
        k.1 += 1;
        if theirs != Some(k.0) || k.1 > 10 {
            *r = Reply::status(403);
        }
    });
    let url = s.serve("/v/new.m3u8", &File::new(0), move |_, r| {
        let mut k = key.lock().unwrap();
        *k = (k.0 + 1, 0);
        *r = Reply::new(200, vec![Piece::Text(list((0..24).map(|n| format!("{n}.ts?key={}", k.0))))]);
    });
    let id = offer(&rig, &url);
    rig.save(id, None);
    finish(&rig, id, std::slice::from_ref(&pieces));
    let lists = s.hits("/v/new.m3u8").len();
    println!("{lists} lists, pieces asked for {:?} times", asked(&s, "/v", 24));
    assert!((3..=12).contains(&lists), "{lists} lists");
}

#[test]
fn a_piece_that_is_gone_and_new_links() {
    let (s, rig) = (Server::new(), Rig::new());
    let pieces = cut(24, 50 * KB);
    quality(&s, "/v", &pieces, NEVER);
    quality(&s, "/w", &pieces, NEVER);
    s.serve("/v/7.ts", &File::new(1), |_, r| *r = Reply::status(410));
    let id = offer(&rig, &s.url("/v/list.m3u8"));
    rig.save(id, None);
    let d = rig.wait(id, 30.0, "failed", |d| matches!(d.state, State::Failed(_)));
    assert_eq!(d.state, State::Failed(Why::LinkExpired), "{d:#?}");
    // Nothing was fetched twice, and the server was not asked forever.
    let hits = asked(&s, "/v", 24);
    assert!(hits.iter().enumerate().all(|(n, h)| n == 7 || *h <= 1) && hits[7] <= 10, "{hits:?}");
    let missing = 25 - hits.iter().filter(|h| **h > 0).count();
    assert!(s.hits("/v/list.m3u8").len() <= 5);
    // Another video with as many pieces of the same size does not get mixed in.
    let mut other = pieces.clone();
    other.iter_mut().for_each(|p| *p.last_mut().unwrap() ^= 1);
    quality(&s, "/x", &other, NEVER);
    rig.send(Command::NewLink { id, url: s.url("/x/list.m3u8") });
    rig.wait(id, 10.0, "another video", |d| d.state == State::Failed(Why::FileChanged));
    // The same video under other links carries on.
    rig.send(Command::NewLink { id, url: s.url("/w/list.m3u8") });
    rig.wait(id, 5.0, "the new link", |d| d.url.contains("/w/"));
    finish(&rig, id, std::slice::from_ref(&pieces));
    let hits = asked(&s, "/w", 24);
    // And one to see that it is the same video.
    assert!(hits[7] == 1 && hits.iter().sum::<usize>() <= missing + 1, "{missing} missing, {hits:?}");
}

#[test]
fn the_limit_holds() {
    let (s, rig) = (Server::new(), Rig::with(|s| (s.limit_on, s.limit_mbps) = (true, 16)));
    let id = offer(&rig, &s.url(&quality(&s, "/v", &cut(60, 250 * KB), NEVER)));
    thread::sleep(Duration::from_secs(2));
    let (t, from) = (Instant::now(), rig.get(id).unwrap().done);
    thread::sleep(Duration::from_secs(4));
    let rate = (rig.get(id).unwrap().done - from) as f64 / t.elapsed().as_secs_f64();
    // The lower end is wide because other tests keep the computer busy.
    assert!((1.0e6..2.2e6).contains(&rate), "{rate:.0} bytes a second");
    rig.send(Command::Cancel(id));
    until(5.0, "gone", || rig.get(id).is_none().then_some(()));
    nothing_left(&rig);
}

#[test]
fn five_thousand_tiny_pieces() {
    let (s, rig) = (Server::new(), Rig::new());
    let pieces = cut(5000, 0);
    let url = s.url(&quality(&s, "/v", &pieces, NEVER));
    let t = Instant::now();
    let id = offer(&rig, &url);
    rig.save(id, None);
    let d = rig.wait(id, 40.0, "running", |d| d.done > 0);
    assert!(d.parts.len() == 8, "{d:#?}");
    rig.wait(id, 40.0, "all pieces", |d| matches!(d.state, State::Checking | State::Finished));
    println!("5,000 pieces: {:.1} s over {} connections", t.elapsed().as_secs_f64(), s.opened());
    finish(&rig, id, std::slice::from_ref(&pieces));
    assert_eq!(asked(&s, "/v", 5000).iter().sum::<usize>(), 5000);
    // Connections are used again.
    assert!(s.opened() <= 80, "{} connections", s.opened());
}

#[test]
fn many_slow_connections_add_up() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_connections = 16));
    let pieces = cut(200, 400 * KB);
    let total: usize = pieces.iter().map(|p| p.len()).sum();
    let t = Instant::now();
    let id = offer(&rig, &s.url(&quality(&s, "/v", &pieces, MB)));
    rig.save(id, None);
    rig.wait(id, 40.0, "all pieces", |d| matches!(d.state, State::Checking | State::Finished));
    let rate = total as f64 / t.elapsed().as_secs_f64();
    println!("80 MB in 200 pieces, 16 x 1 MB/s: {:.1} MB/s over all", rate / 1e6);
    finish(&rig, id, std::slice::from_ref(&pieces));
    // One gives 1 MB/s. Alone this test gets to 12, with a busy disk to less.
    assert!(rate > 2.5e6, "{rate:.0}");
}

/// The server serves 4 at a time and has different ways to say so.
#[test]
fn a_server_with_few_connections() {
    let refuse: [(&str, fn(&mut Reply)); 4] = [
        ("403", |r| *r = Reply::status(403)),
        ("503", |r| *r = Reply::busy(503, "1")),
        ("text", |r| {
            *r = Reply::new(200, vec![Piece::Text("Too many connections, please wait.".into())]);
            r.set("Content-Type", "text/plain");
        }),
        ("cut", |r| r.cut_after = 20_000),
    ];
    for (name, refuse) in refuse {
        let (s, rig) = (Server::new(), Rig::new());
        let pieces = cut(60, 100 * KB);
        // Each piece takes 100 ms, so four requests in 80 ms are four at the same time.
        let begun = Mutex::new(Vec::<Instant>::new());
        let path = quality_with(&s, "/v", &pieces, MB, move |_, r| {
            let mut b = begun.lock().unwrap();
            b.retain(|t| t.elapsed() < Duration::from_millis(80));
            if b.len() < 4 { b.push(Instant::now()) } else { refuse(r) }
        });
        let t = Instant::now();
        let id = offer(&rig, &s.url(&path));
        rig.save(id, None);
        rig.wait(id, 40.0, "all pieces", |d| matches!(d.state, State::Checking | State::Finished));
        let took = t.elapsed().as_secs_f64();
        finish(&rig, id, std::slice::from_ref(&pieces));
        let hits: usize = asked(&s, "/v", 60).iter().sum();
        println!("{name}: {took:.1} s (best 1.5 s), {hits} requests for 60 pieces");
        assert!(hits < 160, "{name}: {hits} requests");
        assert!(s.hits("/v/list.m3u8").len() <= 4);
    }
}

#[test]
fn cancel_leaves_nothing_of_ours_and_all_of_the_rest() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let pieces = cut(40, 500 * KB);
    let url = s.url(&quality(&s, "/v", &pieces, NEVER));
    for n in 0..24 {
        let id = offer(&rig, &url);
        thread::sleep(Duration::from_millis(n * 12));
        rig.send(match n % 3 {
            0 => Command::Cancel(id),
            1 => Command::Remove(id),
            _ => Command::Delete(id),
        });
        if n % 4 == 0 {
            // The program ends right after the click.
            rig.restart(|r| assert!(r.files().is_empty() && folders(&r.dl()).is_empty(), "round {n}: {:?}", r.files()));
        }
        until(5.0, "gone", || rig.get(id).is_none().then_some(()));
        nothing_left(&rig);
    }
    // Something of the person's in our folder stays, and so does the folder.
    let id = offer(&rig, &s.url(&quality(&s, "/w", &pieces, MB)));
    rig.wait(id, 5.0, "running", |d| d.done > MB);
    let folder = until(5.0, "a piece", || Some(rig.files().first()?.parent()?.to_path_buf()));
    fs::write(folder.join("notes.txt"), "mine").unwrap();
    rig.send(Command::Cancel(id));
    until(5.0, "gone", || (rig.files() == [folder.join("notes.txt")]).then_some(()));
}

/// The pieces of a larger video, stopped while they are put together.
#[test]
fn stopping_while_it_is_joined() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let pieces = cut(100, 2 * MB as usize);
    let id = offer(&rig, &s.url(&quality(&s, "/v", &pieces, NEVER)));
    rig.save(id, None);
    // All of it is there, so this one has nothing to wait for after a restart.
    rig.send(Command::CarryOn { id, on: false });
    rig.wait(id, 40.0, "joining", |d| d.state == State::Checking);
    rig.restart(|r| assert!(!r.files().is_empty()));
    assert_ne!(rig.get(id).unwrap().state, State::Paused);
    rig.send(Command::Pause(id));
    rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    rig.send(Command::Resume(id));
    finish(&rig, id, std::slice::from_ref(&pieces));
    assert_eq!(asked(&s, "/v", 100), [1; 100]);
}

/// A drive that does not answer while the pieces are joined.
#[test]
fn joining_that_hangs_holds_up_nobody() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let pieces = cut(10, 100 * KB);
    let url = s.url(&quality(&s, "/v", &pieces, NEVER));
    let hang = |rig: &Rig| hooks::HANG.lock().unwrap().push(rig.dl());
    let go_on = |rig: &Rig| hooks::HANG.lock().unwrap().retain(|h| *h != rig.dl());
    let id = offer(&rig, &url);
    hang(&rig);
    rig.save(id, None);
    let joins = |rig: &Rig, id| {
        rig.wait(id, 10.0, "joining", |d| d.state == State::Checking);
        until(5.0, "all of one track", || rig.files().iter().any(|f| f.ends_with("track0")).then_some(()));
    };
    joins(&rig, id);
    let t = Instant::now();
    rig.send(Command::Pause(id));
    rig.wait(id, 4.0, "paused", |d| d.state == State::Paused);
    println!("paused after {:.1?}", t.elapsed());
    // Again, while the first one still hangs.
    rig.send(Command::Resume(id));
    joins(&rig, id);
    thread::sleep(Duration::from_millis(300));
    go_on(&rig);
    finish(&rig, id, std::slice::from_ref(&pieces));
    assert_eq!(asked(&s, "/v", 10), [1; 10]);

    hang(&rig);
    let id = offer(&rig, &url);
    joins(&rig, id);
    let t = Instant::now();
    rig.send(Command::Cancel(id));
    until(4.0, "off the list", || rig.get(id).is_none().then_some(()));
    println!("cancelled after {:.1?}", t.elapsed());
    go_on(&rig);
    until(5.0, "only the first video", || (rig.files().len() == 1 && folders(&rig.dl()).is_empty()).then_some(()));

    // `restart` checks the time.
    hang(&rig);
    let id = offer(&rig, &url);
    joins(&rig, id);
    rig.restart(go_on);
    rig.save(id, Some("Second"));
    finish(&rig, id, std::slice::from_ref(&pieces));
}

/// Cancelled while joining hangs, and the same video again. When the old thread wakes up, it is not in the way.
#[test]
fn the_thread_left_behind_touches_nothing_new() {
    let pieces = cut(30, MB as usize);
    for round in 0..6 {
        let (s, rig) = (Server::new(), Rig::new());
        let url = s.url(&quality(&s, "/v", &pieces, NEVER));
        let track = || rig.files().iter().any(|f| f.ends_with("track0"));
        hooks::HANG.lock().unwrap().push(rig.dl());
        let old = offer(&rig, &url);
        rig.save(old, None);
        until(20.0, "the first one joins", || track().then_some(()));
        thread::sleep(Duration::from_millis(100));
        rig.send(Command::Cancel(old));
        until(5.0, "cancelled", || (rig.get(old).is_none() && rig.files().is_empty()).then_some(()));
        let new = offer(&rig, &url);
        rig.save(new, None);
        until(20.0, "the second one joins", || track().then_some(()));
        thread::sleep(Duration::from_millis(100 + round * 10));
        hooks::HANG.lock().unwrap().retain(|h| *h != rig.dl());
        assert_eq!(finish(&rig, new, std::slice::from_ref(&pieces)).name, "A talk 1-2.mp4");
        // Not even its folder.
        until(5.0, "nothing else", || (rig.files().len() == 1 && folders(&rig.dl()).is_empty()).then_some(()));
    }
}
