//! What no other file covers: TLS, a full or locked disk, no network, deleting, hours, time left,
//! state files, many downloads at once. Needs the feature `hooks`, see `engine/src/hooks.rs`.
use crate::{rig::*, server::*};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use swath_core::*;
use swath_engine::hooks;

const WAIT: Duration = Duration::from_secs(10);

fn secs(n: f64) -> Duration {
    Duration::from_secs_f64(n)
}
fn failed(d: &Download) -> bool {
    matches!(d.state, State::Failed(_))
}
/// Gives a failed download another chance and waits until the engine has heard it.
fn again(rig: &Rig, c: Command) {
    let (Command::Resume(id) | Command::NewLink { id, .. }) = &c else { panic!("{c:?}") };
    let id = *id;
    rig.send(c);
    rig.wait(id, 5.0, "tried again", |d| !failed(d));
}

// 1. TLS

#[derive(Clone)]
struct Key(p256::ecdsa::SigningKey, Vec<u8>);

impl Key {
    /// Always the same key for the same number; they protect nothing.
    fn new(n: u8) -> Key {
        let k = p256::ecdsa::SigningKey::from_slice(&[n; 32]).unwrap();
        let public = k.verifying_key().to_encoded_point(false).as_bytes().to_vec();
        Key(k, public)
    }
    fn der(&self) -> rustls::pki_types::PrivateKeyDer<'static> {
        use p256::pkcs8::EncodePrivateKey;
        rustls::pki_types::PrivatePkcs8KeyDer::from(self.0.to_pkcs8_der().unwrap().as_bytes().to_vec()).into()
    }
}
impl rcgen::PublicKeyData for Key {
    fn der_bytes(&self) -> &[u8] {
        &self.1
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}
impl rcgen::SigningKey for Key {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        use p256::ecdsa::{DerSignature, signature::Signer};
        let s: DerSignature = self.0.sign(msg);
        Ok(s.as_bytes().to_vec())
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cert {
    Good,
    Expired,
    NotYet,
    /// By an issuer that nobody knows.
    Unknown,
    SelfSigned,
}

/// A chain and its key for `swath.test` and `offline.test`. Engines started later trust its issuer.
fn certificate(kind: Cert) -> (Vec<rustls::pki_types::CertificateDer<'static>>, Key) {
    let year = |y| rcgen::date_time_ymd(y, 1, 1);
    let params = |names: &[&str], n: u8| {
        let mut p = rcgen::CertificateParams::new(names.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        p.serial_number = Some(vec![n].into());
        p.key_identifier_method = rcgen::KeyIdMethod::PreSpecified(vec![n; 20]);
        p.distinguished_name = rcgen::DistinguishedName::new();
        p.distinguished_name.push(rcgen::DnType::CommonName, format!("Swath test {n}"));
        (p.not_before, p.not_after) = (year(2020), year(2090));
        p
    };
    let root = |n: u8| {
        let mut p = params(&[], n);
        p.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        p.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::DigitalSignature];
        let cert = p.self_signed(&Key::new(n)).unwrap();
        (p, cert)
    };
    let known = root(1);
    *hooks::ROOT.lock().unwrap() = Some(known.1.der().to_vec());
    let (issuer, n) = if kind == Cert::Unknown { (root(2), 2) } else { (known, 1) };
    let key = Key::new(3);
    let mut p = params(&["swath.test", "offline.test"], 3);
    p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    // A day back, so that the first hours of a year are not too early.
    let this_year = 1970 + ((now() - 24 * 3600) / 31_556_952) as i32;
    (p.not_before, p.not_after) = match kind {
        Cert::Expired => (year(2020), year(2021)),
        Cert::NotYet => (year(2089), year(2090)),
        // Apple trusts no server whose certificate is good for more than 825 days.
        _ => (year(this_year), year(this_year + 2)),
    };
    if kind == Cert::SelfSigned {
        return (vec![p.self_signed(&key).unwrap().der().clone()], key);
    }
    let leaf = p.signed_by(&key, &rcgen::Issuer::from_params(&issuer.0, Key::new(n))).unwrap();
    (vec![leaf.der().clone(), issuer.1.der().clone()], key)
}

/// Speaks TLS on a port of its own and hands everything on to a `Server`.
struct Tls {
    port: u16,
    open: Arc<AtomicUsize>,
    accepted: Arc<AtomicUsize>,
    handshakes_failed: Arc<AtomicUsize>,
    /// Ends connections without the TLS goodbye, as a broken line or an attacker does.
    abrupt: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static R: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    R.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap())
}

impl Tls {
    fn new(s: &Server, cert: Cert) -> Tls {
        Tls::speaking(s, cert, rustls::ALL_VERSIONS)
    }
    fn speaking(s: &Server, cert: Cert, versions: &[&'static rustls::SupportedProtocolVersion]) -> Tls {
        let (chain, key) = certificate(cert);
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(chain, key.der())
            .unwrap();
        // A client that asks for HTTP/2 would get it here and then fail.
        config.alpn_protocols = vec![b"h2".into(), b"http/1.1".into()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let to = s.port();
        let (open, accepted, bad, abrupt) = <(Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicBool>)>::default();
        let (o, a, b, x) = (open.clone(), accepted.clone(), bad.clone(), abrupt.clone());
        let listener = runtime().block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0))).unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = runtime().spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                a.fetch_add(1, SeqCst);
                o.fetch_add(1, SeqCst);
                let (o, b, x, acceptor) = (o.clone(), b.clone(), x.clone(), acceptor.clone());
                tokio::spawn(async move {
                    if relay(client, acceptor, to, &x).await.is_none() {
                        b.fetch_add(1, SeqCst);
                    }
                    o.fetch_sub(1, SeqCst);
                });
            }
        });
        Tls { port, open, accepted, handshakes_failed: bad, abrupt, task }
    }
    fn url(&self, host: &str, path: &str) -> String {
        format!("https://{host}:{}{path}", self.port)
    }
}
impl Drop for Tls {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// None: no handshake.
async fn relay(client: tokio::net::TcpStream, acceptor: tokio_rustls::TlsAcceptor, to: u16, abrupt: &AtomicBool) -> Option<()> {
    use tokio::io::{AsyncWriteExt, copy, split};
    let _ = client.set_nodelay(true);
    let (mut cr, mut cw) = split(acceptor.accept(client).await.ok()?);
    let Ok(mut plain) = tokio::net::TcpStream::connect(("127.0.0.1", to)).await else { return Some(()) };
    let (mut pr, mut pw) = plain.split();
    tokio::select! {
        _ = copy(&mut cr, &mut pw) => {}
        _ = copy(&mut pr, &mut cw) => {}
    }
    if !abrupt.load(SeqCst) {
        _ = cw.shutdown().await;
    }
    Some(())
}

#[test]
fn https_uses_32_real_connections() {
    let s = Server::new();
    let all = [("TLS 1.3", &[&rustls::version::TLS13][..]), ("TLS 1.2", &[&rustls::version::TLS12])];
    // Apple's Secure Transport ends at 1.2, see `Http::new`.
    for (name, versions) in all.into_iter().skip(cfg!(target_os = "macos") as usize) {
        let tls = Tls::speaking(&s, Cert::Good, versions);
        let rig = Rig::new();
        let f = File::new(300 * MB).rate(MB);
        s.file("/f.bin", &f);
        let t = Instant::now();
        let id = rig.add(&tls.url("swath.test", "/f.bin"));
        let (mut most, mut said, mut full) = (0, 0, None);
        while !matches!(rig.get(id).unwrap().state, State::Finished | State::Failed(_)) && t.elapsed() < secs(60.0) {
            (most, said) = (most.max(tls.open.load(SeqCst)), said.max(rig.get(id).unwrap().connections));
            if most >= 32 {
                full.get_or_insert(t.elapsed());
            }
            thread::sleep(secs(0.01));
        }
        let took = t.elapsed().as_secs_f64();
        rig.finish(id, 1.0, &f);
        let hits = s.hits("/f.bin");
        println!("{name}: {most} TCP connections at once after {full:?}, {} in all, {} requests, {:.1} MB/s", tls.accepted.load(SeqCst), hits.len(), 300.0 / took);
        assert!((32..=34).contains(&most) && said == 32, "{most} connections, the engine says {said}");
        assert!(hits.iter().all(|h| h.req.line.ends_with("HTTP/1.1")));
        assert_eq!(tls.handshakes_failed.load(SeqCst), 0);
        // Unpacking takes most of a core, more so in a debug build.
        assert!(300.0 / took > 0.4 * 32.0, "{took} s");
    }
}

#[test]
fn https_resumes() {
    let s = Server::new();
    let tls = Tls::new(&s, Cert::Good);
    let mut rig = Rig::new();
    let f = File::new(40 * MB).rate(2 * MB);
    s.file("/f.bin", &f);
    let id = rig.add(&tls.url("swath.test", "/f.bin"));
    rig.wait(id, 20.0, "5 MB", |d| d.done > 5 * MB);
    rig.send(Command::Pause(id));
    rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    rig.send(Command::Resume(id));
    rig.wait(id, 20.0, "15 MB", |d| d.done > 15 * MB);
    rig.restart(|_| {});
    let d = rig.wait(id, 5.0, "in the list", |_| true);
    assert!(d.done > 12 * MB, "{d:?}");
    rig.finish(id, 30.0, &f);
    assert!(s.sent("/f.bin") < f.size * 14 / 10, "sent {}", s.sent("/f.bin"));
}

#[test]
fn https_refuses_bad_certificates() {
    let s = Server::new();
    let f = File::new(100_000);
    s.file("/f.bin", &f);
    let good = Tls::new(&s, Cert::Good);
    let all: Vec<_> = [Cert::Expired, Cert::NotYet, Cert::Unknown, Cert::SelfSigned].map(|c| (c, Tls::new(&s, c))).into();
    let rig = Rig::with(|s| s.start_before_save = true);
    let other = [("other name", good.url("other.test", "/f.bin")), ("address", good.url("127.0.0.1", "/f.bin"))];
    let urls = all.iter().map(|(c, t)| (format!("{c:?}"), t.url("swath.test", "/f.bin"))).chain(other.map(|(n, u)| (n.into(), u)));
    for (what, url) in urls {
        let t = Instant::now();
        let got = rig.offer(request(&url), WAIT);
        println!("{what}: {got:?} after {:?}", t.elapsed());
        assert!(matches!(&got, Err(Why::Other(w)) if w.contains("certificate")), "{what}: {got:?}");
        assert!(rig.snapshot().downloads.is_empty());
    }
    assert!(s.hits("/f.bin").is_empty(), "a request was sent to a server nobody trusts");
    rig.finish(rig.add(&good.url("swath.test", "/f.bin")), 10.0, &f);
}

/// The first server is fine, the redirect or the second connection leads to a bad one.
#[test]
fn https_checks_every_connection() {
    let s = Server::new();
    let f = File::new(60 * MB).rate(MB);
    let bad = Tls::new(&s, Cert::Expired);
    let good = Tls::new(&s, Cert::Good);
    let rig = Rig::new();
    s.file("/f.bin", &f);
    let to = bad.url("swath.test", "/f.bin");
    s.serve("/go.bin", &f, move |_, r| *r = Reply::redirect(&to));
    let got = rig.offer(request(&good.url("swath.test", "/go.bin")), WAIT);
    assert!(matches!(&got, Err(Why::Other(w)) if w.contains("certificate")), "{got:?}");

    // An old link of a paused download leads to a server with a bad certificate now.
    let id = rig.add(&good.url("swath.test", "/f.bin"));
    rig.wait(id, 20.0, "5 MB", |d| d.done > 5 * MB);
    rig.send(Command::Pause(id));
    let had = rig.wait(id, 5.0, "paused", |d| d.state == State::Paused).done;
    // Requests that were just on their way still arrive.
    thread::sleep(secs(0.5));
    let hits = s.hits("/f.bin").len();
    rig.send(Command::NewLink { id, url: bad.url("swath.test", "/f.bin") });
    let d = rig.wait(id, 20.0, "refused", failed);
    println!("{:?}", d.state);
    assert!(matches!(&d.state, State::Failed(Why::Other(w)) if w.contains("certificate")), "{d:?}");
    assert_eq!((s.hits("/f.bin").len(), d.done), (hits, had));
    // What is there is kept.
    again(&rig, Command::NewLink { id, url: good.url("swath.test", "/f.bin") });
    rig.finish(id, 40.0, &f);
}

#[test]
fn https_dropped_in_the_middle() {
    let s = Server::new();
    let tls = Tls::new(&s, Cert::Good);
    tls.abrupt.store(true, SeqCst);
    let rig = Rig::new();
    let f = File::new(30 * MB).rate(4 * MB);
    s.serve("/f.bin", &f, |q, r| {
        if q.n % 3 != 2 {
            r.cut_after = 700_000 + 1000 * q.n as u64;
        }
    });
    rig.finish(rig.add(&tls.url("swath.test", "/f.bin")), 60.0, &f);
}

// 2. The disk

/// A folder with little room, whatever the real drive has.
struct Room(PathBuf);
impl Room {
    fn new(dir: &Path, bytes: u64) -> Room {
        hooks::ROOM.lock().unwrap().push((dir.into(), bytes));
        Room(dir.into())
    }
    fn set(&self, bytes: u64) {
        hooks::ROOM.lock().unwrap().iter_mut().find(|r| r.0 == self.0).unwrap().1 = bytes;
    }
}
impl Drop for Room {
    fn drop(&mut self) {
        hooks::ROOM.lock().unwrap().retain(|r| r.0 != self.0);
    }
}

#[test]
fn disk_fills_up_in_the_middle() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let f = File::new(100 * MB).rate(MB);
    let id = rig.add(&s.file("/f.bin", &f));
    // Another program takes the rest of the disk.
    rig.wait(id, 20.0, "10 MB", |d| d.done > 10 * MB);
    let room = Room::new(&rig.dl(), 20 * MB);
    let d = rig.wait(id, 20.0, "disk full", failed);
    println!("full: {:?}, {} connections, {} of {} received", d.state, d.connections, d.done, d.size.unwrap());
    let kept = d.done;
    let State::Failed(Why::DiskFull { need }) = d.state else { panic!("{d:?}") };
    let left = hooks::room(&rig.dl()).unwrap();
    assert!(kept >= 25 * MB, "what fitted is lost: {kept}");
    // "Not enough space. This file needs 2.1 GB more." Never too little, or it is full again after making room.
    // A little more is fine: other connections may still write while the first one counts.
    let truth = f.size - kept - left;
    assert!((truth..truth + 8 * MB).contains(&need), "says {need} more, but it is {truth}");
    // Again, still full: nothing changes and nothing is sent.
    until(5.0, "all connections closed", || (s.live("/f.bin") == 0).then_some(()));
    let sent = s.sent("/f.bin");
    rig.send(Command::Resume(id));
    thread::sleep(secs(1.0));
    let d = rig.wait(id, 5.0, "still full", failed);
    assert_eq!((d.done, d.state), (kept, State::Failed(Why::DiskFull { need: f.size - kept - left })));
    assert_eq!(s.sent("/f.bin"), sent);
    rig.restart(|_| {});
    assert_eq!(rig.wait(id, 5.0, "in the list", |_| true).done, kept);
    // Room again.
    room.set(1000 * MB);
    again(&rig, Command::Resume(id));
    rig.finish(id, 40.0, &f);
    assert!(s.sent("/f.bin") < f.size * 14 / 10, "sent {}", s.sent("/f.bin"));
}

