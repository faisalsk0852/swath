//! Numbers and states as words. 1 MB is 1,000,000 bytes, so MB/s times 8 is Mbps.
use std::path::Path;
use crate::{kit, shared::Link};
use swath_core::*;

/// What Windows and the Mac call differently: the words of Windows, and those of the Mac.
const MAC: [(&str, &str); 28] = [
    ("Start with Windows", "Open at login"),
    ("Ready to catch downloads as soon as you sign in.", "Ready to catch downloads as soon as you log in."),
    ("Downloads carry on. Find the app beside the clock.", "Downloads carry on. Find Swath in the menu bar."),
    ("Follows Windows", "Follows macOS"),
    ("Put the PC to sleep", "Put the Mac to sleep"),
    ("Shut down the PC", "Shut down the Mac"),
    ("Windows doesn't allow this name.", "This name can't be used."),
    ("Hold Alt while you click to let the browser handle one file.", "Hold Option (⌥) while you click to let the browser handle one file."),
    ("Show in folder", "Show in Finder"),
    ("Delete file", "Move to Trash"),
    ("Move this file to the Recycle Bin?", "Move this file to the Trash?"),
    ("Auto-resume after a power cut", "Auto-resume"),
    ("Minimise to tray", "To the menu bar"),
    ("Enter", "↩"),
    ("Ctrl+Enter", "⌘↩"),
    ("Ctrl+C", "⌘C"),
    ("Del", "⌫"),
    ("Shift+Del", "⌥⌘⌫"),
    ("Or press Ctrl+V", "Or press ⌘V"),
    ("Swath adds its version and that of Windows, nothing else.", "Swath adds its version and that of macOS, nothing else."),
    ("In {}, press Ctrl+V, then Enter. The address is copied.", "In {}, press ⌘V, then Return. The address is copied."),
    ("Type {} in {}, then press Enter.", "Type {} in {}, then press Return."),
    ("Cannot drag? Press Load unpacked in {}, then paste the folder.", "Cannot drag? Press Load unpacked in {}, then ⇧⌘G, and paste the folder."),
    ("Paste, then press Enter", "Press ⇧⌘G, paste, then Return"),
    // In the menu of the tray icon. In the window they are the same.
    ("Add a link", "Add a Link…"),
    ("Pause all", "Pause All"),
    ("Resume all", "Resume All"),
    ("Quit", "Quit Swath"),
];

