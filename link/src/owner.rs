//! Keeps the pipe to one Windows account.
use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt, ptr::null_mut, slice};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
                SDDL_REVISION_1, SE_KERNEL_OBJECT,
            },
            GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::BOOL,
};

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// `first`: fail with "access denied" when the name is taken.
pub fn create_pipe(name: &str, first: bool) -> io::Result<NamedPipeServer> {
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
pub fn me() -> io::Result<String> {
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
pub fn of(pipe: HANDLE) -> io::Result<String> {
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