/// The last bytes do not fit: the message must not say that one byte is missing.
#[test]
fn disk_full_at_the_very_end() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_connections = 1));
    let f = File::new(900_000).rate(MB);
    let id = rig.add(&s.file("/f.bin", &f));
    rig.wait(id, 10.0, "it runs", |d| d.done > 100_000);
    let _room = Room::new(&rig.dl(), 0);
    let d = rig.wait(id, 10.0, "disk full", failed);
    println!("{:?}, {} received", d.state, d.done);
    assert!(matches!(d.state, State::Failed(Why::DiskFull { need }) if need == f.size - d.done), "{:?} with {} of {}", d.state, d.done, f.size);
}

#[test]
fn disk_full_with_unknown_size() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(20 * MB).no_ranges().rate(20 * MB);
    let _room = Room::new(&rig.dl(), 5 * MB);
    let id = rig.add(&s.serve("/f.bin", &f, |_, r| r.framing = Framing::Chunked));
    let d = rig.wait(id, 10.0, "disk full", failed);
    assert!(matches!(d.state, State::Failed(Why::DiskFull { .. })), "{:?}", d.state);
    rig.never_wrong(id, 0.1, &[&f]);
}

/// Nobody may make or rename files in `dir` until it is dropped.
struct Locked(PathBuf);
impl Locked {
    fn new(dir: &Path) -> Locked {
        Locked::set(dir, true);
        assert!(fs::write(dir.join("probe"), "").is_err(), "the folder is not locked");
        Locked(dir.into())
    }
    #[cfg(windows)]
    fn set(dir: &Path, locked: bool) {
        let me = std::env::var("USERNAME").unwrap();
        let args = if locked { ["/deny".to_owned(), format!("{me}:(OI)(CI)(WD,AD,DC,DE)")] } else { ["/remove:d".to_owned(), me] };
        let out = std::process::Command::new("icacls.exe").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    #[cfg(unix)]
    fn set(dir: &Path, locked: bool) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(if locked { 0o555 } else { 0o755 })).unwrap();
    }
}
impl Drop for Locked {
    fn drop(&mut self) {
        Locked::set(&self.0, false);
    }
}

