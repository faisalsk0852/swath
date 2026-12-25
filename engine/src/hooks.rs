//! What a test needs and must never do to the real PC. Exists only with the feature `hooks`,
//! which only the engine's own tests switch on.
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::{
    collections::HashMap,
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};
use windows_sys::Win32::Foundation::ERROR_DISK_FULL;

/// A root certificate (DER) that engines started from now on trust, on top of Windows' own.
pub static ROOT: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// This computer has no connection, as far as `offline.test` is concerned.
pub static OFFLINE: AtomicBool = AtomicBool::new(false);
/// Bytes that still fit into a folder, whatever the drive says.
pub static ROOM: Mutex<Vec<(PathBuf, u64)>> = Mutex::new(vec![]);
/// The only way for a test to the person's real Recycle Bin.
pub static REAL_BIN: AtomicBool = AtomicBool::new(false);
/// Files deleted from this folder go to the other one instead of the Recycle Bin. Without one they are gone.
pub static BIN: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(vec![]);
/// Minutes after midnight for the engine with this data folder.
pub static CLOCK: Mutex<Option<HashMap<PathBuf, u16>>> = Mutex::new(None);

/// How much longer each save takes for the engine with this data folder.
pub static SLOW_SAVE: Mutex<Vec<(PathBuf, Duration)>> = Mutex::new(vec![]);
/// Joining in this folder hangs, whatever anyone wants, for as long as this is on the list.
pub static HANG: Mutex<Vec<PathBuf>> = Mutex::new(vec![]);

pub fn slow_save(data_dir: &Path) {
    let wait = SLOW_SAVE.lock().unwrap().iter().find(|s| s.0 == data_dir).map(|s| s.1);
    wait.into_iter().for_each(std::thread::sleep);
}
pub fn hang(folder: &Path) {
    while HANG.lock().unwrap().iter().any(|h| folder.starts_with(h)) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn root() -> Vec<reqwest::Certificate> {
    ROOT.lock().unwrap().iter().map(|der| reqwest::Certificate::from_der(der).unwrap()).collect()
}

/// Some for names under `.test`.
pub fn offline(host: &str) -> Option<bool> {
    host.ends_with(".test").then(|| host == "offline.test" && OFFLINE.load(Relaxed))
}

/// Names under `.test` are this computer; the others are asked as usual.
pub struct Names;
impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let all: Addrs = match offline(name.as_str()) {
                Some(true) => return Err(io::Error::from_raw_os_error(11001).into()),
                Some(false) => Box::new([SocketAddr::from(([127, 0, 0, 1], 0))].into_iter()),
                None => Box::new(tokio::net::lookup_host((name.as_str(), 0)).await?.collect::<Vec<_>>().into_iter()),
            };
            Ok(all)
        })
    }
}

pub fn room(path: &Path) -> Option<u64> {
    ROOM.lock().unwrap().iter().find(|r| path.starts_with(&r.0)).map(|r| r.1)
}
/// As a full drive does it: a write that does not fit fails as a whole.
pub fn write(path: &Path, n: u64) -> io::Result<()> {
    let mut all = ROOM.lock().unwrap();
    let Some((_, left)) = all.iter_mut().find(|r| path.starts_with(&r.0)) else { return Ok(()) };
    *left = left.checked_sub(n).ok_or(io::Error::from_raw_os_error(ERROR_DISK_FULL as i32))?;
    Ok(())
}

pub fn recycle(path: &Path) -> Option<io::Result<()>> {
    if REAL_BIN.load(Relaxed) {
        return None;
    }
    let to = BIN.lock().unwrap().iter().find(|b| path.starts_with(&b.0)).map(|b| b.1.clone());
    Some(match to {
        Some(to) => fs::create_dir_all(&to).and_then(|_| fs::rename(path, to.join(path.file_name().unwrap()))),
        None => fs::remove_file(path),
    })
}

pub fn minute(data_dir: &Path) -> Option<u16> {
    CLOCK.lock().unwrap().as_ref()?.get(data_dir).copied()
}
