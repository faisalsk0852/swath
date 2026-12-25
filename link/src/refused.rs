//! Why there was no download for the button on a video. The page only says that it did not work.
use std::{fs, io, path::Path};
use swath_core::{date, host, now};

/// In the data folder. No line for a click, and no window either, means that the extension itself found nothing to
/// ask for.
pub const FILE: &str = "refused-videos.txt";
const LINES: usize = 20;

/// Adds a line: the time, the host of the link and the reason. Nothing else of the link gets there, for it can hold
/// a key, or tell what somebody watches.
// shortcut: of two at the same moment one can get lost. Lock the file if that ever matters.
pub fn note(url: &str, why: &str, data_dir: &Path) -> io::Result<()> {
    let file = data_dir.join(FILE);
    let old = fs::read_to_string(&file).unwrap_or_default();
    let (now, host, why) = (now(), host(url).unwrap_or_default(), why.replace(char::is_control, " "));
    let ((y, m, d), minute) = (date((now / 86_400) as i64), now % 86_400 / 60);
    let line = format!("{y}-{m:02}-{d:02} {:02}:{:02} UTC, {host}: {why}", minute / 60, minute % 60);
    let lines: Vec<&str> = old.lines().chain([&*line]).collect();
    fs::create_dir_all(data_dir)?;
    fs::write(file, lines[lines.len().saturating_sub(LINES)..].join("\n") + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_last_lines_and_only_the_host() {
        let dir = std::env::temp_dir().join(format!("swath-refused-videos-{}", std::process::id()));
        for n in 0..25 {
            note("https://me:pw@CDN.example.org:444/A-title/1.m3u8?key=secret", &format!("Reason\n{n}."), &dir).unwrap();
        }
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), LINES);
        for (n, line) in lines.iter().enumerate() {
            let (time, rest) = line.split_once(" UTC, ").unwrap();
            assert!(time.len() == 16 && time.starts_with("20"), "{line}");
            assert_eq!(rest, format!("cdn.example.org: Reason {}.", n + 5));
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