/// These words of Windows as this system says them.
pub fn here(words: &'static str) -> &'static str {
    let found = MAC.iter().find(|w| w.0 == words);
    debug_assert!(found.is_some(), "the Mac has no words for {words:?}");
    found.filter(|_| kit::is_mac()).map_or(words, |w| w.1)
}

/// The same with these names in the places of `{}`.
pub fn here_with(words: &'static str, names: &[&str]) -> String {
    names.iter().fold(here(words).into(), |all: String, name| all.replacen("{}", name, 1))
}

pub fn size(b: u64) -> String {
    let (v, unit) = match b {
        0..1_000 => return format!("{b} bytes"),
        1_000..1_000_000 => (b as f64 / 1e3, "KB"),
        1_000_000..1_000_000_000 => (b as f64 / 1e6, "MB"),
        1_000_000_000..1_000_000_000_000 => (b as f64 / 1e9, "GB"),
        _ => (b as f64 / 1e12, "TB"),
    };
    if unit == "KB" || v >= 99.95 || (unit == "MB" && v >= 9.95) { format!("{v:.0} {unit}") } else { format!("{v:.1} {unit}") }
}

/// "3.6 of 5.8 GB", or "214 MB so far" when the size is unknown.
pub fn progress(done: u64, total: Option<u64>) -> String {
    let Some(total) = total else { return format!("{} so far", size(done)) };
    let (d, t) = (size(done), size(total));
    match (d.split_once(' '), t.split_once(' ')) {
        (Some((n, a)), Some((_, b))) if a == b => format!("{n} of {t}"),
        _ => format!("{d} of {t}"),
    }
}

pub fn speed(bytes: u64, unit: SpeedUnit) -> String {
    match unit {
        SpeedUnit::Mbps => format!("{:.0} Mbps", bytes as f64 / 125_000.0),
        SpeedUnit::MBps => format!("{:.1} MB/s", bytes as f64 / 1e6),
    }
}

/// Whole minutes, or steps of 10 seconds under a minute.
pub fn time_left(s: u64) -> String {
    match s {
        0..=5 => "Almost done".into(),
        6..55 => format!("About {} s left", s.div_ceil(10).max(1) * 10),
        55..3570 => format!("About {} min left", (s + 30) / 60),
        _ => format!("About {} h {} min left", (s + 30) / 3600, (s + 30) % 3600 / 60),
    }
}

/// "2 min 41 s"
pub fn took(s: u64) -> String {
    match s {
        0..60 => format!("{} s", s.max(1)),
        60..3600 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

pub fn percent(d: &Download) -> Option<u64> {
    d.size.filter(|s| *s > 0).map(|s| (d.done as u128 * 100 / s as u128).min(100) as u64)
}

/// The name of the folder rule a download saves to, else the last part of its path.
pub fn folder(d: &Download, s: &Settings) -> String {
    folder_name(&d.dir, s)
}

pub fn folder_name(dir: &std::path::Path, s: &Settings) -> String {
    s.folders
        .iter()
        .find(|f| s.sort_into_folders && s.dir_of(f) == dir)
        .map(|f| if f.types.is_empty() { "Downloads".into() } else { f.name.clone() })
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| dir.display().to_string())
}

/// What has arrived is of no use after a pause: the server sends the file in one piece only.
pub fn starts_over(d: &Download) -> bool {
    d.can_resume == Some(false) && d.done > 0 && d.size.is_none_or(|s| d.done < s)
}

/// It runs or waits in line, and pausing it loses nothing.
pub fn can_pause(d: &Download) -> bool {
    match d.state {
        State::Waiting => true,
        State::Connecting | State::Downloading | State::Retrying { .. } => !starts_over(d),
        _ => false,
    }
}

/// Before the person has answered, nothing says that a part of the file is already here.
fn kept(d: &Download) -> String {
    match percent(d) {
        Some(p) if d.saved && p > 0 && d.can_resume != Some(false) => format!(" The {p}% you have is kept."),
        _ => String::new(),
    }
}

pub fn why(d: &Download, w: &Why) -> String {
    match w {
        Why::LinkExpired | Why::ServerError(_) => plain(w) + &kept(d),
        _ => plain(w),
    }
}

/// The same for a link that never became a download.
pub fn plain(w: &Why) -> String {
    match w {
        Why::BadLink => "This link doesn't work. Check it and paste it again.".into(),
        Why::Offline => "You're offline. Downloads carry on when the connection is back.".into(),
        Why::Dropped => "Connection dropped.".into(),
        Why::ServerBusy => "Server asked us to wait.".into(),
        Why::LinkExpired => "Link expired.".into(),
        Why::Protected => "This video is copy-protected, so it can't be downloaded.".into(),
        Why::WebPage => "This link opens a web page, not a file.".into(),
        Why::NoVideo => "There is no video on this page.".into(),
        Why::YouTube => "Swath doesn't download videos from YouTube. Its terms don't allow it.".into(),
        Why::NotFound => "The file is no longer on the server.".into(),
        Why::ServerError(c) => format!("The server has a problem ({c})."),
        Why::FileChanged => "The file on the server has changed. Start again to get the new one.".into(),
        Why::DiskFull { need } => format!("Not enough space. This file needs {} more.", size(*need)),
        Why::CannotWrite(p) => format!("Can't save here: {p}"),
        Why::Other(t) => t.clone(),
    }
}

/// How it goes with a page that may have a video: what it is, and a smaller line about it.
pub fn look(l: &Search) -> (String, String) {
    const AGAIN: &str = "Try again when the connection is back.";
    let (title, line) = match l {
        Search::NeedsHelper(None) => ("This page needs a helper", format!("yt-dlp finds the video. Free, {}, from GitHub.", size(HELPER_SIZE))),
        Search::NeedsHelper(Some(Why::Offline)) => ("yt-dlp did not arrive", format!("You're offline. {AGAIN}")),
        Search::NeedsHelper(Some(w)) => ("yt-dlp did not arrive", plain(w)),
        Search::Getting(done, all) => ("Getting yt-dlp", format!("{:.0} of {}", *done as f64 / 1e6, size(*all))),
        Search::Looking | Search::Found(_) => ("Looking for the video", "This takes a few seconds.".into()),
        Search::Nothing(Why::NoVideo) => ("No video on this page", "Open the video itself and copy that address.".into()),
        Search::Nothing(Why::YouTube) => ("Not from YouTube", "YouTube does not allow downloads.".into()),
        Search::Nothing(Why::Protected) => ("This video is copy-protected", "It can't be downloaded.".into()),
        Search::Nothing(Why::Offline) => ("You're offline", AGAIN.into()),
        Search::Nothing(w) => {
            let text = plain(w);
            // The engine gives its reasons as two sentences.
            return match text.split_once(". ") {
                Some((title, line)) => (title.into(), line.into()),
                None => ("This video can't be downloaded".into(), text),
            };
        }
    };
    (title.into(), line)
}

/// Why a finished file is still where it was.
pub fn refused(delete: bool, w: &Why) -> String {
    let reason = match w {
        // It is about the old place or a deletion as often as about the new place.
        Why::CannotWrite(p) => p.trim_end_matches('.').to_owned() + ".",
        _ => plain(w),
    };
    format!("{} {reason}", if delete { "Not deleted." } else { "Not moved." })
}

/// The small line of a browser in Settings. `forgets`: Firefox without a signed add-on.
pub fn browser(name: &str, l: Link, on: bool, forgets: bool) -> String {
    match l {
        Link::Never => "Not connected".into(),
        Link::Gone { .. } => lost(name, forgets) + " Connect it again.",
        _ if !on => "Off. The browser downloads files itself.".into(),
        Link::Catching => "Catching downloads".into(),
        Link::Waiting => format!("Waiting for {name}"),
        Link::Closed => format!("Catches downloads when {name} is open"),
    }
}

/// A browser that was connected and is not any more.
pub fn lost(name: &str, forgets: bool) -> String {
    if forgets { format!("{name} forgets Swath when it closes.") } else { format!("{name} no longer has Swath.") }
}

/// The disk that a folder is on: "C:", or "This Mac" and the name of any other disk.
pub fn drive(dir: &Path) -> String {
    let mut parts = dir.components().map(|c| c.as_os_str().to_string_lossy().into_owned());
    if !kit::is_mac() {
        return parts.next().unwrap_or_default();
    }
    if parts.nth(1).as_deref() == Some("Volumes") { parts.next() } else { None }.unwrap_or("This Mac".into())
}

/// For a taskbar button or the tray icon, which cut the end.
pub fn title(d: &Download) -> String {
    match (&d.state, percent(d)) {
        (State::Paused, _) => format!("Paused. {}", d.name),
        (State::Finished, _) => format!("Finished. {}", d.name),
        (State::Failed(_), _) => format!("Stopped. {}", d.name),
        (_, Some(p)) => format!("{p}% {}", d.name),
        (_, None) => format!("{} {}", size(d.done), d.name),
    }
}

/// The small line under a file name.
pub fn state(d: &Download, s: &Settings) -> String {
    let to = folder(d, s);
    match &d.state {
        State::Waiting => format!("Waiting, next in line. Saving to {to}"),
        State::Connecting => format!("Connecting to {}", d.host),
        State::Downloading => format!("{}, saving to {to}", progress(d.done, d.size)),
        State::Paused if starts_over(d) => "Paused. It will start from the beginning.".into(),
        State::Paused => percent(d).map_or("Paused".into(), |p| format!("Paused at {p}%")),
        State::Retrying { why: Why::Offline, .. } => why(d, &Why::Offline),
        State::Retrying { at, why: w } => {
            let left = at.saturating_sub(now());
            format!("{} Trying again in {}:{:02}", why(d, w), left / 60, left % 60)
        }
        State::Checking if !d.choices.is_empty() => "Joining the pieces".into(),
        State::Checking => "Checking the file".into(),
        State::Finished => format!("{} in {to}", size(d.done)),
        State::Failed(w) => why(d, w),
    }
}

/// Symbol of a folder rule, by what it holds, so that a new name keeps it.
pub fn symbol(f: &Folder) -> &'static str {
    use crate::kit::icon;
    let holds = |t: &str| f.types.iter().any(|x| x == t);
    match () {
        _ if holds("zip") => icon::ZIP,
        _ if holds("pdf") => icon::DOCUMENT,
        _ if holds("jpg") => icon::IMAGE,
        _ if holds("mp3") => icon::MUSIC,
        _ if holds("exe") || holds("dmg") => icon::PROGRAM,
        _ if holds("mp4") => icon::VIDEO,
        _ => icon::FOLDER,
    }
}

/// "Downloads\Compressed" for a folder of the person's own, else the whole path.
pub fn place(dir: &Path) -> String {
    let home = std::env::home_dir().unwrap_or_default();
    match dir.strip_prefix(home) {
        Ok(rest) if rest != Path::new("") => rest.display().to_string(),
        _ => dir.display().to_string(),
    }
}

/// "14:21" for minutes after midnight.
pub fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// "Today", "Yesterday", "21 December" or "21 December 2025". Both are days since 1970.
pub fn day(day: i64, today: i64) -> String {
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
    ];
    let (y, m, d) = date(day);
    match today - day {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        _ if y == date(today).0 => format!("{d} {}", MONTHS[m - 1]),
        _ => format!("{d} {} {y}", MONTHS[m - 1]),
    }
}

