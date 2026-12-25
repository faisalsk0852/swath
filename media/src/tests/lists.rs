use crate::{Error, Piece, Pieces, Quality, Track, mark::Mark, pieces, qualities};

const URL: &str = "https://example.com/video/7/list?token=a%2Fb";

fn piece(url: &str, range: Option<(u64, u64)>) -> Piece {
    Piece { url: url.into(), range }
}

fn labels(q: &[Quality]) -> Vec<&str> {
    q.iter().map(|q| q.label.as_str()).collect()
}

fn playlists(q: &Quality) -> Vec<&str> {
    q.tracks.iter().map(|t| if let Track::Playlist(u) = t { u.as_str() } else { panic!("{t:?}") }).collect()
}

fn lists(q: &Quality) -> Vec<&Pieces> {
    q.tracks.iter().map(|t| if let Track::Pieces(p) = t { p } else { panic!("{t:?}") }).collect()
}

fn urls(p: &Pieces) -> Vec<&str> {
    p.list.iter().map(|p| p.url.strip_prefix("https://example.com/video/7/").unwrap_or(&p.url)).collect()
}

const MASTER: &str = r#"#EXTM3U
#EXT-X-VERSION:6
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="Deutsch, Kommentar",LANGUAGE="de",URI="a/de.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="English",DEFAULT=YES,URI="a/en.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="dolby",NAME="English",DEFAULT=YES,URI="a/en-ac3.m3u8"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="s",NAME="English",URI="s/en.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720,FRAME-RATE=25.000,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="aac"
720.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5200000,AVERAGE-BANDWIDTH=4800000,RESOLUTION=1920x1080,CODECS="avc1.640028,mp4a.40.2",AUDIO="aac"

/hd/1080.m3u8?x=1
#EXT-X-STREAM-INF:BANDWIDTH=9000000,RESOLUTION=1920x1080,CODECS="avc1.640028,ec-3",AUDIO="dolby"
1080-dolby.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080,CODECS="hvc1.1.6.L120.90,mp4a.40.2",AUDIO="aac"
1080-small.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=9900000,RESOLUTION=3840x2160,CODECS="av01.0.12M.08,mp4a.40.2",AUDIO="aac"
2160.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,FRAME-RATE=50,CODECS="avc1.4d4020,mp4a.40.2",AUDIO="aac"
https://cdn.example.net/720p50.m3u8
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=100000,RESOLUTION=1920x1080,URI="i.m3u8"
"#;

#[test]
fn hls_master() {
    for text in [MASTER.to_string(), format!("\u{feff}{}", MASTER.replace('\n', "\r\n"))] {
        let q = qualities(URL, text.as_bytes()).unwrap();
        assert_eq!(labels(&q), ["1080p", "720p50", "720p25", "Sound only"]);
        assert_eq!(playlists(&q[0]), ["https://example.com/hd/1080.m3u8?x=1", "https://example.com/video/7/a/en.m3u8"]);
        assert_eq!(q[0].bits_per_second, Some(4_800_000));
        assert_eq!(playlists(&q[1])[0], "https://cdn.example.net/720p50.m3u8");
        assert_eq!(playlists(&q[3]), ["https://example.com/video/7/a/en.m3u8"]);
        assert!(q[3].sound_only && !q[0].sound_only);
    }
}

#[test]
fn hls_sound_only_without_a_sound_track() {
    let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360\nb.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=360x640\na.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1080x1920\nc.m3u8";
    let q = qualities(URL, text.as_bytes()).unwrap();
    assert_eq!(labels(&q), ["1080p", "360p", "Sound only"]);
    assert_eq!((playlists(&q[2]), q[2].bits_per_second), (vec!["https://example.com/video/7/a.m3u8"], Some(300_000)));

    let with = format!("{text}\n#EXT-X-STREAM-INF:BANDWIDTH=64000,CODECS=\"mp4a.40.5\"\nsound.m3u8");
    let q = qualities(URL, with.as_bytes()).unwrap();
    assert_eq!(playlists(&q[2]), ["https://example.com/video/7/sound.m3u8"]);

    let silent = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.4d401f\"\nb.m3u8";
    assert_eq!(labels(&qualities(URL, silent.as_bytes()).unwrap()), ["0.9 Mbps"]);
}

