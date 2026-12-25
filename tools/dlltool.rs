// Stand-in for dlltool: builds import libraries with the LLD that ships in the Rust toolchain.
// The rust-mingw dlltool needs an assembler (as.exe) that rustup does not install.
use std::{
    env, fs,
    process::{exit, Command},
};
fn main() {
    let a: Vec<String> = env::args().skip(1).collect();
    let get = |k: &str| {
        a.iter().position(|x| x == k).and_then(|i| a.get(i + 1)).cloned().unwrap_or_else(|| {
            eprintln!("dlltool stand-in: missing {k}");
            exit(2)
        })
    };
    if get("-m") != "i386:x86-64" {
        eprintln!("dlltool stand-in: only x86-64 is supported");
        exit(2)
    }
    // The librarian ignores /name, so the DLL name must stand in the definition file.
    let def = format!("{}.named", get("-d"));
    let exports = fs::read_to_string(get("-d")).expect("read definition file");
    fs::write(&def, format!("LIBRARY \"{}\"\n{exports}", get("-D"))).expect("write definition file");
    let out = Command::new("rustc").args(["--print", "sysroot"]).output().expect("rustc on PATH");
    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let status = Command::new(format!("{root}/lib/rustlib/x86_64-pc-windows-gnu/bin/rust-lld.exe"))
        .args(["-flavor", "link", "/lib", "/nologo", "/machine:x64"])
        .arg(format!("/def:{def}"))
        .arg(format!("/out:{}", get("-l")))
        .status()
        .expect("run rust-lld");
    exit(status.code().unwrap_or(1));
}
