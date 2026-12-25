//! What people write about Swath, with pictures and videos, without an account anywhere. Rules: docs/FEEDBACK.md.
//! It goes to the service in `service/`, which makes an entry at GitHub of it. The window is in small_windows.rs.
use crate::{shared::Engine, update::VERSION, win, words};
use eframe::egui::{ColorImage, Context};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
};
use swath_core::Why;

/// Where the service is. Empty: the buttons open the forms at GitHub, which need an account there.
const SERVICE: &str = "https://swath-service.vercel.app";

/// The service has the same limits.
pub const LETTERS: usize = 5000;
pub const FILES: usize = 3;
const SIZE: u64 = 25_000_000;
const PART: usize = 4_000_000;
/// The endings that the service knows by their first bytes.
const PICTURES: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];
const VIDEOS: [&str; 5] = ["mp4", "m4v", "mov", "webm", "mkv"];

fn service() -> Option<String> {
    let given = if std::env::var_os("SWATH_DATA_DIR").is_some() { std::env::var("SWATH_FEEDBACK").ok() } else { None };
    given.or_else(|| Some(SERVICE.to_owned())).filter(|s| !s.is_empty() || cfg!(feature = "demo"))
}

/// Nobody needs an account.
pub fn is_open_to_all() -> bool {
    service().is_some()
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Topic {
    #[default]
    Problem,
    Idea,
}

#[derive(Clone)]
enum Source {
    Disk(PathBuf),
    Copied(Arc<Vec<u8>>),
}

#[derive(Clone)]
pub struct Attached {
    pub name: String,
    pub size: u64,
    pub video: bool,
    /// Why it cannot go along.
    pub wrong: Option<String>,
    source: Source,
}

impl Attached {
    fn new(name: String, size: u64, source: Source) -> Self {
        let ending = name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase());
        let video = VIDEOS.contains(&&*ending);
        let wrong = match size {
            _ if !video && !PICTURES.contains(&&*ending) => Some("Only pictures and videos can go along.".into()),
            0 => Some("This file is empty.".into()),
            SIZE.. if size > SIZE => Some(format!("{} is too big. The limit is {}.", words::size(size), words::size(SIZE))),
            _ => None,
        };
        Self { name, size, video, wrong, source }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Step {
    #[default]
    Writing,
    Sending,
    /// Its number in the list and its address.
    Sent(u64, String),
    Failed(String),
}

type Answer = Result<(u64, String), String>;

/// What the window is about. It stays when the window closes, until it has been sent.
#[derive(Default)]
pub struct Feedback {
    pub open: bool,
    pub topic: Topic,
    pub text: String,
    pub files: Vec<Attached>,
    pub step: Step,
    /// Bytes of the files that are there.
    sent: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    answer: Option<mpsc::Receiver<Answer>>,
}

impl Feedback {
    pub fn start(&mut self, topic: Topic) {
        (self.open, self.topic) = (true, topic);
    }

    pub fn close(&mut self) {
        self.cancel();
        self.open = false;
        match self.step {
            Step::Sent(..) => *self = Self::default(),
            _ => self.step = Step::Writing,
        }
    }

    pub fn is_ready(&self) -> bool {
        !self.text.trim().is_empty() && self.files.iter().all(|f| f.wrong.is_none()) && self.step != Step::Sending
    }

    pub fn has_room(&self) -> bool {
        self.files.len() < FILES && self.step != Step::Sending
    }

    pub fn add(&mut self, file: &Path) {
        if self.has_room() {
            let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let size = std::fs::metadata(file).map_or(0, |m| m.len());
            self.files.push(Attached::new(name, size, Source::Disk(file.to_owned())));
        }
    }

    /// A picture from the clipboard, such as a screenshot. `minute`: the time of day.
    pub fn paste(&mut self, image: &ColorImage, minute: u16) {
        if self.has_room() && let Some(png) = png(image) {
            let name = format!("Screenshot {}.png", words::clock(minute).replace(':', "."));
            self.files.push(Attached::new(name, png.len() as u64, Source::Copied(png.into())));
        }
    }

    /// Bytes that are there, and all.
    pub fn progress(&self) -> (u64, u64) {
        let all = self.files.iter().map(|f| f.size).sum();
        (self.sent.load(Relaxed).min(all), all)
    }

    pub fn cancel(&mut self) {
        self.stop.store(true, Relaxed);
        self.answer = None;
        if self.step == Step::Sending {
            self.step = Step::Writing;
        }
    }

    pub fn send(&mut self, engine: &Engine, ctx: &Context) {
        let Some(service) = service().filter(|_| self.is_ready()) else { return };
        // New ones each time: a thread that was told to stop may still be there.
        (self.step, self.sent, self.stop) = (Step::Sending, Arc::default(), Arc::default());
        let (tell, told) = mpsc::channel();
        self.answer = Some(told);
        let (engine, ctx, window) = (engine.clone(), ctx.clone(), ctx.viewport_id());
        let (text, files, topic) = (self.text.trim().to_owned(), self.files.clone(), self.topic);
        let (sent, stop) = (self.sent.clone(), self.stop.clone());
        std::thread::spawn(move || {
            _ = tell.send(send(&engine, &service, topic, &text, &files, &sent, &stop));
            ctx.request_repaint_of(window);
        });
    }

    /// In every frame of the window.
    pub fn follow(&mut self) {
        let news = match self.answer.as_ref().map(|a| a.try_recv()) {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return,
            Some(news) => news.unwrap_or(Err("Something went wrong.".into())),
        };
        self.answer = None;
        self.step = match news {
            Ok((number, url)) => Step::Sent(number, url),
            Err(why) => {
                let all = if self.files.is_empty() { "Your text stays here." } else { "Your text and files stay here." };
                Step::Failed(format!("Could not send it. {why} {all}"))
            }
        };
    }

    #[cfg(any(test, feature = "demo"))]
    pub fn pretend(&mut self, files: &[(&str, u64)], step: Step, sent: u64) {
        self.files = files.iter().map(|(n, size)| Attached::new((*n).into(), *size, Source::Copied(Arc::default()))).collect();
        self.sent.store(sent, Relaxed);
        self.step = step;
    }
}

fn send(engine: &Engine, service: &str, topic: Topic, text: &str, files: &[Attached], sent: &AtomicU64, stop: &AtomicBool) -> Answer {
    let post = |what: &str, kind: &str, body: Vec<u8>| -> Result<Value, String> {
        let went = engine.post(&format!("{service}/api/{what}"), kind, body, || !stop.load(Relaxed));
        answer(went)
    };
    let mut all = vec![];
    for f in files {
        let read;
        let bytes: &[u8] = match &f.source {
            Source::Copied(b) => b,
            Source::Disk(path) => {
                read = std::fs::read(path).map_err(|_| format!("\"{}\" cannot be read.", f.name))?;
                &read
            }
        };
        if bytes.is_empty() || bytes.len() as u64 > SIZE {
            return Err(format!("\"{}\" has changed. Take it out and add it again.", f.name));
        }
        let mut parts = vec![];
        // shortcut: the bar moves by whole parts, stream the body when that looks slow on slow lines.
        for part in bytes.chunks(PART) {
            let v = post("part", "application/octet-stream", part.to_vec())?;
            parts.push(v["id"].as_str().ok_or(NONSENSE)?.to_owned());
            sent.fetch_add(part.len() as u64, Relaxed);
        }
        all.push(parts);
    }
    let kind = if topic == Topic::Idea { "idea" } else { "problem" };
    let body = json!({ "kind": kind, "text": text, "swath": VERSION, SYSTEM: win::version(), "files": all });
    let v = post("send", "application/json", body.to_string().into_bytes())?;
    let url = v["url"].as_str().filter(|u| u.starts_with("https://github.com/")).ok_or(NONSENSE)?;
    Ok((v["number"].as_u64().ok_or(NONSENSE)?, url.to_owned()))
}

/// The service names the system of the person by this.
const SYSTEM: &str = if cfg!(windows) { "windows" } else { "macos" };
const NONSENSE: &str = "The answer of the server makes no sense.";

/// What the service said, or a sentence about why it did not work.
fn answer(went: Result<(u16, Vec<u8>), Why>) -> Result<Value, String> {
    let (status, body) = went.map_err(|w| match w {
        Why::Offline => "You're offline.".into(),
        w => words::plain(&w),
    })?;
    let v = serde_json::from_slice::<Value>(&body).ok();
    match (status, v) {
        (200, Some(v)) => Ok(v),
        // Its own words, and not those of anything that stands in between.
        (400..500, Some(v)) if v["error"].is_string() => {
            Err(v["error"].as_str().unwrap_or_default().chars().filter(|c| !c.is_control()).take(120).collect())
        }
        _ => Err("The server has a problem. Try again later.".into()),
    }
}

fn png(image: &ColorImage) -> Option<Vec<u8>> {
    let [width, height] = image.resolution().map(|n| n as u32);
    let mut out = vec![];
    let mut e = png::Encoder::new(&mut out, width, height);
    e.set_color(png::ColorType::Rgb);
    e.set_compression(png::Compression::Fast);
    let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    let mut w = e.write_header().ok()?;
    w.write_image_data(&bytes).ok()?;
    w.finish().ok()?;
    Some(out)
}

/// For the file dialog of the system.
pub fn endings() -> String {
    PICTURES.iter().chain(&VIDEOS).map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";")
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;

    #[test]
    fn only_pictures_and_videos_up_to_the_limit() {
        let mut f = Feedback { text: "It broke".into(), ..Default::default() };
        assert!(f.is_ready());
        f.pretend(&[("a.PNG", 5), ("b.mp4", SIZE)], Step::Writing, 0);
        assert!(f.is_ready() && !f.files[0].video && f.files[1].video && f.has_room());
        for (name, size, why) in [("a.exe", 5, "Only pictures"), ("png", 5, "Only pictures"), ("a.jpg", 0, "empty"), ("a.mov", 61_000_000, "61 MB is too big. The limit is 25 MB.")] {
            f.pretend(&[(name, size)], Step::Writing, 0);
            assert!(f.files[0].wrong.as_ref().is_some_and(|w| w.contains(why)) && !f.is_ready(), "{name}");
        }
        f.pretend(&[("a.png", 1); 3], Step::Writing, 0);
        f.paste(&ColorImage::filled([2, 2], Color32::RED), 0);
        assert!(!f.has_room() && f.files.len() == 3);
        (f.files, f.text) = (vec![], " \n".into());
        assert!(!f.is_ready());
    }

    #[test]
    fn a_screenshot_is_a_picture() {
        let mut f = Feedback::default();
        f.paste(&ColorImage::new([2, 1], vec![Color32::RED, Color32::from_rgb(1, 2, 3)]), 14 * 60 + 5);
        let Source::Copied(bytes) = &f.files[0].source else { panic!() };
        assert_eq!((f.files[0].name.as_str(), f.files[0].size, &f.files[0].wrong), ("Screenshot 14.05.png", bytes.len() as u64, &None));
        let mut r = png::Decoder::new(std::io::Cursor::new(&**bytes)).read_info().unwrap();
        let mut pixels = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut pixels).unwrap();
        assert_eq!(pixels, [255, 0, 0, 1, 2, 3]);
    }

    #[test]
    fn says_why_and_keeps_everything() {
        let says = |status: u16, body: &str| answer(Ok((status, body.into()))).unwrap_err();
        assert_eq!(answer(Ok((200, br#"{"id":"x"}"#.into()))).unwrap()["id"], "x");
        assert_eq!(says(429, r#"{"error":"Try again\n in an hour."}"#), "Try again in an hour.");
        for (status, body) in [(200, "<html>"), (404, "<html>"), (403, "{}"), (500, r#"{"error":"inside"}"#), (302, "")] {
            assert_eq!(says(status, body), "The server has a problem. Try again later.", "{status}");
        }
        assert_eq!(answer(Err(Why::Offline)).unwrap_err(), "You're offline.");
        let mut f = Feedback { open: true, text: "It broke".into(), ..Default::default() };
        let (tell, told) = mpsc::channel();
        (f.step, f.answer) = (Step::Sending, Some(told));
        f.follow();
        assert!(f.step == Step::Sending && !f.is_ready());
        tell.send(Err("You're offline.".into())).unwrap();
        f.follow();
        assert_eq!(f.step, Step::Failed("Could not send it. You're offline. Your text stays here.".into()));
        assert!(f.is_ready());
        // The window closes and comes back: everything is there. After it was sent, nothing is.
        f.close();
        f.start(Topic::Idea);
        assert_eq!((f.text.as_str(), &f.step, f.topic), ("It broke", &Step::Writing, Topic::Idea));
        f.step = Step::Sent(1, String::new());
        f.close();
        assert!(f.text.is_empty() && f.step == Step::Writing);
    }
}
