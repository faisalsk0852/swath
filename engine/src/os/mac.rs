//! What only the Mac does this way. `windows.rs` has the same functions.
use crate::lock;
use libc::{EDQUOT, EINVAL, ENOSPC, ENOTSUP, ENOTTY, EOPNOTSUPP};
use objc2::{rc::autoreleasepool, runtime::AnyObject};
use objc2_foundation::*;
use std::{
    error::Error,
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{self, Read, Write},
    mem::zeroed,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    os::{
        fd::AsRawFd,
        macos::fs::MetadataExt,
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    ptr::null_mut,
    sync::{
        Mutex,
        atomic::{AtomicI32, Ordering::Relaxed},
    },
};
use system_configuration::network_reachability::{ReachabilityFlags, SCNetworkReachability};

/// Codes of errors: no room, the other end of a move is on another drive, nobody listens at the port.
pub const FULL: [i32; 2] = [ENOSPC, EDQUOT];
pub const OTHER_DRIVE: i32 = libc::EXDEV;
pub const REFUSED: i32 = libc::ECONNREFUSED;

/// How a browser on this system calls itself; all of them stay at this version and "Intel".
pub const AGENT: &str = concat!("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Swath/", env!("CARGO_PKG_VERSION"));

// Files

/// A new file or folder that is not on the list yet. Without `keep` it goes again.
// shortcut: a kill within the milliseconds before `keep` leaves one with nothing in it, still with the ending of
// a partial file, for macOS cannot delete a file when its program ends. Note the name on the list first when
// that turns up in practice.
pub struct New(pub Option<PathBuf>);

impl New {
    pub fn file(path: &Path) -> io::Result<New> {
        File::options().write(true).create_new(true).open(path).map(|_| New(Some(path.into())))
    }

    pub fn folder(path: &Path) -> io::Result<New> {
        fs::create_dir(path).map(|_| New(Some(path.into())))
    }

    pub fn keep(mut self) -> io::Result<()> {
        self.0 = None;
        Ok(())
    }
}

impl Drop for New {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            _ = if p.is_dir() { fs::remove_dir(p) } else { fs::remove_file(p) };
        }
    }
}

/// The ids of the folders that one of our threads works in.
static HELD: Mutex<Vec<String>> = Mutex::new(vec![]);

pub struct Held(String);

/// While this is there, nobody in this program deletes the folder or gives it another name. And its id.
// shortcut: macOS lets other programs do both. Then the thread in it finds nothing any more and gives up; only
// a new folder that takes the name within that time could get its files. Work through `openat` when that turns up.
pub fn hold(folder: &Path) -> io::Result<(Held, String)> {
    // Locked first, so that `remove_folder` cannot come in between.
    let mut all = lock(&HELD);
    let id = id_of(&look(folder)?)?;
    all.push(id.clone());
    Ok((Held(id.clone()), id))
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut all = lock(&HELD);
        if let Some(n) = all.iter().position(|id| *id == self.0) {
            all.swap_remove(n);
        }
    }
}

fn not_held(all: &[String], path: &Path) -> io::Result<()> {
    let held = !all.is_empty() && look(path).and_then(|f| id_of(&f)).is_ok_and(|id| all.contains(&id));
    if held { Err(io::Error::from_raw_os_error(libc::EBUSY)) } else { Ok(()) }
}

/// What the system itself puts into folders. It goes with them. Finder makes this one wherever somebody looks.
pub fn of_system(name: &OsStr) -> bool {
    name == ".DS_Store"
}

/// Deletes an empty folder that nobody holds.
pub fn remove_folder(folder: &Path) -> io::Result<()> {
    let all = lock(&HELD);
    not_held(&all, folder)?;
    _ = fs::remove_file(folder.join(".DS_Store"));
    fs::remove_dir(folder)
}

/// The drive of a path. An external one has a folder in `/Volumes` for as long as it is plugged in.
pub fn root(path: &Path) -> Option<&Path> {
    let volumes = Path::new("/Volumes");
    path.ancestors().find(|p| p.parent() == Some(volumes)).or(path.ancestors().last())
}

