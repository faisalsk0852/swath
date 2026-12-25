//! Everything done to downloaded files on disk. All of it blocks.
use crate::{job::At, names, video};
use std::{
    fs::{self, File},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed},
    thread,
    time::Duration,
};
use swath_core::Why;
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{IO::DeviceIoControl, Ioctl::FSCTL_SET_SPARSE},
    UI::Shell::*,
};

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
    id_of(&look(path)?)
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
    for e in fs::read_dir(folder)? {
        let e = e?;
        if video::ours(&e.file_name().to_string_lossy()) && e.file_type()?.is_file() {
            fs::remove_file(e.path())?;
        } else {
            others = true;
        }
    }
    if others { Ok(()) } else { fs::remove_dir(folder) }
}

/// A new file or folder that is not on the list yet. When the program is killed before `keep`, Windows
/// deletes it, for nobody would know whose it is.
pub struct New(Option<File>);

impl New {
    // shortcut: drives that cannot do this (FAT, some network drives) get ordinary files, and a kill within
    // these milliseconds leaves an empty one. Note the name on the list first when that turns up in practice.
    fn file(path: &Path) -> io::Result<New> {
        let mut new = File::options();
        new.write(true).create_new(true);
        let made = new.clone().access_mode(DELETE).custom_flags(FILE_FLAG_DELETE_ON_CLOSE).open(path);
        match made {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            Ok(f) if on_close(&f, FILE_DISPOSITION_FLAG_DELETE).is_ok() => Ok(New(Some(f))),
            other => {
                drop(other);
                new.open(path).map(|_| New(None))
            }
        }
    }

    fn folder(path: &Path) -> io::Result<New> {
        fs::create_dir(path)?;
        let flags = FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_BACKUP_SEMANTICS;
        match File::options().access_mode(DELETE).custom_flags(flags).open(path) {
            Ok(f) if on_close(&f, FILE_DISPOSITION_FLAG_DELETE).is_ok() => Ok(New(Some(f))),
            Ok(f) => {
                drop(f);
                fs::create_dir(path).map(|_| New(None))
            }
            Err(_) => Ok(New(None)),
        }
    }

    pub fn keep(self) -> io::Result<()> {
        self.0.map_or(Ok(()), |f| on_close(&f, FILE_DISPOSITION_FLAG_DO_NOT_DELETE))
    }
}

/// What Windows does when this handle is closed, also by a kill.
fn on_close(f: &File, what: FILE_DISPOSITION_INFO_EX_FLAGS) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_FLAG_ON_CLOSE | what };
    let size = size_of_val(&info) as u32;
    // SAFETY: the handle is open, and `info` is of the type that this class wants.
    ok(unsafe { SetFileInformationByHandle(f.as_raw_handle(), FileDispositionInfoEx, (&raw const info).cast(), size) })
}

/// A new folder for pieces, and its id.
pub fn new_folder(dir: &Path, name: &str, free: Free) -> io::Result<(At, New)> {
    let (path, new) = unique(dir, name, free, New::folder)?;
    let id = id(&path).inspect_err(|_| _ = fs::remove_dir(&path))?;
    Ok(((path, id), new))
}

/// While this is open nobody can delete the folder or give it another name. An error when the folder is
/// not the one with that id.
pub fn hold(folder: &Path, id: Option<&str>) -> io::Result<File> {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let mut how = File::options();
    how.access_mode(FILE_LIST_DIRECTORY).share_mode(share).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    let f = how.open(folder)?;
    let now = id_of(&f)?;
    if id.is_some_and(|i| same(i, &now)) { Ok(f) } else { Err(io::ErrorKind::NotFound.into()) }
}