/// "Checked today at 15:51." `at` is a day and a minute, as `win::local_time` tells them.
pub fn checked(at: (i64, u16), today: i64) -> String {
    let day = match today - at.0 {
        ..=0 => "today".into(),
        1 => "yesterday".into(),
        _ => format!("on {}", day(at.0, today)),
    };
    format!("Checked {day} at {:02}:{:02}.", at.1 / 60, at.1 % 60)
}

/// Year, month and day of the month from days since 1970 (Howard Hinnant's civil_from_days).
fn date(days: i64) -> (i64, usize, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m as usize, doy - (153 * mp + 2) / 5 + 1)
}

/// Half of a file, for tests.
#[cfg(test)]
pub fn sample(url: &str) -> Download {
    Download {
        id: 1,
        name: "file.zip".into(),
        url: url.into(),
        host: "releases.example.org".into(),
        dir: Default::default(),
        size: Some(100),
        done: 50,
        state: State::Downloading,
        speed: 0,
        eta_secs: None,
        parts: vec![],
        connections: 0,
        can_resume: None,
        added: 0,
        finished: None,
        active_secs: 0,
        limit_mbps: None,
        saved: true,
        carry_on: true,
        browser: None,
        choices: vec![],
        choice: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(size(5_800_000_000), "5.8 GB");
        assert_eq!(size(96_000_000), "96 MB");
        assert_eq!(size(1_200_000), "1.2 MB");
        assert_eq!(progress(3_600_000_000, Some(5_800_000_000)), "3.6 of 5.8 GB");
        assert_eq!(progress(700_000_000, Some(2_100_000_000)), "700 MB of 2.1 GB");
        assert_eq!(speed(12_500_000, SpeedUnit::Mbps), "100 Mbps");
        assert_eq!(speed(35_400_000, SpeedUnit::MBps), "35.4 MB/s");
        assert_eq!(time_left(62), "About 1 min left");
        assert_eq!(time_left(24), "About 30 s left");
        assert_eq!(time_left(0), "Almost done");
        assert_eq!(time_left(3600), "About 1 h 0 min left");
        assert_eq!(took(161), "2 min 41 s");
        assert_eq!(title(&sample("")), "50% file.zip");
        assert_eq!(title(&Download { size: None, ..sample("") }), "50 bytes file.zip");
        assert_eq!(title(&Download { state: State::Paused, ..sample("") }), "Paused. file.zip");
    }

    #[test]
    fn both_systems_have_their_words() {
        assert!(MAC.iter().enumerate().all(|(i, w)| w.0 != w.1 && MAC[..i].iter().all(|x| x.0 != w.0)));
        // Every entry is in use, and `here` itself says when one is missing.
        assert_eq!(here("Show in folder"), kit::either("Show in folder", "Show in Finder"));
        assert_eq!(here_with("Type {} in {}, then press Enter.", &["a", "b"]), kit::either("Type a in b, then press Enter.", "Type a in b, then press Return."));
        assert_eq!(drive(Path::new("/Volumes/Photos/2025")), kit::either("/", "Photos").replace('/', std::path::MAIN_SEPARATOR_STR));
        assert_eq!(drive(Path::new("/Users/me/Downloads")), kit::either("/", "This Mac").replace('/', std::path::MAIN_SEPARATOR_STR));
    }

    #[test]
    fn reasons_for_a_file_that_stayed() {
        assert_eq!(refused(true, &Why::CannotWrite("D:\\ is not there".into())), "Not deleted. D:\\ is not there.");
        assert_eq!(refused(false, &Why::Other("The file is no longer in this folder.".into())), "Not moved. The file is no longer in this folder.");
        assert_eq!(refused(false, &Why::DiskFull { need: 96_000_000 }), "Not moved. Not enough space. This file needs 96 MB more.");
    }

    #[test]
    fn browsers() {
        let say = |l, on| browser("Chrome", l, on, false);
        assert_eq!(say(Link::Never, true), "Not connected");
        assert_eq!(say(Link::Catching, true), "Catching downloads");
        assert_eq!(say(Link::Closed, true), "Catches downloads when Chrome is open");
        assert_eq!(say(Link::Closed, false), "Off. The browser downloads files itself.");
        assert_eq!(say(Link::Gone { open: true }, false), "Chrome no longer has Swath. Connect it again.");
        assert_eq!(browser("Firefox", Link::Gone { open: false }, true, true), "Firefox forgets Swath when it closes. Connect it again.");
    }

    #[test]
    fn days() {
        // 2026-12-25 is day 20,812.
        assert_eq!(date(20_812), (2026, 12, 25));
        assert_eq!(date(11_016), (2000, 2, 29));
        assert_eq!(day(20_812, 20_812), "Today");
        assert_eq!(day(20_811, 20_812), "Yesterday");
        assert_eq!(day(20_808, 20_812), "21 December");
        assert_eq!(day(20_440, 20_812), "18 December 2025");
        assert_eq!(clock(14 * 60 + 5), "14:05");
    }
}
