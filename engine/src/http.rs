//! Requests, redirects and what the answers mean.
use crate::{names, os};
use percent_encoding::percent_decode_str;
use reqwest::{
    Client, Response, Url,
    header::{self, HeaderMap, HeaderName, HeaderValue},
    redirect::Policy,
};
use std::{
    error::Error,
    io,
    net::IpAddr,
    time::{Duration, Instant, SystemTime},
};
use swath_core::{Request, Why, is_site, is_youtube};

const CONNECT: Duration = Duration::from_secs(15);
const HEADERS: Duration = Duration::from_secs(30);
/// Longer waits would overflow clocks, and nobody waits for them.
const LONGEST_WAIT: u64 = 24 * 3600;
/// An answer under this size can be a few words like "too many connections" instead of the file.
pub const SHORT: u64 = 64 * 1024;

/// What can go wrong with one connection.
#[derive(Clone, Debug, PartialEq)]
pub enum Fault {
    /// We ended it ourselves.
    Stopped,
    /// 429 or 503, with the time the server asked for.
    Busy(Option<Duration>),
    Refused,
    Offline,
    Dropped,
    NoHost,
    /// 401, 403, 410, or a web page instead of the file.
    Denied(u16),
    Status(u16),
    /// The server has another file now.
    Changed,
    /// The answer is not the part that was asked for, so it cannot be used.
    NoRange,
    /// Trying again would not help.
    Fatal(Why),
}

impl Fault {
    pub fn why(&self) -> Why {
        match self {
            Fault::Busy(_) => Why::ServerBusy,
            Fault::Offline => Why::Offline,
            Fault::Stopped | Fault::Refused | Fault::Dropped => Why::Dropped,
            Fault::NoHost => Why::BadLink,
            Fault::Status(404) | Fault::Denied(410) => Why::NotFound,
            Fault::Status(c) | Fault::Denied(c) => Why::ServerError(*c),
            Fault::Changed => Why::FileChanged,
            Fault::NoRange => Why::Other("The server's answers do not fit together.".into()),
            Fault::Fatal(w) => w.clone(),
        }
    }
}

/// Who asks: what the browser sent along with the link.
#[derive(Default)]
pub struct Who {
    referrer: Option<Url>,
    user_agent: Option<String>,
    /// With the link they came with. Only ever in memory.
    cookies: Option<(Url, String)>,
    /// For the button on a video, which has rules of its own.
    video: bool,
}

impl Who {
    pub fn new(url: &Url, r: &Request) -> Who {
        Who {
            referrer: r.referrer.as_deref().and_then(|u| link(u).ok()),
            user_agent: r.user_agent.clone(),
            cookies: r.cookies.clone().map(|c| (url.clone(), c)),
            video: r.video,
        }
    }

    /// A link that this request leads to.
    pub fn link(&self, s: &str) -> Result<Url, Fault> {
        link(s).and_then(|u| self.may_ask(&u).map(|_| u))
    }

    /// YouTube's terms do not allow downloads.
    fn may_ask(&self, url: &Url) -> Result<(), Fault> {
        let from = self.referrer.as_ref().is_some_and(youtube);
        match self.video && (from || youtube(url)) {
            true => Err(Fault::Fatal(Why::YouTube)),
            false => Ok(()),
        }
    }

    fn headers(&self, to: &Url) -> HeaderMap {
        let mut h = HeaderMap::new();
        let mut set = |name: HeaderName, v: &str| _ = HeaderValue::from_str(v).map(|v| h.insert(name, v));
        // Packed answers would break sizes and ranges.
        set(header::ACCEPT_ENCODING, "identity");
        set(header::USER_AGENT, self.user_agent.as_deref().unwrap_or(os::AGENT));
        if let Some(r) = self.referrer.as_ref().filter(|r| !downgrade(r, to)) {
            set(header::REFERER, &referer(r, to));
        }
        if let Some((_, c)) = self.cookies.as_ref().filter(|(from, _)| may_have_cookies(from, to)) {
            set(header::COOKIE, c);
        }
        h
    }
}

/// What browsers send by default: other sites learn only which site the page is on.
fn referer(page: &Url, to: &Url) -> String {
    if page.origin() != to.origin() {
        return page.origin().ascii_serialization() + "/";
    }
    let mut page = page.clone();
    page.set_fragment(None);
    _ = page.set_username("");
    _ = page.set_password(None);
    page.into()
}