/// Moves a folder of pieces to `dir`. From another drive these are copies; the old ones stay for now.
pub fn move_folder(from: &Path, dir: &Path, name: &str, way: &Way) -> io::Result<At> {
    let moved = unique(dir, name, way.free, |p| rename(from, p, 0)).map(|m| m.0);
    if code(&moved) != Some(ERROR_NOT_SAME_DEVICE) {
        let id = id(moved.as_deref().unwrap_or(from))?;
        return moved.map(|p| (p, id));
    }
    let ((new, id), made) = new_folder(dir, name, way.free)?;
    (way.copy)(&new, &id);
    made.keep()?;
    for e in fs::read_dir(from)? {
        let e = e?;
        if video::ours(&e.file_name().to_string_lossy()) {
            copy(&e.path(), &new.join(e.file_name()), way.quit)?;
        }
    }
    Ok((new, id))
}

/// An unplugged drive comes back; nobody should give up the data on it.
pub fn plugged_in(path: &Path) -> Result<(), Why> {
    match path.ancestors().last().filter(|p| !p.exists()) {
        Some(root) => Err(Why::CannotWrite(format!("{} is not there", root.display()))),
        None => Ok(()),
    }
}

/// Gives a complete file its name.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    rename(from, to, MOVEFILE_REPLACE_EXISTING)
}

/// This handle follows the file when it gets another name, and is in nobody's way.
fn look(path: &Path) -> io::Result<File> {
    // The flag lets it open folders as well.
    File::options().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)
}