#[test]
fn hls_pieces() {
    let text = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"800@0\"\n#EXTINF:6.0,\n#EXT-X-BYTERANGE:1000@800\nall.mp4\n#EXTINF:6,Title, with comma\n#EXT-X-BYTERANGE:500\nall.mp4\n#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"800@0\"\n#EXTINF:2.5,\n../b.m4s?x\n#EXT-X-GAP\n#EXTINF:6,\nmissing.m4s\n#EXT-X-ENDLIST\n";
    for text in [text.to_string(), text.replace('\n', "\r\n")] {
        let p = pieces(URL, text.as_bytes()).unwrap();
        assert_eq!(p.seconds, 14.5);
        let at = |name: &str| format!("https://example.com/video/{name}");
        assert_eq!(p.list, [
            piece(&at("7/init.mp4"), Some((0, 800))),
            piece(&at("7/all.mp4"), Some((800, 1800))),
            piece(&at("7/all.mp4"), Some((1800, 2300))),
            piece(&at("b.m4s?x"), None),
        ]);
        let q = qualities(URL, text.as_bytes()).unwrap();
        assert_eq!((labels(&q), lists(&q[0])), (vec!["Original"], vec![&p]));
    }
    let sound = qualities(URL, b"#EXTM3U\n#EXTINF:6,\n1.aac?a\n#EXTINF:6,\n2.aac\n#EXT-X-ENDLIST").unwrap();
    assert!(sound.len() == 1 && sound[0].sound_only);
}

#[test]
fn hls_refusals() {
    let list = |extra: &str| pieces(URL, format!("#EXTM3U\n{extra}\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST").as_bytes());
    assert!(list("#EXT-X-KEY:METHOD=NONE").is_ok());
    for key in ["METHOD=AES-128,URI=\"k\"", "METHOD=SAMPLE-AES,URI=\"skd://x\"", "URI=\"METHOD=NONE\""] {
        assert!(matches!(list(&format!("#EXT-X-KEY:{key}")), Err(Error::Protected)), "{key}");
        let master = format!("{MASTER}#EXT-X-SESSION-KEY:{key}");
        assert!(matches!(qualities(URL, master.as_bytes()), Err(Error::Protected)));
    }
    let odd = ["#EXT-X-KEY", "#ext-x-key:method=aes-128", "\u{200b}#EXT-X-KEY:METHOD=AES-128", "#EXT-X-KEY:METHOD=NONE,METHOD=AES-128", "#x\r#EXT-X-KEY:METHOD=AES-128", "#EXT-X-FAXS-CM:x"];
    for key in odd {
        assert!(matches!(list(key), Err(Error::Protected)), "{key}");
    }
    // Protection comes first, also in a live list and further down.
    let live = b"#EXTM3U\n#EXTINF:6,\na.ts\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:6,\nb.ts\n";
    assert!(matches!(pieces(URL, live), Err(Error::Protected)));
    assert!(matches!(pieces(URL, b"#EXTM3U\n#EXTINF:6,\na.ts\n"), Err(Error::Live)));
    assert!(matches!(qualities(URL, b"#EXTM3U\n#EXTINF:6,\na.ts\n"), Err(Error::Live)));

    let two_headers = "#EXT-X-MAP:URI=\"a\"\n#EXTINF:6,\n1.m4s\n#EXT-X-MAP:URI=\"b\"";
    assert!(matches!(list(two_headers), Err(Error::Unsupported(_))));
    let only_av1 = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,RESOLUTION=2x2,CODECS=\"av01.0.12M.08,opus\"\na\n";
    assert!(matches!(qualities(URL, only_av1.as_bytes()), Err(Error::Unsupported(_))));
    for text in ["", "<html>", "#EXTM3U", "#EXTM3U\n#EXT-X-ENDLIST", "\u{0}\u{1}"] {
        assert!(matches!(qualities(URL, text.as_bytes()), Err(Error::NotMedia | Error::Live)), "{text}");
        assert!(matches!(pieces(URL, text.as_bytes()), Err(Error::NotMedia | Error::Live)), "{text}");
    }
    assert!(matches!(pieces(URL, MASTER.as_bytes()), Err(Error::NotMedia)));
    assert!(matches!(qualities("no address", MASTER.as_bytes()), Err(Error::NotMedia)));
}

