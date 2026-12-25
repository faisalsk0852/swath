//! One connection: asks for its part, checks the answer, and writes the data to the file.
use crate::{
    Core,
    file::{self, PartFile},
    http::{self, Fault},
    job::{Job, MIB, Part, UNKNOWN},
    lock,
    transfer::Stop,
};
use reqwest::{
    Response, Url,
    header::{self, HeaderMap, HeaderValue},
};
use std::{
    io,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};
use tokio::time::timeout;

/// No data for this long: the connection is dead.
pub const SILENCE: Duration = Duration::from_secs(15);
/// The longest that received data waits in memory for more.
const HOLD: Duration = Duration::from_millis(250);

/// An answer that somebody has asked for already, and the bytes that were read of it.
pub struct Answer(pub Response, pub Vec<u8>);

/// Asks for the rest of a part from `at` and waits for its first bytes.
pub async fn first_bytes(core: &Core, job: &Job, part: &Part, at: u64, direct: Option<Url>) -> Result<Answer, Fault> {
    let mut r = ask(core, job, part, at, direct).await?;
    match timeout(SILENCE, r.chunk()).await {
        Ok(Ok(Some(c))) => Ok(Answer(r, c.to_vec())),
        Ok(Err(e)) => Err(http::fault(&e, r.url())),
        _ => Err(Fault::Dropped),
    }
}

/// One connection filling one part, until the part ends or something breaks.
pub async fn connection(
    core: &Core,
    job: &Job,
    part: &Arc<Part>,
    file: Arc<PartFile>,
    direct: Option<Url>,
    answer: Option<Answer>,
    mut stop: Stop,
) -> Result<(), Fault> {
    let mut body = match answer {
        Some(a) => a,
        None => tokio::select! {
            _ = &mut stop => return Err(Fault::Stopped),
            a = ask(core, job, part, part.start + part.kept(), direct) => Answer(a?, vec![]),
        },
    };
    let mut disk = Disk {
        file,
        part: part.clone(),
        at: part.start + part.kept(),
        buf: Vec::new(),
        since: Instant::now(),
    };
    let r = receive(core, job, part, &mut body, &mut disk, &mut stop).await;
    if let Err(Fault::Fatal(_)) = r {
        return r;
    }
    // What has arrived is worth keeping, however the connection ended.
    disk.write().map_err(|e| disk_fault(job, &e)).and(r)
}

fn disk_fault(job: &Job, e: &io::Error) -> Fault {
    let r = lock(&job.rec);
    let dir = r.part_file.as_deref().and_then(|p| p.parent()).unwrap_or(&r.dir);
    // What has arrived but is not in the file yet needs its room too. Of a file without a known size at
    // least the next piece is missing.
    let rest = r.size.map_or(MIB, |_| lock(&job.parts).iter().map(|p| p.end() - p.start - p.kept()).sum());
    Fault::Fatal(file::why(e, dir, rest))
}

/// Requests a part from `at` and accepts only exactly that, of exactly that file.
async fn ask(core: &Core, job: &Job, part: &Part, at: u64, direct: Option<Url>) -> Result<Response, Fault> {
    let end = part.end();
    let rec = lock(&job.rec).clone();
    let url = direct.map_or_else(|| http::link(&rec.url), Ok)?;
    let mut h = HeaderMap::new();
    let value = |s: &str| HeaderValue::from_str(s).map_err(|_| Fault::Changed);
    h.insert(header::RANGE, value(&format!("bytes={at}-{}", end - 1))?);
    if let Some(v) = rec.validator() {
        h.insert(header::IF_RANGE, value(v)?);
    }
    let (r, facts) = match core.http.get(&url, &job.who, h).await {
        // The range is inside the file we know, so the file must be another one now.
        Err(Fault::Status(416)) => return Err(Fault::Changed),
        r => r?,
    };
    let same = rec.same_file(&facts);
    if r.status() != 206 {
        return Err(match (same, facts.length) {
            _ if facts.page => Fault::Denied(200),
            (Some(false), _) => Fault::Changed,
            // All of the file: parts do not work here.
            (_, l) if l == rec.size => Fault::NoRange,
            (Some(true), None) => Fault::NoRange,
            (None, l) if l.is_none_or(|l| l < http::SHORT) => Fault::Busy(None),
            _ => Fault::Changed,
        });
    }
    let Some((start, stop, total)) = facts.range else { return Err(Fault::NoRange) };
    if same == Some(false) || Some(total) != rec.size {
        return Err(Fault::Changed);
    }
    let exact = (start, stop) == (at, end) && facts.length.is_none_or(|l| l == end - at);
    // A server that told us how to recognise the file has to do so again.
    if !exact || (same.is_none() && rec.validator().is_some()) {
        return Err(Fault::NoRange);
    }
    *lock(&job.direct) = Some(r.url().clone());
    Ok(r)
}

