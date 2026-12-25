//! A newer version of the program itself: what the server says about it, and its files. Whether a file may
//! be installed is decided in the app, which checks the signature. Rules: docs/UPDATES.md.
use crate::{
    Engine,
    connection::SILENCE,
    http::{self, Fault, Who},
};
use reqwest::header::HeaderMap;
use serde_json::Value;
use swath_core::{Release, Why};
use tokio::time::timeout;

/// More than any description of a version.
const NEWS: usize = 1 << 20;

impl Engine {
    /// The newest version that the server has, from GitHub's address for it. Blocks, so not for the window's thread.
    pub fn newest(&self, api: &str) -> Result<Release, Why> {
        let body = self.get(api, NEWS, |_| true)?;
        release(&body)
    }

    /// A small file as it is, at most `most` bytes. `step` hears how much is there, and false from it ends this.
    pub fn get(&self, url: &str, most: usize, mut step: impl FnMut(u64) -> bool) -> Result<Vec<u8>, Why> {
        self.get_of(url, most, |n, _| step(n))
    }

    /// The same. `step` also hears the size of the file, when the server tells it.
    pub(crate) fn get_of(&self, url: &str, most: usize, mut step: impl FnMut(u64, Option<u64>) -> bool) -> Result<Vec<u8>, Why> {
        let load = async {
            let (mut r, facts) = self.0.core.http.get(&http::link(url)?, &Who::default(), HeaderMap::new()).await?;
            let mut all = vec![];
            loop {
                let part = timeout(SILENCE, r.chunk()).await.map_err(|_| Fault::Dropped)?;
                let Some(part) = part.map_err(|e| http::fault(&e, r.url()))? else { break };
                all.extend_from_slice(&part);
                if all.len() > most {
                    return Err(Fault::Fatal(Why::Other("The file is larger than it should be.".into())));
                }
                if !step(all.len() as u64, facts.length) {
                    return Err(Fault::Stopped);
                }
            }
            // An answer that ends early is no error to HTTP when the server never said how long it is.
            Ok(all)
        };
        self.0.runtime.block_on(load).map_err(|f: Fault| f.why())
    }
}

/// What a version is called on this system. Each system has its own file.
fn zip_name(version: &str) -> String {
    format!("Swath-{version}{}.zip", if cfg!(target_os = "macos") { "-mac" } else { "" })
}

/// From GitHub's answer. NotFound when this version has no file for this system.
fn release(body: &[u8]) -> Result<Release, Why> {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let version = v["tag_name"].as_str().unwrap_or_default().trim_start_matches('v');
    let files = v["assets"].as_array().filter(|_| Release::parts(version).is_some()).ok_or_else(nonsense)?;
    let file = |name: &str| files.iter().find(|a| a["name"].as_str() == Some(name));
    let name = zip_name(version);
    let zip = file(&name).ok_or(Why::NotFound)?;
    signed(&v, version, zip, file(&(name + ".sig"))).ok_or_else(nonsense)
}

fn nonsense() -> Why {
    Why::Other("The answer of the server makes no sense.".into())
}

fn signed(v: &Value, version: &str, zip: &Value, signature: Option<&Value>) -> Option<Release> {
    let link = |a: &Value| a["browser_download_url"].as_str().map(str::to_owned);
    Some(Release {
        size: zip["size"].as_u64()?,
        zip: link(zip)?,
        signature: link(signature?)?,
        notes: notes(v["body"].as_str().unwrap_or_default()),
        version: version.to_owned(),
    })
}

/// The list in a description, without signs of formatting. Everything else in it is left out.
fn notes(text: &str) -> Vec<String> {
    let line = |l: &str| {
        let l = l.trim().strip_prefix(['-', '*']).filter(|l| l.starts_with(' '))?;
        // [words](address) becomes words.
        let (mut out, mut rest) = (String::new(), l.trim());
        while let Some((before, after)) = rest.split_once('[') {
            let link = after.split_once("](").and_then(|(words, r)| Some((words, r.split_once(')')?.1)));
            out += before;
            (out, rest) = match link {
                Some((words, r)) => (out + words, r),
                None => (out + "[", after),
            };
        }
        out += rest;
        out.retain(|c| !matches!(c, '*' | '`') && !c.is_control());
        Some(out.chars().take(160).collect::<String>()).filter(|l| !l.is_empty())
    };
    text.lines().filter_map(line).take(12).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_githubs_answer() {
        let answer = |tag: &str, name: &str| {
            format!(
                r#"{{"tag_name":"{tag}","body":"Hello\r\n- **Faster** `x`\r\n* See [the page](https://a.org/b) now\n-- no\n- [ open","assets":[
                {{"name":"{name}","size":12,"browser_download_url":"https://a.org/z"}},
                {{"name":"{name}.sig","size":1,"browser_download_url":"https://a.org/s"}}]}}"#
            )
        };
        let r = release(answer("v0.2.0", &zip_name("0.2.0")).as_bytes()).unwrap();
        assert_eq!((r.version.as_str(), r.size, r.zip.as_str(), r.signature.as_str()), ("0.2.0", 12, "https://a.org/z", "https://a.org/s"));
        assert_eq!(r.notes, ["Faster x", "See the page now", "[ open"]);
        let (ours, theirs) = ("Swath-0.2.0.zip", "Swath-0.2.0-mac.zip");
        let (ours, theirs) = if cfg!(windows) { (ours, theirs) } else { (theirs, ours) };
        assert_eq!(zip_name("0.2.0"), ours);
        for (tag, name) in [("0.2", zip_name("0.2")), ("../x", zip_name("../x"))] {
            assert!(matches!(release(answer(tag, &name).as_bytes()), Err(Why::Other(_))), "{tag}");
        }
        assert!(matches!(release(b"<html>"), Err(Why::Other(_))));
        let unsigned = answer("v0.2.0", ours).replace(".sig", ".txt");
        assert!(matches!(release(unsigned.as_bytes()), Err(Why::Other(_))));
        // A version for the other system only is nothing new here, and no fault.
        assert_eq!(release(answer("v0.2.0", theirs).as_bytes()), Err(Why::NotFound));
    }
}
