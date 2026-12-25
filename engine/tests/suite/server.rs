//! A small HTTP/1.1 server on 127.0.0.1 that can misbehave on purpose.
//! Content is generated from a seed and the offset, so a file of any size costs nothing here.
use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};

const PAGE: usize = 4096;
const TABLE: usize = 1 << 20;
pub const NEVER: u64 = u64::MAX;

/// Bytes of file `seed` from `offset`. Every page carries its own number, so data that lands
/// at a wrong offset or comes from another file never matches.
pub fn fill(seed: u64, offset: u64, buf: &mut [u8]) {
    static NOISE: OnceLock<Vec<u8>> = OnceLock::new();
    let noise = NOISE.get_or_init(|| {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        (0..(TABLE + PAGE) / 8)
            .flat_map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()
            })
            .collect()
    });
    let mut at = 0;
    while at < buf.len() {
        let pos = offset + at as u64;
        let (page, skip) = (pos / PAGE as u64, (pos % PAGE as u64) as usize);
        let stamp = (page ^ seed.rotate_left(40)).wrapping_mul(0xD6E8_FEB8_6659_FD93);
        let from = (stamp >> 40) as usize % TABLE;
        let n = (PAGE - skip).min(buf.len() - at);
        let out = &mut buf[at..at + n];
        out.copy_from_slice(&noise[from + skip..from + skip + n]);
        for (i, b) in stamp.to_le_bytes().iter().enumerate().skip(skip) {
            if let Some(o) = out.get_mut(i - skip) {
                *o = *b;
            }
        }
        at += n;
    }
}

#[derive(Clone, Debug)]
pub struct File {
    pub seed: u64,
    pub size: u64,
    pub etag: Option<String>,
    pub modified: Option<String>,
    pub ranges: bool,
    /// Bytes per second for each connection.
    pub rate: u64,
    /// Real content instead of the generated one.
    pub data: Option<Arc<Vec<u8>>>,
}

impl File {
    pub fn of(data: impl Into<Vec<u8>>) -> File {
        let data = data.into();
        File { size: data.len() as u64, data: Some(Arc::new(data)), ..File::new(0) }
    }
    fn piece(&self, start: u64, len: u64) -> Piece {
        match &self.data {
            Some(d) => Piece::Data { data: d.clone(), start, len },
            None => Piece::File { seed: self.seed, start, len },
        }
    }
    /// A new file with its own content and a strong ETag, served as fast as possible.
    pub fn new(size: u64) -> File {
        static SEED: AtomicU64 = AtomicU64::new(1);
        let seed = SEED.fetch_add(1, SeqCst);
        File { seed, size, etag: Some(format!("\"v{seed}\"")), modified: None, ranges: true, rate: NEVER, data: None }
    }
    pub fn rate(self, rate: u64) -> File {
        File { rate, ..self }
    }
    pub fn no_ranges(self) -> File {
        File { ranges: false, ..self }
    }
    pub fn validators(self, etag: Option<&str>, modified: Option<&str>) -> File {
        File { etag: etag.map(Into::into), modified: modified.map(Into::into), ..self }
    }

    /// What an honest server answers.
    pub fn reply(&self, req: &Req) -> Reply {
        let mut r = Reply::new(200, vec![self.piece(0, self.size)]);
        r.rate = self.rate;
        r.set("Content-Type", "application/octet-stream");
        if let Some(e) = &self.etag {
            r.set("ETag", e);
        }
        if let Some(m) = &self.modified {
            r.set("Last-Modified", m);
        }
        let same = req.header("if-range").is_none_or(|v| {
            (Some(v) == self.etag.as_deref() && !v.starts_with("W/")) || Some(v) == self.modified.as_deref()
        });
        if let Some((start, end)) = req.range.filter(|_| self.ranges && same) {
            if start >= self.size {
                let mut r = Reply::new(416, vec![]);
                r.set("Content-Range", &format!("bytes */{}", self.size));
                return r;
            }
            let end = end.map_or(self.size, |e| (e + 1).min(self.size));
            r.status = 206;
            r.body = vec![self.piece(start, end - start)];
            r.framing = Framing::Length(end - start);
            r.set("Content-Range", &format!("bytes {start}-{}/{}", end - 1, self.size));
        }
        r
    }
}

