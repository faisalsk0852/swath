//! What the feedback form sends: `Engine::post`. Without a network: gaps.rs.
use crate::{rig::*, server::*};
use std::{
    io::Read,
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
use swath_core::*;

const TEXT: &str = "text/plain";

#[test]
fn arrives_whole() {
    let (s, rig) = (Server::new(), Rig::new());
    let url = s.file("/x", &File::of("thanks"));
    let mut body = vec![0; 4_000_000];
    fill(1, 0, &mut body);
    for _ in 0..2 {
        assert_eq!(rig.post(&url, "application/octet-stream", body.clone(), || true), Ok((200, b"thanks".to_vec())));
    }
    let hits = s.hits("/x");
    assert_eq!(hits.len(), 2);
    for Hit { req, .. } in hits {
        assert!(req.line == "POST /x HTTP/1.1" && req.body == body, "{} with {} bytes", req.line, req.body.len());
        assert_eq!(req.header("content-type"), Some("application/octet-stream"));
        assert!(req.header("user-agent").unwrap().contains("Swath"));
        assert_eq!((req.header("cookie"), req.header("referer")), (None, None));
    }
    assert_eq!(s.opened(), 2, "a used connection may be closing just now");
}

#[test]
fn every_status_is_an_answer() {
    let (s, rig) = (Server::new(), Rig::new());
    let other = s.file("/other", &File::of("other"));
    for status in [201, 302, 307, 400, 404, 413, 429, 500, 503] {
        let other = other.clone();
        let url = s.serve("/x", &File::of("words"), move |_, r| {
            r.status = status;
            r.set("Location", &other);
        });
        assert_eq!(rig.post(&url, TEXT, b"a".to_vec(), || true), Ok((status, b"words".to_vec())));
        assert_eq!(s.hits("/x").len(), 1);
    }
    assert!(s.hits("/other").is_empty());
}

#[test]
fn ends_when_told_to() {
    let (s, rig) = (Server::new(), Rig::new());
    let post = |url: &str, wait: f64| {
        let t = Instant::now();
        let r = rig.post(url, TEXT, vec![1; 4_000_000], || t.elapsed().as_secs_f64() < wait);
        println!("told after {wait} s, over after {:?}", t.elapsed());
        assert_eq!(r, Err(Why::Dropped));
        assert!((wait..wait + 0.7).contains(&t.elapsed().as_secs_f64()), "{:?}", t.elapsed());
    };
    let silent = s.serve("/silent", &File::of("a"), |_, r| r.queue = 0);
    post(&silent, 0.0);
    assert_eq!(s.opened(), 0);
    let half = s.serve("/half", &File::of("half of it"), |_, r| r.stall_after = 5);
    for (path, url) in [("/silent", silent), ("/half", half)] {
        post(&url, 1.0);
        assert_eq!(s.hits(path).len(), 1);
        until(2.0, "hung up", || (s.live(path) == 0).then_some(()));
    }
    // Nobody reads there, so most of it cannot be sent.
    let deaf = TcpListener::bind("127.0.0.1:0").unwrap();
    post(&format!("http://{}/x", deaf.local_addr().unwrap()), 1.0);
}

#[test]
fn endless_answer() {
    let (s, rig) = (Server::new(), Rig::new());
    let post = |url: &str| rig.post(url, TEXT, b"a".to_vec(), || true);
    let url = s.file("/x", &File::new(65_536));
    assert_eq!(post(&url).map(|(status, all)| (status, all.len())), Ok((200, 65_536)));
    for (size, framing) in [(65_537, Framing::Length(65_537)), (1_000_000 * MB, Framing::Chunked), (1_000_000 * MB, Framing::Close)] {
        let url = s.serve("/x", &File::new(size), move |_, r| r.framing = framing);
        let r = post(&url);
        assert!(matches!(r, Err(Why::Other(_))), "{framing:?}: {:?}", r.map(|r| r.1.len()));
        until(2.0, "hung up", || (s.live("/x") == 0).then_some(()));
        println!("{framing:?}: {} bytes sent", s.sent("/x"));
        assert!(s.sent("/x") < 20 * MB, "{}", s.sent("/x"));
    }
}

/// The server has the report but does not say so: it must not get it again.
#[test]
fn never_sent_twice() {
    let rig = Rig::new();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/x", l.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let mut got = vec![];
        while !got.ends_with(b"a report") {
            let mut b = [0; 4096];
            let n = c.read(&mut b).unwrap();
            assert!(n > 0, "{}", String::from_utf8_lossy(&got));
            got.extend_from_slice(&b[..n]);
        }
        drop(c);
        l.set_nonblocking(true).unwrap();
        thread::sleep(Duration::from_secs(1));
        l.accept().is_err()
    });
    assert_eq!(rig.post(&url, TEXT, b"a report".to_vec(), || true), Err(Why::Dropped));
    assert!(server.join().unwrap(), "it came again");
}
