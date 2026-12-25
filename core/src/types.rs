//! Shared types. Every crate builds against these, so change them only with a reason.
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub type Id = u64;

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Year, month and day of the month from days since 1970 (Howard Hinnant's civil_from_days).
pub fn date(days: i64) -> (i64, usize, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m as usize, doy - (153 * mp + 2) / 5 + 1)
}

/// The host of an http or https link, in lower case, without sign-in and port.
pub fn host(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !["http", "https"].contains(&scheme.to_ascii_lowercase().as_str()) || url.contains(char::is_control) {
        return None;
    }
    let host = rest.split(['/', '\\', '?', '#']).next()?.rsplit('@').next()?;
    let host = if host.starts_with('[') { host.split_inclusive(']').next()? } else { host.split(':').next()? };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// `host` is this site or a part of it, such as www. A dot at the end is the same host.
pub fn is_site(host: &str, site: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host.strip_suffix(site).is_some_and(|h| h.is_empty() || h.ends_with('.'))
}

/// YouTube's terms do not allow downloads. This is the one list for every lock in the program; the extension has its own.
pub fn is_youtube(host: &str) -> bool {
    const SITES: [&str; 8] = [
        "youtube.com",
        "youtube-nocookie.com",
        "youtu.be",
        "googlevideo.com",
        "youtube.googleapis.com",
        "youtubeeducation.com",
        "youtubekids.com",
        "yt.be",
    ];
    SITES.iter().any(|s| is_site(host, s))
}

/// What a browser, a pasted link or a retry hands to the engine.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub url: String,
    pub referrer: Option<String>,
    pub user_agent: Option<String>,
    /// Sign-in cookies. Never write these to disk or to a log.
    pub cookies: Option<String>,
    pub file_name: Option<String>,
    /// What the browser got for this link: size and type. When our answer is another file, the link
    /// worked only once, and the browser has to keep its own copy.
    pub size: Option<u64>,
    pub mime: Option<String>,
    /// Unix milliseconds. Accepting later than this would make a second copy.
    pub until: Option<u64>,
    /// "chrome", "edge" or "firefox"; None when the person asked for it: a pasted link, the menu, a video.
    pub browser: Option<String>,
    /// From the button on a video: `url` may be a playlist of pieces. See docs/VIDEO.md.
    pub video: bool,
    /// A DASH list that the extension has written, for a site that gives its own player none. `url` is then
    /// one of the files in it.
    pub list: Option<String>,
    /// The web page that `Engine::look` has found this video on. The windows show its site.
    pub page: Option<String>,
}