/// This handle follows the file when it gets another name, and is in nobody's way.
pub fn look(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub fn id_of(f: &File) -> io::Result<String> {
    const FORMAT: usize = libc::VOL_CAPABILITIES_FORMAT;
    let m = f.metadata()?;
    // The number of the device is another one after each start of the Mac.
    let drive = of_drive::<[u8; 16]>(f, libc::ATTR_VOL_UUID).map_or(0, u128::from_be_bytes);
    let can = of_drive::<[libc::vol_capabilities_set_t; 2]>(f, libc::ATTR_VOL_CAPABILITIES);
    // Files on this drive have lasting numbers: APFS and Mac OS Extended, which use none a second time.
    let numbered = can.is_some_and(|[can, known]| can[FORMAT] & known[FORMAT] & libc::VOL_CAP_FMT_PERSISTENTOBJECTIDS != 0);
    Ok(match numbered {
        true => format!("{drive:x}:{:x}", m.st_ino()),
        // shortcut: FAT has only the time it was made. With another size it is another file; compare more when
        // equal sizes turn up on memory cards. The size of a folder grows with what is in it.
        false => {
            let size = if m.is_dir() { 0 } else { m.len() };
            format!("{drive:x}:made {:x}.{:x} {size}", m.st_birthtime(), m.st_birthtime_nsec())
        }
    })
}

/// One fact about the drive that a file is on. None when the drive does not tell.
/// `T` has to be what getattrlist(2) says for `what`, made of plain numbers.
fn of_drive<T: Copy>(f: &File, what: libc::attrgroup_t) -> Option<T> {
    #[repr(C, packed(4))]
    struct Answer<T> {
        size: u32,
        fact: T,
    }
    // SAFETY: both are made of numbers, for which zero is fine.
    let (mut ask, mut answer): (libc::attrlist, Answer<T>) = unsafe { (zeroed(), zeroed()) };
    (ask.bitmapcount, ask.volattr) = (libc::ATTR_BIT_MAP_COUNT, libc::ATTR_VOL_INFO | what);
    let size = size_of_val(&answer);
    // SAFETY: the file is open, and the answer has room for `size` bytes.
    let r = unsafe { libc::fgetattrlist(f.as_raw_fd(), (&raw mut ask).cast(), (&raw mut answer).cast(), size, 0) };
    (r == 0 && answer.size as usize == size).then_some(answer.fact)
}

pub fn write_at(f: &File, data: &[u8], at: u64) -> io::Result<usize> {
    f.write_all_at(data, at).map(|_| data.len())
}

/// Until this returns, a power cut can take what was written. `sync_all` is F_FULLFSYNC here, which also
/// empties the memory of the drive itself; fsync(2) alone does not.
pub fn flush(f: &File) -> io::Result<()> {
    match f.sync_all() {
        // Network drives and some others do not know it. They get what they can do.
        Err(e) if matches!(e.raw_os_error(), Some(ENOTSUP | EOPNOTSUPP | ENOTTY | EINVAL)) => {
            // SAFETY: the file is open.
            ok(unsafe { libc::fsync(f.as_raw_fd()) })
        }
        r => r,
    }
}

/// Until then a power cut can take a new name, although it leaves the file.
pub fn flush_folder(folder: &Path) {
    _ = look(folder).and_then(|f| flush(&f));
}

/// On APFS every file is sparse by itself: what nobody wrote takes no room.
pub fn set_sparse(_: &File, _: bool) -> io::Result<()> {
    Ok(())
}

/// A flushed copy, or none at all. What is at `to` already is ours.
pub fn copy(from: &Path, to: &Path, quit: &AtomicI32) -> io::Result<()> {
    let go = || {
        let (mut source, mut target) = (File::open(from)?, File::options().write(true).truncate(true).open(to)?);
        let mut buf = vec![0; 1 << 20];
        loop {
            if quit.load(Relaxed) != 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            match source.read(&mut buf)? {
                0 => break,
                n => target.write_all(&buf[..n])?,
            }
        }
        // The mark of the web, tags of Finder and the like. Not every drive can keep them.
        // SAFETY: both files are open, and without a state it needs no memory of ours.
        unsafe { libc::fcopyfile(source.as_raw_fd(), target.as_raw_fd(), null_mut(), libc::COPYFILE_XATTR) };
        let m = source.metadata()?;
        _ = target.set_permissions(m.permissions());
        _ = m.modified().and_then(|t| target.set_modified(t));
        flush(&target)
    };
    go().inspect_err(|_| _ = fs::remove_file(to))
}

/// `fs::rename` always overwrites, this one only when `replace` says so.
pub fn rename(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    not_held(&lock(&HELD), from)?;
    if replace {
        return fs::rename(from, to);
    }
    let (a, b) = (text(from)?, text(to)?);
    // SAFETY: both paths end in zero.
    match ok(unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) }) {
        // shortcut: FAT and some network drives cannot refuse to overwrite, so another program that makes a file
        // of this name between these two lines loses it. Take the name with an empty file first when that turns up.
        Err(e) if matches!(e.raw_os_error(), Some(ENOTSUP | EOPNOTSUPP)) => {
            static ONE: Mutex<()> = Mutex::new(());
            let _one = lock(&ONE);
            if to.symlink_metadata().is_ok() { Err(io::ErrorKind::AlreadyExists.into()) } else { fs::rename(from, to) }
        }
        r => r,
    }
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kLSQuarantineAgentNameKey: &'static NSString;
    static kLSQuarantineTypeKey: &'static NSString;
    static kLSQuarantineTypeWebDownload: &'static NSString;
    static kLSQuarantineDataURLKey: &'static NSString;
}

