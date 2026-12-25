// These two look at the joined file with Windows' own reader and player. Nothing in `join` depends on the
// system, so that is enough.
#[cfg(windows)]
mod clock;
mod damage;
#[cfg(windows)]
mod join;
mod lists;

use crate::{Error, clips::*};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};

pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new() -> Dir {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("swath-media-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    /// Names say nothing about the content, and have characters that mean something in an address.
    pub fn join(&self, tracks: &[Vec<u8>], name: &str) -> Result<PathBuf, Error> {
        let out = self.0.join(name);
        let save = |(i, t): (usize, &Vec<u8>)| {
            let p = self.0.join(format!("50% #{i} ü.part"));
            fs::write(&p, t).unwrap();
            p
        };
        let tracks: Vec<_> = tracks.iter().enumerate().map(save).collect();
        let _ = fs::remove_file(&out);
        let result = crate::join(&tracks, &out);
        assert_eq!(out.exists(), result.is_ok(), "{result:?}");
        result.map(|_| out)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub const BOTH: &[usize] = &[PICTURE, SOUND];
