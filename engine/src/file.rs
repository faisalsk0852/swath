//! Everything done to downloaded files on disk. All of it blocks.
use crate::{job::At, names, os, video};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed},
    thread,
    time::Duration,
};
use swath_core::Why;

pub use os::New;

/// May this name be used? No, when another download keeps its partial file there.
pub type Free<'a> = &'a dyn Fn(&Path) -> bool;

/// For moves, which take long when they go to another drive.
pub struct Way<'a> {
    /// Not 0: give up. A Windows BOOL.
    pub quit: &'a AtomicI32,
    pub free: Free<'a>,
    /// Told where the copy is and its id, before anything is in it. The caller deletes it after an error.
    pub copy: &'a dyn Fn(&Path, &str),
}

/// Which file this is, whatever its name. Another file that gets the name later has another id.
pub fn id(path: &Path) -> io::Result<String> {
    os::id_of(&os::look(path)?)
}

/// Is this still the file with that id?
pub fn is(path: &Path, file: Option<&str>) -> io::Result<bool> {
    let now = id(path)?;
    Ok(file.is_some_and(|f| same(f, &now)))
}

fn same(before: &str, now: &str) -> bool {
    // Without numbers the size is part of the id. 0: it was not known yet.
    before == now || before.strip_suffix(" 0").is_some_and(|b| now.strip_prefix(b).is_some_and(|n| n.starts_with(' ')))
}

