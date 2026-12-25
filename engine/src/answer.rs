//! What yt-dlp says about a page, and which of the files in it Swath can load. All of it comes from the open
//! internet: addresses are checked, and words only ever become a name. Rules: docs/SITES.md.
use crate::{http, video};
use percent_encoding::percent_decode_str;
use reqwest::Url;
use serde_json::Value;
use std::borrow::Cow;
use swath_core::{Request, Why, is_site, is_youtube};

/// Lists that are tried, for the same video often lies on several servers.
const LISTS: usize = 4;
/// More than any video has.
const FORMATS: usize = 1000;
const LONGEST: usize = 8_000;
/// Swath can put sound and picture together only in this kind of file.
const MP4: [&str; 3] = ["mp4", "m4a", "m4v"];

/// One of YouTube's addresses, or one that has it inside: links that pass on, archives, players in a frame.
pub fn leads_to_youtube(address: &str) -> bool {
    let mut text = Cow::Borrowed(address);
    // An address in an address in an address
    for _ in 0..3 {
        // Only with something behind it: "?from=youtube.com" is no address.
        let hosts = text.split_inclusive(['/', '\\', '?', '&', '=', '#', ',', ';', '|', '@', ' ']).filter_map(|p| p.strip_suffix(['/', '\\']));
        if hosts.filter_map(|h| h.split(':').next()).any(is_youtube) {
            return true;
        }
        text = Cow::Owned(percent_decode_str(&text).decode_utf8_lossy().into_owned());
    }
    Url::parse(address).is_ok_and(|u| http::youtube(&u))
}

/// What to ask the servers for, the best first. Each stands for the whole video, so the first that works will do.
pub fn videos(page: &str, answer: &[u8]) -> Result<Vec<Request>, Why> {
    let all: Value = serde_json::from_slice(answer).map_err(|_| nonsense())?;
    let mut v = &all;
    // Several videos on one page: the first. The helper is not asked for more.
    for _ in 0..3 {
        if !v.is_object() {
            return Err(Why::NoVideo);
        }
        if [&v["webpage_url"], &v["original_url"], &v["url"]].iter().any(|u| u.as_str().is_some_and(leads_to_youtube))
            || v["extractor_key"].as_str().is_some_and(|k| k.to_ascii_lowercase().contains("youtube"))
        {
            return Err(Why::YouTube);
        }
        match v["_type"].as_str() {
            Some("playlist") => v = &v["entries"][0],
            Some("multi_video") => {
                return Err(Why::Other("This video comes in several parts. Swath can't join those yet.".into()));
            }
            _ => break,
        }
    }
    let formats: Vec<Format> = match v["formats"].as_array() {
        Some(all) => all.iter().take(FORMATS).map(Format).collect(),
        None => vec![Format(v)],
    };
    // One of these is enough: the others are the same video.
    if formats.iter().any(Format::is_youtubes) {
        return Err(Why::YouTube);
    }
    if is_on(&v["_has_drm"]) || formats.iter().any(|f| is_on(&f.0["has_drm"])) {
        return Err(Why::Protected);
    }
    if is_on(&v["is_live"]) || matches!(v["live_status"].as_str(), Some("is_live" | "is_upcoming" | "post_live")) {
        return Err(Why::Other("This is a live video. It can be downloaded once it has ended.".into()));
    }
    let title = v["title"].as_str().map(|t| t.chars().take(200).collect::<String>());
    let request = |f: &Format, url: &str, list: Option<String>| Request {
        url: url.into(),
        referrer: Some(f.header("Referer").filter(|r| http::link(r).is_ok()).unwrap_or(page).into()),
        user_agent: f.header("User-Agent").filter(|a| a.len() < 300 && a.bytes().all(|b| (b' '..127).contains(&b))).map(Into::into),
        cookies: f.cookies(url),
        file_name: title.clone(),
        video: true,
        list,
        page: Some(page.into()),
        ..Request::default()
    };
    let mut found = vec![];
    let mut apart = separate(&formats, seconds(v)).map(|(f, url, list)| (f.plays(), request(f, url, Some(list))));
    found.extend(apart.take_if(|a| a.0).map(|a| a.1));
    let mut lists: Vec<(&Format, &str)> = vec![];
    // The helper puts the best one last.
    for f in formats.iter().rev() {
        if let Some(url) = f.list().filter(|u| lists.iter().all(|l| l.1 != *u)) {
            lists.push((f, url));
        }
    }
    lists.sort_by_key(|l| !l.1.starts_with("https:"));
    found.extend(lists.into_iter().take(LISTS).map(|(f, url)| request(f, url, f.music(url))));
    found.extend(whole(&formats).map(|(f, url)| request(f, url, None)));
    found.extend(apart.map(|a| a.1));
    match found.is_empty() {
        false => Ok(found),
        true if formats.iter().any(|f| f.picture() == Some(true)) => {
            Err(Why::Other("This video has a format that Swath can't save yet.".into()))
        }
        true => Err(Why::NoVideo),
    }
}