#[test]
fn folder_becomes_read_only() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(20 * MB).rate(2 * MB);
    let id = rig.add(&s.file("/f.bin", &f));
    rig.wait(id, 20.0, "5 MB", |d| d.done > 5 * MB);
    let lock = Locked::new(&rig.dl());
    let d = rig.wait(id, 30.0, "no way to finish", |d| failed(d) || d.state == State::Finished);
    println!("locked while running: {:?}, {} of {}", d.state, d.done, f.size);
    assert!(matches!(d.state, State::Failed(Why::CannotWrite(_))), "{d:?}");
    // One that starts here
    let g = File::new(100_000);
    let other = rig.offer(request(&s.file("/g.bin", &g)), WAIT).unwrap();
    rig.save(other, None);
    let e = rig.wait(other, 10.0, "cannot write", failed);
    println!("started in a locked folder: {:?}", e.state);
    assert!(matches!(e.state, State::Failed(Why::CannotWrite(_))), "{e:?}");
    // Another folder is the way out.
    let free = rig.dl().parent().unwrap().join("dl2");
    rig.send(Command::Move { id: other, dir: free.clone() });
    let e = rig.wait(other, 10.0, "finished elsewhere", |d| d.state == State::Finished);
    check(&e.path(), &g);
    fs::remove_dir_all(free).unwrap();
    drop(lock);
    // The server notices late that a connection has gone.
    until(5.0, "nobody loads", || (s.live("/f.bin") == 0).then_some(()));
    let sent = s.sent("/f.bin");
    again(&rig, Command::Resume(id));
    rig.finish(id, 20.0, &f);
    assert_eq!(s.sent("/f.bin"), sent, "fetched again");
}

#[test]
fn folder_disappears() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(20 * MB).rate(2 * MB);
    let url = s.file("/f.bin", &f);
    let dir = rig.dl().join("sub");
    rig.set(|s| s.base_dir = dir.clone());
    // Paused, then gone.
    let id = rig.offer(request(&url), WAIT).unwrap();
    rig.send(Command::Save { id, dir: dir.clone(), name: None });
    rig.wait(id, 20.0, "5 MB", |d| d.done > 5 * MB);
    rig.send(Command::Pause(id));
    rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    fs::remove_dir_all(&dir).unwrap();
    rig.send(Command::Resume(id));
    assert_eq!(rig.finish(id, 40.0, &f).path(), dir.join("f.bin"));
    // Gone in the middle.
    let id = rig.offer(request(&url), WAIT).unwrap();
    rig.send(Command::Save { id, dir: dir.clone(), name: Some("second.bin".into()) });
    rig.wait(id, 20.0, "5 MB", |d| d.done > 5 * MB);
    let t = Instant::now();
    let gone = fs::remove_dir_all(&dir);
    println!("deleting the folder of a running download: {gone:?}, there: {}", dir.exists());
    let state = rig.never_wrong(id, 40.0, &[&f]);
    println!("then after {:?}: {state:?}", t.elapsed());
    if state != State::Finished {
        again(&rig, Command::Resume(id));
        rig.finish(id, 40.0, &f);
    }
}

// 3. No network

/// Tests that take the network away do it one after the other: there is one switch for all.
fn offline_turn() -> std::sync::MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    hooks::OFFLINE.store(false, SeqCst);
    g
}
/// The plug: names cannot be found and connections break, or all is well again.
fn plug(s: &Server, out: bool) {
    hooks::OFFLINE.store(out, SeqCst);
    s.down(out);
}
fn named(s: &Server, path: &str) -> String {
    format!("http://offline.test:{}{path}", s.port())
}
fn is_offline(d: &Download) -> bool {
    matches!(d.state, State::Retrying { why: Why::Offline, .. })
}

#[test]
fn offline_waits_and_carries_on() {
    let _one = offline_turn();
    let (s, mut rig) = (Server::new(), Rig::with(|s| s.retries = 1));
    let f = File::new(60 * MB).rate(MB);
    s.file("/f.bin", &f);
    let id = rig.add(&named(&s, "/f.bin"));
    rig.wait(id, 20.0, "10 MB", |d| d.done > 10 * MB && d.connections >= 16);
    plug(&s, true);
    let t = Instant::now();
    let d = rig.wait(id, 25.0, "offline", |d| is_offline(d) || failed(d));
    println!("offline after {:?}: {:?}, {} received", t.elapsed(), d.state, d.done);
    assert!(is_offline(&d), "{:?}", d.state);
    assert!(d.done > 9 * MB && d.speed == 0 && d.eta_secs.is_none(), "{d:?}");
    // No connection is not the server's fault, so it does not use up the one retry.
    let end = Instant::now() + secs(17.0);
    let mut looks = 0;
    while Instant::now() < end {
        let d = rig.get(id).unwrap();
        assert!(!failed(&d), "gave up after {:?}: {:?}", t.elapsed(), d.state);
        assert_eq!(rig.offer(request(&named(&s, "/f.bin")), WAIT), Err(Why::Offline));
        looks += is_offline(&d) as u32;
        thread::sleep(secs(0.5));
    }
    assert!(looks > 20, "{looks}");
    // Also after a new start.
    rig.restart(|_| {});
    rig.wait(id, 10.0, "offline again", is_offline);
    plug(&s, false);
    let back = Instant::now();
    rig.wait(id, 15.0, "carries on", |d| d.state == State::Downloading);
    println!("carries on {:?} after the connection is back", back.elapsed());
    assert!(back.elapsed() < secs(12.0), "{:?}", back.elapsed());
    rig.finish(id, 60.0, &f);
    assert!(s.sent("/f.bin") < f.size * 14 / 10, "sent {}", s.sent("/f.bin"));
}

#[test]
fn a_report_says_offline() {
    let _one = offline_turn();
    let (s, rig) = (Server::new(), Rig::new());
    s.file("/x", &File::of("ok"));
    let post = |path: &str| rig.post(&named(&s, path), "text/plain", b"a".to_vec(), || true);
    assert_eq!(post("/x"), Ok((200, b"ok".to_vec())));
    s.serve("/silent", &File::of("ok"), |_, r| r.queue = 0);
    thread::scope(|t| {
        let middle = t.spawn(|| post("/silent"));
        until(5.0, "asked", || (s.live("/silent") == 1).then_some(()));
        plug(&s, true);
        assert_eq!(middle.join().unwrap(), Err(Why::Offline));
    });
    assert_eq!(post("/x"), Err(Why::Offline));
    plug(&s, false);
}