fn id_of(f: &File) -> io::Result<String> {
    /// FILE_SUPPORTS_OPEN_BY_FILE_ID: files on this drive have lasting numbers.
    const NUMBERS: u32 = 0x0100_0000;
    let (mut drive, mut can, mut info) = (0, 0, FILE_ID_INFO::default());
    // SAFETY: the handle is open, and all pointers are null or valid for the size given.
    let numbered = unsafe {
        let h = f.as_raw_handle();
        // When some network drive has no answer to this, the time below still counts.
        GetVolumeInformationByHandleW(h, null_mut(), 0, &mut drive, null_mut(), &mut can, null_mut(), 0);
        let size = size_of::<FILE_ID_INFO>() as u32;
        can & NUMBERS != 0 && GetFileInformationByHandleEx(h, FileIdInfo, (&raw mut info).cast(), size) != 0
    };
    Ok(match numbered {
        true => format!("{drive:x}:{:x}", u128::from_le_bytes(info.FileId.Identifier)),
        // shortcut: FAT has only the time it was made, which Windows also gives to a file that takes the
        // name of one deleted under 15 s ago. With another size it is another file; compare more when
        // equal sizes turn up on memory cards.
        false => {
            let m = f.metadata()?;
            format!("{drive:x}:made {:x} {}", m.creation_time(), m.len())
        }
    })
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
            _ = f.set_sparse(true);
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
        id_of(&self.file)
    }

    pub fn write(&self, mut at: u64, mut data: &[u8]) -> io::Result<()> {
        #[cfg(feature = "hooks")]
        crate::hooks::write(&self.path, data.len() as u64)?;
        while !data.is_empty() {
            let n = self.file.seek_write(data, at)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            (at, data) = (at + n as u64, &data[n..]);
        }
        Ok(())
    }

    pub fn flush(&self) -> io::Result<()> {
        self.flusher.sync_all()
    }

    /// The last step before the file gets its real name.
    pub fn finish(&self, size: u64) -> io::Result<()> {
        // Windows does not mount disk images that are marked sparse.
        _ = self.set_sparse(false);
        self.flush()?;
        match self.file.metadata()?.len() == size {
            true => Ok(()),
            false => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    fn set_sparse(&self, on: bool) -> io::Result<()> {
        let (on, mut n) = (on as u8, 0);
        // SAFETY: the handle is open and the buffer is the one byte that this call reads.
        ok(unsafe {
            let h = self.file.as_raw_handle();
            DeviceIoControl(h, FSCTL_SET_SPARSE, (&raw const on).cast(), 1, null_mut(), 0, &mut n, null_mut())
        })
    }
}

/// Moves a file to `dir` as `name`, or `name (1)` and so on; only `replace` overwrites a file.
/// Another drive: copies, flushes, renames, then deletes `from`.
/// Returns where the file is now, and its id there.
pub fn place(from: &Path, dir: &Path, name: &str, replace: bool, way: &Way) -> io::Result<At> {
    fs::create_dir_all(dir)?;
    let mut file = look(from)?;
    let old = id_of(&file).ok();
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
        let flags = if replace && n == 0 { MOVEFILE_REPLACE_EXISTING } else { 0 };
        let mut moved = rename(copy.as_deref().unwrap_or(from), &to, flags);
        if copy.is_none() && code(&moved) == Some(ERROR_NOT_SAME_DEVICE) {
            moved = copy_beside(from, dir, name, way).and_then(|c| {
                let c = copy.insert(c);
                file = look(c)?;
                if gives_up(way) { Err(io::ErrorKind::Interrupted.into()) } else { rename(c, &to, flags) }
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
    let id = id_of(&file).unwrap_or_default();
    drop(file);
    if copy.is_some() && placed.is_ok() {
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
        return Err(io::Error::from_raw_os_error(ERROR_DISK_FULL as i32));
    }
    let (to, new) = unique(dir, name, way.free, New::file)?;
    (way.copy)(&to, &id(&to)?);
    new.keep()?;
    copy(from, &to, way.quit)?;
    Ok(to)
}

/// A flushed copy, or none at all. What is at `to` already is ours.
fn copy(from: &Path, to: &Path, quit: &AtomicI32) -> io::Result<()> {
    let (source, target) = (wide(from)?, wide(to)?);
    // Keeps the time and the mark of the web. Deletes the copy itself when it fails.
    // SAFETY: both paths end in zero and `quit` outlives the call.
    ok(unsafe {
        CopyFileExW(source.as_ptr(), target.as_ptr(), None, null(), quit.as_ptr(), 0)
    })?;
    let flushed = File::options().write(true).open(to).and_then(|f| f.sync_all());
    flushed.inspect_err(|_| _ = fs::remove_file(to))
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

/// `fs::rename` always overwrites, this one only when the flags say so.
fn rename(from: &Path, to: &Path, flags: u32) -> io::Result<()> {
    #[cfg(test)]
    {
        if tests::other_drive(from) != tests::other_drive(to) {
            return Err(io::Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE as i32));
        }
    }
    let (a, b) = (wide(from)?, wide(to)?);
    for wait in [20, 100, 300, 600, 0] {
        // SAFETY: both paths end in zero.
        let r = ok(unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), flags) });
        // A virus scanner often holds a new file for a moment.
        if wait == 0 || !matches!(code(&r), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)) {
            return r;
        }
        thread::sleep(Duration::from_millis(wait));
    }
    unreachable!()
}

/// Tells Windows that the file came from the internet, so that it checks programs before they run.
/// Drives without file streams (FAT) have no place for it.
pub fn mark_from_web(path: &Path, url: &str) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let Ok(mut url) = reqwest::Url::parse(url) else { return };
    // These can hold passwords and sign-in tokens.
    _ = (url.set_username(""), url.set_password(None));
    (url.set_query(None), url.set_fragment(None));
    _ = fs::write(stream, format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={url}\r\n"));
}

/// On a drive without a Recycle Bin Windows asks before it deletes for good. `Interrupted`: the answer was no.
pub fn recycle(path: &Path) -> io::Result<()> {
    #[cfg(feature = "hooks")]
    if let Some(r) = crate::hooks::recycle(path) {
        return r;
    }
    // Two zeros end the list of files. The shell does not take `\\?\` paths.
    let from: Vec<u16> = std::path::absolute(path)?.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT | FOF_NOERRORUI) as u16,
        ..Default::default()
    };
    // SAFETY: `op` and the path it points to live until the call returns.
    let r = unsafe { SHFileOperationW(&mut op) };
    match (r as u32, op.fAnyOperationsAborted) {
        (0, 0) => Ok(()),
        (0 | ERROR_CANCELLED, _) => Err(io::Error::new(io::ErrorKind::Interrupted, "The file was not deleted.")),
        _ => Err(io::Error::other(format!("Recycle Bin: {r}"))),
    }
}

