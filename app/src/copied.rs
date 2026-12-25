//! "Ask about links I copied": offers what is in the clipboard once for each copy.
use crate::{small_windows::links, win};
use eframe::egui::{Context, OutputCommand};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
};
use swath_core::Download;

/// Whoever copies more than this copied a text, not some files.
const MOST: usize = 1000;

#[derive(Default)]
pub struct Copied {
    /// Number of the last copy that was looked at. None: none yet since Swath started.
    number: Option<u32>,
    /// Hash of the last links that were looked at, also from before the start.
    hash: Option<u64>,
    /// Hash of what Swath itself copied last.
    own: Option<u64>,
    /// Keeps `hash` for the next start, and nothing else: the links are the person's business.
    file: Option<PathBuf>,
}

/// The links in a text that is nothing but links, one per line.
fn only_links(text: &str) -> Option<String> {
    let (good, bad) = links(text);
    (!good.is_empty() && bad.is_empty() && good.len() <= MOST).then(|| good.join("\n"))
}

/// Stays the same from start to start. Another Rust version may change it; then one link is offered twice.
fn hash(links: &str) -> u64 {
    let mut h = DefaultHasher::new();
    links.hash(&mut h);
    h.finish()
}

impl Copied {
    pub fn load(file: PathBuf) -> Self {
        let hash = std::fs::read_to_string(&file).ok().and_then(|t| t.trim().parse().ok());
        Self { hash, file: Some(file), ..Self::default() }
    }

    /// There is nothing new, so the text need not even be read.
    pub fn knows(&self, number: u32) -> bool {
        self.number == Some(number)
    }

    /// Leaves out the copy with this number.
    pub fn skip(&mut self, number: u32) {
        self.number = Some(number);
    }

    /// The links to offer from this copy: only new ones, only once, and nothing that Swath copied.
    pub fn offer(&mut self, number: u32, text: &str, list: &[Download]) -> Option<String> {
        let before = self.number;
        let all = only_links(text);
        let now = all.as_deref().map(hash);
        // After a start only the hash can tell.
        let seen = before.map_or(self.hash == now, |n| n == number);
        let own = self.own.take().is_some_and(|h| Some(h) == now);
        self.note(number, now);
        let all = all.filter(|_| !seen && !own)?;
        let new: Vec<_> = all.lines().filter(|u| list.iter().all(|d| d.url != *u)).collect();
        (!new.is_empty()).then(|| new.join("\n"))
    }

    /// The links for a window that the person opened, also from between other words. It counts as an offer.
    pub fn by_hand(&mut self) -> Option<String> {
        let (number, text) = win::clipboard()?;
        let all = Some(links(&text).0).filter(|l| !l.is_empty() && l.len() <= MOST).map(|l| l.join("\n"));
        self.note(number, all.as_deref().map(hash));
        all
    }

    fn note(&mut self, number: u32, now: Option<u64>) {
        self.number = Some(number);
        if now.is_some() && self.hash != now {
            self.hash = now;
            if let (Some(file), Some(h)) = (&self.file, now) {
                _ = std::fs::write(file, h.to_string());
            }
        }
    }

    /// Notices what Swath copies in this frame. Call it after a window is drawn.
    pub fn watch(&mut self, ctx: &Context) {
        ctx.output_mut(|o| {
            o.commands.retain(|c| {
                let OutputCommand::CopyText(text) = c else { return true };
                self.own = only_links(text).as_deref().map(hash);
                !win::copied_in_test(text)
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "https://a.org/x.zip";
    const B: &str = "https://b.org/y.zip";

    fn with(url: &str) -> Vec<Download> {
        vec![crate::words::sample(url)]
    }

    #[test]
    fn a_copied_link_is_offered_once() {
        let mut c = Copied::default();
        assert_eq!(c.offer(1, &format!(" {A}\r\n"), &[]).as_deref(), Some(A), "a new link");
        assert!(c.knows(1));
        assert_eq!(c.offer(1, A, &[]), None, "the same copy");
        assert_eq!(c.offer(2, A, &[]).as_deref(), Some(A), "copied again");
        assert_eq!(c.offer(3, "some words", &[]), None);
        assert_eq!(c.offer(4, &format!("look at {A}"), &[]), None, "mixed text");
        assert_eq!(c.offer(5, "", &[]), None);
        assert_eq!(c.offer(5, "\"D:\\My files\\a.pdf\"", &[]), None, "a file copied by Swath");
        assert_eq!(c.offer(6, &"https://a.org/x ".repeat(60), &[]).as_deref(), Some("https://a.org/x"));
        let many: String = (0..=MOST).map(|i| format!("https://a.org/{i} ")).collect();
        assert_eq!(c.offer(7, &many, &[]), None, "too many");
    }

    #[test]
    fn links_in_the_list_are_left_out() {
        let mut c = Copied::default();
        assert_eq!(c.offer(1, A, &with(A)), None);
        assert_eq!(c.offer(1, A, &[]), None, "gone from the list, but not copied again");
        assert_eq!(c.offer(2, &format!("{A}\n{B}"), &with(A)).as_deref(), Some(B));
    }

    #[test]
    fn a_refused_link_stays_refused_after_a_start() {
        let file = std::env::temp_dir().join(format!("swath-copied-{}.txt", std::process::id()));
        _ = std::fs::remove_file(&file);
        let start = || Copied::load(file.clone());
        assert!(start().offer(1, A, &[]).is_some());
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(kept.parse::<u64>().is_ok(), "only a number, not the link: {kept}");
        let mut c = start();
        assert_eq!(c.offer(9, A, &[]), None);
        assert_eq!(c.offer(9, A, &[]), None);
        assert!(c.offer(10, A, &[]).is_some(), "copied again after the start");
        assert!(start().offer(11, B, &[]).is_some());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn swaths_own_copies_are_left_out() {
        let mut c = Copied { own: Some(hash(A)), ..Default::default() };
        assert_eq!(c.offer(1, A, &[]), None);
        assert!(c.offer(2, A, &[]).is_some(), "copied again, somewhere else");
        let mut c = Copied { own: Some(hash(A)), ..Default::default() };
        assert!(c.offer(1, B, &[]).is_some());
    }

    #[test]
    fn switching_it_on_leaves_out_what_is_there() {
        let mut c = Copied::default();
        c.skip(5);
        assert_eq!(c.offer(5, A, &[]), None);
        // The next start has only the hash to go by.
        let mut next = Copied { hash: c.hash, ..Default::default() };
        assert_eq!(next.offer(5, A, &[]), None);
        assert!(c.offer(6, B, &[]).is_some());
    }
}
