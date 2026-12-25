//! Sends something to a server, for the feedback form.
use crate::{
    Engine,
    http::{self, Fault},
};
use std::{
    sync::mpsc::{self, RecvTimeoutError},
    time::Duration,
};
use swath_core::Why;
use tokio::time::timeout;

/// For all of it: 4 MB over a slow line, and a minute in which the server thinks.
const LONGEST: Duration = Duration::from_secs(180);
/// More than any answer.
const ANSWER: usize = 64 * 1024;

impl Engine {
    /// Sends `body` and returns the status and the answer, whatever the status is. Blocks, so not for the
    /// window's thread. It ends soon after `go` says false.
    pub fn post(&self, url: &str, kind: &str, body: Vec<u8>, go: impl Fn() -> bool) -> Result<(u16, Vec<u8>), Why> {
        let url = http::link(url).map_err(|f| f.why())?;
        if !go() {
            return Err(Why::Dropped);
        }
        let (core, kind) = (self.0.core.clone(), kind.to_owned());
        let (reply, answer) = mpsc::channel();
        let task = self.0.runtime.spawn(async move {
            let send = async {
                let mut r = core.http.post(&url, &kind, body).await?;
                let mut all = vec![];
                while let Some(part) = r.chunk().await.map_err(|e| http::fault(&e, &url))? {
                    all.extend_from_slice(&part);
                    if all.len() > ANSWER {
                        return Err(Fault::Fatal(Why::Other("The answer is longer than it should be.".into())));
                    }
                }
                Ok((r.status().as_u16(), all))
            };
            let r = timeout(LONGEST, send).await.unwrap_or_else(|_| Err(http::broken(Fault::Dropped, &url)));
            _ = reply.send(r.map_err(|f| f.why()));
        });
        loop {
            match answer.recv_timeout(Duration::from_millis(100)) {
                Err(RecvTimeoutError::Timeout) if go() => {}
                r => {
                    task.abort();
                    return r.unwrap_or(Err(Why::Dropped));
                }
            }
        }
    }
}