pub fn nonsense() -> Why {
    Why::Other("yt-dlp can't read this page. Try again later.".into())
}

/// "maybe" counts as well.
fn is_on(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Bool(false))
}

fn seconds(v: &Value) -> f64 {
    v["duration"].as_f64().filter(|s| (0.0..1e6).contains(s)).unwrap_or(0.0)
}

/// Picture and sound that are a whole file each, as the list that the site does not have. With the first of the
/// files and its address.
fn separate<'a, 'f>(all: &'f [Format<'a>], seconds: f64) -> Option<(&'f Format<'a>, &'a str, String)> {
    let mp4 = |f: &&Format| f.ending().is_some_and(|e| MP4.contains(&e)) && f.whole().is_some();
    let mut pictures: Vec<_> = all.iter().filter(mp4).filter(|f| f.is(true, false)).collect();
    if pictures.iter().any(|f| f.plays()) {
        pictures.retain(|f| f.plays());
    }
    let sound = all.iter().filter(mp4).rfind(|f| f.is(false, true))?;
    let file = |f: &Format, kind: &str| {
        let bits = f.number("filesize").filter(|_| seconds > 0.0).map(|s| s * 8.0 / seconds).or(f.number("tbr").map(|b| b * 1000.0));
        let named = ["width", "height", "fps"].iter().zip(["width", "height", "frameRate"]);
        let sides: String = named.filter_map(|(from, to)| Some(format!(r#" {to}="{}""#, f.number(from)?))).collect();
        // The parser makes sure that no sign in it could end the text around it.
        let url = f.whole().and_then(|u| http::link(u).ok()).map(String::from).unwrap_or_default().replace('&', "&amp;");
        format!(
            r#"<AdaptationSet mimeType="{kind}/mp4"><Representation bandwidth="{:.0}"{sides}><BaseURL>{url}</BaseURL></Representation></AdaptationSet>"#,
            bits.unwrap_or(0.0)
        )
    };
    let first = *pictures.last()?;
    let sets: String = pictures.iter().map(|f| file(f, "video")).chain([file(sound, "audio")]).collect();
    let list = format!(r#"<MPD type="static" mediaPresentationDuration="PT{seconds}S"><Period>{sets}</Period></MPD>"#);
    Some((first, first.whole()?, list))
}

/// The best file that is the whole video by itself, or the whole sound where there is no picture.
fn whole<'a, 'f>(all: &'f [Format<'a>]) -> Option<(&'f Format<'a>, &'a str)> {
    let none = |has: fn(&Format<'a>) -> Option<bool>| all.iter().all(|f| has(f) != Some(true));
    let (no_picture, no_sound) = (none(Format::picture), none(Format::sound));
    let fits = |f: &&Format| (no_picture || f.picture() != Some(false)) && (no_sound || f.sound() != Some(false));
    let good = || all.iter().rev().filter(fits).filter(|f| f.ending().is_some_and(video::is_media));
    let mut files = good().filter(|f| f.ending().is_some_and(|e| MP4.contains(&e))).chain(good());
    files.find_map(|f| Some((f, f.whole()?)))
}

/// One of the files or lists that a video can come from.
struct Format<'a>(&'a Value);

impl<'a> Format<'a> {
    fn text(&self, name: &str) -> Option<&'a str> {
        self.0[name].as_str()
    }

    fn number(&self, name: &str) -> Option<f64> {
        self.0[name].as_f64().filter(|n| (1.0..1e12).contains(n))
    }

    fn header(&self, name: &str) -> Option<&'a str> {
        self.0["http_headers"][name].as_str()
    }

    fn address(&self, name: &str) -> Option<&'a str> {
        self.text(name).filter(|u| u.len() <= LONGEST && http::link(u).is_ok())
    }

    fn ending(&self) -> Option<&'a str> {
        self.text("ext")
    }

    /// None: the site does not tell.
    fn picture(&self) -> Option<bool> {
        self.text("vcodec").map(|c| c != "none")
    }

    fn sound(&self) -> Option<bool> {
        self.text("acodec").map(|c| c != "none")
    }

    /// The other kinds of picture go into MP4 too, but many players show nothing then.
    fn plays(&self) -> bool {
        self.text("vcodec").is_some_and(|c| ["avc", "hvc", "hev"].iter().any(|k| c.starts_with(k)))
    }

    fn is(&self, picture: bool, sound: bool) -> bool {
        (self.picture(), self.sound()) == (Some(picture), Some(sound))
    }

    fn whole(&self) -> Option<&'a str> {
        let file = matches!(self.text("protocol"), None | Some("http" | "https")) && !is_on(&self.0["fragments"]);
        self.address("url").filter(|_| file)
    }

    fn list(&self) -> Option<&'a str> {
        match self.text("protocol")? {
            "m3u8" | "m3u8_native" => self.address("manifest_url").or(self.address("url")),
            "http_dash_segments" => self.address("manifest_url"),
            _ => None,
        }
    }

    /// A list of nothing but pieces does not say that they are only sound, so one around it has to.
    fn music(&self, url: &str) -> Option<String> {
        let alone = self.picture() == Some(false) && self.address("manifest_url").is_none();
        let url = http::link(url).ok().filter(|_| alone)?;
        let bits = self.number("tbr").unwrap_or(0.0) * 1000.0;
        Some(format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH={bits:.0},CODECS=\"mp4a.40.2\"\n{url}\n"))
    }

    fn is_youtubes(&self) -> bool {
        let is = |u: &Value| u.as_str().and_then(|u| Url::parse(u).ok()).is_some_and(|u| http::youtube(&u));
        ["url", "manifest_url", "fragment_base_url"].iter().any(|n| is(&self.0[n])) || is(&self.0["http_headers"]["Referer"])
    }

    /// What the site wants to see again with this address. These are its answer to the helper, which has no
    /// cookies of the person.
    fn cookies(&self, url: &str) -> Option<String> {
        let url = http::link(url).ok()?;
        let mut all: Vec<(&str, bool)> = vec![];
        for part in self.text("cookies")?.split("; ") {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            match name.to_ascii_lowercase().as_str() {
                "domain" => all.last_mut()?.1 = is_site(url.host_str()?, value.trim_start_matches('.')),
                "path" | "expires" | "secure" | "discard" | "version" | "httponly" | "samesite" | "max-age" => {}
                _ => all.push((part, false)),
            }
        }
        let ours: Vec<&str> = all.into_iter().filter(|c| c.1).map(|c| c.0).collect();
        (!ours.is_empty()).then(|| ours.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PAGE: &str = "https://a.org/watch/1";

    fn read(v: Value) -> Result<Vec<Request>, Why> {
        videos(PAGE, v.to_string().as_bytes())
    }

    fn urls(v: Value) -> Vec<String> {
        read(v).unwrap().into_iter().map(|r| r.url).collect()
    }

    /// As in the answers of real sites: the best one last.
    fn picture(id: &str, height: u32, codec: &str, ext: &str) -> Value {
        json!({"url": format!("https://cdn.org/{id}.{ext}?a=1&b=2"), "protocol": "https", "ext": ext, "vcodec": codec, "acodec": "none", "height": height, "width": height * 2, "tbr": 1000.5, "fps": 25})
    }

    fn sound(id: &str, ext: &str) -> Value {
        json!({"url": format!("https://cdn.org/{id}.{ext}"), "protocol": "https", "ext": ext, "vcodec": "none", "acodec": "mp4a.40.2", "tbr": 128, "filesize": 1_000_000})
    }

    #[test]
    fn picture_and_sound_apart_come_first() {
        let v = json!({"title": "A <talk>", "duration": 80.5, "webpage_url": PAGE, "formats": [
            sound("low", "m4a"), sound("high", "m4a"), sound("best", "webm"),
            picture("small", 360, "avc1.4d401e", "mp4"), picture("large", 1080, "avc1.640028", "mp4"),
            picture("new", 2160, "av01.0.12M.08", "mp4"), picture("web", 2160, "vp9", "webm"),
            {"url": "https://cdn.org/hd/index.m3u8", "manifest_url": "https://cdn.org/all.m3u8", "protocol": "m3u8_native", "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a"},
            {"url": "https://cdn.org/both.mp4", "protocol": "https", "ext": "mp4"},
        ]});
        let all = read(v).unwrap();
        assert_eq!(all.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), ["https://cdn.org/large.mp4?a=1&b=2", "https://cdn.org/all.m3u8", "https://cdn.org/both.mp4"]);
        assert!(all.iter().all(|r| r.video && r.browser.is_none() && r.page.as_deref() == Some(PAGE) && r.file_name.as_deref() == Some("A <talk>") && r.referrer.as_deref() == Some(PAGE)));
        assert!(all[1..].iter().all(|r| r.list.is_none()));
        let list = swath_media::qualities(&all[0].url, all[0].list.as_ref().unwrap().as_bytes()).unwrap();
        assert_eq!(list.iter().map(|q| q.label.as_str()).collect::<Vec<_>>(), ["1080p", "360p", "Sound only"]);
        assert_eq!(list[2].bits_per_second, Some(99_379));
        let swath_media::Track::Pieces(p) = &list[0].tracks[0] else { panic!() };
        assert_eq!((p.list[0].url.as_str(), p.seconds), ("https://cdn.org/large.mp4?a=1&b=2", 80.5));
        let swath_media::Track::Pieces(p) = &list[0].tracks[1] else { panic!() };
        assert_eq!(p.list[0].url, "https://cdn.org/high.m4a");
    }

    #[test]
    fn only_a_newer_format_is_better_than_nothing() {
        let v = json!({"formats": [sound("s", "m4a"), picture("p", 720, "av01.0.12M.08", "mp4")]});
        assert_eq!(urls(v), ["https://cdn.org/p.mp4?a=1&b=2"]);
        let both = json!({"url": "https://cdn.org/hd.mp4", "protocol": "https", "ext": "mp4"});
        let v = json!({"formats": [sound("s", "m4a"), both, picture("p", 720, "vp09.00.21.08", "mp4")]});
        assert_eq!(urls(v), ["https://cdn.org/hd.mp4", "https://cdn.org/p.mp4?a=1&b=2"], "as on Facebook");
        let web = json!({"formats": [picture("web", 720, "vp9", "webm")]});
        assert_eq!(urls(web), ["https://cdn.org/web.webm?a=1&b=2"], "a silent film");
        let apart = json!({"formats": [sound("s", "webm"), picture("web", 720, "vp9", "webm")]});
        assert!(matches!(read(apart), Err(Why::Other(w)) if w.contains("format")));
    }

    #[test]
    fn lists_from_several_servers() {
        let list = |server: &str, n: u32| json!({"url": format!("{server}/{n}.m3u8"), "manifest_url": format!("{server}/all.m3u8"), "protocol": "m3u8_native", "vcodec": "avc1", "ext": "mp4"});
        let formats: Vec<_> = (0..12).map(|n| list(&format!("http{}://cdn{}.org", if n % 2 == 0 { "" } else { "s" }, n / 2), n)).chain([list("https://cdn9.org", 1), list("https://cdn9.org", 2)]).collect();
        assert_eq!(urls(json!({"formats": formats})), ["https://cdn9.org/all.m3u8", "https://cdn5.org/all.m3u8", "https://cdn4.org/all.m3u8", "https://cdn3.org/all.m3u8"]);
        // A list without one above it, as for music
        let one = read(json!({"formats": [{"url": "https://a.org/x.m3u8", "protocol": "m3u8", "vcodec": "none", "acodec": "mp4a", "ext": "m4a"}]})).unwrap();
        let q = swath_media::qualities(&one[0].url, one[0].list.as_ref().unwrap().as_bytes()).unwrap();
        assert_eq!((q.len(), q[0].sound_only, &q[0].tracks[..]), (1, true, &[swath_media::Track::Playlist("https://a.org/x.m3u8".into())][..]));
        let dash = json!({"formats": [{"url": "https://a.org/x", "manifest_url": "https://a.org/x.mpd", "protocol": "http_dash_segments", "vcodec": "avc1", "ext": "mp4", "fragments": [{"path": "1"}]}]});
        assert_eq!(urls(dash), ["https://a.org/x.mpd"]);
    }

    #[test]
    fn the_best_whole_file() {
        let file = |name: &str, ext: &str| json!({"url": format!("https://a.org/{name}.{ext}"), "protocol": "https", "ext": ext});
        assert_eq!(urls(json!({"formats": [file("small", "mp4"), file("large", "mp4"), file("odd", "ogv")]})), ["https://a.org/large.mp4"]);
        assert_eq!(urls(json!({"formats": [file("small", "webm"), file("large", "webm"), file("board", "mhtml")]})), ["https://a.org/large.webm"]);
        assert_eq!(urls(json!({"formats": [sound("a", "mp3"), sound("b", "mp3")]})), ["https://cdn.org/b.mp3"]);
        // An answer without a list of formats
        assert_eq!(urls(json!({"url": "https://a.org/x.mp4", "ext": "mp4"})), ["https://a.org/x.mp4"]);
        assert_eq!(urls(json!({"_type": "playlist", "entries": [{"formats": [file("first", "mp4")]}, {"formats": [file("second", "mp4")]}]})), ["https://a.org/first.mp4"]);
    }

    #[test]
    fn youtube_in_every_disguise() {
        for page in [
            "https://www.youtube.com/watch?v=a",
            "https://YOUTU.BE/a",
            "https://music.youtube.com/playlist?list=a",
            "https://www.youtube.com:443/shorts/a",
            "https://me@www.youtube.com/a",
            "https://web.archive.org/web/2016/https://www.youtube.com/watch?v=a",
            "https://www.google.com/url?q=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3Da",
            "https://a.org/?to=https%253A%252F%252Fyoutu.be%252Fa",
            "https://youtube.googleapis.com/v/a",
            "https://www.youtube-nocookie.com/embed/a",
            "https://mirror.org/latest_version?id=a&itag=22",
        ] {
            assert!(leads_to_youtube(page), "{page}");
        }
        for page in ["https://vimeo.com/1", "https://a.org/why-youtube.com-is-slow", "https://a.org/?from=youtube.com", "https://notyoutube.com/a", ""] {
            assert!(!leads_to_youtube(page), "{page}");
        }
        let good = || json!({"url": "https://a.org/x.mp4", "protocol": "https", "ext": "mp4"});
        for (what, v) in [
            ("page", json!({"webpage_url": "https://www.youtube.com/watch?v=a", "formats": [good()]})),
            ("first page", json!({"original_url": "https://youtu.be/a", "formats": [good()]})),
            ("part", json!({"extractor_key": "YoutubeTab", "formats": [good()]})),
            ("archive", json!({"extractor_key": "YoutubeWebArchive", "formats": [good()]})),
            ("in a list", json!({"_type": "playlist", "entries": [{"webpage_url": "https://youtu.be/a", "formats": [good()]}]})),
            ("one of the files", json!({"formats": [good(), {"url": "https://rr1---sn-a.googlevideo.com/videoplayback?itag=22", "ext": "mp4"}]})),
            ("a list of files", json!({"formats": [good(), {"url": "https://a.org/1", "manifest_url": "https://manifest.googlevideo.com/api/manifest/hls_variant/a", "protocol": "m3u8", "ext": "mp4"}]})),
            ("a mirror", json!({"formats": [{"url": "https://mirror.org/videoplayback?itag=22&host=x", "ext": "mp4"}]})),
            ("its player", json!({"formats": [{"url": "https://a.org/x.mp4", "ext": "mp4", "http_headers": {"Referer": "https://www.youtube.com/"}}]})),
        ] {
            assert_eq!(read(v).err(), Some(Why::YouTube), "{what}");
        }
        // Only words about it
        assert!(read(json!({"title": "youtube.com/", "description": "https://www.youtube.com/watch?v=a", "formats": [good()]})).is_ok());
    }

    #[test]
    fn protected_and_live() {
        let with = |name: &str, value: Value| {
            let mut v = json!({"formats": [{"url": "https://a.org/x.mp4", "ext": "mp4"}]});
            v[name] = value;
            read(v).err()
        };
        assert_eq!(with("_has_drm", json!(null)), None);
        assert_eq!(with("_has_drm", json!(false)), None);
        assert_eq!(with("_has_drm", json!(true)), Some(Why::Protected));
        for drm in [json!(true), json!("maybe")] {
            let v = json!({"formats": [{"url": "https://a.org/x.mp4", "ext": "mp4"}, {"url": "https://a.org/y.mp4", "ext": "mp4", "has_drm": drm}]});
            assert_eq!(read(v).err(), Some(Why::Protected));
        }
        for live in [with("is_live", json!(true)), with("live_status", json!("is_upcoming"))] {
            assert!(matches!(live, Some(Why::Other(w)) if w.contains("live video")));
        }
    }

    #[test]
    fn nonsense_is_no_video() {
        for text in ["", "<html>", "{", "\u{0}", &"[".repeat(100_000)] {
            assert_eq!(videos(PAGE, text.as_bytes()).err(), Some(nonsense()));
        }
        let deep = json!({"_type": "playlist", "entries": [{"_type": "playlist", "entries": [{"_type": "playlist", "entries": [{"_type": "playlist"}]}]}]});
        for v in [json!(null), json!([]), json!("x"), json!({}), json!({"formats": 7}), json!({"formats": [1, null, "x", {}]}), json!({"_type": "playlist"}), json!({"_type": "playlist", "entries": []}), deep] {
            assert_eq!(read(v.clone()).err(), Some(Why::NoVideo), "{v}");
        }
        for url in ["file:///C:/x.mp4", "ftp://a.org/x.mp4", "javascript:1", "data:video/mp4;base64,AA", "--exec", "x.mp4", &format!("https://a.org/{}.mp4", "x".repeat(LONGEST))] {
            assert_eq!(read(json!({"formats": [{"url": url, "manifest_url": url, "protocol": "https", "ext": "mp4"}]})).err(), Some(Why::NoVideo), "{url}");
            assert_eq!(read(json!({"formats": [{"url": url, "manifest_url": url, "protocol": "m3u8", "ext": "mp4"}]})).err(), Some(Why::NoVideo), "{url}");
        }
    }

    /// What goes into the list that we write cannot change it.
    #[test]
    fn no_way_out_of_the_list() {
        let mut p = picture("p", 720, "avc1", "mp4");
        p["url"] = json!("https://a.org/\"/><ContentProtection/>&lt;.mp4?a='b'&c=<d>#\"<e>");
        p["fps"] = json!("25\" x=\"");
        let all = read(json!({"duration": 1e300, "formats": [sound("s", "m4a"), p]})).unwrap();
        let q = swath_media::qualities(&all[0].url, all[0].list.as_ref().unwrap().as_bytes()).unwrap();
        assert_eq!(q.iter().map(|q| q.label.as_str()).collect::<Vec<_>>(), ["720p", "Sound only"]);
    }

    #[test]
    fn headers_and_cookies_of_the_site() {
        let with = |more: Value| {
            let mut f = json!({"url": "https://v1.cdn.org/x.mp4", "ext": "mp4"});
            f.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            read(json!({"formats": [f]})).unwrap().remove(0)
        };
        let r = with(json!({"http_headers": {"Referer": "https://player.org/", "User-Agent": "Mozilla/5.0 X"}, "cookies": "a=1; Domain=.cdn.org; Path=/; Secure; Expires=1800810850; b=\"2\"; Domain=v1.cdn.org; Path=/; c=3; Domain=other.org; d=4"}));
        assert_eq!((r.referrer.as_deref(), r.user_agent.as_deref(), r.cookies.as_deref()), (Some("https://player.org/"), Some("Mozilla/5.0 X"), Some("a=1; b=\"2\"")));
        let r = with(json!({"http_headers": {"Referer": "file:///c", "User-Agent": "a\r\nHost: b"}, "cookies": "Domain=x"}));
        assert_eq!((r.referrer.as_deref(), r.user_agent, r.cookies), (Some(PAGE), None, None));
    }
}