/// Wi-Fi to cable: every connection breaks, and new ones work at once or a moment later.
#[test]
fn network_changes_in_the_middle() {
    let _one = offline_turn();
    for pause in [0.0, 1.0, 4.0] {
        let (s, rig) = (Server::new(), Rig::new());
        let f = File::new(150 * MB).rate(MB);
        s.file("/f.bin", &f);
        let id = rig.add(&named(&s, "/f.bin"));
        rig.wait(id, 20.0, "32 connections", |d| d.connections == 32 && d.done > 30 * MB);
        plug(&s, true);
        thread::sleep(secs(pause));
        plug(&s, false);
        let t = Instant::now();
        let mut full = None;
        let mut most = 0;
        while !matches!(rig.get(id).unwrap().state, State::Finished | State::Failed(_)) && t.elapsed() < secs(60.0) {
            most = most.max(rig.get(id).unwrap().connections);
            if most == 32 {
                full.get_or_insert(t.elapsed());
            }
            thread::sleep(secs(0.02));
        }
        println!("away for {pause} s: at most {most} connections, 32 again after {full:?}, over after {:?}", t.elapsed());
        rig.finish(id, 1.0, &f);
        // A second download from the same host, long after the trouble.
        let g = File::new(150 * MB).rate(MB);
        s.file("/g.bin", &g);
        let id = rig.add(&named(&s, "/g.bin"));
        thread::sleep(secs(4.0));
        let now = rig.get(id).unwrap().connections;
        println!("away for {pause} s: the next download from there gets {now} connections");
        // One or two may be changing places at this moment.
        assert!(now >= 28, "a line that was gone for {pause} s costs this server half its connections for good: {now}");
    }
}

/// A server that restarts refuses connections for a moment. That says nothing about how many it allows.
#[test]
fn a_server_restart_costs_no_speed_for_good() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(3000 * MB).rate(MB);
    let id = rig.add(&s.file("/f.bin", &f));
    rig.wait(id, 20.0, "32 connections", |d| d.connections == 32);
    let mut seen = vec![];
    for _ in 0..3 {
        thread::sleep(secs(2.0));
        s.down(true);
        thread::sleep(secs(4.0));
        s.down(false);
        rig.wait(id, 20.0, "carries on", |d| d.state == State::Downloading && d.speed > MB);
        thread::sleep(secs(6.0));
        seen.push(rig.get(id).unwrap().connections);
    }
    println!("connections 6 s after each restart of the server: {seen:?}");
    rig.send(Command::Cancel(id));
    // Fewer for a while is careful. For as long as the app runs is a fault.
    let next = File::new(500 * MB).rate(MB);
    let id = rig.add(&s.file("/next.bin", &next));
    thread::sleep(secs(6.0));
    let now = rig.get(id).unwrap().connections;
    println!("the next download from there gets {now}");
    rig.send(Command::Cancel(id));
    assert!(now >= 28, "{now}");
}

// 4. Delete, finished files, power, hours

#[test]
fn delete_a_partial_download() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let f = File::new(60 * MB).rate(2 * MB);
    let url = s.file("/f.bin", &f);
    for what in ["running", "paused", "retrying", "failed", "after a restart"] {
        let id = rig.add(&url);
        rig.wait(id, 20.0, "8 MB", |d| d.done > 8 * MB);
        match what {
            "running" => {}
            "paused" | "after a restart" => {
                rig.send(Command::Pause(id));
                rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
                if what != "paused" {
                    rig.restart(|_| {});
                }
            }
            _ => {
                rig.set(|s| s.retries = if what == "failed" { 0 } else { 5 });
                s.down(true);
                rig.wait(id, 30.0, what, |d| if what == "failed" { failed(d) } else { matches!(d.state, State::Retrying { .. }) });
            }
        }
        assert_eq!(rig.parts().len(), 1);
        rig.send(Command::Delete(id));
        let t = Instant::now();
        until(5.0, "off the list", || rig.get(id).is_none().then_some(()));
        until(5.0, "off the disk", || rig.files().is_empty().then_some(()));
        println!("{what}: gone after {:?}", t.elapsed());
        s.down(false);
        until(5.0, "no connections left", || (s.live("/f.bin") == 0).then_some(()));
        rig.tidy();
    }
    rig.restart(|_| {});
    assert!(rig.snapshot().downloads.is_empty() && rig.files().is_empty());
}

/// See `hooks::hold`.
#[cfg(windows)]
fn hold(p: &Path) -> hooks::Locked {
    // Whoever may delete it at the moment would be in the way.
    until(5.0, "the file to hold", || hooks::hold(p).ok())
}

/// Somebody holds the file while it is to be deleted: for a moment, or for as long as the program runs.
/// Only Windows minds that.
#[cfg(windows)]
#[test]
fn delete_a_file_that_somebody_holds() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let bin = rig.data().join("bin");
    hooks::BIN.lock().unwrap().push((rig.dl(), bin.clone()));
    let small = File::new(5000);
    let done = |rig: &Rig, name: &str| rig.finish(rig.add(&s.file(name, &small)), 10.0, &small);

    // A moment
    let d = done(&rig, "/a.bin");
    let held = hold(&d.path());
    rig.send(Command::Delete(d.id));
    thread::sleep(secs(2.5));
    assert!(rig.get(d.id).is_some() && d.path().exists());
    drop(held);
    until(5.0, "off the list", || rig.get(d.id).is_none().then_some(()));
    assert!(rig.files().is_empty() && files(&bin) == [bin.join("a.bin")] && rig.refused().is_empty());

    // Long: the person hears why, and nothing has changed.
    let d = done(&rig, "/b.bin");
    let held = hold(&d.path());
    rig.send(Command::Delete(d.id));
    let why = until(10.0, "a reason", || rig.refused().pop());
    assert!(matches!(&why, (id, Why::CannotWrite(_)) if *id == d.id), "{why:?}");
    assert!(rig.get(d.id).unwrap().state == State::Finished && d.path().exists());
    drop(held);
    rig.send(Command::Delete(d.id));
    until(5.0, "off the list", || rig.get(d.id).is_none().then_some(()));
    assert!(rig.files().is_empty() && files(&bin).len() == 2);

    // Not complete: off the list at once, and the next start deletes the rest.
    let id = rig.add(&s.file("/c.bin", &File::new(50 * MB).rate(MB)));
    let held = hold(&until(5.0, "a partial file", || rig.parts().pop()));
    rig.send(Command::Cancel(id));
    until(3.0, "off the list", || rig.get(id).is_none().then_some(()));
    thread::sleep(secs(6.0));
    assert_eq!(rig.parts().len(), 1);
    rig.restart(|_| drop(held));
    until(3.0, "gone after the next start", || rig.files().is_empty().then_some(()));
    hooks::BIN.lock().unwrap().retain(|b| b.1 != bin);
}

/// "Remove from the list and send the file to the Recycle Bin", also in the moment when the file gets its name.
/// On the Mac nothing holds a file up in that moment: a lock would also keep the engine from opening it.
#[cfg(windows)]
#[test]
fn delete_while_the_file_is_put_in_place() {
    let mut still = vec![];
    // "Remove and delete" of an unfinished file is `Cancel`, "Delete file" of a finished one is `Delete`.
    for (finished, delete) in [(false, Command::Cancel as fn(Id) -> Command), (false, Command::Delete), (true, Command::Delete)] {
        let (s, rig) = (Server::new(), Rig::new());
        let bin = rig.data().join("bin");
        hooks::BIN.lock().unwrap().push((rig.dl(), bin.clone()));
        let f = File::new(3 * MB).rate(3 * MB);
        let id = rig.add(&s.file("/f.bin", &f));
        // A virus scanner looks at the file, so the rename waits a moment.
        let held = if finished {
            let d = rig.finish(id, 10.0, &f);
            let held = hold(&d.path());
            rig.send(Command::Move { id, dir: rig.dl().join("other") });
            held
        } else {
            let part = until(5.0, "a partial file", || rig.parts().pop());
            let held = hold(&part);
            rig.wait(id, 10.0, "checking", |d| d.state == State::Checking);
            held
        };
        thread::sleep(secs(0.1));
        rig.send(delete(id));
        thread::sleep(secs(0.2));
        drop(held);
        until(10.0, "off the list", || rig.get(id).is_none().then_some(()));
        thread::sleep(secs(0.5));
        let (left, recycled) = (rig.files(), files(&bin));
        println!("{:?} while {}: {} in the folder, {} in the bin", delete(id), if finished { "moving" } else { "checking" }, left.len(), recycled.len());
        hooks::BIN.lock().unwrap().retain(|b| b.1 != bin);
        still.extend(left);
    }
    assert!(still.is_empty(), "deleted, but still there: {still:?}");
}