/// YouTube itself, or a mirror that passes its files on under a name of its own.
pub fn youtube(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let mirrored = || ["/videoplayback", "/latest_version"].iter().any(|p| url.path().ends_with(p));
    // Google Drive calls people's own videos the same.
    is_youtube(host) || mirrored() && !is_site(host, "google.com")
}

fn downgrade(from: &Url, to: &Url) -> bool {
    from.scheme() == "https" && to.scheme() != "https"
}

/// The same host and port, or the same host's step up from http to https.
fn may_have_cookies(from: &Url, to: &Url) -> bool {
    let port = |u: &Url| u.port_or_known_default();
    let up = (from.scheme(), port(from), to.scheme(), port(to)) == ("http", Some(80), "https", Some(443));
    from.host_str() == to.host_str() && !downgrade(from, to) && (port(from) == port(to) || up)
}

/// Only http and https links with a host.
pub fn link(s: &str) -> Result<Url, Fault> {
    let url = Url::parse(s.trim()).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host());
    url.ok_or(Fault::Fatal(Why::BadLink))
}

/// The link itself asks for a web page, so getting one is no surprise.
pub fn page_name(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    path.ends_with(".html") || path.ends_with(".htm")
}

/// What the headers say about the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub etag: Option<String>,
    pub modified: Option<String>,
    /// A web page to look at, not a file to save.
    pub page: bool,
    pub text: bool,
    /// Zipped on the way, although nobody asked for that.
    pub packed: bool,
    /// Zipped for those who ask, such as browsers.
    pub packs: bool,
    /// The type in lower case.
    pub kind: String,
    pub length: Option<u64>,
    /// (start, end, total); `end` is exclusive.
    pub range: Option<(u64, u64, u64)>,
}

impl Facts {
    fn of(r: &Response) -> Facts {
        let h = r.headers();
        let text = |n: HeaderName| h.get(n).and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string());
        let kind = text(header::CONTENT_TYPE).unwrap_or_default().to_ascii_lowercase();
        Facts {
            etag: text(header::ETAG).filter(|e| !e.is_empty()),
            modified: text(header::LAST_MODIFIED).filter(|e| !e.is_empty()),
            page: kind.starts_with("text/html") && !h.get(header::CONTENT_DISPOSITION).is_some_and(|v| disposition(v.as_bytes()).0),
            text: kind.starts_with("text/plain"),
            packed: h.get(header::CONTENT_ENCODING).is_some_and(|e| e != "identity"),
            packs: text(header::VARY).is_some_and(|v| v.to_ascii_lowercase().contains("accept-encoding")),
            kind,
            length: r.content_length(),
            range: text(header::CONTENT_RANGE).and_then(|s| content_range(&s)),
        }
    }
}

/// Is this another file than the one that the browser got for the same link? Some links work only once.
/// In doubt yes: then the browser keeps its own.
pub fn other_file(browser: &Request, now: &Facts, size: Option<u64>) -> bool {
    match (browser.size, size) {
        // Theirs may have been zipped on the way, which makes it smaller, not larger.
        (Some(theirs @ 1..), Some(ours)) if !now.packed => return theirs != ours && !(now.packs && ours > theirs),
        // For them the server knew the size.
        (Some(1..), None) => return true,
        _ => {}
    }
    let kind = |s: &str| s.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let (theirs, ours) = (kind(browser.mime.as_deref().unwrap_or_default()), kind(&now.kind));
    let words = ours.starts_with("text/") || ["json", "xml"].iter().any(|e| ours.ends_with(e)) || ours.ends_with("/javascript");
    words && !theirs.is_empty() && theirs != ours
}

/// The first answer for a file, with its body still to be read.
pub struct Probe {
    pub answer: Response,
    pub facts: Facts,
    pub size: Option<u64>,
    pub ranges: bool,
    pub name: String,
    /// How long the server took to answer.
    pub took: Duration,
}

pub struct Http(Client);