#[derive(Clone, Debug)]
pub enum Piece {
    File { seed: u64, start: u64, len: u64 },
    Text(String),
    Data { data: Arc<Vec<u8>>, start: u64, len: u64 },
}

impl Piece {
    fn len(&self) -> u64 {
        match self {
            Piece::File { len, .. } | Piece::Data { len, .. } => *len,
            Piece::Text(t) => t.len() as u64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Framing {
    /// The promised Content-Length; the body may be longer or shorter.
    Length(u64),
    Chunked,
    Close,
}

/// Exactly what goes on the wire.
#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<Piece>,
    pub framing: Framing,
    pub rate: u64,
    /// Drop the connection after this many body bytes.
    pub cut_after: u64,
    /// Send nothing more after this many body bytes, but keep the connection.
    pub stall_after: u64,
    /// Before the headers.
    pub delay: Duration,
    /// Answer at most this many at a time; the others wait without a word.
    pub queue: usize,
    /// How long after the end the server still counts this connection.
    pub linger: Duration,
}

impl Reply {
    pub fn new(status: u16, body: Vec<Piece>) -> Reply {
        let len = body.iter().map(Piece::len).sum();
        let (cut_after, stall_after, delay) = (NEVER, NEVER, Duration::ZERO);
        Reply { status, headers: vec![], body, framing: Framing::Length(len), rate: NEVER, cut_after, stall_after, delay, queue: usize::MAX, linger: Duration::ZERO }
    }
    pub fn status(status: u16) -> Reply {
        Reply::new(status, vec![])
    }
    pub fn busy(status: u16, retry_after: &str) -> Reply {
        let mut r = Reply::status(status);
        r.set("Retry-After", retry_after);
        r
    }
    pub fn redirect(to: &str) -> Reply {
        let mut r = Reply::status(302);
        r.set("Location", to);
        r
    }
    pub fn html() -> Reply {
        let mut r = Reply::new(200, vec![Piece::Text("<!doctype html><title>Sign in</title>".repeat(40))]);
        r.set("Content-Type", "text/html; charset=utf-8");
        r
    }
    pub fn set(&mut self, name: &str, value: &str) {
        self.unset(name);
        self.headers.push((name.into(), value.into()));
    }
    pub fn unset(&mut self, name: &str) {
        self.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
    }
}

#[derive(Clone, Debug)]
pub struct Req {
    /// Requests on this path before this one.
    pub n: usize,
    /// Requests being answered on this path now, with this one.
    pub live: usize,
    /// `end` is inclusive, as in the header.
    pub range: Option<(u64, Option<u64>)>,
    pub headers: Vec<(String, String)>,
    pub line: String,
    pub body: Vec<u8>,
    pub at: Instant,
}

impl Req {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    /// Asks for something other than the whole file.
    pub fn middle(&self) -> bool {
        self.range.is_some_and(|(s, _)| s > 0)
    }
}

/// A request and the status it got.
#[derive(Clone, Debug)]
pub struct Hit {
    pub req: Req,
    pub status: u16,
}

type Tweak = Box<dyn Fn(&Req, &mut Reply) + Send + Sync>;

struct Route {
    file: Mutex<File>,
    tweak: Tweak,
    hits: Mutex<Vec<Hit>>,
    live: AtomicUsize,
    /// With `Reply::queue`: who waits, first come first served, and how many are being served.
    line: Mutex<(VecDeque<thread::ThreadId>, usize)>,
    sent: AtomicU64,
}

struct Inner {
    port: u16,
    routes: Mutex<HashMap<String, Arc<Route>>>,
    /// Open connections, to end them from outside.
    conns: Mutex<HashMap<usize, TcpStream>>,
    /// Connections accepted so far.
    opened: AtomicUsize,
    /// At this many connections the port is closed, so Windows itself refuses the next one.
    max_conns: AtomicUsize,
    down: AtomicBool,
    /// The port is open.
    open: AtomicBool,
    stop: AtomicBool,
}

impl Inner {
    fn over(&self) -> bool {
        self.stop.load(SeqCst) || self.down.load(SeqCst)
    }
}

pub struct Server(Arc<Inner>);

impl Server {
    pub fn new() -> Server {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let inner = Arc::new(Inner {
            port: listener.local_addr().unwrap().port(),
            routes: Default::default(),
            conns: Default::default(),
            opened: AtomicUsize::new(0),
            max_conns: AtomicUsize::new(usize::MAX),
            down: AtomicBool::new(false),
            open: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        });
        let i = inner.clone();
        thread::spawn(move || accept(&i, listener));
        Server(inner)
    }

    /// Serves `file` at `path` and returns the link.
    pub fn file(&self, path: &str, file: &File) -> String {
        self.serve(path, file, |_, _| {})
    }

    /// The same, with a chance to change every reply.
    pub fn serve(&self, path: &str, file: &File, tweak: impl Fn(&Req, &mut Reply) + Send + Sync + 'static) -> String {
        let route = Route {
            file: Mutex::new(file.clone()),
            tweak: Box::new(tweak),
            hits: Default::default(),
            live: AtomicUsize::new(0),
            line: Default::default(),
            sent: AtomicU64::new(0),
        };
        self.0.routes.lock().unwrap().insert(path.into(), Arc::new(route));
        self.url(path)
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.0.port)
    }
    pub fn opened(&self) -> usize {
        self.0.opened.load(SeqCst)
    }
    pub fn port(&self) -> u16 {
        self.0.port
    }

    fn route(&self, path: &str) -> Arc<Route> {
        self.0.routes.lock().unwrap()[path].clone()
    }
    /// The file at `path` is another one from now on; replies already on their way go on.
    pub fn replace(&self, path: &str, file: &File) {
        *self.route(path).file.lock().unwrap() = file.clone();
    }
    pub fn hits(&self, path: &str) -> Vec<Hit> {
        self.route(path).hits.lock().unwrap().clone()
    }
    pub fn count(&self, path: &str, status: u16) -> usize {
        self.route(path).hits.lock().unwrap().iter().filter(|h| h.status == status).count()
    }
    /// Body bytes sent.
    pub fn sent(&self, path: &str) -> u64 {
        self.route(path).sent.load(SeqCst)
    }
    pub fn live(&self, path: &str) -> usize {
        self.route(path).live.load(SeqCst)
    }

    pub fn max_conns(&self, n: usize) {
        self.0.max_conns.store(n, SeqCst);
        self.knock();
    }
    /// Closes the port and every connection, or opens the port again.
    pub fn down(&self, down: bool) {
        self.0.down.store(down, SeqCst);
        self.knock();
        // Windows knocks at a closed port again for a while, macOS says no at once.
        let t = Instant::now();
        while !down && !self.0.open.load(SeqCst) && t.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(1));
        }
    }
    /// Lets the accept loop look at the flags, and ends all connections when it is over.
    fn knock(&self) {
        let _ = TcpStream::connect(("127.0.0.1", self.0.port));
        if self.0.over() {
            self.0.conns.lock().unwrap().values().for_each(|c| _ = c.shutdown(Shutdown::Both));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.0.stop.store(true, SeqCst);
        self.knock();
    }
}

