//! Notes from the lists for `join`. They lie between the pieces of a track file, as an MP4 box of 48 bytes
//! that says "skip me", and the readers of the other formats look for them too.
pub const SIZE: usize = 48;
const HEAD: &str = "\0\0\0\x30freeswath ";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mark {
    /// The clock starts anew: from here on it is part 1, 2, ... of the video. All tracks count alike.
    Part(u32),
    /// The time that this track calls the start, in 100 ns.
    Zero(i64),
}

impl Mark {
    pub fn text(self) -> String {
        let note = match self {
            Mark::Part(n) => format!("{HEAD}part {n}"),
            Mark::Zero(t) => format!("{HEAD}zero {t}"),
        };
        format!("{note:SIZE$}")
    }

    /// The mark at the start of `data`, if there is one.
    pub fn read(data: &[u8]) -> Option<Mark> {
        let note = data.get(..SIZE).filter(|d| d.starts_with(HEAD.as_bytes()))?;
        let (kind, value) = std::str::from_utf8(&note[HEAD.len()..]).ok()?.trim_end().split_once(' ')?;
        match kind {
            "part" => value.parse().ok().map(Mark::Part),
            "zero" => value.parse().ok().map(Mark::Zero),
            _ => None,
        }
    }
}

/// Where a mark begins that lies in the middle of something, because a piece was cut short.
pub fn find(data: &[u8]) -> Option<usize> {
    data.windows(HEAD.len()).position(|w| w == HEAD.as_bytes())
}