async fn receive(
    core: &Core,
    job: &Job,
    part: &Part,
    Answer(body, first): &mut Answer,
    disk: &mut Disk,
    stop: &mut Stop,
) -> Result<(), Fault> {
    let mut room = 0;
    let mut more = disk.take(core, job, first, &mut room, stop).await?;
    while more {
        if room == 0 {
            room = part.claim() as usize;
        }
        if room == 0 {
            return Ok(());
        }
        let next = tokio::select! {
            biased;
            _ = &mut *stop => return Err(Fault::Stopped),
            c = timeout(SILENCE, body.chunk()) => c,
        };
        more = match next {
            Ok(Ok(Some(c))) => disk.take(core, job, &c, &mut room, stop).await?,
            // shortcut: over HTTPS this can also be a cut, for many servers never say goodbye (close_notify)
            // and nobody can tell. Browsers accept it too; ask for the size again when it turns up in practice.
            Ok(Ok(None)) if part.end() == UNKNOWN => {
                part.end_here();
                false
            }
            Ok(Ok(None)) => return Err(Fault::Dropped),
            Ok(Err(e)) => return Err(http::fault(&e, body.url())),
            Err(_) => return Err(http::broken(Fault::Dropped, body.url())),
        };
    }
    Ok(())
}

/// Waits for the speed limits. Returns how many of the next `n` bytes they let through.
pub async fn pass(core: &Core, job: &Job, n: usize) -> usize {
    let Some(rate) = [core.limit.rate(), job.limit.rate()].into_iter().flatten().min() else { return n };
    // Small steps, so that all connections get their turn and speeds stay even.
    let n = n.min((rate as usize / 20).max(1024));
    tokio::join!(job.limit.take(n), core.limit.take(n));
    n
}

/// Collects small pieces into writes of up to 1 MiB, one at a time and in order.
/// So `Part::kept` always means "everything up to here".
struct Disk {
    file: Arc<PartFile>,
    part: Arc<Part>,
    /// Where `buf` goes.
    at: u64,
    buf: Vec<u8>,
    since: Instant,
}

impl Disk {
    /// What has just arrived, as fast as the limits allow. `room` is what is left of the last claim.
    /// False: another connection has the rest.
    async fn take(
        &mut self,
        core: &Core,
        job: &Job,
        mut data: &[u8],
        room: &mut usize,
        stop: &mut Stop,
    ) -> Result<bool, Fault> {
        while !data.is_empty() {
            if *room == 0 {
                *room = self.part.claim() as usize;
            }
            if *room == 0 {
                return Ok(false);
            }
            let n = tokio::select! {
                biased;
                _ = &mut *stop => return Err(Fault::Stopped),
                n = pass(core, job, data.len().min(*room)) => n,
            };
            self.part.got.fetch_add(n as u64, Relaxed);
            job.traffic.fetch_add(n as u64, Relaxed);
            *room -= n;
            self.push(&data[..n]).map_err(|e| disk_fault(job, &e))?;
            data = &data[n..];
        }
        Ok(true)
    }

    fn push(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            if self.buf.is_empty() {
                self.buf.reserve_exact(MIB as usize);
                self.since = Instant::now();
            }
            let n = data.len().min(MIB as usize - self.buf.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            // Slow connections write smaller pieces: that keeps memory and what a crash costs small.
            if self.buf.len() == MIB as usize || self.since.elapsed() >= HOLD {
                self.write()?;
            }
        }
        Ok(())
    }

    fn write(&mut self) -> io::Result<()> {
        self.part.on_disk(|| self.file.write(self.at, &self.buf))?;
        self.at += self.buf.len() as u64;
        self.part.kept.fetch_add(self.buf.len() as u64, Relaxed);
        self.buf.clear();
        Ok(())
    }
}