/// Bytes this user may still write; `dir` must exist.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(feature = "hooks")]
    if let Some(n) = crate::hooks::room(dir) {
        return Some(n);
    }
    let (dir, mut free) = (wide(dir).ok()?, 0);
    // SAFETY: the path ends in zero and `free` is a valid place for the answer.
    ok(unsafe { GetDiskFreeSpaceExW(dir.as_ptr(), &mut free, null_mut(), null_mut()) }).ok()?;
    Some(free)
}

/// What a disk error means for the person; `rest` is what still had to be written to `dir`.
pub fn why(e: &io::Error, dir: &Path, rest: u64) -> Why {
    match e.raw_os_error().map(|c| c as u32) {
        Some(ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL) => {
            Why::DiskFull { need: rest.saturating_sub(free_space(dir).unwrap_or(0)).max(1) }
        }
        _ => Why::CannotWrite(e.to_string()),
    }
}

fn code<T>(r: &io::Result<T>) -> Option<u32> {
    r.as_ref().err()?.raw_os_error().map(|c| c as u32)
}

fn ok(r: i32) -> io::Result<()> {
    if r == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Zero-terminated and absolute, in the form without a length limit.
fn wide(p: &Path) -> io::Result<Vec<u16>> {
    let p = std::path::absolute(p)?.into_os_string();
    let s: Vec<u16> = p.encode_wide().collect();
    let (prefix, rest) = match String::from_utf16_lossy(&s[..s.len().min(4)]).as_str() {
        "\\\\?\\" | "\\\\.\\" => ("", &s[..]),
        start if start.starts_with("\\\\") => ("\\\\?\\UNC\\", &s[2..]),
        _ => ("\\\\?\\", &s[..]),
    };
    Ok(prefix.encode_utf16().chain(rest.iter().copied()).chain([0]).collect())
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
        assert!(fs::rename(&folder, t.0.join("other")).is_err());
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
        let sparse = || fs::metadata(&path).unwrap().file_attributes() & 0x200 != 0;
        assert!(sparse());
        assert!(f.finish(11).is_err());
        f.finish(10).unwrap();
        assert!(!sparse());
        mark_from_web(&path, "https://me:token@example.org/a.bin?token=1");
        assert!(PartFile::open(&path, 9).is_err() && PartFile::open(&path, 10).is_ok());

        fs::write(t.0.join("a.bin"), "mine").unwrap();
        fs::create_dir(t.0.join("a (1).bin")).unwrap();
        // The handles in `f` are still open, as they are while a save runs.
        let (to, id) = place(&path, &t.0, "a.bin", false, &way(&no, &any)).unwrap();
        assert_eq!((&to, &id), (&t.0.join("a (2).bin"), &f.id().unwrap()));
        assert_eq!((fs::read(&to).unwrap(), fs::read(t.0.join("a.bin")).unwrap()), (b"helloworld".into(), b"mine".into()));
        let mark = fs::read_to_string(t.0.join("a (2).bin:Zone.Identifier")).unwrap();
        assert!(mark.contains("ZoneId=3") && mark.contains("a.bin\r\n") && !mark.contains("token"));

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
        let held = File::options().write(true).share_mode(0).open(&a).unwrap();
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
        let held = File::options().read(true).share_mode(3).open(&a).unwrap();
        assert!(!discard(&a, Some(&ours), &false.into()) && a.exists());
        drop(held);
        // Not ours, not there, ours.
        assert!(discard(&a, Some("1:2"), &false.into()) && discard(&gone, Some(&ours), &false.into()) && a.exists());
        assert!(discard(&a, Some(&ours), &false.into()) && !a.exists());
    }
}
