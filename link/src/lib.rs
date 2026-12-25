//! Pipe between the browser host and the app: one JSON line each way. Rules: docs/SPEC.md.
pub mod browsers;
#[cfg(windows)]
pub mod drag;
// The same functions with the same names for each system.
#[cfg_attr(target_os = "macos", path = "owner_mac.rs")]
mod owner;
pub mod refused;
pub mod state;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{io, path::PathBuf, sync::Arc, time::Duration};
use swath_core::{Id, Request};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    runtime::{self, Runtime},
    time::timeout,
};

/// Longest message either way, also the browsers' own limit for a host's answer.
pub const MAX_MESSAGE: usize = 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub enum ToApp {
    Show,
    Hello { browser: String },
    Offer(Request),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FromApp {
    Ok,
    /// `version` is that of Swath. An extension that is older loads itself again.
    Rules { catch: bool, min_bytes: u64, skip_sites: Vec<String>, video_button: bool, version: String },
    Accepted { id: Id },
    Refused,
}

/// Answers browsers and second starts until it is dropped.
pub struct Server(Option<Runtime>);

impl Drop for Server {
    fn drop(&mut self) {
        // A plain drop would wait for a handler that is still busy.
        self.0.take().map(Runtime::shutdown_background);
    }
}

/// None: another Swath already owns the pipe.
/// `sent` hears after each reply whether it went out. False: nobody waited for it any more, so what
/// the reply promised must be undone.
pub fn serve(
    handler: impl Fn(ToApp) -> FromApp + Send + Sync + 'static,
    sent: impl Fn(FromApp, bool) + Send + Sync + 'static,
) -> io::Result<Option<Server>> {
    serve_on(owner::pipe_name(), handler, sent)
}

/// Sends one message to the running app. `NotFound` means that it is not running.
pub fn call(m: &ToApp, wait: Duration) -> io::Result<FromApp> {
    call_on(&owner::pipe_name(), m, wait)
}

/// Where settings and the list are; `SWATH_DATA_DIR` overrides it.
pub fn data_dir() -> PathBuf {
    std::env::var_os("SWATH_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| {
        #[cfg(windows)]
        let folder = std::env::var_os("APPDATA").map(PathBuf::from);
        #[cfg(target_os = "macos")]
        let folder = std::env::home_dir().map(|home| home.join("Library/Application Support"));
        folder.unwrap_or_else(std::env::temp_dir).join("Swath")
    })
}

fn serve_on(
    name: String,
    handler: impl Fn(ToApp) -> FromApp + Send + Sync + 'static,
    sent: impl Fn(FromApp, bool) + Send + Sync + 'static,
) -> io::Result<Option<Server>> {
    let runtime =
        runtime::Builder::new_multi_thread().worker_threads(1).thread_name("swath-link").enable_all().build()?;
    let first = {
        let _inside = runtime.enter();
        owner::listen(&name)?
    };
    let Some(listener) = first else { return Ok(None) };
    runtime.spawn(accept(listener, Arc::new(handler), Arc::new(sent)));
    Ok(Some(Server(Some(runtime))))
}

async fn accept<H, S>(mut listener: owner::Listener, handler: Arc<H>, sent: Arc<S>)
where
    H: Fn(ToApp) -> FromApp + Send + Sync + 'static,
    S: Fn(FromApp, bool) + Send + Sync + 'static,
{
    loop {
        let pipe = listener.accept().await;
        tokio::spawn(answer(pipe, handler.clone(), sent.clone()));
    }
}

async fn answer<H, S>(mut pipe: owner::Stream, handler: Arc<H>, sent: Arc<S>) -> io::Result<()>
where
    H: Fn(ToApp) -> FromApp + Send + Sync + 'static,
    S: Fn(FromApp, bool) + Send + Sync + 'static,
{
    let message = timeout(Duration::from_secs(5), read(&mut pipe)).await??;
    let reply = tokio::task::spawn_blocking(move || handler(message)).await?;
    let written = match line(&reply) {
        Ok(line) => pipe.write_all(&line).await,
        Err(e) => Err(e),
    };
    sent(reply, written.is_ok());
    written?;
    // Hang up second, so that the reply is certainly read.
    let _ = timeout(Duration::from_secs(5), pipe.read_u8()).await;
    Ok(())
}

fn call_on(name: &str, m: &ToApp, wait: Duration) -> io::Result<FromApp> {
    let message = line(m)?;
    runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        timeout(wait, async {
            let mut pipe = owner::connect(name).await?;
            pipe.write_all(&message).await?;
            read(&mut pipe).await
        })
        .await?
    })
}

fn line(m: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(m)?;
    line.push(b'\n');
    if line.len() > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too long"));
    }
    Ok(line)
}

