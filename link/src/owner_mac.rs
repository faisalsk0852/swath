//! The pipe on the Mac: a socket in a folder that only this account can open. `name` is that folder.
use std::{
    fs::{self, File, Permissions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    time::sleep,
};

pub type Stream = UnixStream;

pub struct Listener {
    socket: UnixListener,
    /// Whoever has it is the one Swath that runs. macOS lets go of it when we end, however that happens.
    _lock: File,
}

/// `SWATH_PIPE` may be a bare name, for a folder in the data folder, or a full path.
/// shortcut: with "/socket" behind it, macOS takes at most 103 bytes. A data folder with a longer
/// path needs a short `SWATH_PIPE`; the usual one leaves over 40 bytes for the name of the person.
pub fn pipe_name() -> String {
    let name = std::env::var("SWATH_PIPE").unwrap_or_else(|_| "link".into());
    crate::data_dir().join(name).display().to_string()
}

/// None: another process has it.
pub fn listen(name: &str) -> io::Result<Option<Listener>> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(name)?;
    // It may have been there before. This fails when it belongs to somebody else.
    fs::set_permissions(name, Permissions::from_mode(0o700))?;
    let lock = Path::new(name).join("lock");
    // Never deleted: two processes could then each lock a file of their own.
    let lock = File::options().create(true).write(true).truncate(false).mode(0o600).open(lock)?;
    match lock.try_lock() {
        Err(TryLockError::WouldBlock) => return Ok(None),
        tried => tried?,
    }
    // The lock is ours, so nobody listens here any more: an earlier Swath has left it behind.
    match fs::remove_file(socket(name)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    Ok(Some(Listener { socket: UnixListener::bind(socket(name))?, _lock: lock }))
}

impl Listener {
    pub async fn accept(&mut self) -> Stream {
        loop {
            match self.socket.accept().await {
                Ok((stream, _)) if check(&stream).is_ok() => return stream,
                Ok(_) => {}
                Err(_) => sleep(Duration::from_millis(100)).await, // too many open files, for example
            }
        }
    }
}

pub async fn connect(name: &str) -> io::Result<Stream> {
    let stream = UnixStream::connect(socket(name)).await.map_err(|e| match e.kind() {
        // The file is there, but the Swath that made it has ended.
        io::ErrorKind::ConnectionRefused => io::ErrorKind::NotFound.into(),
        _ => e,
    })?;
    check(&stream)?;
    Ok(stream)
}

fn socket(name: &str) -> PathBuf {
    Path::new(name).join("socket")
}

/// Is the other end this account too? Offers carry cookies.
fn check(stream: &Stream) -> io::Result<()> {
    let same = stream.peer_cred()?.uid() == unsafe { libc::geteuid() };
    if same { Ok(()) } else { Err(io::ErrorKind::PermissionDenied.into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder that goes away again.
    struct Throwaway(String);
    impl Throwaway {
        fn new(test: &str) -> Throwaway {
            let name = format!("swath-{test}-{}", std::process::id());
            Throwaway(std::env::temp_dir().join(name).display().to_string())
        }
    }
    impl Drop for Throwaway {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn what_a_crash_leaves_behind_is_in_nobodys_way() {
        let place = Throwaway::new("crash");
        let name = &place.0;
        fs::create_dir(name).unwrap();
        fs::set_permissions(name, Permissions::from_mode(0o755)).unwrap();
        fs::write(Path::new(name).join("lock"), "").unwrap();
        drop(std::os::unix::net::UnixListener::bind(socket(name)).unwrap());
        assert!(socket(name).exists());
        assert_eq!(connect(name).await.unwrap_err().kind(), io::ErrorKind::NotFound);

        let first = listen(name).unwrap();
        assert!(first.is_some());
        assert_eq!(fs::metadata(name).unwrap().permissions().mode() & 0o777, 0o700);
        connect(name).await.unwrap();
        assert!(listen(name).unwrap().is_none());
        connect(name).await.unwrap(); // the second one has not taken the file away
        drop(first);
        assert_eq!(connect(name).await.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(listen(name).unwrap().is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn of_many_at_once_one_gets_it() {
        let place = Throwaway::new("many");
        for _ in 0..20 {
            let tries: Vec<_> = (0..8).map(|_| place.0.clone()).map(|n| tokio::spawn(async move { listen(&n) })).collect();
            let mut owners = vec![];
            for t in tries {
                owners.extend(t.await.unwrap().unwrap());
            }
            assert_eq!(owners.len(), 1);
            connect(&place.0).await.unwrap();
        }
    }
}