#[test]
fn delete_a_finished_file() {
    let (s, rig) = (Server::new(), Rig::new());
    let bin = rig.data().join("bin");
    hooks::BIN.lock().unwrap().push((rig.dl(), bin.clone()));
    let f = File::new(5000);
    let d = rig.finish(rig.add(&s.file("/f.bin", &f)), 10.0, &f);
    rig.send(Command::Delete(d.id));
    until(5.0, "gone", || rig.get(d.id).is_none().then_some(()));
    assert!(rig.files().is_empty() && files(&bin) == [bin.join("f.bin")]);
    // "Remove and delete" for an unfinished one, answered when it was complete.
    let d = rig.finish(rig.add(&s.file("/late.bin", &f)), 10.0, &f);
    rig.send(Command::Cancel(d.id));
    until(5.0, "gone", || rig.get(d.id).is_none().then_some(()));
    assert!(rig.files().is_empty() && files(&bin).len() == 2);
    // Not there any more: only the entry goes.
    let d = rig.finish(rig.add(&s.file("/f.bin", &f)), 10.0, &f);
    fs::remove_file(d.path()).unwrap();
    rig.send(Command::Delete(d.id));
    until(5.0, "gone", || rig.get(d.id).is_none().then_some(()));
    hooks::BIN.lock().unwrap().retain(|b| b.1 != bin);
}

/// For the moment until a new file is on the list, only programs that let others delete it can open it.
/// The one that failed once under load: a test that wanted to hold it just then.
#[cfg(windows)]
#[test]
fn a_new_file_cannot_be_held_until_it_is_on_the_list() {
    use std::os::windows::fs::OpenOptionsExt;
    let (s, rig) = (Server::new(), Rig::new());
    hooks::SLOW_SAVE.lock().unwrap().push((rig.data(), Duration::from_millis(600)));
    let url = s.file("/f.bin", &File::new(5 * MB).rate(MB));
    thread::scope(|t| {
        let id = t.spawn(|| rig.offer(request(&url), WAIT).unwrap());
        let part = until(5.0, "a partial file", || rig.parts().pop());
        let e = fs::File::options().read(true).share_mode(3).open(&part).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(32));
        assert!(fs::File::open(&part).is_ok());
        drop(hold(&part));
        rig.send(Command::Cancel(id.join().unwrap()));
    });
    hooks::SLOW_SAVE.lock().unwrap().retain(|r| r.0 != rig.data());
    until(5.0, "gone", || rig.files().is_empty().then_some(()));
}

/// Changes `downloads.json` while the engine is off.
fn edit(rig: &mut Rig, f: impl FnOnce(&mut serde_json::Value)) {
    rig.restart(|rig| {
        let p = rig.data().join("downloads.json");
        // On a busy disk the last save can take longer than `stop` waits.
        let mut v = until(10.0, "the list", || serde_json::from_slice(&fs::read(&p).ok()?).ok());
        f(&mut v);
        fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
    });
}

#[test]
fn finished_entries_go_after_one_day() {
    let (s, mut rig) = (Server::new(), Rig::with(|s| s.remove_finished = RemoveFinished::AfterOneDay));
    let f = File::new(5000);
    let ids: Vec<Id> = ["/old.bin", "/soon.bin", "/new.bin", "/tomorrow.bin"].iter().map(|p| rig.add(&s.file(p, &f))).collect();
    for id in &ids {
        rig.finish(*id, 10.0, &f);
    }
    let part = File::new(20 * MB).rate(MB);
    let running = rig.add(&s.file("/part.bin", &part));
    rig.wait(running, 10.0, "some", |d| d.done > MB);
    rig.send(Command::Pause(running));
    rig.wait(running, 5.0, "paused", |d| d.state == State::Paused);
    const DAY: u64 = 24 * 3600;
    let t = now();
    edit(&mut rig, |v| {
        for (d, at) in v["downloads"].as_array_mut().unwrap().iter_mut().zip([t - DAY - 60, t - DAY + 5, t, t + DAY]) {
            d["finished"] = at.into();
        }
        // An old partial download is not a finished one.
        v["downloads"][4]["added"] = (t - 30 * DAY).into();
    });
    let list = || rig.snapshot().downloads.iter().map(|d| d.id).rev().collect::<Vec<_>>();
    until(2.0, "the old one goes", || (list() == [ids[1], ids[2], ids[3], running]).then_some(()));
    until(8.0, "the next one goes", || (list() == [ids[2], ids[3], running]).then_some(()));
    assert!((5..=7).contains(&(now() - t)), "after {} s", now() - t);
    thread::sleep(secs(1.5));
    assert_eq!(list(), [ids[2], ids[3], running]);
    assert_eq!(rig.files().len(), 5, "files have to stay: {:?}", rig.files());
    rig.set(|s| s.remove_finished = RemoveFinished::Never);
    thread::sleep(secs(1.2));
    assert_eq!(list().len(), 3);
}

/// "When everything is done" looks for a moment without any work. There must be none in between,
/// or the PC goes to sleep with half of the list still to come.
#[test]
fn no_idle_moment_between_downloads() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_active = 1));
    let f = File::new(300_000);
    let ids: Vec<Id> = (0..12)
        .map(|n| {
            // Every third one needs a second try.
            let fails = n % 3 == 1;
            let url = s.serve(&format!("/{n}.bin"), &f, move |q, r| {
                if fails && q.n == 0 {
                    r.cut_after = 1000;
                }
            });
            rig.add(&url)
        })
        .collect();
    let end = Instant::now() + secs(60.0);
    loop {
        let now = rig.snapshot();
        let over = now.downloads.iter().filter(|d| matches!(d.state, State::Finished | State::Failed(_))).count();
        if over == ids.len() {
            break;
        }
        let work = |d: &Download| matches!(d.state, State::Waiting | State::Connecting | State::Downloading | State::Retrying { .. } | State::Checking);
        assert!(now.downloads.iter().any(work), "nothing to do with {over} of {} done: {now:#?}", ids.len());
        assert!(Instant::now() < end);
    }
    ids.into_iter().for_each(|id| _ = rig.finish(id, 1.0, &f));
}

/// The clock on the wall for one engine.
fn clock(rig: &Rig, h: u16, m: u16) {
    hooks::CLOCK.lock().unwrap().get_or_insert_with(HashMap::new).insert(rig.data(), h * 60 + m);
    // The engine looks at least once a second.
    thread::sleep(secs(1.1));
}

#[test]
fn limited_hours() {
    let (s, rig) = (Server::new(), Rig::with(|s| (s.limit_on, s.limit_mbps, s.limit_hours_on) = (true, 40, true)));
    let limit = || rig.snapshot().limit;
    let on = Some(5_000_000);
    // (from, to, then the clock and whether the limit counts)
    type Look = ((u16, u16), bool);
    let cases: &[((u16, u16), (u16, u16), &[Look])] = &[
        ((9, 0), (18, 0), &[((8, 59), false), ((9, 0), true), ((17, 59), true), ((18, 0), false), ((0, 0), false)]),
        // Past midnight
        ((22, 0), (6, 0), &[((21, 59), false), ((22, 0), true), ((23, 59), true), ((0, 0), true), ((5, 59), true), ((6, 0), false)]),
        ((18, 0), (0, 0), &[((17, 59), false), ((23, 59), true), ((0, 0), false)]),
        // Summer time begins: 1:59 is followed by 3:00. And ends: 2:59 is followed by 2:00.
        ((1, 0), (2, 30), &[((1, 59), true), ((3, 0), false)]),
        ((2, 30), (5, 0), &[((1, 59), false), ((3, 0), true)]),
        ((2, 30), (5, 0), &[((2, 29), false), ((2, 59), true), ((2, 0), false), ((2, 30), true)]),
    ];
    for (from, to, looks) in cases {
        rig.set(|s| (s.limit_from, s.limit_to) = (from.0 * 60 + from.1, to.0 * 60 + to.1));
        for ((h, m), want) in *looks {
            clock(&rig, *h, *m);
            assert_eq!(limit(), on.filter(|_| *want), "{from:?} to {to:?} at {h}:{m:02}");
        }
    }
    // It really slows down and speeds up a running download.
    rig.set(|s| (s.limit_from, s.limit_to) = (9 * 60, 18 * 60));
    clock(&rig, 8, 59);
    let f = File::new(2000 * MB).rate(4 * MB);
    let id = rig.add(&s.file("/f.bin", &f));
    let speed = |n: f64| {
        let (t, from) = (Instant::now(), rig.get(id).unwrap().done);
        thread::sleep(secs(n));
        (rig.get(id).unwrap().done - from) as f64 / t.elapsed().as_secs_f64() / 1e6
    };
    thread::sleep(secs(3.0));
    let free = speed(2.0);
    clock(&rig, 9, 0);
    let slow = speed(4.0);
    clock(&rig, 18, 0);
    thread::sleep(secs(2.0));
    let after = speed(2.0);
    println!("limit of 5 MB/s from 9 to 18: {free:.1} before, {slow:.1} within, {after:.1} MB/s after");
    assert!(free > 15.0 && (2.0..=5.6).contains(&slow) && after > 15.0, "{free:.1} {slow:.1} {after:.1}");
    rig.send(Command::Cancel(id));
}