fn accept(i: &Arc<Inner>, first: TcpListener) {
    let mut listener = Some(first);
    let mut key = 0;
    while !i.stop.load(SeqCst) {
        if i.down.load(SeqCst) || i.conns.lock().unwrap().len() >= i.max_conns.load(SeqCst) {
            listener = None;
            i.open.store(false, SeqCst);
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        let Some(l) = &listener else {
            listener = TcpListener::bind(("127.0.0.1", i.port)).ok();
            i.open.store(listener.is_some(), SeqCst);
            continue;
        };
        let Ok((stream, _)) = l.accept() else { continue };
        key += 1;
        i.opened.store(key, SeqCst);
        i.conns.lock().unwrap().insert(key, stream.try_clone().unwrap());
        let i = i.clone();
        thread::spawn(move || {
            connection(&i, stream);
            i.conns.lock().unwrap().remove(&key);
        });
    }
}

fn connection(i: &Inner, mut out: TcpStream) {
    let _ = out.set_nodelay(true);
    let mut input = BufReader::new(out.try_clone().unwrap());
    while let Some((path, mut req)) = read_request(&mut input) {
        if i.over() {
            break;
        }
        let route = i.routes.lock().unwrap().get(&path).cloned();
        let Some(route) = route else {
            if !send(i, None, &mut out, Reply::status(404)) {
                break;
            }
            continue;
        };
        req.live = route.live.fetch_add(1, SeqCst) + 1;
        let reply = {
            // Under the lock, so that `n` and the tweak see requests one at a time.
            let mut hits = route.hits.lock().unwrap();
            req.n = hits.len();
            let mut reply = route.file.lock().unwrap().reply(&req);
            (route.tweak)(&req, &mut reply);
            hits.push(Hit { req, status: reply.status });
            reply
        };
        let linger = reply.linger;
        let keep = send(i, Some(&route), &mut out, reply);
        thread::sleep(linger);
        route.live.fetch_sub(1, SeqCst);
        if !keep {
            break;
        }
    }
    let _ = out.shutdown(Shutdown::Both);
}

fn read_request(input: &mut BufReader<TcpStream>) -> Option<(String, Req)> {
    let mut lines = vec![];
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        match line.trim_end() {
            "" => break,
            l => lines.push(l.to_string()),
        }
    }
    let line = lines.first()?.clone();
    let headers: Vec<(String, String)> =
        lines[1..].iter().filter_map(|l| l.split_once(':')).map(|(n, v)| (n.into(), v.trim().into())).collect();
    let path = line.split(' ').nth(1)?.split('?').next()?.to_string();
    let mut req = Req { n: 0, live: 0, range: None, headers, line, body: vec![], at: Instant::now() };
    req.range = req.header("range").and_then(|r| {
        let (s, e) = r.strip_prefix("bytes=")?.split_once('-')?;
        Some((s.parse().ok()?, e.parse().ok()))
    });
    req.body = vec![0; req.header("content-length").map_or(0, |n| n.parse().unwrap())];
    input.read_exact(&mut req.body).ok()?;
    Some((path, req))
}

