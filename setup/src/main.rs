//! Installs Swath for one person from a single file, without questions and without an administrator.
//! `tools/release.mjs` puts the parts of a version behind this program. The copy without them stays in the folder of
//! Swath as `uninstall.exe` and takes everything out again.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod install;

fn main() {
    #[cfg(windows)]
    install::run();
}