impl Http {
    // shortcut: the proxy of the system is read once at start, rebuild the client when someone changes proxies on the way.
    // shortcut: on the Mac this speaks TLS 1.2 at most, the newest that Apple's Secure Transport knows. Take rustls
    // when servers turn up that want 1.3.
    pub fn new() -> io::Result<Http> {
        let c = Client::builder()
            .http1_only()
            .redirect(Policy::none())
            .referer(false)
            .connect_timeout(CONNECT)
            .pool_idle_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(swath_core::MAX_CONNECTIONS as usize);
        #[cfg(feature = "hooks")]
        let c = c.tls_certs_merge(crate::hooks::root()).dns_resolver(crate::hooks::Names);
        c.build().map(Http).map_err(io::Error::other)
    }

    /// One GET, through redirects, until an answer with status 200 or 206.
    pub async fn get(&self, url: &Url, who: &Who, extra: HeaderMap) -> Result<(Response, Facts), Fault> {
        let mut url = url.clone();
        for _ in 0..10 {
            who.may_ask(&url)?;
            let ask = self.0.get(url.clone()).headers(who.headers(&url)).headers(extra.clone()).send();
            let r = match tokio::time::timeout(HEADERS, ask).await {
                Ok(r) => r.map_err(|e| fault(&e, &url))?,
                Err(_) => return Err(broken(Fault::Dropped, &url)),
            };
            let status = r.status().as_u16();
            let to = r.headers().get(header::LOCATION).and_then(|l| std::str::from_utf8(l.as_bytes()).ok());
            match (status, to) {
                (200 | 203 | 206, _) => {
                    let facts = Facts::of(&r);
                    return Ok((r, facts));
                }
                (301 | 302 | 303 | 307 | 308, Some(to)) => {
                    url = url.join(to).ok().and_then(|u| link(u.as_str()).ok()).ok_or(Fault::Fatal(Why::BadLink))?;
                }
                (429 | 503, _) => {
                    let wait = r.headers().get(header::RETRY_AFTER).and_then(|v| v.to_str().ok());
                    return Err(Fault::Busy(wait.and_then(|w| retry_after(w, SystemTime::now()))));
                }
                (401 | 403 | 410, _) => return Err(Fault::Denied(status)),
                _ => return Err(Fault::Status(status)),
            }
        }
        Err(Fault::Fatal(Why::Other("The link leads in circles.".into())))
    }

    /// One POST, with any status as the answer. When it fails, the server may have got it all the same.
    pub async fn post(&self, url: &Url, kind: &str, body: Vec<u8>) -> Result<Response, Fault> {
        let ask = self.0.post(url.clone()).headers(Who::default().headers(url)).header(header::CONTENT_TYPE, kind);
        // Closed after use, so the next one gets a new connection: the server may be closing a used one just
        // now, and then nobody knows whether this may be sent again.
        ask.header(header::CONNECTION, "close").body(body).send().await.map_err(|e| fault(&e, url))
    }

    /// The first request for a file: all of it, to see its size and whether parts work.
    /// `whole`: parts are known not to work.
    pub async fn probe(&self, url: &Url, who: &Who, given_name: Option<&str>, whole: bool) -> Result<Probe, Fault> {
        let asked = Instant::now();
        let all = HeaderMap::from_iter([(header::RANGE, HeaderValue::from_static("bytes=0-"))]);
        let first = if whole { Err(Fault::Status(416)) } else { self.get(url, who, all).await };
        let (answer, facts) = match first {
            Ok((r, f)) if r.status() != 206 => (r, f),
            Ok((r, f)) if full(&f) => (r, f),
            // An empty file has no first byte; other answers contradict themselves. Ask for all of it.
            Ok(_) | Err(Fault::Status(416)) => match self.get(url, who, HeaderMap::new()).await? {
                (r, _) if r.status() == 206 => return Err(Fault::NoRange),
                other => other,
            },
            Err(e) => return Err(e),
        };
        let names = names_for(url, &answer, given_name);
        let name = names.iter().find_map(|n| names::clean(n)).unwrap_or_else(|| "download".into());
        let ending = name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
        // Many servers call the archive itself "encoded"; anything else would be saved unreadable.
        if facts.packed && !["gz", "tgz", "svgz", "br", "zst", "xz", "bz2", "z"].contains(&ending.as_str()) {
            return Err(Fault::Fatal(packed()));
        }
        let ranges = answer.status() == 206;
        let size = facts.range.filter(|_| ranges).map(|r| r.2).or(facts.length);
        Ok(Probe { answer, facts, size, ranges, name, took: asked.elapsed() })
    }
}