struct Turn<'a>(&'a Route);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.line.lock().unwrap().1 -= 1;
    }
}

/// None when the client hangs up meanwhile.
fn wait_in_line<'a>(route: &'a Route, out: &TcpStream, most: usize) -> Option<Turn<'a>> {
    let me = thread::current().id();
    route.line.lock().unwrap().0.push_back(me);
    let _ = out.set_nonblocking(true);
    let turn = loop {
        {
            let mut line = route.line.lock().unwrap();
            if line.1 < most && line.0[0] == me {
                line.0.pop_front();
                line.1 += 1;
                break Some(Turn(route));
            }
            if out.peek(&mut [0]).is_ok_and(|n| n == 0) {
                line.0.retain(|w| *w != me);
                break None;
            }
        }
        thread::sleep(Duration::from_millis(5));
    };
    let _ = out.set_nonblocking(false);
    turn
}

/// True when the connection can take another request.
fn send(i: &Inner, route: Option<&Route>, out: &mut TcpStream, r: Reply) -> bool {
    thread::sleep(r.delay);
    let _turn = match route.filter(|_| r.queue != usize::MAX).map(|route| wait_in_line(route, out, r.queue)) {
        Some(None) => return false,
        turn => turn,
    };
    let mut head = format!("HTTP/1.1 {} X\r\n", r.status);
    for (n, v) in &r.headers {
        head += &format!("{n}: {v}\r\n");
    }
    head += &match r.framing {
        Framing::Length(n) => format!("Content-Length: {n}\r\n\r\n"),
        Framing::Chunked => "Transfer-Encoding: chunked\r\n\r\n".into(),
        Framing::Close => "Connection: close\r\n\r\n".into(),
    };
    let write = |out: &mut TcpStream, mut b: &[u8], count: bool| {
        while !b.is_empty() {
            let Ok(n) = out.write(b) else { return false };
            b = &b[n..];
            if let (Some(r), true) = (route, count) {
                r.sent.fetch_add(n as u64, SeqCst);
            }
        }
        true
    };
    if !write(out, head.as_bytes(), false) {
        return false;
    }

    let step = if r.rate == NEVER { 1 << 20 } else { (r.rate / 50).clamp(512, 1 << 20) };
    let mut buf = vec![0; step as usize];
    let (mut sent, mut next) = (0, Instant::now());
    for piece in &r.body {
        let mut at = 0;
        while at < piece.len() {
            if i.over() || sent == r.cut_after {
                return false;
            }
            if sent == r.stall_after {
                let _ = out.set_nonblocking(true);
                // Err(WouldBlock) means the client is still there.
                while out.peek(&mut [0]).is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock) {
                    thread::sleep(Duration::from_millis(20));
                }
                return false;
            }
            let n = step.min(piece.len() - at).min(r.cut_after - sent).min(r.stall_after - sent);
            let b = &mut buf[..n as usize];
            match piece {
                Piece::File { seed, start, .. } => fill(*seed, start + at, b),
                Piece::Data { data, start, .. } => b.copy_from_slice(&data[(start + at) as usize..(start + at + n) as usize]),
                Piece::Text(t) => b.copy_from_slice(&t.as_bytes()[at as usize..(at + n) as usize]),
            }
            let chunked = r.framing == Framing::Chunked;
            if chunked && !write(out, format!("{n:x}\r\n").as_bytes(), false) {
                return false;
            }
            if !write(out, b, true) || (chunked && !write(out, b"\r\n", false)) {
                return false;
            }
            at += n;
            sent += n;
            if r.rate != NEVER {
                // At most 0.1 s of arrears is made up, so a paused reader does not cause a burst.
                let now = Instant::now();
                next = next.max(now - Duration::from_millis(100)) + Duration::from_secs_f64(n as f64 / r.rate as f64);
                thread::sleep(next.saturating_duration_since(now));
            }
        }
    }
    match r.framing {
        Framing::Length(n) => n == sent,
        Framing::Chunked => write(out, b"0\r\n\r\n", false),
        Framing::Close => false,
    }
}