/// Tells macOS that the file came from the internet, so that it checks programs before they run.
/// `url` is without secrets: it stays in a list of all downloads, and Finder shows the host.
pub fn mark_from_web(path: &Path, url: &str) {
    autoreleasepool(|_| {
        let (Some(file), Some(url)) = (NSURL::from_file_path(path), NSURL::URLWithString(&NSString::from_str(url))) else { return };
        let name = NSString::from_str("Swath");
        // SAFETY: these are strings that live as long as the program, and the values are of the types that
        // LSQuarantine.h names for them.
        unsafe {
            let keys = [kLSQuarantineAgentNameKey, kLSQuarantineTypeKey, kLSQuarantineDataURLKey];
            let values: [&AnyObject; 3] = [&name, kLSQuarantineTypeWebDownload, &url];
            let all = NSDictionary::from_slices(&keys, &values);
            _ = file.setResourceValue_forKey_error(Some(&all), NSURLQuarantinePropertiesKey);
        }
    });
}

/// Moves a file to the Trash. A drive without one keeps the file. `Interrupted`: trying again does not help.
pub fn recycle(path: &Path) -> io::Result<()> {
    autoreleasepool(|_| {
        let url = NSURL::from_file_path(path).ok_or(io::ErrorKind::InvalidInput)?;
        let done = NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None);
        done.map_err(|e| io::Error::new(io::ErrorKind::Interrupted, e.localizedDescription().to_string()))
    })
}

/// Bytes this user may still write; `dir` must exist.
pub fn free_space(dir: &Path) -> Option<u64> {
    autoreleasepool(|_| {
        let url = NSURL::from_file_path(dir)?;
        let room = |key: &NSURLResourceKey| {
            let mut n = None;
            // SAFETY: both keys have a number as their value, and `downcast` makes sure of it.
            unsafe { url.getResourceValue_forKey_error(&mut n, key) }.ok()?;
            u64::try_from(n?.downcast::<NSNumber>().ok()?.longLongValue()).ok()
        };
        // SAFETY: strings that live as long as the program.
        let (now, freed) =
            unsafe { (NSURLVolumeAvailableCapacityKey, NSURLVolumeAvailableCapacityForImportantUsageKey) };
        // The second also counts what macOS throws away when somebody needs the room, and is what Finder shows.
        // Drives other than APFS say 0 to it.
        room(now).max(room(freed))
    })
}