async fn read<T: DeserializeOwned>(pipe: impl AsyncRead + Unpin) -> io::Result<T> {
    let mut line = vec![];
    BufReader::new(pipe.take(MAX_MESSAGE as u64)).read_until(b'\n', &mut line).await?;
    if line.pop() != Some(b'\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too long or cut off"));
    }
    Ok(serde_json::from_slice(&line)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        time::Instant,
    };

    const WAIT: Duration = Duration::from_secs(5);

    fn name(test: &str) -> String {
        let name = format!("swath-{test}-{}", std::process::id());
        if cfg!(windows) { format!(r"\\.\pipe\{name}") } else { std::env::temp_dir().join(name).display().to_string() }
    }

    /// A client that knows nothing of our messages.
    #[cfg(windows)]
    fn stranger(name: &str) -> std::fs::File {
        std::fs::File::options().read(true).write(true).open(name).unwrap()
    }
    #[cfg(target_os = "macos")]
    fn stranger(name: &str) -> std::os::unix::net::UnixStream {
        std::os::unix::net::UnixStream::connect(format!("{name}/socket")).unwrap()
    }

    fn offer(url: &str) -> ToApp {
        ToApp::Offer(Request { url: url.into(), cookies: Some("a=1".into()), ..Default::default() })
    }

    #[test]
    fn round_trip_and_single_owner() {
        let name = name("round");
        assert_eq!(call_on(&name, &ToApp::Show, WAIT).unwrap_err().kind(), io::ErrorKind::NotFound);
        let rules = FromApp::Rules { catch: true, min_bytes: 5, skip_sites: vec!["é.example".into()], video_button: true, version: "0.1.2".into() };
        let reply = rules.clone();
        let answer = move |m| match m {
            ToApp::Show => FromApp::Ok,
            ToApp::Hello { browser } if browser == "edge" => reply.clone(),
            ToApp::Offer(r) if r.cookies.as_deref() == Some("a=1") => FromApp::Accepted { id: 7 },
            _ => FromApp::Refused,
        };
        let server = serve_on(name.clone(), answer, |_, _| {}).unwrap();
        assert!(server.is_some());
        assert!(serve_on(name.clone(), |_| FromApp::Ok, |_, _| {}).unwrap().is_none());
        for _ in 0..50 {
            assert_eq!(call_on(&name, &ToApp::Show, WAIT).unwrap(), FromApp::Ok);
        }
        assert_eq!(call_on(&name, &ToApp::Hello { browser: "edge".into() }, WAIT).unwrap(), rules);
        assert_eq!(call_on(&name, &offer("http://x/"), WAIT).unwrap(), FromApp::Accepted { id: 7 });

        drop(server);
        let again = Instant::now();
        while serve_on(name.clone(), |_| FromApp::Ok, |_, _| {}).unwrap().is_none() {
            assert!(again.elapsed() < WAIT, "the pipe outlived its server");
        }
    }

    #[test]
    fn slow_answers_do_not_hold_up_others() {
        let name = name("slow");
        let answer = |m| {
            if let ToApp::Offer(_) = m {
                std::thread::sleep(Duration::from_millis(800));
            }
            FromApp::Ok
        };
        let _server = serve_on(name.clone(), answer, |_, _| {}).unwrap().unwrap();
        let start = Instant::now();
        std::thread::scope(|s| {
            let slow = [(); 2].map(|_| s.spawn(|| call_on(&name, &offer("http://x/"), WAIT).unwrap()));
            std::thread::sleep(Duration::from_millis(100));
            call_on(&name, &ToApp::Show, WAIT).unwrap();
            assert!(start.elapsed() < Duration::from_millis(600), "waited for the slow ones");
            slow.into_iter().for_each(|t| drop(t.join().unwrap()));
        });
        assert!(start.elapsed() < Duration::from_millis(1500), "answered one after the other");
        let late = call_on(&name, &offer("http://x/"), Duration::from_millis(100));
        assert_eq!(late.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_reply_that_comes_too_late_is_noticed() {
        let name = name("late");
        let (tell, told) = std::sync::mpsc::channel();
        let slow = |m| {
            if let ToApp::Offer(_) = m {
                std::thread::sleep(Duration::from_millis(400));
            }
            FromApp::Accepted { id: 7 }
        };
        let _server = serve_on(name.clone(), slow, move |r, ok| _ = tell.send((r, ok))).unwrap().unwrap();
        call_on(&name, &ToApp::Show, WAIT).unwrap();
        assert_eq!(told.recv_timeout(WAIT).unwrap(), (FromApp::Accepted { id: 7 }, true));
        call_on(&name, &offer("http://x/"), Duration::from_millis(100)).unwrap_err();
        assert_eq!(told.recv_timeout(WAIT).unwrap(), (FromApp::Accepted { id: 7 }, false));
    }

    #[test]
    fn bad_messages_get_no_answer_and_do_no_harm() {
        let name = name("bad");
        let _server = serve_on(name.clone(), |_| FromApp::Ok, |_, _| {}).unwrap().unwrap();
        let mut huge = vec![b'x'; MAX_MESSAGE + 10];
        huge.push(b'\n');
        for bad in [&b"hello\n"[..], b"{\"Offer\":5}\n", b"\n", b"\"Quit\"\n", &huge] {
            let mut pipe = stranger(&name);
            let _ = pipe.write_all(bad); // breaks off once the limit is reached
            let mut reply = vec![];
            let _ = pipe.read_to_end(&mut reply);
            assert!(reply.is_empty());
        }
        assert!(call_on(&name, &offer(&"x".repeat(MAX_MESSAGE)), WAIT).is_err());
        assert_eq!(call_on(&name, &ToApp::Show, WAIT).unwrap(), FromApp::Ok);
    }
}