// 5. Speed and time left

/// A line of its own to a `Server`: all connections share so many bytes per second.
struct Line {
    port: u16,
    rate: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}
impl Line {
    fn new(s: &Server, rate: u64) -> Line {
        let (rate, to) = (Arc::new(AtomicU64::new(rate)), s.port());
        let listener = runtime().block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0))).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (r, booked) = (rate.clone(), Arc::new(tokio::sync::Mutex::new(Instant::now())));
        let task = runtime().spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(slowly(client, to, r.clone(), booked.clone()));
            }
        });
        Line { port, rate, task }
    }
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}
impl Drop for Line {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn slowly(mut client: tokio::net::TcpStream, to: u16, rate: Arc<AtomicU64>, booked: Arc<tokio::sync::Mutex<Instant>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt, copy};
    let Ok(mut plain) = tokio::net::TcpStream::connect(("127.0.0.1", to)).await else { return };
    let (mut cr, mut cw) = client.split();
    let (mut pr, mut pw) = plain.split();
    let down = async {
        let mut buf = vec![0; 16 * 1024];
        while let Ok(n @ 1..) = pr.read(&mut buf).await {
            let until = {
                let mut b = booked.lock().await;
                *b = (*b).max(Instant::now() - secs(0.03)) + secs(n as f64 / rate.load(SeqCst) as f64);
                *b
            };
            tokio::time::sleep_until(until.into()).await;
            if cw.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        _ = copy(&mut cr, &mut pw) => {}
        _ = down => {}
    }
}

/// (seconds since the start, speed, time left, received), four times a second until it is over.
fn follow(rig: &Rig, id: Id, from: Instant, mut each: impl FnMut(f64, &Download)) -> Vec<(f64, f64, Option<u64>, u64)> {
    let mut all = vec![];
    loop {
        let d = rig.get(id).unwrap();
        let t = from.elapsed().as_secs_f64();
        if d.state == State::Finished || failed(&d) || t > 120.0 {
            all.push((t, 0.0, None, d.done));
            return all;
        }
        each(t, &d);
        all.push((t, d.speed as f64 / 1e6, d.eta_secs, d.done));
        thread::sleep(secs(0.25));
    }
}

#[test]
#[ignore = "needs an idle machine, or the line itself is not steady"]
fn time_left_on_a_steady_line() {
    let s = Server::new();
    for conns in [32, 1] {
        let (line, rig) = (Line::new(&s, 20 * MB), Rig::with(|s| s.max_connections = conns));
        let f = File::new(500 * MB);
        s.file("/f.bin", &f);
        let from = Instant::now();
        let id = rig.add(&line.url("/f.bin"));
        let all = follow(&rig, id, from, |_, _| {});
        rig.finish(id, 5.0, &f);
        let end = all.last().unwrap().0;
        let shown: Vec<_> = all.iter().filter(|a| a.2.is_some()).collect();
        println!("{conns} connections, over after {end:.1} s, first time left at {:.1} s", shown[0].0);
        for a in all.iter().step_by(8) {
            println!("  {:5.1} s: {:5.1} MB/s, left {:?}, truth {:.1}", a.0, a.1, a.2, end - a.0);
        }
        let worst = shown.iter().map(|a| (a.2.unwrap() as f64 - (end - a.0)).abs()).fold(0.0, f64::max);
        let late = shown.iter().filter(|a| end - a.0 < 5.0).map(|a| (a.2.unwrap() as f64 - (end - a.0)).abs()).fold(0.0, f64::max);
        let speeds: Vec<f64> = all.iter().filter(|a| a.0 > 3.0 && end - a.0 > 2.0).map(|a| a.1).collect();
        let (low, high) = (speeds.iter().copied().fold(f64::MAX, f64::min), speeds.iter().copied().fold(0.0, f64::max));
        println!("  time left wrong by {worst:.1} s at most, by {late:.1} s in the last 5 s; speed {low:.1} to {high:.1} MB/s");
        assert!((24.0..28.0).contains(&end), "{end}");
        assert!(shown[0].0 >= 3.0 && worst < 4.0 && late < 2.0, "{worst:.1} s, at the end {late:.1} s");
        assert!(low > 17.0 && high < 23.0, "{low:.1} to {high:.1} MB/s on a line of 20");
    }
}

#[test]
#[ignore = "needs an idle machine, or the line itself is not steady"]
fn time_left_when_the_line_halves() {
    let (s, rig) = (Server::new(), Rig::new());
    let line = Line::new(&s, 20 * MB);
    let f = File::new(500 * MB);
    s.file("/f.bin", &f);
    let from = Instant::now();
    let id = rig.add(&line.url("/f.bin"));
    let mut changed = None;
    let all = follow(&rig, id, from, |t, _| {
        if t > 10.0 && changed.is_none() {
            line.rate.store(10 * MB, SeqCst);
            changed = Some(t);
        }
    });
    rig.finish(id, 5.0, &f);
    let (end, at) = (all.last().unwrap().0, changed.unwrap());
    let mut last = None;
    for a in &all {
        if last.is_none_or(|l| a.0 - l > 1.9) {
            last = Some(a.0);
            println!("  {:5.1} s: {:5.1} MB/s, left {:?}, truth {:.1}", a.0, a.1, a.2, end - a.0);
        }
    }
    let seen = all.iter().find(|a| a.0 > at && a.1 < 11.0).unwrap().0 - at;
    let near = |a: &(f64, f64, Option<u64>, u64), by: f64| a.2.is_some_and(|e| (e as f64 - (end - a.0)).abs() <= by * (end - a.0) + 1.5);
    let right = all.iter().rev().take_while(|a| a.2.is_none() || near(a, 0.2)).last().unwrap().0 - at;
    println!("the speed shows it after {seen:.1} s, the time left is within 20% after {right:.1} s");
    assert!(seen < 2.0, "{seen}");
    assert!(right < 20.0, "{right}");
}

// 6. State files

/// Two finished downloads and a partial one, then `f` changes `downloads.json`. Returns what the list has then.
fn with_changed_list(f: impl FnOnce(&mut serde_json::Value)) -> (Server, Rig, File, [Id; 3]) {
    let (s, mut rig) = (Server::new(), Rig::new());
    let (small, big) = (File::new(5000), File::new(12 * MB).rate(2 * MB));
    let a = rig.finish(rig.add(&s.file("/a.bin", &small)), 10.0, &small).id;
    let b = rig.finish(rig.add(&s.file("/b.bin", &small)), 10.0, &small).id;
    let c = rig.add(&s.file("/c.bin", &big));
    rig.wait(c, 10.0, "5 MB", |d| d.done > 5 * MB);
    rig.send(Command::Pause(c));
    rig.wait(c, 5.0, "paused", |d| d.state == State::Paused);
    edit(&mut rig, f);
    (s, rig, big, [a, b, c])
}

/// A list as the first version writes it. Every later version has to read it, so a new field needs a default.
#[test]
fn a_list_from_the_first_version() {
    let root = new_root();
    let dl = root.join("a").join("b").join("dl");
    fs::create_dir_all(root.join("data")).unwrap();
    let entry = |id: u32, state: &str, finished: &str| {
        format!(
            r#"{{"id":{id},"url":"http://127.0.0.1:9/{id}.bin","name":"{id}.bin","dir":{dir:?},"state":{state},"order":{id},
            "size":3,"etag":"\"x\"","modified":null,"ranges":true,"part_file":null,"file":null,"parts":[],"added":5,
            "finished":{finished},"active_ms":7000,"limit_mbps":16,"saved":true,"browser":"edge","referrer":null,"user_agent":null}}"#,
            dir = dl.to_str().unwrap()
        )
    };
    let states = [
        ("\"Finished\"", "6"),
        ("\"Paused\"", "null"),
        (r#"{"Failed":{"DiskFull":{"need":9}}}"#, "null"),
        (r#"{"Failed":{"CannotWrite":"x"}}"#, "null"),
        (r#"{"Failed":{"ServerError":500}}"#, "null"),
    ];
    let all: Vec<_> = states.iter().zip(1..).map(|((s, f), n)| entry(n, s, f)).collect();
    // The unknown field is one of a version that is newer than the one that reads it.
    let list = format!(r#"{{"clean":true,"next_id":9,"later":1,"downloads":[{}]}}"#, all.join(","));
    fs::write(root.join("data").join("downloads.json"), list).unwrap();
    fs::write(root.join("data").join("settings.json"), r#"{"max_active":7,"later":1}"#).unwrap();
    let rig = Rig::open(root);
    let got: Vec<State> = rig.snapshot().downloads.iter().rev().map(|d| d.state.clone()).collect();
    let want = [State::Finished, State::Paused]
        .into_iter()
        .chain([Why::DiskFull { need: 9 }, Why::CannotWrite("x".into()), Why::ServerError(500)].map(State::Failed));
    assert_eq!(got, want.collect::<Vec<_>>());
    assert_eq!((rig.settings().max_active, rig.settings().max_connections), (7, 32));
    let d = rig.get(1).unwrap();
    assert_eq!((d.finished, d.active_secs, d.limit_mbps, d.browser.as_deref()), (Some(6), 7, Some(16), Some("edge")));
}

/// One entry that cannot be read must not take the others with it.
#[test]
fn one_bad_entry_costs_one_entry() {
    let (_s, rig, big, [_, b, c]) = with_changed_list(|v| v["downloads"][0]["state"] = "Zipping".into());
    let list: Vec<_> = rig.snapshot().downloads.iter().map(|d| (d.id, d.state.clone())).collect();
    println!("{list:?}");
    assert!(rig.get(b).is_some() && rig.get(c).is_some(), "all entries are gone, there were three: {list:?}");
    rig.send(Command::Resume(c));
    rig.finish(c, 20.0, &big);
}

#[test]
fn one_bad_setting_costs_one_setting() {
    let mut rig = Rig::with(|s| (s.limit_on, s.limit_mbps, s.max_active) = (true, 55, 7));
    let dir = rig.dl();
    rig.restart(|rig| {
        let p = rig.data().join("settings.json");
        let mut v: serde_json::Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
        v["theme"] = "Sepia".into();
        fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
    });
    let s = rig.settings();
    println!("limit {} {}, {} at once, folder kept: {}", s.limit_on, s.limit_mbps, s.max_active, s.base_dir == dir);
    assert!(s.base_dir == dir && s.limit_on && s.limit_mbps == 55 && s.max_active == 7, "all settings are gone");
}

/// A folder on a drive that is not there.
#[test]
fn a_drive_that_is_not_there() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(3 * MB).rate(3 * MB);
    #[cfg(windows)]
    let gone = ('D'..='Z').rev().map(|c| PathBuf::from(format!("{c}:\\x"))).find(|p| !p.parent().unwrap().exists()).unwrap();
    // Where macOS puts drives, and only macOS may make a folder there.
    #[cfg(unix)]
    let gone = PathBuf::from("/Volumes/Swath has no such drive/x");
    let id = rig.offer(request(&s.file("/f.bin", &f)), WAIT).unwrap();
    rig.wait(id, 5.0, "it runs", |d| d.done > 0);
    rig.send(Command::Save { id, dir: gone.clone(), name: None });
    let d = rig.wait(id, 15.0, "cannot save there", failed);
    println!("{:?}, {} received", d.state, d.done);
    assert!(matches!(d.state, State::Failed(Why::CannotWrite(_))) && d.done == f.size, "{d:?}");
    let sent = s.sent("/f.bin");
    rig.send(Command::Move { id, dir: rig.dl() });
    rig.wait(id, 5.0, "tried again", |d| !failed(d));
    let d = rig.finish(id, 10.0, &f);
    assert_eq!(s.sent("/f.bin"), sent, "fetched again");
    // A finished one stays where it is when the new place does not work.
    rig.send(Command::Move { id, dir: gone });
    thread::sleep(secs(1.0));
    assert_eq!(rig.get(id).unwrap(), d);
    check(&d.path(), &f);
}

/// Whatever a damaged list says: the engine starts, answers, and never calls a wrong file finished.
#[test]
fn nonsense_in_the_list() {
    use serde_json::json;
    let cases = [
        ("twice the same id", "id", json!(2)),
        ("another size", "size", json!(11_999_999)),
        ("size zero", "size", json!(0)),
        ("a huge size", "size", json!(1u64 << 60)),
        ("no size", "size", json!(null)),
        ("no parts", "parts", json!([])),
        ("a hole between parts", "parts", json!([[0, 100, 100], [200, 12_000_000, 0]])),
        ("too much done", "parts", json!([[0, 12_000_000, 12_000_001]])),
        ("overlapping parts", "parts", json!([[0, 100, 100], [50, 12_000_000, 0]])),
        ("another file's validator", "etag", json!("\"other\"")),
        ("no validator", "etag", json!(null)),
        ("no partial file", "part_file", json!(null)),
        ("a partial file of someone else", "file", json!("1:2")),
        ("a partial file that is a folder", "part_file", json!(std::env::temp_dir())),
        ("a bad link", "url", json!("nonsense")),
    ];
    for some in cases.chunks(5) {
        thread::scope(|scope| {
            for (what, field, value) in some {
                scope.spawn(move || one_nonsense(what, field, value));
            }
        });
    }
}

fn one_nonsense(what: &str, field: &str, value: &serde_json::Value) {
    let (s, rig, file, [_, _, c]) = with_changed_list(|v| {
        // Only what is not there is made up, so that a wrong file can be told from a lost one.
        v["downloads"][2][field] = value.clone();
    });
    let c = if field == "id" { 2 } else { c };
    rig.send(Command::Resume(c));
    let end = Instant::now() + secs(20.0);
    let d = loop {
        let d = rig.snapshot().downloads.iter().find(|d| d.name.ends_with("c.bin")).cloned().unwrap();
        if matches!(d.state, State::Finished | State::Failed(_)) || Instant::now() > end {
            break d;
        }
        thread::sleep(secs(0.01));
    };
    println!("{what}: {:?} {:?}", d.state, wrong(&d.path(), &file).filter(|_| d.state == State::Finished));
    if d.state == State::Finished {
        check(&d.path(), &file);
    }
    rig.tidy();
    // And it still works.
    let new = File::new(3000);
    rig.finish(rig.add(&s.file("/new.bin", &new)), 10.0, &new);
}

// 7. Many downloads

fn running(rig: &Rig) -> Vec<Id> {
    let on = |d: &&Download| matches!(d.state, State::Connecting | State::Downloading | State::Checking);
    rig.snapshot().downloads.iter().rev().filter(on).map(|d| d.id).collect()
}

#[test]
fn first_goes_first_and_the_last_steps_back() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_active = 2));
    let f = File::new(16 * MB).rate(2 * MB);
    let ids: Vec<Id> = (0..5).map(|n| rig.add(&s.file(&format!("/{n}.bin"), &f))).collect();
    until(5.0, "two run", || (running(&rig) == ids[..2]).then_some(()));
    rig.wait(ids[1], 10.0, "3 MB", |d| d.done > 3 * MB);
    let done = rig.get(ids[1]).unwrap().done;
    // Both at once, faster than the ones that run can stop.
    rig.send(Command::First(ids[3]));
    rig.send(Command::First(ids[4]));
    let mut most = 0;
    let mut order = vec![];
    let end = Instant::now() + secs(60.0);
    let mut over = None;
    while order.len() < 5 {
        assert!(Instant::now() < end, "{order:?}");
        let now = running(&rig);
        most = most.max(now.len());
        // A moment with one more is no harm, more than half a second is.
        if now.len() > 2 {
            assert!(over.get_or_insert_with(Instant::now).elapsed() < secs(0.5), "{now:?} run at once");
        } else {
            over = None;
        }
        for d in rig.snapshot().downloads.iter().filter(|d| d.state == State::Finished) {
            if !order.contains(&d.id) {
                order.push(d.id);
            }
        }
        thread::sleep(secs(0.01));
    }
    println!("order {order:?} of {ids:?}, at most {most} at once");
    order[..2].sort();
    assert_eq!(order[..2], ids[3..], "the two that were put first");
    assert_eq!(order[4], ids[2], "the ones that stepped back come before the one that never ran");
    assert!(s.sent("/1.bin") < f.size + done / 2 + 4 * MB, "stepping back cost data: {}", s.sent("/1.bin"));
    for id in ids {
        check(&rig.get(id).unwrap().path(), &f);
    }
}