// Hand-written so that cookies cannot reach a log through {:?}.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("url", &self.url)
            .field("browser", &self.browser)
            .field("has_cookies", &self.cookies.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    Light,
    Dark,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeedUnit {
    MBps,
    Mbps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IfExists {
    KeepBoth,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoveFinished {
    Never,
    AfterOneDay,
    AtOnce,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhenDone {
    Nothing,
    Sleep,
    ShutDown,
}

/// One rule for sorting files by type. `types` empty means "everything else".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub name: String,
    /// Lower case, without the dot.
    pub types: Vec<String>,
    /// None: a folder called `name` inside `Settings::base_dir`.
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub start_with_windows: bool,
    pub keep_running: bool,
    pub notify_finished: bool,
    /// Open "Add a link" by itself when the person comes to the app with a link in the clipboard.
    pub offer_copied: bool,
    pub speed_unit: SpeedUnit,

    /// The person's own line, for "Leaves 200 Mbps for everything else".
    pub line_mbps: u32,
    pub limit_on: bool,
    pub limit_mbps: u32,
    /// Unix seconds when the limit switches itself off; None: until turned off.
    pub limit_until: Option<u64>,
    pub limit_hours_on: bool,
    /// Minutes after local midnight. `from > to` runs past midnight.
    pub limit_from: u16,
    pub limit_to: u16,
    pub max_active: u32,
    /// 1 to 32.
    pub max_connections: u32,

    pub start_before_save: bool,
    pub ask_where: bool,
    pub if_exists: IfExists,
    pub retries: u32,
    pub remove_finished: RemoveFinished,
    pub when_done: WhenDone,

    pub base_dir: PathBuf,
    pub sort_into_folders: bool,
    pub folders: Vec<Folder>,

    pub bring_to_front: bool,
    /// Browsers the person switched off, by their `Browser::id`.
    pub browsers_off: Vec<String>,
    /// Browsers that lost the extension, and the person does not want to hear about it again.
    pub browsers_hidden: Vec<String>,
    /// Show "Download video" on videos in web pages.
    pub video_button: bool,
    pub min_catch_bytes: u64,
    pub skip_sites: Vec<String>,
    /// Ask once a day whether there is a newer Swath.
    pub check_updates: bool,
}

pub const MAX_CONNECTIONS: u32 = 32;
pub const OTHER: &str = "Other";

impl Default for Settings {
    fn default() -> Self {
        let f = |name: &str, types: &str| Folder {
            name: name.into(),
            types: types.split_whitespace().map(Into::into).collect(),
            path: None,
        };
        let home = std::env::home_dir().unwrap_or_default();
        let programs = if cfg!(target_os = "macos") { f("Apps", "dmg pkg") } else { f("Programs", "exe msi msix appx apk jar") };
        Self {
            theme: Theme::System,
            start_with_windows: false,
            keep_running: true,
            notify_finished: true,
            offer_copied: true,
            speed_unit: SpeedUnit::MBps,
            line_mbps: 300,
            limit_on: false,
            limit_mbps: 100,
            limit_until: None,
            limit_hours_on: false,
            limit_from: 9 * 60,
            limit_to: 18 * 60,
            max_active: 3,
            max_connections: MAX_CONNECTIONS,
            start_before_save: true,
            ask_where: true,
            if_exists: IfExists::KeepBoth,
            retries: 10,
            remove_finished: RemoveFinished::Never,
            when_done: WhenDone::Nothing,
            base_dir: home.join("Downloads"),
            sort_into_folders: true,
            folders: vec![
                f("Compressed", "zip rar 7z gz tar bz2 xz zst iso img cab"),
                f("Documents", "pdf doc docx xls xlsx ppt pptx txt csv rtf odt ods epub"),
                f("Images", "jpg jpeg png gif webp avif bmp svg tif tiff heic ico psd raw dng"),
                f("Music", "mp3 flac wav m4a aac ogg opus wma"),
                programs,
                f("Video", "mp4 mkv mov webm avi wmv m4v ts"),
                f(OTHER, ""),
            ],
            bring_to_front: true,
            browsers_off: vec![],
            browsers_hidden: vec![],
            video_button: true,
            min_catch_bytes: 1024 * 1024,
            skip_sites: vec![],
            check_updates: true,
        }
    }
}

impl Settings {
    /// The rule for a file name: by its last extension, else "Other".
    pub fn folder_for(&self, file_name: &str) -> &Folder {
        let ext = Path::new(file_name).extension().map(|e| e.to_string_lossy().to_lowercase());
        ext.and_then(|e| self.folders.iter().find(|f| f.types.contains(&e)))
            .or_else(|| self.folders.iter().find(|f| f.types.is_empty()))
            .unwrap_or(&self.folders[0])
    }

    /// Where a folder rule saves to. "Other" and unsorted files go to `base_dir`.
    pub fn dir_of(&self, folder: &Folder) -> PathBuf {
        match &folder.path {
            _ if !self.sort_into_folders => self.base_dir.clone(),
            Some(p) => p.clone(),
            None if folder.types.is_empty() => self.base_dir.clone(),
            None => self.base_dir.join(&folder.name),
        }
    }

    /// The limit that applies at this moment, in bytes per second. Never more than the line, so that it is
    /// what the app shows; `limit_mbps` keeps what the person has chosen.
    pub fn limit_now(&self, unix: u64, local_minute: u16) -> Option<u64> {
        // The same time twice is the whole day.
        let within = if self.limit_from < self.limit_to {
            (self.limit_from..self.limit_to).contains(&local_minute)
        } else {
            local_minute >= self.limit_from || local_minute < self.limit_to
        };
        (self.limit_on
            && self.limit_until.is_none_or(|t| unix < t)
            && (!self.limit_hours_on || within))
            .then_some(self.limit_mbps.min(self.line_mbps).max(1) as u64 * 125_000)
    }
}

/// Why a download waits or failed. The app turns these into words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Why {
    BadLink,
    Offline,
    Dropped,
    ServerBusy,
    LinkExpired,
    NotFound,
    ServerError(u16),
    /// The file on the server changed, so the parts would not fit together.
    FileChanged,
    /// Encrypted or copy-protected video.
    Protected,
    /// The link opens a web page, not a file. `Engine::look` may find a video there.
    WebPage,
    NoVideo,
    /// Its terms do not allow downloads.
    YouTube,
    DiskFull { need: u64 },
    CannotWrite(String),
    Other(String),
}

/// How far Swath is with finding the video of a web page. See docs/SITES.md.
#[derive(Clone, Debug, PartialEq)]
pub enum Search {
    /// The program yt-dlp is not here yet, and only a person may ask for it. With the reason when it did not arrive.
    NeedsHelper(Option<Why>),
    /// It is on its way: the bytes that are here, and all.
    Getting(u64, u64),
    Looking,
    /// In the list, as after `offer`.
    Found(Id),
    Nothing(Why),
}

/// What the file of yt-dlp has in bytes, for as long as nobody has asked the server.
pub const HELPER_SIZE: u64 = if cfg!(target_os = "macos") { 37_929_376 } else { 23_676_803 };

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum State {
    Waiting,
    Connecting,
    Downloading,
    Paused,
    /// Unix seconds of the next try.
    Retrying { at: u64, why: Why },
    /// Writing out and moving into place.
    Checking,
    Finished,
    Failed(Why),
}

/// One quality of a streamed video.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    /// "1080p" or "Sound only".
    pub label: String,
    pub size: Option<u64>,
}

/// One stretch of the file. `end` is exclusive.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub start: u64,
    pub end: u64,
    pub done: u64,
    /// Bytes per second.
    pub speed: u64,
    /// A connection is working on it now.
    pub live: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub id: Id,
    pub name: String,
    pub url: String,
    /// Host name of the link or of its web page, for "from example.org".
    pub host: String,
    pub dir: PathBuf,
    pub size: Option<u64>,
    pub done: u64,
    pub state: State,
    /// Bytes per second, averaged over about one second.
    pub speed: u64,
    /// None until the speed has settled, or when the size is unknown.
    pub eta_secs: Option<u64>,
    /// In file order. Empty before the first byte and when finished.
    pub parts: Vec<Part>,
    pub connections: u32,
    pub can_resume: Option<bool>,
    pub added: u64,
    pub finished: Option<u64>,
    /// Seconds spent downloading, without pauses.
    pub active_secs: u64,
    pub limit_mbps: Option<u32>,
    /// False while the capture window still waits for an answer.
    pub saved: bool,
    /// Goes on by itself after a restart or a power cut. If not, it waits as paused.
    pub carry_on: bool,
    pub browser: Option<String>,
    /// Best first. Empty unless this is a streamed video.
    pub choices: Vec<Choice>,
    /// Index in `choices`.
    pub choice: usize,
}