pub fn packed() -> Why {
    Why::Other("The server sends this file only in packed form.".into())
}

/// An answer to `bytes=0-` that really holds all of the file.
fn full(f: &Facts) -> bool {
    f.range.is_some_and(|(start, end, total)| start == 0 && end == total && f.length.is_none_or(|l| l == total))
}

/// The ending for a type, for names that have none. Nothing that Windows would run.
pub fn ending(kind: &str) -> Option<&'static str> {
    Some(match kind.split(';').next()?.trim().to_ascii_lowercase().as_str() {
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/x-7z-compressed" => "7z",
        "application/vnd.rar" | "application/x-rar-compressed" | "application/x-rar" => "rar",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/x-tar" => "tar",
        "application/x-iso9660-image" => "iso",
        "application/vnd.android.package-archive" => "apk",
        "application/pdf" => "pdf",
        "application/epub+zip" => "epub",
        "application/rtf" => "rtf",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/json" => "json",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "video/mp4" => "mp4",
        "video/webm" | "audio/webm" => "webm",
        "video/quicktime" => "mov",
        "video/x-matroska" => "mkv",
        "video/ogg" => "ogv",
        "audio/mpeg" => "mp3",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "audio/wav" | "audio/x-wav" => "wav",
        _ => return None,
    })
}

/// Possible names, best first.
fn names_for(url: &Url, r: &Response, given: Option<&str>) -> Vec<String> {
    let sent = r.headers().get(header::CONTENT_DISPOSITION).map(|v| disposition(v.as_bytes()).1);
    let in_link = |u: &Url| {
        let last = u.path_segments()?.next_back()?;
        Some(percent_decode_str(last).decode_utf8_lossy().into_owned())
    };
    let links = [r.url(), url].into_iter().filter_map(in_link);
    sent.into_iter().flatten().chain(given.map(Into::into)).chain(links).collect()
}

/// "bytes 0-99/200" as (0, 100, 200). None for anything that does not make sense.
fn content_range(s: &str) -> Option<(u64, u64, u64)> {
    let (unit, rest) = s.split_once(' ')?;
    let (range, total) = rest.split_once('/')?;
    let (start, last) = range.split_once('-')?;
    let n = |s: &str| s.trim().parse::<u64>().ok();
    let (start, last, total) = (n(start)?, n(last)?, n(total)?);
    (unit.eq_ignore_ascii_case("bytes") && start <= last && last < total).then(|| (start, last + 1, total))
}

/// (is it an attachment, file names with `filename*` first)
fn disposition(raw: &[u8]) -> (bool, Vec<String>) {
    // Many servers send plain UTF-8, old ones Latin-1.
    let text = std::str::from_utf8(raw).map_or_else(|_| latin1(raw), Into::into);
    let kind = text.split(';').next().unwrap_or_default().trim();
    let mut rest = if kind.contains('=') { &text[..] } else { text.split_once(';').map_or("", |s| s.1) };
    let (mut coded, mut plain) = (None, None);
    while let Some((key, value)) = rest.split_once('=') {
        let value = value.trim_start();
        let v;
        if let Some(quoted) = value.strip_prefix('"') {
            let (mut s, mut end, mut it) = (String::new(), quoted.len(), quoted.char_indices().peekable());
            while let Some((i, c)) = it.next() {
                match (c, it.peek()) {
                    ('"', _) => {
                        end = i + 1;
                        break;
                    }
                    // Only these two are escapes: some servers send Windows paths as they are.
                    ('\\', Some(&(_, next @ ('"' | '\\')))) => {
                        s.push(next);
                        it.next();
                    }
                    _ => s.push(c),
                }
            }
            v = s;
            rest = quoted[end..].split_once(';').map_or("", |s| s.1);
        } else {
            let (s, r) = value.split_once(';').unwrap_or((value, ""));
            (v, rest) = (s.trim().to_string(), r);
        }
        match key.rsplit(';').next().unwrap_or(key).trim().to_ascii_lowercase().as_str() {
            "filename*" => coded = coded.or_else(|| extended(&v)),
            "filename" => plain = plain.or(Some(v)),
            _ => {}
        }
    }
    (kind.eq_ignore_ascii_case("attachment"), [coded, plain].into_iter().flatten().collect())
}