#[test]
fn a_limit_is_shared() {
    let (s, rig) = (Server::new(), Rig::with(|s| (s.limit_on, s.limit_mbps) = (true, 80)));
    let f = File::new(1000 * MB);
    // Many slow connections, one fast one, and one with a limit of its own.
    let ids = [
        rig.add(&s.file("/many.bin", &f.clone().rate(MB))),
        rig.add(&s.file("/one.bin", &f.clone().no_ranges())),
        rig.add(&s.file("/own.bin", &f)),
    ];
    rig.send(Command::SetLimit { id: ids[2], mbps: Some(8) });
    thread::sleep(secs(5.0));
    let done = || ids.map(|id| rig.get(id).unwrap().done);
    let (t, from) = (Instant::now(), done());
    let mut quiet = [0.0f64; 3];
    let mut last = [(from[0], Instant::now()), (from[1], Instant::now()), (from[2], Instant::now())];
    while t.elapsed() < secs(15.0) {
        for (n, d) in done().into_iter().enumerate() {
            if d > last[n].0 {
                last[n] = (d, Instant::now());
            }
            quiet[n] = quiet[n].max(last[n].1.elapsed().as_secs_f64());
        }
        thread::sleep(secs(0.02));
    }
    let took = t.elapsed().as_secs_f64();
    let got: Vec<f64> = done().iter().zip(from).map(|(a, b)| (a - b) as f64 / took / 1e6).collect();
    println!("10 MB/s for three: {got:.2?} MB/s, connections {:?}, longest silence {quiet:.2?} s", ids.map(|id| rig.get(id).unwrap().connections));
    assert!((9.5..=10.5).contains(&got.iter().sum::<f64>()), "{got:?}");
    assert!(got[2] <= 1.05 && got[2] > 0.5, "its own limit is 1 MB/s: {got:?}");
    assert!(got[0] > 0.5 && got[1] > 0.5, "one of them starves: {got:?}");
    ids.into_iter().for_each(|id| rig.send(Command::Cancel(id)));
}