impl Download {
    pub fn path(&self) -> PathBuf {
        self.dir.join(&self.name)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Newest first.
    pub downloads: Vec<Download>,
    /// Bytes per second over all downloads.
    pub speed: u64,
    /// The limit that applies now, in bytes per second.
    pub limit: Option<u64>,
}

/// A version of the program that people can get.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Release {
    /// "0.2.0"
    pub version: String,
    /// What is new, one line each.
    pub notes: Vec<String>,
    pub size: u64,
    /// Addresses of the program and of its signature.
    pub zip: String,
    pub signature: String,
}

impl Release {
    /// Three numbers and nothing else, to compare.
    pub fn parts(version: &str) -> Option<[u32; 3]> {
        let mut n = version.split('.').map(|n| n.parse::<u32>().ok().filter(|v| v.to_string() == n));
        let all = [n.next()??, n.next()??, n.next()??];
        n.next().is_none().then_some(all)
    }
    pub fn is_newer(&self, than: &str) -> bool {
        Self::parts(&self.version) > Self::parts(than)
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    /// The answer from the capture window. `name` is only a file name.
    Save { id: Id, dir: PathBuf, name: Option<String> },
    /// Another quality of a streamed video. What the old one received is deleted.
    Choose { id: Id, choice: usize },
    /// Keep it in the list, paused.
    Later { id: Id, dir: PathBuf },
    /// Stop and delete the partial file and the entry.
    Cancel(Id),
    Pause(Id),
    /// Also "Try now" and "Start now".
    Resume(Id),
    PauseAll,
    ResumeAll,
    /// Move to the front of the line and start it.
    First(Id),
    SetLimit { id: Id, mbps: Option<u32> },
    /// Sets `Download::carry_on`, also before the capture window has its answer.
    CarryOn { id: Id, on: bool },
    /// Move to another folder, finished or not.
    Move { id: Id, dir: PathBuf },
    /// Carry on with a fresh link for the same file.
    NewLink { id: Id, url: String },
    /// Remove from the list. A finished file stays on disk; a partial one is deleted.
    Remove(Id),
    /// Remove from the list and send the file to the Recycle Bin, or to the Trash of a Mac.
    Delete(Id),
    ClearFinished,
    SetSettings(Box<Settings>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        let r = |v: &str| Release { version: v.into(), notes: vec![], size: 0, zip: String::new(), signature: String::new() };
        assert!(r("0.10.0").is_newer("0.9.9") && r("1.0.0").is_newer("0.99.0"));
        assert!(!r("0.2.0").is_newer("0.2.0") && !r("0.1.9").is_newer("0.2.0"));
        for no in ["", "1", "1.2", "1.2.3.4", "1.2.x", "+1.2.3", "01.2.3", "1.2.-3", " 1.2.3"] {
            assert!(Release::parts(no).is_none() && !r(no).is_newer("0.0.0"), "{no}");
        }
    }

    #[test]
    fn youtube_in_each_of_its_names() {
        for host in ["youtube.com", "WWW.YouTube.com.", "music.youtube.com", "youtu.be", "rr3---sn-a.googlevideo.com", "www.youtube-nocookie.com", "youtube.googleapis.com", "yt.be"] {
            assert!(is_youtube(host), "{host}");
        }
        for host in ["", "notyoutube.com", "youtube.com.example.org", "googleapis.com", "vimeo.com"] {
            assert!(!is_youtube(host), "{host}");
        }
    }

    #[test]
    fn sorts_by_type() {
        let s = Settings { base_dir: "D:/x".into(), ..Default::default() };
        let dir = |n: &str| s.dir_of(s.folder_for(n));
        assert_eq!(dir("a.ISO"), Path::new("D:/x/Compressed"));
        assert_eq!(dir("a.tar.gz"), Path::new("D:/x/Compressed"));
        assert_eq!(dir("photo.JPG"), Path::new("D:/x/Images"));
        assert_eq!(dir("noext"), Path::new("D:/x"));
        assert_eq!(dir("a.unknown"), Path::new("D:/x"));
        let flat = Settings { sort_into_folders: false, ..s.clone() };
        assert_eq!(flat.dir_of(flat.folder_for("a.mp3")), Path::new("D:/x"));
    }

    #[test]
    fn limit_follows_hours_and_end_time() {
        let mut s = Settings { limit_on: true, limit_mbps: 100, ..Default::default() };
        assert_eq!(s.limit_now(0, 0), Some(12_500_000));
        s.limit_hours_on = true;
        assert_eq!(s.limit_now(0, 8 * 60), None);
        assert_eq!(s.limit_now(0, 9 * 60), Some(12_500_000));
        assert_eq!(s.limit_now(0, 18 * 60), None);
        (s.limit_from, s.limit_to) = (22 * 60, 6 * 60);
        assert!(s.limit_now(0, 23 * 60).is_some() && s.limit_now(0, 60).is_some());
        assert_eq!(s.limit_now(0, 12 * 60), None);
        s.limit_until = Some(10);
        assert_eq!(s.limit_now(10, 23 * 60), None);
    }

    #[test]
    fn a_limit_above_the_line_is_the_line() {
        let mut s = Settings { limit_on: true, limit_mbps: 100, line_mbps: 300, ..Default::default() };
        assert_eq!(s.limit_now(0, 0), Some(100 * 125_000));
        s.line_mbps = 50;
        assert_eq!(s.limit_now(0, 0), Some(50 * 125_000));
        s.line_mbps = 0;
        assert_eq!(s.limit_now(0, 0), Some(125_000));
    }

    #[test]
    fn the_same_time_twice_is_the_whole_day() {
        for time in [0, 9 * 60, 23 * 60 + 30] {
            let s = Settings { limit_on: true, limit_hours_on: true, limit_from: time, limit_to: time, ..Default::default() };
            assert!((0..24 * 60).all(|m| s.limit_now(0, m).is_some()), "{time}");
        }
    }

    #[test]
    fn cookies_stay_out_of_debug() {
        let r = Request { cookies: Some("secret=1".into()), ..Default::default() };
        assert!(!format!("{r:?}").contains("secret"));
    }
}