/// `UTF-8'en'na%C3%AFve.txt` (RFC 8187)
fn extended(s: &str) -> Option<String> {
    let mut it = s.splitn(3, '\'');
    let (charset, _, value) = (it.next()?, it.next()?, it.next()?);
    let bytes: Vec<u8> = percent_decode_str(value).collect();
    Some(match charset.eq_ignore_ascii_case("iso-8859-1") {
        true => latin1(&bytes),
        false => String::from_utf8_lossy(&bytes).into_owned(),
    })
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&b| b as char).collect()
}

/// Seconds or a date.
fn retry_after(s: &str, now: SystemTime) -> Option<Duration> {
    let wait = match s.trim().parse::<u64>() {
        Ok(n) => Duration::from_secs(n),
        // A date has whole seconds: a little late is polite, a little early is not.
        Err(_) => httpdate::parse_http_date(s.trim()).ok()?.duration_since(now).unwrap_or_default(),
    };
    Some(wait.min(Duration::from_secs(LONGEST_WAIT)))
}

/// Sorts a failed request or a broken body.
pub fn fault(e: &reqwest::Error, url: &Url) -> Fault {
    let mut cause: Option<&(dyn Error + 'static)> = Some(e);
    let (mut code, mut insecure, mut old) = (None, false, false);
    while let Some(c) = cause {
        let tls = os::tls_code(c);
        insecure |= tls.is_some_and(os::bad_certificate);
        old |= tls.is_some_and(os::wants_newer);
        code = c.downcast_ref::<io::Error>().and_then(|e| e.raw_os_error()).or(code);
        cause = c.source();
    }
    match code {
        Some(os::REFUSED) => Fault::Refused,
        _ if os::no_host(e, code) => broken(Fault::NoHost, url),
        _ if e.is_connect() && insecure => {
            Fault::Fatal(Why::Other("The certificate of this server is not valid, so Swath does not trust it.".into()))
        }
        _ if e.is_connect() && old => {
            Fault::Fatal(Why::Other("This server wants a newer kind of secure connection (TLS 1.3) than Swath has on a Mac.".into()))
        }
        _ if e.is_builder() => Fault::Fatal(Why::BadLink),
        _ => broken(Fault::Dropped, url),
    }
}

/// `Offline` when it is this computer that has no connection.
pub fn broken(f: Fault, url: &Url) -> Fault {
    let host = url.host_str().unwrap_or_default();
    #[cfg(feature = "hooks")]
    if let Some(off) = crate::hooks::offline(host) {
        return if off { Fault::Offline } else { f };
    }
    // Addresses are often in the same house and work without internet.
    let near = host == "localhost" || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok();
    if near || os::online() { f } else { Fault::Offline }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What comes of a server that ends the handshake with this alert.
    fn alerted(alert: u8) -> Option<Fault> {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = link(&format!("https://{}/a.zip", server.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut c, _) = server.accept().unwrap();
            _ = c.read(&mut [0; 4096]);
            c.write_all(&[21, 3, 3, 0, 2, 2, alert]).unwrap();
            _ = c.read(&mut [0; 4096]);
        });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(Http::new().unwrap().get(&url, &Who::default(), HeaderMap::new())).err()
    }

    /// "Protocol version" is what a server says that speaks only TLS 1.3. Windows speaks it too.
    #[test]
    fn a_server_that_wants_a_newer_tls_says_so() {
        let newer = matches!(alerted(70), Some(Fault::Fatal(Why::Other(w))) if w.contains("TLS 1.3"));
        assert_eq!(newer, cfg!(target_os = "macos"));
    }

    #[test]
    fn only_certificates_are_final() {
        // "Internal error", as busy ones say.
        assert_eq!(alerted(80), Some(Fault::Dropped));
        // Expired, other name, unknown issuer; then alert received, message damaged, connection reset
        #[cfg(windows)]
        let (bad, passing) = ([-2146762495, -2146893022, -2146762487, -2146893019], [-2146893018, -2146893041, 10054]);
        #[cfg(target_os = "macos")]
        let (bad, passing) = ([-67818, -67602, -67843, -25318], [-9838, -9846, 54]);
        for code in bad {
            assert!(os::bad_certificate(code), "{code}");
        }
        for code in passing {
            assert!(!os::bad_certificate(code), "{code}");
        }
    }

    #[test]
    fn no_videos_from_youtube() {
        let may = |video, referrer: Option<&str>, url: &str| {
            let url = link(url).unwrap();
            Who::new(&url, &Request { video, referrer: referrer.map(Into::into), ..Default::default() }).may_ask(&url).is_ok()
        };
        for url in ["https://youtu.be/a", "http://WWW.YouTube.com./a", "https://r3---sn.googlevideo.com/v?x", "https://m.youtube-nocookie.com/a"] {
            assert!(!may(true, None, url) && may(false, None, url), "{url}");
        }
        assert!(!may(true, Some("https://www.youtube.com/watch"), "https://example.com/a.mp4"));
        assert!(may(true, Some("https://example.com/"), "https://notyoutube.com/youtube.com/a.mp4"));
        // Mirrors
        assert!(!may(true, None, "https://mirror.example.org/videoplayback?itag=22"));
        assert!(!may(true, None, "https://mirror.example.org/latest_version?id=x&itag=22"));
        assert!(may(true, None, "https://doc-0s.c.drive.google.com/videoplayback?id=x"));
    }

    #[test]
    fn the_file_that_the_browser_got() {
        const ZIP: &str = "application/zip";
        const JSON: &str = "application/json; charset=utf-8";
        // (what the browser got, what we get, is it another file)
        for (size, mime, now, kind, other) in [
            (Some(300_000), Some(ZIP), Some(300_000), ZIP, false),
            (Some(300_000), Some(ZIP), Some(2_000), ZIP, true),
            (Some(300_000), None, Some(300_001), "", true),
            // Unknown sizes and types
            (None, Some(ZIP), Some(2_000), ZIP, false),
            (Some(0), Some(ZIP), Some(2_000), ZIP, false),
            (Some(300_000), Some(ZIP), None, ZIP, true),
            (Some(300_000), None, None, "", true),
            (None, None, Some(2_000), JSON, false),
            (None, Some(""), Some(2_000), JSON, false),
            (None, Some(ZIP), Some(2_000), "", false),
            (None, None, None, "", false),
            // Words instead of a file
            (None, Some(ZIP), Some(2_000), JSON, true),
            (Some(0), Some(ZIP), None, "text/html", true),
            (None, Some("application/octet-stream"), None, "text/plain", true),
            (None, Some("image/png"), None, "application/problem+json", true),
            (None, Some("Application/JSON"), Some(2_000), JSON, false),
            (None, Some("text/csv"), None, "text/csv;header=present", false),
            // Chrome looks into a file and names its type better than the server does.
            (Some(5_000), Some("application/x-rar"), Some(5_000), "text/plain", false),
        ] {
            let browser = Request { size, mime: mime.map(Into::into), ..Default::default() };
            let facts = Facts { kind: kind.to_ascii_lowercase(), ..Facts::default() };
            assert_eq!(other_file(&browser, &facts, now), other, "{size:?} {mime:?} {now:?} {kind}");
        }
        // The browser asked for it zipped, we did not.
        let browser = Request { size: Some(1_000), mime: Some("text/csv".into()), ..Default::default() };
        let facts = |packed, packs| Facts { kind: "text/csv".into(), packed, packs, ..Facts::default() };
        assert!(!other_file(&browser, &facts(false, true), Some(4_000)));
        assert!(other_file(&browser, &facts(false, true), Some(400)));
        assert!(other_file(&browser, &facts(false, false), Some(4_000)));
        assert!(!other_file(&browser, &facts(true, true), Some(4_000)));
    }

    #[test]
    fn content_ranges() {
        for (s, want) in [
            ("bytes 0-99/200", Some((0, 100, 200))),
            ("BYTES 100-199/200", Some((100, 200, 200))),
            ("bytes 5-5/6", Some((5, 6, 6))),
            ("bytes 0-99/*", None),
            ("bytes */200", None),
            ("bytes 9-3/200", None),
            ("bytes 0-200/200", None),
            ("bytes 0-18446744073709551615/18446744073709551616", None),
            ("bytes 0-18446744073709551615/18446744073709551615", None),
            ("bytes -5-9/20", None),
            ("items 0-99/200", None),
            ("", None),
        ] {
            assert_eq!(content_range(s), want, "{s}");
        }
    }

    #[test]
    fn dispositions() {
        for (s, attachment, names) in [
            ("attachment; filename=a.zip", true, &["a.zip"][..]),
            ("inline", false, &[]),
            ("ATTACHMENT;FileName = \"a b;c.zip\" ; x=1", true, &["a b;c.zip"]),
            ("attachment; filename=\"x.pdf\"; filename*=UTF-8''na%C3%AFve.pdf", true, &["naïve.pdf", "x.pdf"]),
            ("attachment; filename*=iso-8859-1'en'%A3.txt", true, &["£.txt"]),
            ("attachment; filename=\"C:\\dir\\a.zip\"", true, &["C:\\dir\\a.zip"]),
            ("attachment; filename=\"say \\\"hi\\\".txt\"", true, &["say \"hi\".txt"]),
            ("attachment; foo; filename=a.zip", true, &["a.zip"]),
            ("filename=a.zip", false, &["a.zip"]),
            ("attachment; filename=\"open", true, &["open"]),
            ("attachment; filename=文件.zip", true, &["文件.zip"]),
            ("attachment; filename*=broken; filename=a.zip", true, &["a.zip"]),
        ] {
            assert_eq!(disposition(s.as_bytes()), (attachment, names.iter().map(|s| s.to_string()).collect()), "{s}");
        }
        assert_eq!(disposition(b"attachment; filename=\xe9.txt").1, ["é.txt"]);
    }

    #[test]
    fn retry_after_seconds_and_dates() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let secs = |s: &str| retry_after(s, now).map(|d| d.as_secs());
        assert_eq!(secs(" 42 "), Some(42));
        assert_eq!(secs(&httpdate::fmt_http_date(now + Duration::from_secs(90))), Some(90));
        assert_eq!(secs(&httpdate::fmt_http_date(now - Duration::from_secs(90))), Some(0));
        assert_eq!(secs("18446744073709551615"), Some(LONGEST_WAIT));
        assert_eq!(secs("soon"), None);
        assert_eq!(secs("-1"), None);
    }

    #[test]
    fn cookies_go_only_home() {
        let ok = |a: &str, b: &str| may_have_cookies(&link(a).unwrap(), &link(b).unwrap());
        assert!(ok("https://a.org/x", "https://a.org/y"));
        assert!(ok("http://a.org/x", "https://a.org/y"));
        assert!(!ok("https://a.org/x", "http://a.org/y"));
        assert!(!ok("https://a.org/x", "http://a.org:443/y"));
        assert!(!ok("https://a.org/x", "https://b.a.org/y"));
        assert!(!ok("http://127.0.0.1:81/x", "http://127.0.0.1:82/x"));
    }

    #[test]
    fn other_sites_learn_only_the_site() {
        let page = "https://me:secret@a.org/list?user=7#top";
        let sent = |page: &str, to: &str| {
            let r = Request { referrer: Some(page.into()), ..Request::default() };
            let to = link(to).unwrap();
            Who::new(&to, &r).headers(&to).get(header::REFERER).map(|v| v.to_str().unwrap().to_string())
        };
        assert_eq!(sent(page, "https://a.org/f.zip").as_deref(), Some("https://a.org/list?user=7"));
        for other in ["https://b.org/f.zip", "https://cdn.a.org/f.zip", "https://a.org:444/f.zip"] {
            assert_eq!(sent(page, other).as_deref(), Some("https://a.org/"), "{other}");
        }
        assert_eq!(sent(page, "http://a.org/f.zip"), None);
        assert_eq!(sent("http://a.org:81/x", "https://a.org/f.zip").as_deref(), Some("http://a.org:81/"));
    }

    #[test]
    fn links() {
        for bad in ["", "a.zip", "ftp://a.org/x", "file:///C:/x", "javascript:alert(1)", "http://"] {
            assert!(link(bad).is_err(), "{bad}");
        }
        assert!(link(" https://a.org/x ").is_ok());
    }
}
