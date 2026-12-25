//! The pipe on Windows, kept to one account.
use std::{
    ffi::OsStr,
    io, mem,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    ptr::null_mut,
    slice,
    time::Duration,
};
use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    time::sleep,
};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, HANDLE, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
                SDDL_REVISION_1, SE_KERNEL_OBJECT,
            },
            GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        System::{
            Pipes::GetNamedPipeServerProcessId,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
        UI::WindowsAndMessaging::AllowSetForegroundWindow,
    },
    core::BOOL,
};

pub type Stream = NamedPipeServer;

pub struct Listener {
    name: String,
    /// Waits for the next client.
    pipe: NamedPipeServer,
}

/// `SWATH_PIPE` may be a bare name or a full path.
pub fn pipe_name() -> String {
    let name = std::env::var("SWATH_PIPE")
        .unwrap_or_else(|_| format!("swath-{}", std::env::var("USERNAME").unwrap_or_default()));
    if name.starts_with('\\') { name } else { format!(r"\\.\pipe\{name}") }
}

/// None: another process has it.
pub fn listen(name: &str) -> io::Result<Option<Listener>> {
    match create_pipe(name, true) {
        Ok(pipe) => Ok(Some(Listener { name: name.into(), pipe })),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Listener {
    pub async fn accept(&mut self) -> Stream {
        while self.pipe.connect().await.is_err() {
            // The client left before we got to it.
            let _ = self.pipe.disconnect();
            sleep(Duration::from_millis(20)).await;
        }
        // The next instance comes before the answer, so the name never disappears.
        let next = loop {
            match create_pipe(&self.name, false) {
                Ok(next) => break next,
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        };
        mem::replace(&mut self.pipe, next)
    }
}

pub async fn connect(name: &str) -> io::Result<NamedPipeClient> {
    let pipe = loop {
        // Tokio's default lets the server identify us, not act as us.
        match ClientOptions::new().open(name) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => sleep(Duration::from_millis(10)).await,
            opened => break opened?,
        }
    };
    let handle = pipe.as_raw_handle();
    // Another account could have taken the name first, and offers carry cookies.
    if of(handle)? != me()? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // We are close to the person's click; the app needs our word to come to the front.
    // Windows may refuse, then the app flashes in the taskbar.
    unsafe {
        let mut app = 0;
        if GetNamedPipeServerProcessId(handle, &mut app) != 0 {
            AllowSetForegroundWindow(app);
        }
    }
    Ok(pipe)
}

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// `first`: fail with "access denied" when the name is taken.
fn create_pipe(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let me = me()?;
    // Owned by this account, and nobody else may open it.
    let rules = wide(format!("O:{me}D:P(A;;GA;;;{me})"));
    unsafe {
        let mut descriptor = null_mut();
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rules.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ))?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast());
        LocalFree(descriptor);
        pipe
    }
}

/// The account this process runs as.
fn me() -> io::Result<String> {
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token))?;
        let mut user = [0u64; 16]; // TOKEN_USER with the longest SID is 84 bytes
        let read = check(GetTokenInformation(
            token,
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut 0,
        ));
        CloseHandle(token);
        read?;
        text((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

/// The account that made a pipe.
fn of(pipe: HANDLE) -> io::Result<String> {
    unsafe {
        let (mut owner, mut descriptor) = (null_mut(), null_mut());
        let error = GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let owner = text(owner);
        LocalFree(descriptor);
        owner
    }
}

unsafe fn text(sid: PSID) -> io::Result<String> {
    unsafe {
        let mut wide = null_mut();
        check(ConvertSidToStringSidW(sid, &mut wide))?;
        let len = (0..).take_while(|&i| *wide.add(i) != 0).count();
        let text = String::from_utf16_lossy(slice::from_raw_parts(wide, len));
        LocalFree(wide.cast());
        Ok(text)
    }
}

fn check(ok: BOOL) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
