//! Stands in for yt-dlp in the tests, see `tests/suite/sites.rs`. It does what the file `say` in the data folder
//! tells it: a word in the first line, and what to print in the others.
use std::{
    env, fs,
    io::{Write, stderr, stdout},
    path::{Path, PathBuf},
    process::{Command, exit},
    thread::sleep,
    time::Duration,
};

fn main() {
    let me = env::current_exe().unwrap();
    let args: Vec<String> = env::args().skip(1).collect();
    if let [word, file] = &args[..]
        && word == "live"
    {
        // For as long as nobody ends it.
        for n in 0.. {
            fs::write(file, format!("{n}")).unwrap();
            sleep(Duration::from_millis(20));
        }
    }
    let data = me.parent().and_then(Path::parent).unwrap();
    let mut log = fs::File::options().create(true).append(true).open(data.join("asked")).unwrap();
    log.write_all((args.join("\n") + "\n\n").as_bytes()).unwrap();
    // Like the real one, which unpacks itself there.
    fs::write(PathBuf::from(env::var_os("TMP").unwrap()).join("unpacked"), "x").unwrap();
    // A newer version has one more byte at its end.
    let newer = fs::read(&me).unwrap().ends_with(b"2") && data.join("say2").exists();
    let say = fs::read_to_string(data.join(if newer { "say2" } else { "say" })).unwrap();
    let (word, text) = say.split_once('\n').unwrap_or((&say, ""));
    match word {
        "answer" => stdout().write_all(text.as_bytes()).unwrap(),
        "error" => {
            println!("null");
            stderr().write_all(text.as_bytes()).unwrap();
            exit(1);
        }
        "endless" => while stdout().write_all(&[b'x'; 65536]).is_ok() {},
        "slow" => {
            Command::new(&me).arg("live").arg(data.join("alive")).spawn().unwrap();
            sleep(Duration::from_secs(600));
        }
        _ => exit(3),
    }
}
