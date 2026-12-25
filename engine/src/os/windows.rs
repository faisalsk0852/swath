//! What only Windows does this way. `mac.rs` has the same functions.
use std::{
    error::Error,
    ffi::OsStr,
    fs::{self, File},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command},
    ptr::{null, null_mut},
    sync::atomic::AtomicI32,
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    NetworkManagement::IpHelper::GetNetworkConnectivityHint,
    Networking::WinSock::*,
    Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash},
    Storage::FileSystem::*,
    System::{
        IO::DeviceIoControl, Ioctl::FSCTL_SET_SPARSE, JobObjects::*, SystemInformation::GetLocalTime, Threading::CREATE_NO_WINDOW,
    },
    UI::Shell::*,
};

/// Codes of errors: no room, the other end of a move is on another drive, nobody listens at the port.
pub const FULL: [i32; 2] = [ERROR_DISK_FULL as i32, ERROR_HANDLE_DISK_FULL as i32];
pub const OTHER_DRIVE: i32 = ERROR_NOT_SAME_DEVICE as i32;
pub const REFUSED: i32 = WSAECONNREFUSED;

/// How a browser on this system calls itself.
pub const AGENT: &str = concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Swath/", env!("CARGO_PKG_VERSION"));

// Files

/// A new file or folder that is not on the list yet. When the program is killed before `keep`, Windows
/// deletes it, for nobody would know whose it is.
pub struct New(pub Option<File>);

impl New {
    // shortcut: drives that cannot do this (FAT, some network drives) get ordinary files, and a kill within
    // these milliseconds leaves an empty one. Note the name on the list first when that turns up in practice.
    pub fn file(path: &Path) -> io::Result<New> {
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

    pub fn folder(path: &Path) -> io::Result<New> {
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

pub type Held = File;

/// While this is open nobody can delete the folder or give it another name. And the folder's id.
pub fn hold(folder: &Path) -> io::Result<(Held, String)> {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let mut how = File::options();
    how.access_mode(FILE_LIST_DIRECTORY).share_mode(share).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    let f = how.open(folder)?;
    let id = id_of(&f)?;
    Ok((f, id))
}

/// What the system itself puts into folders. It goes with them.
pub fn of_system(_: &OsStr) -> bool {
    false
}

/// Deletes an empty folder that nobody holds.
pub fn remove_folder(folder: &Path) -> io::Result<()> {
    fs::remove_dir(folder)
}

/// The drive of a path.
pub fn root(path: &Path) -> Option<&Path> {
    path.ancestors().last()
}

/// This handle follows the file when it gets another name, and is in nobody's way.
pub fn look(path: &Path) -> io::Result<File> {
    // The flag lets it open folders as well.
    File::options().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)
}

pub fn id_of(f: &File) -> io::Result<String> {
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

pub fn write_at(f: &File, data: &[u8], at: u64) -> io::Result<usize> {
    f.seek_write(data, at)
}

/// Until this returns, a power cut can take what was written.
pub fn flush(f: &File) -> io::Result<()> {
    f.sync_all()
}

/// Only the Mac does something here. On Windows the order in which NTFS writes names down has to do.
pub fn flush_folder(_: &Path) {}

/// Without this Windows writes zeros up to the last part first. FAT cannot do it.
pub fn set_sparse(f: &File, on: bool) -> io::Result<()> {
    let (on, mut n) = (on as u8, 0);
    // SAFETY: the handle is open and the buffer is the one byte that this call reads.
    ok(unsafe {
        let h = f.as_raw_handle();
        DeviceIoControl(h, FSCTL_SET_SPARSE, (&raw const on).cast(), 1, null_mut(), 0, &mut n, null_mut())
    })
}

/// A flushed copy, or none at all. What is at `to` already is ours.
pub fn copy(from: &Path, to: &Path, quit: &AtomicI32) -> io::Result<()> {
    let (source, target) = (wide(from)?, wide(to)?);
    // Keeps the time and the mark of the web. Deletes the copy itself when it fails.
    // SAFETY: both paths end in zero and `quit` outlives the call.
    ok(unsafe {
        CopyFileExW(source.as_ptr(), target.as_ptr(), None, null(), quit.as_ptr(), 0)
    })?;
    let flushed = File::options().write(true).open(to).and_then(|f| f.sync_all());
    flushed.inspect_err(|_| _ = fs::remove_file(to))
}

/// `fs::rename` always overwrites, this one only when `replace` says so.
pub fn rename(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    let (a, b) = (wide(from)?, wide(to)?);
    let flags = if replace { MOVEFILE_REPLACE_EXISTING } else { 0 };
    for wait in [20, 100, 300, 600, 0] {
        // SAFETY: both paths end in zero.
        let r = ok(unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), flags) });
        let code = r.as_ref().err().and_then(|e| e.raw_os_error()).map(|c| c as u32);
        // A virus scanner often holds a new file for a moment.
        if wait == 0 || !matches!(code, Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)) {
            return r;
        }
        thread::sleep(Duration::from_millis(wait));
    }
    unreachable!()
}