/// 0 is good, as for most calls of this system.
fn ok(r: i32) -> io::Result<()> {
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Zero-terminated.
fn text(p: &Path) -> io::Result<CString> {
    Ok(CString::new(p.as_os_str().as_bytes())?)
}

// The network

/// Nobody knows a host of this name, or nobody could be asked. getaddrinfo's own codes do not come with the error.
pub fn no_host(e: &reqwest::Error, _: Option<i32>) -> bool {
    e.is_dns()
}

/// The code in an error of a secure connection. The library shows it only as text for developers:
/// `Error { code: -67843, message: "..." }`
pub fn tls_code(e: &(dyn Error + 'static)) -> Option<i32> {
    format!("{e:?}").strip_prefix("Error { code: ")?.split([',', ' ']).next()?.parse().ok()
}

/// Expired, for another name, unknown issuer, revoked and so on. Anything else that goes wrong with a secure
/// connection can be a busy server and may pass.
pub fn bad_certificate(code: i32) -> bool {
    /// errSecIncompleteCertRevocationCheck: nobody could be asked whether it is revoked.
    const NOT_ASKED: i32 = -67635;
    // From SecBase.h and SecureTransport.h. The library checks a certificate by itself when the handshake is
    // nearly done, and only that check has codes from the first range.
    matches!(code, -67904..=-67585 | -25318 | -9843 | -9815..=-9812 | -9808 | -9807) && code != NOT_ASKED
}

/// The server speaks only TLS 1.3. errSSLPeerProtocolVersion: it has answered with the alert "protocol version".
pub fn wants_newer(code: i32) -> bool {
    code == -9836
}

/// Is there a way out of this Mac, by the old or the new kind of address? Addresses of its own say nothing
/// about that: virtual machines and VPNs have some without any line.
pub fn online() -> bool {
    let any = [SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)), SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))];
    any.into_iter().any(|to| match SCNetworkReachability::from(to).reachability() {
        Ok(f) => f.contains(ReachabilityFlags::REACHABLE) && !f.contains(ReachabilityFlags::CONNECTION_REQUIRED),
        // Not known, so nobody should say that it is offline.
        Err(_) => true,
    })
}

// Another program

/// A program with all that it starts. Dropping this ends every one of them.
// shortcut: when Swath itself is killed, the program goes on until it has its answer, some seconds. Let it watch
// a pipe when that turns out to matter.
pub struct Tree {
    pub child: Child,
}

impl Tree {
    /// In a group of its own, so that one signal reaches all.
    pub fn start(mut c: Command) -> io::Result<Tree> {
        Ok(Tree { child: c.process_group(0).spawn()? })
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: only a signal, to the group that `start` has made.
        unsafe { libc::killpg(self.child.id() as i32, libc::SIGKILL) };
        _ = self.child.wait();
    }
}

/// A new file is not allowed to be started.
pub fn may_run(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

pub fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    // CommonCrypto, in the library that every program has.
    unsafe extern "C" {
        fn CC_SHA256(data: *const u8, len: u32, md: *mut u8) -> *mut u8;
    }
    let (length, mut sum) = (u32::try_from(data.len()).ok()?, [0; 32]);
    // SAFETY: `data` and `sum` are as long as this says.
    unsafe { CC_SHA256(data.as_ptr(), length, sum.as_mut_ptr()) };
    Some(sum)
}

// The rest

/// Minutes after midnight on the clock on the wall.
pub fn local_minute() -> u16 {
    // SAFETY: `t` is made of numbers and null pointers, and both calls get valid places.
    unsafe {
        let (now, mut t) = (libc::time(null_mut()), zeroed::<libc::tm>());
        libc::localtime_r(&now, &mut t);
        (t.tm_hour * 60 + t.tm_min) as u16
    }
}

