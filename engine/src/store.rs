//! `settings.json` and `downloads.json`: written whole and never half. The version before stays as
//! `*.bak`: some drives say too early that a file has reached the disk, and lose it in a power cut.
use crate::os;
use serde::{Serialize, de::DeserializeOwned};
use std::{fs, io, io::Write, path::Path, thread, time::Duration};

/// The newest version that can be read. True: the one before the last, so something may have happened
/// since. A damaged file is set aside as `*.bad`. None when there is nothing to read.
/// An error when a file is there but does not open: starting without it would overwrite it later.
pub fn load<T: DeserializeOwned>(path: &Path) -> io::Result<Option<(T, bool)>> {
    // The program can end between the two renames in `save`; then the new version is still `*.tmp`.
    for ending in ["", "tmp", "bak"] {
        let file = path.with_added_extension(ending);
        let Some(data) = read(&file)? else { continue };
        match serde_json::from_slice(&data) {
            Ok(value) => return Ok(Some((value, ending == "bak"))),
            Err(_) if ending.is_empty() => _ = fs::rename(path, path.with_added_extension("bad")),
            Err(_) => {}
        }
    }
    Ok(None)
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut data = fs::read(path);
    for wait in [20, 100, 300, 600] {
        // Another program may hold it for a moment.
        if matches!(&data, Err(e) if e.kind() != io::ErrorKind::NotFound) {
            thread::sleep(Duration::from_millis(wait));
            data = fs::read(path);
        }
    }
    match data {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        d => d.map(Some),
    }
}

pub fn save(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let tmp = path.with_added_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(&serde_json::to_vec_pretty(value)?)?;
    os::flush(&f)?;
    drop(f);
    // When this does not work, the older copy stays, and the new version replaces the last one.
    _ = fs::rename(path, path.with_added_extension("bak"));
    let take_its_place = || fs::rename(&tmp, path).inspect(|_| path.parent().into_iter().for_each(os::flush_folder));
    // A virus scanner or a backup may hold the old file for a moment.
    for wait in [20, 100, 300] {
        if take_its_place().is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(wait));
    }
    take_its_place()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::tests::Temp;

    #[test]
    fn damaged_files_are_set_aside() {
        let t = Temp::new();
        let p = t.0.join("x.json");
        let load = || load::<Vec<u32>>(&p).unwrap();
        assert_eq!(load(), None);
        save(&p, &[1, 2]).unwrap();
        save(&p, &[3]).unwrap();
        assert_eq!(load(), Some((vec![3], false)));
        for damage in [&b""[..], b"[3", b"\0\0\0"] {
            fs::write(&p, damage).unwrap();
            assert_eq!(load(), Some((vec![1, 2], true)));
            assert!(!p.exists() && fs::read(t.0.join("x.json.bad")).unwrap() == damage);
        }
        // The damaged one never takes the place of the good copy.
        save(&p, &[4]).unwrap();
        fs::write(&p, "").unwrap();
        assert_eq!(load(), Some((vec![1, 2], true)));
        fs::write(t.0.join("x.json.bak"), "\0").unwrap();
        assert_eq!(load(), None);
    }

    #[test]
    fn killed_at_any_moment_of_a_save() {
        let t = Temp::new();
        let p = t.0.join("x.json");
        let load = || load::<Vec<u32>>(&p).unwrap();
        save(&p, &[1]).unwrap();
        save(&p, &[2]).unwrap();
        // While it writes
        fs::write(t.0.join("x.json.tmp"), "[").unwrap();
        assert_eq!(load(), Some((vec![2], false)));
        // Between the two renames
        fs::write(t.0.join("x.json.tmp"), "[3]").unwrap();
        fs::rename(&p, t.0.join("x.json.bak")).unwrap();
        assert_eq!(load(), Some((vec![3], false)));
        fs::remove_file(t.0.join("x.json.tmp")).unwrap();
        assert_eq!(load(), Some((vec![2], true)));
    }

    /// Nobody can read it any more.
    #[cfg(windows)]
    fn closed(p: &Path) -> fs::File {
        std::os::windows::fs::OpenOptionsExt::share_mode(fs::File::options().read(true), 0).open(p).unwrap()
    }
    #[cfg(windows)]
    fn open_again(_: &Path, held: fs::File) {
        drop(held);
    }
    #[cfg(target_os = "macos")]
    fn closed(p: &Path) -> fs::Permissions {
        let before = fs::metadata(p).unwrap().permissions();
        fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0)).unwrap();
        before
    }
    #[cfg(target_os = "macos")]
    fn open_again(p: &Path, before: fs::Permissions) {
        fs::set_permissions(p, before).unwrap();
    }

    #[test]
    fn a_file_in_use_is_not_a_missing_file() {
        let t = Temp::new();
        for name in ["settings.json", "downloads.json"] {
            let p = t.0.join(name);
            fs::write(&p, "{}").unwrap();
            let held = closed(&p);
            assert!(crate::Engine::start(t.0.clone(), || {}).is_err());
            open_again(&p, held);
            assert_eq!(fs::read(&p).unwrap(), b"{}");
            fs::remove_file(&p).unwrap();
        }
    }
}