/// Deletes a partial file or a folder of pieces, but only the one with that id.
/// False when it is still there, because somebody holds it or its drive is not plugged in.
/// `hurry`: wait half a second for whoever holds it, not five.
pub fn discard(path: &Path, file: Option<&str>, hurry: &AtomicBool) -> bool {
    if plugged_in(path).is_err() {
        return false;
    }
    let delete = || if path.is_dir() { clear(path) } else { fs::remove_file(path) };
    // A virus scanner may hold it for a moment.
    for n in 0..50 {
        let gone = match is(path, file) {
            Ok(ours) => !ours || delete().is_ok(),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        if gone || (n >= 5 && hurry.load(Relaxed)) {
            return gone;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Deletes what we put into a folder of pieces, and the folder when nothing else is in it.
fn clear(folder: &Path) -> io::Result<()> {
    let mut others = false;
    // All names first: macOS leaves some out when files go while it reads them.
    for e in fs::read_dir(folder)?.collect::<Vec<_>>() {
        let e = e?;
        if video::ours(&e.file_name().to_string_lossy()) && e.file_type()?.is_file() {
            fs::remove_file(e.path())?;
        } else if !os::of_system(&e.file_name()) {
            others = true;
        }
    }
    if others { Ok(()) } else { os::remove_folder(folder) }
}

/// A new folder for pieces, and its id.
pub fn new_folder(dir: &Path, name: &str, free: Free) -> io::Result<(At, New)> {
    let (path, new) = unique(dir, name, free, New::folder)?;
    let id = id(&path).inspect_err(|_| _ = fs::remove_dir(&path))?;
    Ok(((path, id), new))
}

/// While this is there nobody can delete the folder or give it another name. An error when the folder is
/// not the one with that id.
pub fn hold(folder: &Path, id: Option<&str>) -> io::Result<os::Held> {
    let (held, now) = os::hold(folder)?;
    if id.is_some_and(|i| same(i, &now)) { Ok(held) } else { Err(io::ErrorKind::NotFound.into()) }
}

/// Moves a folder of pieces to `dir`. From another drive these are copies; the old ones stay for now.
pub fn move_folder(from: &Path, dir: &Path, name: &str, way: &Way) -> io::Result<At> {
    let moved = unique(dir, name, way.free, |p| rename(from, p, false)).map(|m| m.0);
    if code(&moved) != Some(os::OTHER_DRIVE) {
        let id = id(moved.as_deref().unwrap_or(from))?;
        return moved.map(|p| (p, id));
    }
    let ((new, id), made) = new_folder(dir, name, way.free)?;
    (way.copy)(&new, &id);
    made.keep()?;
    for e in fs::read_dir(from)? {
        let e = e?;
        if video::ours(&e.file_name().to_string_lossy()) {
            os::copy(&e.path(), &new.join(e.file_name()), way.quit)?;
        }
    }
    Ok((new, id))
}

/// An unplugged drive comes back; nobody should give up the data on it.
pub fn plugged_in(path: &Path) -> Result<(), Why> {
    match os::root(path).filter(|p| !p.exists()) {
        Some(root) => Err(Why::CannotWrite(format!("{} is not there", root.display()))),
        None => Ok(()),
    }
}

/// Gives a complete file its name.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    rename(from, to, true)
}

/// A partial file while a download runs.
pub struct PartFile {
    file: File,
    /// A second handle: Windows runs one call at a time on each, and a flush must not hold up writes.
    flusher: File,
    #[cfg(feature = "hooks")]
    path: PathBuf,
}

impl PartFile {
    /// Makes an empty `<name>.swathpart` in `dir`, with a number when that name is taken.
    pub fn create(dir: &Path, name: &str, size: Option<u64>, free: Free) -> io::Result<(PartFile, PathBuf, New)> {
        let (path, new) = unique(dir, name, free, New::file)?;
        let made = PartFile::handles(&path).and_then(|f| {
            // Without this Windows writes zeros up to the last part first. FAT cannot do it.
            _ = os::set_sparse(&f.file, true);
            f.file.set_len(size.unwrap_or(0))?;
            Ok(f)
        });
        match made {
            Ok(f) => Ok((f, path, new)),
            Err(e) => {
                _ = fs::remove_file(&path);
                Err(e)
            }
        }
    }

    /// Opens a partial file from an earlier run; an error when it is not as that run left it.
    pub fn open(path: &Path, size: u64) -> io::Result<PartFile> {
        let f = PartFile::handles(path)?;
        if f.file.metadata()?.len() != size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(f)
    }

    fn handles(path: &Path) -> io::Result<PartFile> {
        let open = || File::options().write(true).open(path);
        Ok(PartFile {
            file: open()?,
            flusher: open()?,
            #[cfg(feature = "hooks")]
            path: path.into(),
        })
    }

    pub fn id(&self) -> io::Result<String> {
        os::id_of(&self.file)
    }

    pub fn write(&self, mut at: u64, mut data: &[u8]) -> io::Result<()> {
        #[cfg(feature = "hooks")]
        crate::hooks::write(&self.path, data.len() as u64)?;
        while !data.is_empty() {
            let n = os::write_at(&self.file, data, at)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            (at, data) = (at + n as u64, &data[n..]);
        }
        Ok(())
    }

    pub fn flush(&self) -> io::Result<()> {
        os::flush(&self.flusher)
    }

    /// The last step before the file gets its real name.
    pub fn finish(&self, size: u64) -> io::Result<()> {
        // Windows does not mount disk images that are marked sparse.
        _ = os::set_sparse(&self.file, false);
        self.flush()?;
        match self.file.metadata()?.len() == size {
            true => Ok(()),
            false => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

/// Moves a file to `dir` as `name`, or `name (1)` and so on; only `replace` overwrites a file.
/// Another drive: copies, flushes, renames, then deletes `from`.
/// Returns where the file is now, and its id there.
pub fn place(from: &Path, dir: &Path, name: &str, replace: bool, way: &Way) -> io::Result<At> {
    fs::create_dir_all(dir)?;
    let mut file = os::look(from)?;
    let old = os::id_of(&file).ok();
    let mut copy = None;
    let placed = (0..10_000).find_map(|n| {
        let to = dir.join(names::numbered(name, n));
        if !(way.free)(&to) {
            return None;
        }
        if gives_up(way) {
            // During the flush or the copy, which can take seconds.
            return Some(Err(io::ErrorKind::Interrupted.into()));
        }
        let replace = replace && n == 0;
        let mut moved = rename(copy.as_deref().unwrap_or(from), &to, replace);
        if copy.is_none() && code(&moved) == Some(os::OTHER_DRIVE) {
            moved = copy_beside(from, dir, name, way).and_then(|c| {
                let c = copy.insert(c);
                file = os::look(c)?;
                if gives_up(way) { Err(io::ErrorKind::Interrupted.into()) } else { rename(c, &to, replace) }
            });
        }
        match moved {
            Ok(()) => Some(Ok(to)),
            // Taken, a folder, or in use by another program: the next number.
            Err(_) if !gives_up(way) && to.symlink_metadata().is_ok() => None,
            Err(e) => Some(Err(e)),
        }
    });
    let placed = placed.unwrap_or_else(|| Err(io::ErrorKind::AlreadyExists.into()));
    // Asked after the rename, through the handle: by name it could be another file already.
    // Without an answer the file is in place all the same, only nobody will touch it later.
    let id = os::id_of(&file).unwrap_or_default();
    drop(file);
    if copy.is_some() && placed.is_ok() {
        // Until then a power cut could take the new name, and the old file would be gone already.
        os::flush_folder(dir);
        discard(from, old.as_deref(), &false.into());
    }
    placed.map(|to| (to, id))
}

fn gives_up(way: &Way) -> bool {
    way.quit.load(Relaxed) != 0
}

/// A flushed copy of `from` in `dir`, still with the ending of a partial file.
fn copy_beside(from: &Path, dir: &Path, name: &str, way: &Way) -> io::Result<PathBuf> {
    let size = fs::metadata(from)?.len();
    if free_space(dir).is_some_and(|free| free < size) {
        return Err(io::Error::from_raw_os_error(os::FULL[0]));
    }
    let (to, new) = unique(dir, name, way.free, New::file)?;
    (way.copy)(&to, &id(&to)?);
    new.keep()?;
    os::copy(from, &to, way.quit)?;
    Ok(to)
}

/// Tries `<name>.swathpart`, `<name> (1).swathpart` and so on until `make` finds a free one.
fn unique<T>(dir: &Path, name: &str, free: Free, make: impl Fn(&Path) -> io::Result<T>) -> io::Result<(PathBuf, T)> {
    fs::create_dir_all(dir)?;
    for n in 0..10_000 {
        let path = dir.join(names::numbered(name, n) + ".swathpart");
        if !free(&path) {
            continue;
        }
        match make(&path) {
            Ok(made) => return Ok((path, made)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists || path.is_dir() => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// `fs::rename` always overwrites, this one only when `replace` says so.
fn rename(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    #[cfg(test)]
    {
        if tests::other_drive(from) != tests::other_drive(to) {
            return Err(io::Error::from_raw_os_error(os::OTHER_DRIVE));
        }
    }
    os::rename(from, to, replace)
}

/// Tells the system that the file came from the internet, so that it checks programs before they run.
pub fn mark_from_web(path: &Path, url: &str) {
    let Ok(mut url) = reqwest::Url::parse(url) else { return };
    // These can hold passwords and sign-in tokens.
    _ = (url.set_username(""), url.set_password(None));
    (url.set_query(None), url.set_fragment(None));
    os::mark_from_web(path, url.as_str());
}

/// To the Recycle Bin or the Trash. `Interrupted`: trying again does not help.
pub fn recycle(path: &Path) -> io::Result<()> {
    #[cfg(feature = "hooks")]
    if let Some(r) = crate::hooks::recycle(path) {
        return r;
    }
    os::recycle(path)
}

/// Bytes this user may still write; `dir` must exist.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(feature = "hooks")]
    if let Some(n) = crate::hooks::room(dir) {
        return Some(n);
    }
    os::free_space(dir)
}

/// What a disk error means for the person; `rest` is what still had to be written to `dir`.
pub fn why(e: &io::Error, dir: &Path, rest: u64) -> Why {
    match e.raw_os_error() {
        Some(c) if os::FULL.contains(&c) => {
            // macOS also counts room that it has yet to make. When a write fails all the same, it could not.
            let free = free_space(dir).filter(|f| cfg!(windows) || *f < rest);
            Why::DiskFull { need: rest.saturating_sub(free.unwrap_or(0)).max(1) }
        }
        _ => Why::CannotWrite(e.to_string()),
    }
}

fn code<T>(r: &io::Result<T>) -> Option<i32> {
    r.as_ref().err()?.raw_os_error()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    /// A new folder under the system's temporary folder, deleted at the end.
    pub struct Temp(pub PathBuf);
    impl Temp {
        pub fn new() -> Temp {
            static N: AtomicU32 = AtomicU32::new(0);
            let name = format!("swath-unit-{}-{}", std::process::id(), N.fetch_add(1, Relaxed));
            let dir = std::env::temp_dir().join(name);
            // Of a killed run that had the same number
            _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Folders of this name are another drive in unit tests.
    pub fn other_drive(p: &Path) -> bool {
        p.components().any(|c| c.as_os_str() == "drive2")
    }

    /// What tells the system that a file came from the internet.
    #[cfg(windows)]
    fn mark_of(p: &Path) -> String {
        fs::read_to_string(format!("{}:Zone.Identifier", p.display())).unwrap()
    }
    #[cfg(target_os = "macos")]
    pub fn mark_of(p: &Path) -> String {
        let out = std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(p).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn any(_: &Path) -> bool {
        true
    }

    fn way<'a>(quit: &'a AtomicI32, free: Free<'a>) -> Way<'a> {
        Way { quit, free, copy: &|_, _| {} }
    }

    /// On the list already.
    pub fn made(dir: &Path, name: &str, size: Option<u64>, free: Free) -> io::Result<(PartFile, PathBuf)> {
        let (f, path, new) = PartFile::create(dir, name, size, free)?;
        new.keep()?;
        Ok((f, path))
    }

    #[test]
    fn new_files_go_with_the_program() {
        let t = Temp::new();
        for keep in [false, true] {
            let (f, path, new) = PartFile::create(&t.0, "a.bin", Some(10), &any).unwrap();
            let ((folder, _), new_folder) = new_folder(&t.0, "b.mp4", &any).unwrap();
            assert!(new.0.is_some() && new_folder.0.is_some(), "not on this drive");
            assert!(id(&path).is_ok() && folder.is_dir());
            f.write(0, b"hello").unwrap();
            if keep {
                new.keep().unwrap();
                new_folder.keep().unwrap();
                fs::write(folder.join("0-0"), "1").unwrap();
            } else {
                // As a kill does it
                drop((new, new_folder));
            }
            drop(f);
            assert_eq!((path.exists(), folder.exists()), (keep, keep));
        }
    }

    #[test]
    fn a_held_folder_stays_where_it_is() {
        let t = Temp::new();
        let ((folder, id), new) = new_folder(&t.0, "a.mp4", &any).unwrap();
        new.keep().unwrap();
        fs::write(folder.join("track0"), "1").unwrap();
        let held = hold(&folder, Some(&id)).unwrap();
        assert!(!discard(&folder, Some(&id), &true.into()) && !folder.join("track0").exists());
        assert!(rename(&folder, &t.0.join("other"), false).is_err());
        assert!(cfg!(target_os = "macos") || fs::rename(&folder, t.0.join("other")).is_err());
        let ((second, _), _new) = new_folder(&t.0, "a.mp4", &any).unwrap();
        assert_eq!(second, t.0.join("a (1).mp4.swathpart"));
        assert!(hold(&second, Some(&id)).is_err());
        drop(held);
        assert!(discard(&folder, Some(&id), &true.into()) && !folder.exists());
    }

    #[test]
    fn part_file_to_finished_file() {
        let t = Temp::new();
        let no = AtomicI32::new(0);
        let (f, path) = made(&t.0, "a.bin", Some(10), &any).unwrap();
        let (_, second) = made(&t.0, "a.bin", None, &any).unwrap();
        assert_eq!((path.clone(), second), (t.0.join("a.bin.swathpart"), t.0.join("a (1).bin.swathpart")));
        f.write(5, b"world").unwrap();
        f.write(0, b"hello").unwrap();
        #[cfg(windows)]
        let sparse = || std::os::windows::fs::MetadataExt::file_attributes(&fs::metadata(&path).unwrap()) & 0x200 != 0;
        #[cfg(windows)]
        assert!(sparse());
        assert!(f.finish(11).is_err());
        f.finish(10).unwrap();
        #[cfg(windows)]
        assert!(!sparse());
        mark_from_web(&path, "https://me:token@example.org/a.bin?token=1");
        assert!(PartFile::open(&path, 9).is_err() && PartFile::open(&path, 10).is_ok());

        fs::write(t.0.join("a.bin"), "mine").unwrap();
        fs::create_dir(t.0.join("a (1).bin")).unwrap();
        // The handles in `f` are still open, as they are while a save runs.
        let (to, id) = place(&path, &t.0, "a.bin", false, &way(&no, &any)).unwrap();
        assert_eq!((&to, &id), (&t.0.join("a (2).bin"), &f.id().unwrap()));
        assert_eq!((fs::read(&to).unwrap(), fs::read(t.0.join("a.bin")).unwrap()), (b"helloworld".into(), b"mine".into()));
        let mark = mark_of(&t.0.join("a (2).bin"));
        let right = if cfg!(windows) { mark.contains("ZoneId=3") && mark.contains("a.bin\r\n") } else { mark.contains(";Swath;") };
        assert!(right && !mark.contains("token"), "{mark}");

        assert_eq!(place(&to, &t.0, "a.bin", true, &way(&no, &any)).unwrap().0, t.0.join("a.bin"));
        assert_eq!(fs::read(t.0.join("a.bin")).unwrap(), b"helloworld");
    }

    #[test]
    fn a_file_keeps_its_id_and_nobody_else_gets_it() {
        let t = Temp::new();
        let (a, b) = (t.0.join("a"), t.0.join("b"));
        fs::write(&a, "one").unwrap();
        let first = id(&a).unwrap();
        // Written to by someone who lets nobody else in
        let mut alone = File::options();
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut alone, 0);
        let held = alone.write(true).open(&a).unwrap();
        held.set_len(100).unwrap();
        assert!(is(&a, Some(&first)).unwrap() && !is(&a, None).unwrap());
        drop(held);
        fs::rename(&a, &b).unwrap();
        assert_eq!(is(&a, Some(&first)).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(is(&b, Some(&first)).unwrap());
        // A new file of the old name, right after the old one went
        fs::write(&a, "one").unwrap();
        assert!(!is(&a, Some(&first)).unwrap());
    }

    #[test]
    fn names_of_other_downloads_are_left_out() {
        let t = Temp::new();
        let taken = t.0.join("a.bin.swathpart");
        let free = |p: &Path| p != taken;
        let (_, path) = made(&t.0, "a.bin", None, &free).unwrap();
        assert_eq!(path, t.0.join("a (1).bin.swathpart"));
        let (path, _) = place(&path, &t.0, "a.bin.swathpart", true, &way(&AtomicI32::new(0), &free)).unwrap();
        assert_eq!(path, t.0.join("a.bin (1).swathpart"));
        let copy = copy_beside(&path, &t.0, "a.bin", &way(&AtomicI32::new(0), &free)).unwrap();
        assert_eq!(copy, t.0.join("a (1).bin.swathpart"));
    }

    #[test]
    fn long_paths_and_copies() {
        let t = Temp::new();
        let deep = (0..5).fold(t.0.clone(), |p, _| p.join("d".repeat(60)));
        let (_, path) = made(&t.0, "a.bin", Some(3), &any).unwrap();
        let no = AtomicI32::new(0);
        let told = std::cell::RefCell::new(None);
        let note = |p: &Path, id: &str| *told.borrow_mut() = Some((p.to_path_buf(), id.to_string()));
        let copy = copy_beside(&path, &deep, "a.bin", &Way { quit: &no, free: &any, copy: &note }).unwrap();
        assert_eq!(fs::metadata(&copy).unwrap().len(), 3);
        // Filling it does not change its id.
        assert_eq!(told.into_inner(), Some((copy.clone(), id(&copy).unwrap())));
        let (to, id) = place(&copy, &deep, "b.bin", false, &way(&no, &any)).unwrap();
        assert!(to == deep.join("b.bin") && is(&to, Some(&id)).unwrap());
        assert!(free_space(&deep).unwrap() > 0);
        assert!(copy_beside(&path, &t.0, "c.bin", &way(&AtomicI32::new(1), &any)).is_err());
    }

    #[test]
    fn without_numbers_the_size_counts() {
        assert!(same("a:made 5 10", "a:made 5 10") && !same("a:made 5 10", "a:made 5 11"));
        // It was not known at first.
        assert!(same("a:made 5 0", "a:made 5 10"));
        for other in ["a:made 6 10", "b:made 5 10", "a:made 55 10", "a:made 5"] {
            assert!(!same("a:made 5 0", other), "{other}");
        }
        assert!(!same("a:10", "a:1") && !same("a:1", "a:10"));
    }

    #[test]
    fn a_file_in_use_is_not_deleted_yet() {
        let t = Temp::new();
        let (a, gone) = (t.0.join("a"), t.0.join("gone"));
        fs::write(&a, "one").unwrap();
        let ours = id(&a).unwrap();
        let held = crate::hooks::hold(&a).unwrap();
        assert!(!discard(&a, Some(&ours), &false.into()) && a.exists());
        drop(held);
        // Not ours, not there, ours.
        assert!(discard(&a, Some("1:2"), &false.into()) && discard(&gone, Some(&ours), &false.into()) && a.exists());
        assert!(discard(&a, Some(&ours), &false.into()) && !a.exists());
    }
}
