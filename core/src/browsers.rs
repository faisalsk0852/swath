//! The browsers that Swath can be connected to. This table is the only place that names them all;
//! `docs/BROWSERS.md` says where each entry comes from.

#[derive(Debug, PartialEq)]
pub struct Browser {
    /// As in `Request::browser` and `Settings::browsers_off`. People have it in their settings, so it never changes.
    pub id: &'static str,
    pub name: &'static str,
    /// It takes the add-on for Firefox. The others take the folder for Chrome.
    pub firefox: bool,
    /// The address of its page of extensions.
    pub page: &'static str,
    /// Windows: its program, and how the folder ends that its installer chooses.
    pub exe: &'static str,
    pub folder: &'static str,
    /// Windows: below which key of the registry it looks for programs such as `swath-host`.
    pub key: &'static str,
    /// Mac: its app, without ".app".
    pub app: &'static str,
    /// Mac: below which folder in "Application Support" it looks for programs such as `swath-host`.
    pub place: &'static str,
}

/// In the order of the list in Settings.
#[rustfmt::skip]
pub static BROWSERS: [Browser; 12] = [
    // id, name, page of extensions                    Windows: program, folder, key                                             Mac: app, place
    like_chrome(["chrome", "Chrome", "chrome://extensions"], ["chrome.exe", r"Google\Chrome\Application", r"Google\Chrome"], ["Google Chrome", "Google/Chrome"]),
    like_chrome(["edge", "Edge", "edge://extensions"], ["msedge.exe", r"Microsoft\Edge\Application", r"Microsoft\Edge"], ["Microsoft Edge", "Microsoft Edge"]),
    like_firefox("firefox", "Firefox", ["firefox.exe", "Mozilla Firefox"], "Firefox"),
    // Those that look into Chrome's place do so by themselves, also without Chrome.
    like_chrome(["brave", "Brave", "brave://extensions"], ["brave.exe", r"BraveSoftware\Brave-Browser\Application", r"Google\Chrome"], ["Brave Browser", "Google/Chrome"]),
    like_chrome(["vivaldi", "Vivaldi", "vivaldi://extensions"], ["vivaldi.exe", r"Vivaldi\Application", r"Google\Chrome"], ["Vivaldi", "Vivaldi"]),
    like_chrome(["opera", "Opera", "opera://extensions"], ["opera.exe", "Opera", r"Google\Chrome"], ["Opera", "Google/Chrome"]),
    like_chrome(["opera-gx", "Opera GX", "opera://extensions"], ["opera.exe", "Opera GX", r"Google\Chrome"], ["Opera GX", "Google/Chrome"]),
    like_chrome(["chromium", "Chromium", "chrome://extensions"], ["chrome.exe", r"Chromium\Application", r"Google\Chrome"], ["Chromium", "Chromium"]),
    like_firefox("zen", "Zen", ["zen.exe", "Zen Browser"], "Zen"),
    like_firefox("waterfox", "Waterfox", ["waterfox.exe", "Waterfox"], "Waterfox"),
    like_firefox("librewolf", "LibreWolf", ["librewolf.exe", "LibreWolf"], "LibreWolf"),
    like_firefox("floorp", "Floorp", ["floorp.exe", "Ablaze Floorp"], "Floorp"),
];

