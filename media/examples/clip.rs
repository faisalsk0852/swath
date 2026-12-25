//! Writes a short video into a folder, as one file and in pieces with their lists. For tools/mac/video.sh.
use std::{env, fs, io, path::PathBuf};
use swath_media::clips;

fn main() -> io::Result<()> {
    let folder = PathBuf::from(env::args_os().nth(1).ok_or(io::ErrorKind::InvalidInput)?);
    fs::write(folder.join("clip.mp4"), &clips::clip().file)?;
    let mut list = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n");
    for (n, piece) in clips::ts_pieces().iter().enumerate() {
        fs::write(folder.join(format!("{n}.ts")), piece)?;
        list += &format!("#EXTINF:1.000,\n{n}.ts\n");
    }
    fs::write(folder.join("list.m3u8"), list + "#EXT-X-ENDLIST\n")?;
    // Most sites have a list of qualities in front of it.
    let one = "#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=320x240,CODECS=\"avc1.4d401e,mp4a.40.2\"";
    fs::write(folder.join("all.m3u8"), format!("#EXTM3U\n{one}\nlist.m3u8\n"))
}
