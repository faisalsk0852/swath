//! File names that are safe on Windows and the Mac, whatever a server, a browser or a person sends.
use std::path::Path;

/// See `units`; both systems end at 255. Leaves room for " (12)", ".swathpart" and, on Windows, the folder.
const LONGEST: usize = 200;

/// None when nothing usable is left.
pub fn clean(raw: &str) -> Option<String> {
    let last = raw.rsplit(['/', '\\']).next()?;
    let ok = |c: &char| !c.is_control() && !"<>:\"|?*".contains(*c) && !turns_text(*c);
    let mut name: String = last.chars().filter(ok).collect();
    if units(&name) > LONGEST {
        let ext = Path::new(&name).extension().map(|e| format!(".{}", e.to_string_lossy()));
        let ext = ext.filter(|e| units(e) <= 20).unwrap_or_default();
        while units(&name) > LONGEST - units(&ext) {
            name.pop();
        }
        name += &ext;
    }
    let end = |c: char| c == '.' || c.is_whitespace();
    // On the Mac nobody would see a file whose name starts with a dot.
    let start = |c: char| c.is_whitespace() || (cfg!(target_os = "macos") && c == '.');
    let name = name.trim_start_matches(start).trim_end_matches(end);
    let stem = name.split('.').next()?.trim_end().to_uppercase();
    match name {
        "" => None,
        _ if reserved(&stem) => Some(format!("_{name}")),
        // The same ending that browsers add.
        _ if acts_alone(name) => Some(format!("{name}.download")),
        _ => Some(name.into()),
    }
}

/// Marks that change the reading direction can make "gpj.exe" look like "exe.jpg".
fn turns_text(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Explorer reads these as soon as it shows the folder, or programs that start there do.
fn acts_alone(name: &str) -> bool {
    /// Shortcuts and the like. What they show can come from another computer, which then learns who asks.
    const READ: [&str; 10] =
        ["lnk", "pif", "scf", "url", "website", "theme", "library-ms", "search-ms", "searchconnector-ms", "local"];
    let name = name.to_lowercase();
    let ext = Path::new(&name).extension().and_then(|e| e.to_str()).unwrap_or_default();
    // Explorer hides an ending that is the number of a part of Windows, and lets that part open the file.
    let hidden = ext.starts_with('{') && ext.ends_with('}');
    name == "desktop.ini" || READ.contains(&ext) || hidden
}

/// Names Windows keeps for devices, with any extension.
fn reserved(stem: &str) -> bool {
    let port = stem.strip_prefix("COM").or(stem.strip_prefix("LPT"));
    matches!(stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || port.is_some_and(|n| n.chars().count() == 1 && n.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c)))
}

/// How long a system thinks this is: bytes on the Mac, UTF-16 units on Windows.
fn units(s: &str) -> usize {
    if cfg!(target_os = "macos") { s.len() } else { s.encode_utf16().count() }
}

/// "name.ext", "name (1).ext", "name (2).ext" and so on.
pub fn numbered(name: &str, n: u32) -> String {
    let p = Path::new(name);
    match (n, p.file_stem(), p.extension()) {
        (0, ..) => name.into(),
        (_, Some(stem), Some(ext)) => format!("{} ({n}).{}", stem.to_string_lossy(), ext.to_string_lossy()),
        _ => format!("{name} ({n})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans() {
        for (raw, want) in [
            ("a.zip", Some("a.zip")),
            ("../../a.zip", Some("a.zip")),
            ("..\\..\\a.zip", Some("a.zip")),
            ("C:\\Windows\\a.zip", Some("a.zip")),
            ("a.zip:evil.exe", Some("a.zipevil.exe")),
            ("a<b>\"c|d?e*\u{7}.txt", Some("abcde.txt")),
            ("photo\u{202E}gpj.exe", Some("photogpj.exe")),
            ("  a . . ", Some("a")),
            ("..", None),
            ("dir/", None),
            ("", None),
            ("con", Some("_con")),
            ("NUL .tar.gz", Some("_NUL .tar.gz")),
            ("com1.txt", Some("_com1.txt")),
            ("LPT²", Some("_LPT²")),
            ("console.txt", Some("console.txt")),
            ("com10.txt", Some("com10.txt")),
            ("naïve 文件.pdf", Some("naïve 文件.pdf")),
            ("Desktop.ini", Some("Desktop.ini.download")),
            ("my desktop.ini", Some("my desktop.ini")),
            ("a.LNK", Some("a.LNK.download")),
            ("a.pdf.scf. ", Some("a.pdf.scf.download")),
            ("x.url", Some("x.url.download")),
            ("x.library-ms", Some("x.library-ms.download")),
            ("app.exe.local", Some("app.exe.local.download")),
            ("t.Theme", Some("t.Theme.download")),
            ("x.search-ms", Some("x.search-ms.download")),
            ("report.{645FF040-5081-101B-9F08-00AA002F954E}", Some("report.{645FF040-5081-101B-9F08-00AA002F954E}.download")),
            ("report {2}.pdf", Some("report {2}.pdf")),
            ("url", Some("url")),
            (".env", Some(if cfg!(target_os = "macos") { "env" } else { ".env" })),
            (" ..a.zip", Some(if cfg!(target_os = "macos") { "a.zip" } else { "..a.zip" })),
        ] {
            assert_eq!(clean(raw).as_deref(), want, "{raw:?}");
        }
    }

    #[test]
    fn caps_the_length_and_keeps_the_type() {
        let n = clean(&format!("{}.tar", "😀".repeat(300))).unwrap();
        assert!(units(&n) <= LONGEST && n.ends_with("😀.tar"), "{n}");
        let n = clean(&format!("a.{}", "x".repeat(300))).unwrap();
        assert_eq!(units(&n), LONGEST);
    }

    #[test]
    fn numbers() {
        assert_eq!(numbered("a.zip", 0), "a.zip");
        assert_eq!(numbered("a.zip", 2), "a (2).zip");
        assert_eq!(numbered("a", 1), "a (1)");
        assert_eq!(numbered(".env", 1), ".env (1)");
    }
}