/// The server against curl, so that a failure elsewhere is not this file's fault.
#[test]
fn the_server_itself() {
    let dir = crate::rig::new_root();
    let s = Server::new();
    let f = File::new(3_000_001);
    let curl = |args: &[&str], url: &str| {
        let out = std::process::Command::new(if cfg!(windows) { "curl.exe" } else { "curl" }).args(["-s", "-S", "-m", "10", "-i"]).args(args).arg(url).output().unwrap();
        let at = out.stdout.windows(4).position(|w| w == b"\r\n\r\n").map_or(out.stdout.len(), |i| i + 4);
        (String::from_utf8_lossy(&out.stdout[..at]).to_lowercase(), out.stdout[at..].to_vec(), out.status.code().unwrap())
    };
    let bytes = |start: u64, len: u64| {
        let mut b = vec![0; len as usize];
        fill(f.seed, start, &mut b);
        b
    };
    // Any cut through the content gives the same bytes.
    let whole = bytes(0, f.size);
    for (start, len) in [(0, 1), (4090, 20), (4099, 3), (8191, 9000), (1 << 20, 5000)] {
        assert!(bytes(start, len) == whole[start as usize..(start + len) as usize], "{start} {len}");
    }
    for framing in [Framing::Length(f.size), Framing::Chunked, Framing::Close] {
        let (head, body, code) = curl(&[], &s.serve("/f", &f, move |_, r| r.framing = framing));
        assert!(head.starts_with("http/1.1 200") && body == whole && code == 0, "{framing:?} {head} {code}");
    }
    let url = s.file("/f", &f);
    let (head, body, _) = curl(&["-r", "5000-1000000"], &url);
    assert!(head.starts_with("http/1.1 206") && head.contains("content-range: bytes 5000-1000000/3000001"), "{head}");
    assert!(body == whole[5000..1_000_001]);
    let (head, body, _) = curl(&["-r", "5-", "-H", "If-Range: \"other\""], &url);
    assert!(head.starts_with("http/1.1 200") && body == whole);
    assert_eq!(curl(&[], &s.serve("/cut", &f, |_, r| r.cut_after = 1000)).2, 18);

    let t = Instant::now();
    let slow = s.file("/slow", &f.clone().rate(2_000_000));
    curl(&[], &slow);
    assert!((1.3..4.0).contains(&t.elapsed().as_secs_f64()), "{:?}", t.elapsed());

    s.max_conns(1);
    thread::sleep(Duration::from_millis(50));
    thread::scope(|t| {
        t.spawn(|| curl(&[], &slow));
        thread::sleep(Duration::from_millis(700));
        assert_eq!(curl(&[], &url).2, 7, "refused");
    });
    crate::rig::until(3.0, "open again", || (curl(&[], &url).2 == 0).then_some(()));
    s.down(true);
    assert_eq!(curl(&[], &url).2, 7, "down");
    s.down(false);
    crate::rig::until(3.0, "up again", || (curl(&[], &url).2 == 0).then_some(()));
    std::fs::remove_dir_all(dir).unwrap();
}