/// macOS gives a program 256 open files and connections. Eight downloads with 32 connections need more.
pub fn more_files() {
    /// OPEN_MAX in sys/syslimits.h: setrlimit(2) takes nothing above it.
    const MOST: libc::rlim_t = 10_240;
    // SAFETY: `l` is made of numbers and a valid place for both calls.
    unsafe {
        let mut l = zeroed::<libc::rlimit>();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 && l.rlim_cur < MOST {
            l.rlim_cur = l.rlim_max.min(MOST);
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::{self, tests::Temp};
    use std::{os::unix::fs::MetadataExt as _, time::SystemTime};

    #[test]
    fn ids_last() {
        let t = Temp::new();
        let (a, folder) = (t.0.join("a"), t.0.join("folder"));
        fs::write(&a, "1").unwrap();
        fs::create_dir(&folder).unwrap();
        let ids = || [&a, &folder].map(|p| file::id(p).unwrap());
        let before = ids();
        // The drive has a name of its own, for its number changes with each start of the Mac.
        assert!(before.iter().all(|id| !id.starts_with("0:") && !id.contains("made")), "{before:?}");
        fs::write(&a, "123").unwrap();
        (0..100).for_each(|n| fs::write(folder.join(n.to_string()), "1").unwrap());
        // On old drives a time in the past also changes when the file was made.
        File::options().write(true).open(&a).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(ids(), before);
    }

    #[test]
    fn what_nobody_wrote_takes_no_room() {
        let t = Temp::new();
        let f = File::create(t.0.join("a")).unwrap();
        f.set_len(1 << 30).unwrap();
        write_at(&f, b"end", (1 << 30) - 3).unwrap();
        flush(&f).unwrap();
        assert!(f.metadata().unwrap().blocks() * 512 < 1 << 24, "{}", f.metadata().unwrap().blocks());
    }

    #[test]
    fn copies_keep_the_mark_and_the_time() {
        let t = Temp::new();
        let (a, b) = (t.0.join("a"), t.0.join("b"));
        fs::write(&a, vec![7; 3 << 20]).unwrap();
        file::mark_from_web(&a, "https://example.org/a");
        let day = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        File::options().write(true).open(&a).unwrap().set_modified(day).unwrap();
        File::create(&b).unwrap();
        let id = file::id(&b).unwrap();
        copy(&a, &b, &AtomicI32::new(0)).unwrap();
        assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap());
        assert_eq!((file::id(&b).unwrap(), fs::metadata(&b).unwrap().modified().unwrap()), (id, day));
        assert_eq!(file::tests::mark_of(&a), file::tests::mark_of(&b));
        assert!(copy(&a, &b, &AtomicI32::new(1)).is_err() && !b.exists());
    }

    #[test]
    fn drives() {
        let of = |p: &str| root(Path::new(p)).map(|r| r.display().to_string());
        assert_eq!(of("/Volumes/Stick/a/b.zip").as_deref(), Some("/Volumes/Stick"));
        assert_eq!(of("/Volumes/Stick").as_deref(), Some("/Volumes/Stick"));
        assert_eq!(of("/Users/me/Volumes/a").as_deref(), Some("/"));
        assert!(file::plugged_in(Path::new("/Volumes/swath is not there/a")).is_err());
        assert!(file::plugged_in(Path::new("/Users/nobody/a")).is_ok());
    }

    #[test]
    fn codes_of_secure_connections() {
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Error {
            code: std::num::NonZeroI32,
            message: &'static str,
        }
        impl std::fmt::Display for Error {
            fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(self.message)
            }
        }
        impl std::error::Error for Error {}
        let e = Error { code: std::num::NonZeroI32::new(-67818).unwrap(), message: "\"a\" certificate is expired" };
        assert_eq!(tls_code(&e), Some(-67818));
        assert_eq!(tls_code(&io::Error::from_raw_os_error(61)), None);
    }

    #[test]
    fn room_for_many_connections() {
        more_files();
        // SAFETY: `l` is made of numbers and a valid place for the answer.
        let l = unsafe {
            let mut l = zeroed::<libc::rlimit>();
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut l);
            l
        };
        assert!(l.rlim_cur >= l.rlim_max.min(10_240), "{} of {}", l.rlim_cur, l.rlim_max);
        assert!(local_minute() < 24 * 60);
    }
}