/// Tells Windows that the file came from the internet, so that it checks programs before they run.
/// Drives without file streams (FAT) have no place for it. `url` is without secrets.
pub fn mark_from_web(path: &Path, url: &str) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    _ = fs::write(stream, format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={url}\r\n"));
}

/// On a drive without a Recycle Bin Windows asks before it deletes for good. `Interrupted`: the answer was no.
pub fn recycle(path: &Path) -> io::Result<()> {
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
    let (dir, mut free) = (wide(dir).ok()?, 0);
    // SAFETY: the path ends in zero and `free` is a valid place for the answer.
    ok(unsafe { GetDiskFreeSpaceExW(dir.as_ptr(), &mut free, null_mut(), null_mut()) }).ok()?;
    Some(free)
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

// The network

/// Nobody knows a host of this name, or nobody could be asked.
pub fn no_host(_: &reqwest::Error, code: Option<i32>) -> bool {
    matches!(code, Some(WSAHOST_NOT_FOUND | WSATRY_AGAIN | WSANO_RECOVERY | WSANO_DATA))
}

/// The code in an error of a secure connection. The library shows it only as text.
pub fn tls_code(e: &(dyn Error + 'static)) -> Option<i32> {
    e.to_string().rsplit_once("(os error ")?.1.split(')').next()?.parse().ok()
}

/// Expired, for another name, unknown issuer, revoked, and all of CERT_E_*. Anything else that goes
/// wrong with a secure connection can be a busy server and may pass.
pub fn bad_certificate(code: i32) -> bool {
    matches!(code as u32, 0x8009_0322 | 0x8009_0325 | 0x8009_0327 | 0x8009_0328 | 0x8009_2010 | 0x800B_0100..=0x800B_01FF)
}

/// The server speaks only a newer TLS than the system. Windows 11 has the newest.
pub fn wants_newer(_: i32) -> bool {
    false
}

pub fn online() -> bool {
    let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
    // SAFETY: `hint` is a valid place for the answer.
    let known = unsafe { GetNetworkConnectivityHint(&mut hint) } == 0;
    let off = [NetworkConnectivityLevelHintNone, NetworkConnectivityLevelHintLocalAccess];
    !(known && off.contains(&hint.ConnectivityLevel))
}

// Another program

/// A program with all that it starts. Dropping this ends every one of them, and so does the end of Swath,
/// however it comes.
pub struct Tree {
    pub child: Child,
    /// Windows ends what is in it when its last handle closes.
    _job: OwnedHandle,
}

impl Tree {
    /// Without a window.
    pub fn start(mut c: Command) -> io::Result<Tree> {
        // SAFETY: a new handle that nobody else has.
        let job = unsafe {
            let h = CreateJobObjectW(null(), null());
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(h)
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = size_of_val(&limits) as u32;
        // SAFETY: `limits` has the size and the type that this class of information wants.
        ok(unsafe { SetInformationJobObject(job.as_raw_handle(), JobObjectExtendedLimitInformation, (&raw const limits).cast(), size) })?;
        let mut child = c.creation_flags(CREATE_NO_WINDOW).spawn()?;
        // shortcut: what it starts before this line would stay outside. yt-dlp unpacks itself first, for some
        // hundred milliseconds. Start it suspended when another program needs this.
        // SAFETY: both handles are open.
        ok(unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) }).inspect_err(|_| _ = child.kill())?;
        Ok(Tree { child, _job: job })
    }
}

/// Only the Mac asks whether a file may be started.
pub fn may_run(_: &Path) -> io::Result<()> {
    Ok(())
}

pub fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let (length, mut sum) = (u32::try_from(data.len()).ok()?, [0; 32]);
    // SAFETY: `data` and `sum` are as long as this says, and the algorithm needs no key.
    let r = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, data.as_ptr(), length, sum.as_mut_ptr(), 32) };
    (r == 0).then_some(sum)
}

// The rest

/// Minutes after midnight on the clock on the wall.
pub fn local_minute() -> u16 {
    let mut t = SYSTEMTIME::default();
    // SAFETY: `t` is a valid place for the answer.
    unsafe { GetLocalTime(&mut t) };
    t.wHour * 60 + t.wMinute
}

/// Windows has no small limit for open files and connections.
pub fn more_files() {}