/// CPU time of this process.
#[cfg(windows)]
fn cpu() -> f64 {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Time(u32, u32);
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcessTimes(p: isize, a: *mut Time, b: *mut Time, kernel: *mut Time, user: *mut Time) -> i32;
    }
    let mut t = [Time::default(); 4];
    let [a, b, k, u] = &mut t;
    // SAFETY: -1 is this process and all four places are valid.
    assert!(unsafe { GetProcessTimes(-1, a, b, k, u) } != 0);
    let secs = |t: Time| ((t.1 as u64) << 32 | t.0 as u64) as f64 / 1e7;
    secs(t[2]) + secs(t[3])
}

#[cfg(unix)]
fn cpu() -> f64 {
    // SAFETY: all zeros is a valid value, and the place is valid.
    let u = unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, &mut u), 0);
        u
    };
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    secs(u.ru_utime) + secs(u.ru_stime)
}

#[test]
fn two_hundred_in_line() {
    let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_active = 3));
    let slow = File::new(400 * MB).rate(300_000);
    let first: Vec<Id> = (0..3).map(|n| rig.add(&s.file(&format!("/slow{n}.bin"), &slow))).collect();
    let small = File::new(200_000);
    let t = Instant::now();
    let ids: Vec<Id> = (0..200).map(|n| rig.add(&s.file(&format!("/{n:03}.bin"), &small))).collect();
    println!("200 links added in {:?}", t.elapsed());
    assert_eq!(running(&rig), first);
    let (t, c) = (Instant::now(), cpu());
    thread::sleep(secs(5.0));
    println!("three run, 200 wait: {:.1}% of one core for server and engine", (cpu() - c) / t.elapsed().as_secs_f64() * 100.0);
    rig.send(Command::PauseAll);
    until(5.0, "all paused", || rig.snapshot().downloads.iter().all(|d| d.state == State::Paused).then_some(()));
    thread::sleep(secs(3.0));
    let (t, c) = (Instant::now(), cpu());
    thread::sleep(secs(5.0));
    let idle = (cpu() - c) / t.elapsed().as_secs_f64() * 100.0;
    println!("all paused: {idle:.2}% of one core");
    let held: usize = ids.iter().enumerate().map(|(n, _)| s.live(&format!("/{n:03}.bin"))).sum();
    println!("connections that waiting and paused downloads still hold at the server: {held}");
    let t = Instant::now();
    rig.restart(|_| {});
    println!("stop and start: {:?}", t.elapsed());
    assert_eq!(rig.snapshot().downloads.len(), 203);
    first.iter().for_each(|id| rig.send(Command::Cancel(*id)));
    let t = Instant::now();
    rig.send(Command::ResumeAll);
    let mut order = vec![];
    until(60.0, "all 200", || {
        let snapshot = rig.snapshot();
        for d in snapshot.downloads.iter().rev().filter(|d| d.state == State::Finished) {
            if !order.contains(&d.id) {
                order.push(d.id);
            }
        }
        assert!(running(&rig).len() <= 3);
        (order.len() == 200).then_some(())
    });
    println!("200 small files in {:?}", t.elapsed());
    let far = order.iter().enumerate().map(|(n, id)| n.abs_diff(ids.iter().position(|i| i == id).unwrap())).max().unwrap();
    assert!(far <= 4, "out of order by {far}");
    for id in ids {
        check(&rig.get(id).unwrap().path(), &small);
    }
}

/// A server that serves four connections per person. Downloads in line must not take these places
/// away from the one that runs.
#[test]
fn waiting_downloads_leave_the_server_alone() {
    let mut took = vec![];
    for line in [0, 3] {
        let s = Arc::new(Server::new());
        let f = File::new(60 * MB).rate(2 * MB);
        let paths = ["/0.bin", "/1.bin", "/2.bin", "/3.bin"];
        for p in paths {
            let all = Arc::downgrade(&s);
            s.serve(p, &f, move |q, r| {
                // Not the very first request for a file, so that all of them get into the list.
                if q.n > 0 && all.upgrade().is_some_and(|s| paths.iter().map(|p| s.live(p)).sum::<usize>() > 4) {
                    *r = Reply::status(503);
                }
            });
        }
        let rig = Rig::with(|s| s.max_active = 1);
        let ids: Vec<Id> = paths[..=line].iter().map(|p| rig.add(&s.url(p))).collect();
        let t = Instant::now();
        thread::sleep(secs(5.0));
        println!("{line} in line: the first one has {} connections", rig.get(ids[0]).unwrap().connections);
        rig.finish(ids[0], 60.0, &f);
        took.push(t.elapsed().as_secs_f64());
        ids[1..].iter().for_each(|id| rig.send(Command::Cancel(*id)));
        until(5.0, "the server has noticed", || (paths.iter().map(|p| s.live(p)).sum::<usize>() == 0).then_some(()));
        // And later, when nothing else is in the list?
        let id = rig.add(&s.url(paths[0]));
        thread::sleep(secs(5.0));
        println!("{line} in line: a later download has {} connections", rig.get(id).unwrap().connections);
    }
    println!("alone {:.1} s, with three in line {:.1} s", took[0], took[1]);
    assert!(took[1] < 1.5 * took[0], "{took:?}");
}