fn mpd(body: &str) -> String {
    format!(r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" xmlns:cenc="urn:mpeg:cenc:2013" type="static" mediaPresentationDuration="PT0H1M0.5S"><Period>{body}</Period></MPD>"#)
}

fn sets(video: &str, sound: &str) -> String {
    mpd(&format!(r#"<AdaptationSet contentType="video" mimeType="video/mp4"><Representation id="v 1" bandwidth="4000000" width="1920" height="1080" codecs="avc1.640028" frameRate="30000/1001">{video}</Representation></AdaptationSet>
        <AdaptationSet mimeType="audio/mp4" lang="en"><Representation id="a1" bandwidth="128000" codecs="mp4a.40.2">{sound}</Representation></AdaptationSet>"#))
}

#[test]
fn dash_templates() {
    let template = r#"<SegmentTemplate timescale="1000" duration="20000" startNumber="5" initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/$Number%03d$-$Bandwidth$$$.m4s"/>"#;
    let text = mpd(&format!(
        r#"<AdaptationSet mimeType="video/mp4">{template}<Representation id="hd" bandwidth="4000000" width="1920" height="1080" codecs="avc1.640028"/>
        <Representation id="hd2" bandwidth="3000000" width="1920" height="1080" codecs="hvc1.1.6.L120"/><Representation id="sd" bandwidth="1000000" width="640" height="360" codecs="avc1.4d401f"/></AdaptationSet>
        <AdaptationSet mimeType="video/webm"><Representation id="w" bandwidth="1" width="3840" height="2160" codecs="vp09.00.10.08">{template}</Representation></AdaptationSet>
        <AdaptationSet mimeType="audio/mp4" lang="de"><Role schemeIdUri="urn:mpeg:dash:role:2011" value="dub"/><Representation id="de" bandwidth="96000" codecs="mp4a.40.2">{template}</Representation></AdaptationSet>
        <AdaptationSet mimeType="audio/mp4" lang="en"><Role schemeIdUri="urn:mpeg:dash:role:2011" value="main"/>{template}<Representation id="lo" bandwidth="64000" codecs="mp4a.40.5"/><Representation id="hi" bandwidth="128000" codecs="mp4a.40.2"/></AdaptationSet>
        <AdaptationSet mimeType="text/vtt"><Representation id="t" bandwidth="1"><BaseURL>t.vtt</BaseURL></Representation></AdaptationSet>"#
    ));
    let q = qualities(URL, text.as_bytes()).unwrap();
    assert_eq!(labels(&q), ["1080p", "360p", "Sound only"]);
    assert_eq!(q[0].bits_per_second, Some(4_128_000));
    let tracks = lists(&q[0]);
    assert_eq!(tracks[0].seconds, 60.5);
    assert_eq!(urls(tracks[0]), ["hd/init.mp4", "hd/005-4000000$.m4s", "hd/006-4000000$.m4s", "hd/007-4000000$.m4s", "hd/008-4000000$.m4s"]);
    assert_eq!(urls(tracks[1])[1], "hi/005-128000$.m4s");
    assert_eq!(lists(&q[2]), [tracks[1]]);
    assert_eq!(q[2].bits_per_second, Some(128_000));
}

#[test]
fn dash_timeline() {
    let video = r#"<SegmentTemplate timescale="10" presentationTimeOffset="100" initialization="i.mp4" media="$Time%05d$.m4s"><SegmentTimeline><S t="100" d="50" r="1"/><S d="20"/><S t="300" d="200" r="-1"/></SegmentTimeline></SegmentTemplate>"#;
    let sound = r#"<SegmentTemplate media="a$Number$.m4s"><SegmentTimeline><S d="30" r="1"/></SegmentTimeline></SegmentTemplate>"#;
    let q = qualities(URL, sets(video, sound).as_bytes()).unwrap();
    let tracks = lists(&q[0]);
    assert_eq!(urls(tracks[0]), ["i.mp4", "00100.m4s", "00150.m4s", "00200.m4s", "00300.m4s", "00500.m4s", "00700.m4s"]);
    assert_eq!(tracks[0].seconds, 72.0);
    assert_eq!(urls(tracks[1]), ["a1.m4s", "a2.m4s"]);
}

#[test]
fn dash_lists_and_whole_files() {
    let video = r#"<BaseURL>v/</BaseURL><SegmentList duration="10"><Initialization sourceURL="all.mp4" range="0-799"/><SegmentURL media="all.mp4" mediaRange="800-1799"/><SegmentURL media="b.mp4?x=1&amp;y=2"/></SegmentList>"#;
    let sound = r#"<BaseURL> https://cdn.example.net/a.mp4 </BaseURL><SegmentBase indexRange="800-900"><Initialization range="0-799"/></SegmentBase>"#;
    let text = sets(video, sound).replace("<Period>", "<BaseURL>/files/</BaseURL><Period><BaseURL>p1/</BaseURL>");
    let q = qualities(URL, text.as_bytes()).unwrap();
    let tracks = lists(&q[0]);
    let at = "https://example.com/files/p1/v/";
    assert_eq!(tracks[0].list, [
        piece(&format!("{at}all.mp4"), Some((0, 800))),
        piece(&format!("{at}all.mp4"), Some((800, 1800))),
        piece(&format!("{at}b.mp4?x=1&y=2"), None),
    ]);
    assert_eq!(tracks[1].list, [piece("https://cdn.example.net/a.mp4", None)]);
    assert_eq!(tracks[1].seconds, 60.5);

    // Nothing but an address, with picture and sound in one file.
    let one = mpd(r#"<AdaptationSet><Representation mimeType="video/mp4" codecs="avc1.4d401f, mp4a.40.2" height="720" width="1280" bandwidth="9"><BaseURL>a.mp4</BaseURL></Representation></AdaptationSet>"#);
    let q = qualities(URL, one.as_bytes()).unwrap();
    assert_eq!(labels(&q), ["720p", "Sound only"]);
    assert_eq!(urls(lists(&q[0])[0]), ["a.mp4"]);
    assert_eq!(q[0].tracks, q[1].tracks);
}

#[test]
fn dash_refusals() {
    let good = sets("<BaseURL>v.mp4</BaseURL>", "<BaseURL>a.mp4</BaseURL>");
    assert!(qualities(URL, good.as_bytes()).is_ok());
    let get = |text: String| qualities(URL, text.as_bytes());
    let live = good.replace("static", "dynamic");
    assert!(matches!(get(live.clone()), Err(Error::Live)));
    let locked = live.replace("<BaseURL>v", r#"<cenc:ContentProtection value="cenc"/><BaseURL>v"#);
    assert!(matches!(get(locked), Err(Error::Protected)));
    assert!(matches!(get(good.replace("</MPD>", "<Period/></MPD>")), Err(Error::Unsupported(_))));
    assert!(matches!(get(good.replace("mp4a.40.2", "ec-3")), Err(Error::Unsupported(_))));
    assert!(matches!(get(good.replace("mp4a.40.2", "opus").replace("avc1.640028", "vp9")), Err(Error::Unsupported(_))));
    assert!(matches!(get(mpd("")), Err(Error::Unsupported(_))));
    assert!(matches!(get(good.replace("</Period>", "")), Err(Error::NotMedia)));
    let bomb = r#"<!DOCTYPE a [<!ENTITY b "xxxxxxxxxx"><!ENTITY c "&b;&b;&b;&b;">]><MPD>&c;</MPD>"#;
    assert!(matches!(get(bomb.into()), Err(Error::NotMedia)));
}

/// Small lists that ask for a lot, and long ones.
#[test]
fn lists_that_ask_for_too_much() {
    let template = |attributes: &str, inside: &str| {
        let t = format!(r#"<SegmentTemplate media="$Number$.m4s" {attributes}>{inside}</SegmentTemplate>"#);
        qualities(URL, sets(&t, "<BaseURL>a.mp4</BaseURL>").as_bytes())
    };
    for r in [
        template(r#"timescale="4000000000" duration="1""#, ""),
        template(r#"duration="1" endNumber="18446744073709551615" startNumber="0""#, ""),
        template("", r#"<SegmentTimeline><S d="1" r="9223372036854775807"/></SegmentTimeline>"#),
        template(r#"timescale="18446744073709551615""#, r#"<SegmentTimeline><S t="1" d="1" r="-1"/></SegmentTimeline>"#),
    ] {
        assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
    }
    assert!(matches!(template("", r#"<SegmentTimeline><S d="0" r="5"/></SegmentTimeline>"#), Err(Error::NotMedia)));
    let wide = template("", "").map(|_| sets(r#"<SegmentTemplate media="$Number%0999999999d$"/>"#, ""));
    assert!(qualities(URL, wide.unwrap().as_bytes()).is_err());

    let many = format!("#EXTM3U\n{}#EXT-X-ENDLIST", "#EXTINF:1,\na\n".repeat(200_001));
    assert!(matches!(pieces(URL, many.as_bytes()), Err(Error::Unsupported(_))));
    let far = "#EXTM3U\n#EXTINF:nan,\n#EXT-X-BYTERANGE:18446744073709551615@5\na\n#EXT-X-ENDLIST";
    assert!(matches!(pieces(URL, far.as_bytes()), Err(Error::NotMedia)));
    let long = format!("#EXTM3U\n#EXTINF:1,\n{}\n#EXT-X-ENDLIST", "a".repeat(1 << 20));
    assert!(matches!(pieces(URL, long.as_bytes()), Err(Error::NotMedia)));
    assert!(qualities(URL, &vec![b'#'; (32 << 20) + 1]).is_err());
    // Neither deep nesting nor a crowd of sizes takes long.
    assert!(qualities(URL, "<a>".repeat(1 << 20).as_bytes()).is_err());
    let crowd: String = (1..50_000).map(|n| format!(r#"<Representation id="{n}" width="{n}" height="{n}" bandwidth="1" codecs="avc1"/>"#)).collect();
    let crowd = mpd(&format!(r#"<AdaptationSet mimeType="video/mp4"><SegmentTemplate media="$RepresentationID$/$Number$" timescale="1000" duration="1"/>{crowd}</AdaptationSet>"#));
    let started = std::time::Instant::now();
    assert!(qualities(URL, crowd.as_bytes()).unwrap().len() <= 41);
    assert!(started.elapsed().as_secs() < 30);
}

/// Each of these is small, and made memory or time explode.
#[test]
fn lists_that_blow_up() {
    let started = std::time::Instant::now();
    let period = |sets: &str| qualities(URL, mpd(sets).as_bytes());
    let long = "x".repeat(1 << 18);
    let media = "$RepresentationID$".repeat(1 << 14);
    let one = format!(r#"<AdaptationSet mimeType="video/mp4"><Representation id="{long}" codecs="avc1"><SegmentTemplate media="{media}"/></Representation></AdaptationSet>"#);
    assert!(period(&one).is_err());

    let base = format!("https://example.com/{}/", "x".repeat(16000));
    let many = r#"<Representation codecs="avc1"/>"#.repeat(400_000);
    let _ = period(&format!(r#"<BaseURL>{base}</BaseURL><AdaptationSet mimeType="video/mp4">{many}</AdaptationSet>"#));
    let variants = format!("#EXTM3U\n{}", "#EXT-X-STREAM-INF:\na\n".repeat(400_000));
    let _ = qualities(&base, variants.as_bytes());

    let attributes: String = (0..65_000).map(|n| format!(r#" a{n}=">""#)).collect();
    assert!(period(&format!("<AdaptationSet{attributes}/>")).is_err());
    let names = |n: usize| (0..200).map(|k| format!(r#" xmlns:a{n}x{k}="b""#)).collect::<String>();
    let nested: String = (0..2000).map(|n| format!("<a{}>", names(n))).collect();
    assert!(period(&nested).is_err());
    // An address may well have many signs in it, and a comment anything at all.
    let odd = format!("<!-- {} ' -->", "<a b=\"".repeat(1000)) + &sets(&format!("<BaseURL>a?{}</BaseURL>", "a=b&amp;".repeat(1000)), "<BaseURL>a</BaseURL>");
    assert!(qualities(URL, odd.replacen("<?xml version=\"1.0\"?>", "", 1).as_bytes()).is_ok());
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}

#[test]
fn main_picture_before_others() {
    let set = |id: &str, height: u32, bits: u32, more: &str| {
        format!(r#"<AdaptationSet mimeType="video/mp4">{more}<Representation id="{id}" codecs="avc1.4d401f" width="{}" height="{height}" bandwidth="{bits}"><BaseURL>{id}.mp4</BaseURL></Representation></AdaptationSet>"#, height * 2)
    };
    let role = |v: &str| format!(r#"<Role schemeIdUri="urn:mpeg:dash:role:2011" value="{v}"/>"#);
    let main = set("main", 720, 4, &(role("caption") + &role("main")));
    for other in [
        set("sign", 720, 9, &role("sign")),
        set("angle", 1080, 9, &role("alternate")),
        set("tile", 1080, 9, r#"<EssentialProperty schemeIdUri="urn:mpeg:dash:srd:2014" value="0,0,0,1,1,2,2"/>"#),
    ] {
        let q = qualities(URL, mpd(&(other.clone() + &main)).as_bytes()).unwrap();
        assert_eq!((labels(&q), urls(lists(&q[0])[0])), (vec!["720p"], vec!["main.mp4"]), "{other}");
    }
}

#[test]
fn marks_for_the_clock() {
    let text = "#EXTM3U\n#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"i\"\n#EXTINF:6,\n0\n#EXT-X-DISCONTINUITY\n#EXTINF:6,\n1\n#EXTINF:6,\n2\n#EXT-X-DISCONTINUITY\n#EXT-X-GAP\n#EXTINF:6,\n3\n#EXT-X-DISCONTINUITY\n#EXTINF:6,\n4\n#EXT-X-ENDLIST";
    let p = pieces(URL, text.as_bytes()).unwrap();
    assert_eq!(urls(&p), ["i", "0", "1", "2", "4"]);
    assert_eq!(p.marks, [(2, Mark::Part(1).text()), (4, Mark::Part(3).text())]);
    // The first pieces are missing, and other tracks have them.
    let text = "#EXTM3U\n#EXTINF:6,\n#EXT-X-GAP\n0\n#EXTINF:6,\n#EXT-X-GAP\n1\n#EXT-X-DISCONTINUITY\n#EXTINF:6,\n2\n#EXT-X-ENDLIST";
    assert_eq!(pieces(URL, text.as_bytes()).unwrap().marks, [(0, Mark::Part(1).text())]);

    let sound = r#"<SegmentTemplate timescale="48000" presentationTimeOffset="144000" duration="480000" media="$Number$"/>"#;
    let file = r#"<BaseURL>v.mp4</BaseURL><SegmentBase timescale="1000" presentationTimeOffset="1500"/>"#;
    let q = qualities(URL, sets(file, sound).as_bytes()).unwrap();
    assert_eq!(lists(&q[0])[0].marks, [(0, Mark::Zero(15_000_000).text())]);
    assert_eq!(lists(&q[0])[1].marks, [(0, Mark::Zero(30_000_000).text())]);

    for mark in [Mark::Part(u32::MAX), Mark::Zero(i64::MIN), Mark::Zero(0)] {
        assert_eq!((mark.text().len(), Mark::read(mark.text().as_bytes())), (48, Some(mark)));
    }
}

#[test]
fn survives_broken_lists() {
    let timeline = r#"<SegmentTemplate timescale="10" initialization="i" media="$Time$"><SegmentTimeline><S t="1" d="5" r="3"/></SegmentTimeline></SegmentTemplate>"#;
    let mut seed = 7u64;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(0x5851F42D4C957F2D).wrapping_add(0x14057B7EF767814F);
        (seed >> 33) as usize % n
    };
    for good in [MASTER.to_string(), sets(timeline, timeline), "#EXTM3U\n#EXT-X-MAP:URI=\"i\"\n#EXTINF:6,\n#EXT-X-BYTERANGE:5@6\na\n#EXT-X-ENDLIST".into()] {
        for _ in 0..3000 {
            let mut bad = good.clone().into_bytes();
            for _ in 0..1 + random(4) {
                let at = random(bad.len());
                match random(3) {
                    0 => bad[at] = random(256) as u8,
                    1 => drop(bad.drain(at..(at + random(30)).min(bad.len()))),
                    _ => bad.insert(at, b"\"=,$-<>/\n@"[random(10)]),
                }
            }
            let _ = (qualities(URL, &bad), pieces(URL, &bad));
        }
    }
}