const fn like_chrome(
    [id, name, page]: [&'static str; 3],
    [exe, folder, key]: [&'static str; 3],
    [app, place]: [&'static str; 2],
) -> Browser {
    Browser { id, name, firefox: false, page, exe, folder, key, app, place }
}

const fn like_firefox(
    id: &'static str,
    name: &'static str,
    [exe, folder]: [&'static str; 2],
    app: &'static str,
) -> Browser {
    let page = "about:debugging#/runtime/this-firefox";
    Browser { id, name, firefox: true, page, exe, folder, key: "Mozilla", app, place: "Mozilla" }
}

pub fn browser(id: &str) -> Option<&'static Browser> {
    BROWSERS.iter().find(|b| b.id == id)
}

/// The browser that this program of Windows belongs to. `program`: its path, or only its name when that is all we know.
pub fn by_exe(program: &str) -> Option<&'static Browser> {
    let path = format!(r"\{}", program.to_lowercase());
    let (folder, exe) = path.rsplit_once('\\')?;
    let named = || BROWSERS.iter().filter(|b| b.exe == exe);
    // Chromium's program has the name of Chrome's, and Opera GX's that of Opera's.
    let inside = |b: &&Browser| format!(r"{folder}\").contains(&format!(r"\{}\", b.folder.to_lowercase()));
    named().find(inside).or_else(|| named().next())
}

/// The browser that this program of the Mac belongs to. `program`: its path, or only its name when that is all we know.
pub fn by_app(program: &str) -> Option<&'static Browser> {
    let mut up = program.rsplit('/');
    let name = up.next()?;
    let app = match (up.next(), up.next(), up.next()) {
        (Some("MacOS"), Some("Contents"), Some(app)) => app.strip_suffix(".app"),
        _ => None,
    };
    let called = |name: &str| BROWSERS.iter().find(|b| b.app.eq_ignore_ascii_case(name));
    // The program itself is called like its app, apart from capital letters. Nobody says so for Opera GX.
    app.and_then(called).or_else(|| called(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_can_be_told_from_the_others() {
        for (i, b) in BROWSERS.iter().enumerate() {
            assert!(b.id.chars().all(|c| c.is_ascii_lowercase() || c == '-'), "{} is in the name of a file", b.id);
            assert_eq!(browser(b.id), Some(b));
            assert_eq!(by_exe(&format!(r"C:\Program Files\{}\{}", b.folder, b.exe)), Some(b));
            assert_eq!(by_app(&format!("/Applications/{0}.app/Contents/MacOS/{0}", b.app)), Some(b));
            assert!(BROWSERS[..i].iter().all(|x| x.name != b.name));
        }
        assert_eq!(browser("safari"), None);
    }

    #[test]
    fn version_0_1_3_knew_these_names() {
        for (id, name) in [("chrome", "Chrome"), ("edge", "Edge"), ("firefox", "Firefox")] {
            assert_eq!(browser(id).map(|b| b.name), Some(name));
        }
    }

    #[test]
    fn a_program_of_windows() {
        let id = |program| by_exe(program).map(|b| b.id);
        assert_eq!(id(r"C:\Users\Me\AppData\Local\Programs\Opera GX\opera.exe"), Some("opera-gx"));
        assert_eq!(id(r"C:\Users\Me\AppData\Local\Programs\Opera\142.0.6098.63\opera.exe"), Some("opera"));
        assert_eq!(id(r"C:\Users\Me\AppData\Local\Chromium\Application\chrome.exe"), Some("chromium"));
        assert_eq!(id(r"C:\Program Files\Google\Chrome Beta\Application\chrome.exe"), Some("chrome"));
        // Somewhere else, or no more than a name.
        assert_eq!(id(r"D:\Brave\Brave.EXE"), Some("brave"));
        assert_eq!(id("zen.exe"), Some("zen"));
        assert_eq!(id("opera.exe"), Some("opera"));
        for other in ["", "cmd.exe", r"C:\Chromium\Application\thorium.exe", r"C:\Zen Browser\helper.exe"] {
            assert_eq!(id(other), None, "{other}");
        }
    }

    #[test]
    fn a_program_of_the_mac() {
        let id = |program| by_app(program).map(|b| b.id);
        assert_eq!(id("/Applications/Zen.app/Contents/MacOS/zen"), Some("zen"));
        assert_eq!(id("/Applications/Opera GX.app/Contents/MacOS/Opera"), Some("opera-gx"));
        assert_eq!(id("/Users/me/Applications/Firefox 2.app/Contents/MacOS/firefox"), Some("firefox"));
        // Its path is gone when the browser has replaced itself with a new version.
        assert_eq!(id("Microsoft Edge"), Some("edge"));
        assert_eq!(id("librewolf"), Some("librewolf"));
        let helper = "/Applications/Vivaldi.app/Contents/Frameworks/Vivaldi Helper.app/Contents/MacOS/Vivaldi Helper";
        for other in ["", "/bin/sh", "/Applications/Safari.app/Contents/MacOS/Safari", helper] {
            assert_eq!(id(other), None, "{other}");
        }
    }
}
