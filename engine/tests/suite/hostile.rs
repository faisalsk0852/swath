//! Point 4 of "Done means": whatever the server does, a wrong file is never marked finished.
use crate::{rig::*, server::*};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use swath_core::*;

/// Slow enough that the engine opens more connections, quick enough for a test.
fn slow(size: u64) -> File {
    File::new(size).rate(MB)
}

#[test]
fn server_ignores_ranges() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(9 * MB).rate(3 * MB).no_ranges();
    let id = rig.add(&s.file("/f.bin", &f));
    let d = rig.finish(id, 15.0, &f);
    assert_eq!(d.can_resume, Some(false));
    assert!(s.sent("/f.bin") < 10 * MB, "sent {}", s.sent("/f.bin"));
}

#[test]
fn server_honours_ranges_only_at_first() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = slow(12 * MB);
    let whole = f.clone().no_ranges();
    let url = s.serve("/f.bin", &f, move |q, r| {
        if q.n > 0 {
            *r = whole.reply(q);
        }
    });
    let id = rig.add(&url);
    rig.finish(id, 40.0, &f);
    assert!(s.hits("/f.bin").iter().any(|h| h.req.middle()), "nothing was tested");
}

#[test]
fn file_changes_while_downloading() {
    let monday = Some("Mon, 05 Jan 2026 10:00:00 GMT");
    let friday = Some("Fri, 09 Jan 2026 10:00:00 GMT");
    // (validators before and after, does the server look at If-Range)
    let cases = [
        ((Some("\"a\""), None), (Some("\"b\""), None), true),
        ((Some("\"a\""), None), (Some("\"b\""), None), false),
        ((None, monday), (None, friday), true),
        ((None, monday), (None, friday), false),
        ((Some("W/\"a\""), None), (Some("W/\"b\""), None), false),
    ];
    thread::scope(|t| {
        for (i, (before, after, honest)) in cases.into_iter().enumerate() {
            t.spawn(move || {
                let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 3));
                let old = slow(14 * MB).validators(before.0, before.1);
                let new = slow(14 * MB).validators(after.0, after.1);
                let later = new.clone();
                let url = s.serve("/f.bin", &old, move |q, r| {
                    if q.n > 0 {
                        let mut q = q.clone();
                        if !honest {
                            q.headers.retain(|(n, _)| !n.eq_ignore_ascii_case("if-range"));
                        }
                        *r = later.reply(&q);
                    }
                });
                let state = rig.never_wrong(rig.add(&url), 25.0, &[&old, &new]);
                println!("case {i}: {state:?}");
                assert!(s.hits("/f.bin").iter().any(|h| h.req.middle()), "case {i}: nothing was tested");
            });
        }
    });
}

#[test]
fn file_changes_during_a_pause() {
    let day = Some("Mon, 05 Jan 2026 10:00:00 GMT");
    let next = Some("Tue, 06 Jan 2026 10:00:00 GMT");
    // (validators before and after, size after)
    let cases = [
        ((Some("\"a\""), None), (Some("\"b\""), None), 8 * MB),
        ((Some("\"a\""), None), (Some("\"a\""), None), 9 * MB),
        ((Some("W/\"a\""), None), (Some("W/\"a\""), None), 8 * MB),
        ((None, day), (None, next), 8 * MB),
        ((None, day), (None, day), 7 * MB),
        ((None, None), (None, None), 8 * MB),
        ((None, None), (None, None), 9 * MB),
        ((Some("\"a\""), day), (None, None), 8 * MB),
    ];
    thread::scope(|t| {
        for (i, (before, after, size)) in cases.into_iter().enumerate() {
            // The third time the server does not look at If-Range.
            for (restart, honest) in [(false, true), (true, true), (false, false)] {
                t.spawn(move || {
                    let (s, mut rig) = (Server::new(), Rig::with(|s| s.retries = 3));
                    let old = slow(8 * MB).validators(before.0, before.1);
                    let new = File::new(size).rate(4 * MB).validators(after.0, after.1);
                    let later = new.clone();
                    let url = s.serve("/f.bin", &old, move |q, r| {
                        if !honest && q.header("if-range").is_some() && r.status == 200 {
                            let mut q = q.clone();
                            q.headers.retain(|(n, _)| !n.eq_ignore_ascii_case("if-range"));
                            *r = later.reply(&q);
                        }
                    });
                    let id = rig.add(&url);
                    rig.wait(id, 10.0, "2 MB", |d| d.done > 2 * MB);
                    rig.send(Command::Pause(id));
                    rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
                    s.replace("/f.bin", &new);
                    if restart {
                        rig.restart(|_| {});
                    }
                    rig.send(Command::Resume(id));
                    rig.wait(id, 5.0, "resumed", |d| d.state != State::Paused);
                    let state = rig.never_wrong(id, 20.0, &[&new]);
                    println!("case {i}, restart {restart}, honest {honest}: {state:?}");
                });
            }
        }
    });
}

#[test]
fn unknown_length() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 2));
    let f = File::new(3 * MB).rate(3 * MB).no_ranges();
    for (path, framing) in [("/chunked.bin", Framing::Chunked), ("/close.bin", Framing::Close)] {
        let id = rig.add(&s.serve(path, &f, move |_, r| r.framing = framing));
        let d = rig.wait(id, 5.0, "running", |d| d.done > 0);
        assert!(d.size.is_none() && d.eta_secs.is_none(), "{d:?}");
        rig.finish(id, 10.0, &f);
    }
    // Chunks that break off are not the end of the file.
    let url = s.serve("/broken.bin", &f, |q, r| {
        r.framing = Framing::Chunked;
        if q.n < 2 {
            r.cut_after = MB;
        }
    });
    rig.finish(rig.add(&url), 30.0, &f);
    let url = s.serve("/broken2.bin", &f, |_, r| {
        r.framing = Framing::Chunked;
        r.cut_after = MB;
    });
    let rig = Rig::with(|s| s.retries = 2);
    let state = rig.never_wrong(rig.add(&url), 10.0, &[]);
    assert_ne!(state, State::Finished);
}

#[test]
fn content_range_lies() {
    type Lie = fn(&Req, &mut Reply, &File);
    fn range(r: &mut Reply, start: u64, end: u64, total: &str) {
        r.set("Content-Range", &format!("bytes {start}-{end}/{total}"));
    }
    fn whole(r: &mut Reply, f: &File) {
        r.body = vec![Piece::File { seed: f.seed, start: 0, len: f.size }];
        r.framing = Framing::Length(f.size);
    }
    let lies: &[(&str, Lie)] = &[
        ("starts at 0 instead", |_, r, f| {
            whole(r, f);
            range(r, 0, f.size - 1, &f.size.to_string());
        }),
        ("starts one page early", |q, r, f| {
            let start = q.range.unwrap().0.saturating_sub(4096);
            let len = f.size - start;
            r.body = vec![Piece::File { seed: f.seed, start, len }];
            r.framing = Framing::Length(len);
            range(r, start, f.size - 1, &f.size.to_string());
        }),
        ("other total", |q, r, f| {
            let (s, e) = q.range.unwrap();
            range(r, s, e.unwrap_or(f.size - 1), &(f.size + 5).to_string());
        }),
        ("unknown total", |q, r, f| {
            let (s, e) = q.range.unwrap();
            range(r, s, e.unwrap_or(f.size - 1), "*");
        }),
        ("no Content-Range, whole file", |_, r, f| {
            whole(r, f);
            r.unset("Content-Range");
        }),
        ("goes on to the end of the file", |q, r, f| {
            let start = q.range.unwrap().0;
            r.body = vec![Piece::File { seed: f.seed, start, len: f.size - start }];
            r.framing = Framing::Length(f.size - start);
            range(r, start, f.size - 1, &f.size.to_string());
        }),
        ("shorter than asked", |q, r, f| {
            let (s, e) = q.range.unwrap();
            let len = (e.map_or(f.size, |e| e + 1) - s).min(300_000);
            r.body = vec![Piece::File { seed: f.seed, start: s, len }];
            r.framing = Framing::Length(len);
            range(r, s, s + len - 1, &f.size.to_string());
        }),
        ("chunks go on with garbage", |_, r, _| {
            r.framing = Framing::Chunked;
            r.body.push(Piece::File { seed: 999_999, start: 0, len: 700_000 });
        }),
        ("chunks end early", |_, r, _| {
            r.framing = Framing::Chunked;
            if let Piece::File { len, .. } = &mut r.body[0] {
                *len = (*len).min(400_000);
            }
        }),
        ("many ranges in one answer", |_, r, _| {
            r.unset("Content-Range");
            r.set("Content-Type", "multipart/byteranges; boundary=x");
            r.framing = Framing::Chunked;
            r.body.insert(0, Piece::Text("--x\r\nContent-Type: application/octet-stream\r\n\r\n".into()));
        }),
        ("body longer than Content-Length", |_, r, _| {
            r.body.push(Piece::File { seed: 999_998, start: 0, len: 100_000 });
        }),
        ("nonsense", |_, r, _| r.set("Content-Range", "bytes 9-3/zebra")),
        ("huge numbers", |_, r, _| r.set("Content-Range", "bytes 0-18446744073709551615/18446744073709551616")),
    ];
    thread::scope(|t| {
        for &(name, lie) in lies {
            // From the second request on, or from the very first.
            for first in [1, 0] {
                t.spawn(move || {
                    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 3));
                    let f = slow(9 * MB);
                    let g = f.clone();
                    let url = s.serve("/f.bin", &f, move |q, r| {
                        if q.n >= first && r.status == 206 {
                            lie(q, r, &g);
                        }
                    });
                    // Refusing the offer is a clear answer too.
                    let Ok(id) = rig.offer(request(&url), Duration::from_secs(10)) else {
                        return println!("{name}, from {first}: refused");
                    };
                    rig.save(id, None);
                    let state = rig.never_wrong(id, 25.0, &[&f]);
                    println!("{name}, from {first}: {state:?}, {} requests", s.hits("/f.bin").len());
                    assert!(first == 0 || s.hits("/f.bin").len() > 1, "{name}: nothing was tested");
                });
            }
        }
    });
}

#[test]
fn connections_drop() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 50));
    let f = File::new(12 * MB).rate(2 * MB);
    // Every connection breaks, somewhere else each time, and never at the end of a part.
    let url = s.serve("/f.bin", &f, |q, r| r.cut_after = 900_000 + q.n as u64 * 7919 % 300_000);
    rig.finish(rig.add(&url), 45.0, &f);
    let sent = s.sent("/f.bin");
    println!("sent {sent} for {}, {} requests", f.size, s.hits("/f.bin").len());
    assert!(sent < f.size * 13 / 10, "received data was not reused: {sent} sent for {}", f.size);
}

#[test]
fn connections_drop_without_ranges() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 2));
    let f = File::new(3 * MB).no_ranges();
    let url = s.serve("/f.bin", &f, |_, r| r.cut_after = 2 * MB);
    let id = rig.add(&url);
    let state = rig.never_wrong(id, 40.0, &[]);
    assert_eq!(state, State::Failed(Why::Dropped), "after 2 retries");
    // The server is well again.
    s.file("/f.bin", &f);
    rig.send(Command::Resume(id));
    rig.wait(id, 5.0, "started again", |d| !matches!(d.state, State::Failed(_)));
    rig.finish(id, 20.0, &f);
}

#[test]
fn less_than_promised() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 2));
    let f = File::new(2 * MB).no_ranges();
    let url = s.serve("/f.bin", &f, |_, r| r.framing = Framing::Length(2 * MB + 1));
    let state = rig.never_wrong(rig.add(&url), 15.0, &[]);
    assert_ne!(state, State::Finished);
}

#[test]
fn a_connection_stalls() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(10 * MB).rate(2 * MB);
    // The first and the third connection go quiet; the engine must not wait for them for ever.
    let url = s.serve("/f.bin", &f, |q, r| {
        if q.n == 0 || q.n == 2 {
            r.stall_after = 600_000;
        }
    });
    let t = Instant::now();
    rig.finish(rig.add(&url), 45.0, &f);
    println!("stall: finished after {:?}", t.elapsed());
}

#[test]
fn link_expires_and_a_new_one_carries_on() {
    let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_connections = 4));
    let f = File::new(16 * MB).rate(MB);
    let ok = Arc::new(AtomicBool::new(true));
    let still = ok.clone();
    let url = s.serve("/old.bin", &f, move |_, r| match still.load(SeqCst) {
        true => r.cut_after = 2 * MB,
        false => *r = Reply::status(403),
    });
    let id = rig.add(&url);
    rig.wait(id, 20.0, "6 MB", |d| d.done > 6 * MB);
    ok.store(false, SeqCst);
    let d = rig.wait(id, 30.0, "failed", |d| matches!(d.state, State::Failed(_)));
    assert_eq!(d.state, State::Failed(Why::LinkExpired));
    assert!(d.done > 6 * MB && !rig.parts().is_empty(), "the data is gone: {d:?}");

    // The kept data also survives a restart.
    rig.restart(|_| {});
    let kept = rig.wait(id, 5.0, "in the list", |_| true).done;
    assert!(kept > 5 * MB, "kept {kept}");
    let url = s.file("/new.bin", &f);
    rig.send(Command::NewLink { id, url });
    rig.wait(id, 5.0, "carrying on", |d| !matches!(d.state, State::Failed(_)));
    rig.finish(id, 40.0, &f);
    let sent = s.sent("/new.bin");
    println!("new link: kept {kept}, sent {sent}");
    assert!(sent < f.size - kept + 4 * MB, "kept {kept}, but {sent} was sent again");
}

#[test]
fn a_new_link_to_another_file_does_not_mix() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 2));
    let (f, other) = (slow(8 * MB), File::new(8 * MB).rate(4 * MB));
    let id = rig.add(&s.file("/f.bin", &f));
    rig.wait(id, 10.0, "2 MB", |d| d.done > 2 * MB);
    rig.send(Command::Pause(id));
    rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    rig.send(Command::NewLink { id, url: s.file("/other.bin", &other) });
    rig.send(Command::Resume(id));
    rig.wait(id, 5.0, "resumed", |d| d.state != State::Paused);
    println!("{:?}", rig.never_wrong(id, 20.0, &[&other]));
}

#[test]
fn a_login_page_instead_of_the_rest() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 2));
    let f = slow(8 * MB);
    let url = s.serve("/f.bin", &f, |q, r| match q.n {
        0 => r.cut_after = 3 * MB,
        _ => *r = Reply::html(),
    });
    let id = rig.add(&url);
    let state = rig.never_wrong(id, 25.0, &[]);
    println!("{state:?}");
    assert_ne!(state, State::Finished);
    assert!(rig.get(id).unwrap().done > MB, "a web page threw the data away");
}

/// Runs a download against a server that serves 4 requests at a time, then a second one.
fn capped(busy: impl Fn() -> Reply + Send + Sync + Clone + 'static) {
    let (s, rig) = (Server::new(), Rig::new());
    let cap = move |q: &Req, r: &mut Reply| {
        if q.live > 4 {
            *r = busy();
        }
    };
    let f = File::new(40 * MB).rate(MB);
    let url = s.serve("/1.bin", &f, cap.clone());
    let t = Instant::now();
    let id = rig.add(&url);
    rig.wait(id, 20.0, "refused", |_| s.hits("/1.bin").len() > s.count("/1.bin", 206));
    rig.finish(id, 40.0, &f);
    let took = t.elapsed().as_secs_f64();
    let all = s.hits("/1.bin").len();
    let refused = all - s.count("/1.bin", 206);
    println!("cap 4: {took:.1} s (best 10 s), {refused} of {all} requests refused");
    assert!(took < 20.0, "far below 4 connections: {took:.1} s");
    // One step from 4 to 8, at worst up to 32, may be refused; hammering may not.
    assert!(refused <= 32, "{refused} refused requests");

    let f = File::new(12 * MB).rate(MB);
    rig.finish(rig.add(&s.serve("/2.bin", &f, cap)), 30.0, &f);
    let again = s.hits("/2.bin").len() - s.count("/2.bin", 206);
    assert_eq!(again, 0, "the cap of this host was forgotten");
}

#[test]
fn server_allows_four_connections_429() {
    capped(|| Reply::busy(429, "1"));
}

#[test]
fn server_allows_four_connections_503_with_a_date() {
    capped(|| Reply::busy(503, &httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(2))));
}

/// All connections of a big file start together, so many are refused together. What the server took is how many it allows.
#[test]
fn many_refused_at_once() {
    for (status, allowed) in [(429, 4), (503, 4), (403, 4), (503, 1), (503, 12)] {
        let (s, rig) = (Server::new(), Rig::new());
        let refuse = move |q: &Req, r: &mut Reply| {
            if q.live > allowed {
                *r = if status == 403 { Reply::status(status) } else { Reply::busy(status, "1") };
            }
        };
        let f = File::new(300 * MB).rate(40 * MB / allowed as u64);
        let url = s.serve("/1.bin", &f, refuse);
        let t = Instant::now();
        let id = rig.add(&url);
        rig.wait(id, 3.0, "refused", |d| s.hits("/1.bin").len() >= 32 && d.connections <= allowed as u32);
        let settled = t.elapsed().as_secs_f64();
        rig.finish(id, 40.0, &f);
        let (all, took) = (s.hits("/1.bin").len(), t.elapsed().as_secs_f64());
        let refused = all - s.count("/1.bin", 206);
        println!("{status}, {allowed} allowed: settled after {settled:.1} s, over after {took:.1} s (best 7.5), {refused} of {all} refused");
        // Those of the start, and hardly another one.
        assert!(refused <= 32 - allowed + 2, "{refused} refused requests");
        // With time for a busy machine.
        assert!(took < 15.0, "{took:.1} s");
    }
}

/// One refusal among many is no reason to think that the server allows only a few.
#[test]
fn a_hiccup_at_the_start_costs_half_at_most() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(300 * MB).rate(MB);
    let url = s.serve("/f.bin", &f, |q, r| {
        if (5..8).contains(&q.n) {
            *r = Reply::status(503);
        }
    });
    let id = rig.add(&url);
    rig.wait(id, 5.0, "refused", |_| s.count("/f.bin", 503) == 3);
    rig.send(Command::Cancel(id));
    until(5.0, "the server has noticed", || (s.live("/f.bin") == 0).then_some(()));
    let id = rig.add(&s.file("/next.bin", &f));
    let d = rig.wait(id, 5.0, "16 connections again", |d| d.connections >= 15);
    println!("the next download from there gets {}", d.connections);
    rig.send(Command::Cancel(id));
}

/// Servers that say "too many connections" in their own way, without 429 or 503.
fn odd_refusal(name: &str, refuse: impl Fn(&Req, &mut Reply) + Send + Sync + 'static) {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(20 * MB).rate(MB);
    let url = s.serve("/f.bin", &f, move |q, r| {
        if q.live > 4 {
            refuse(q, r);
        }
    });
    let t = Instant::now();
    rig.finish(rig.add(&url), 40.0, &f);
    let hits = s.hits("/f.bin").len();
    println!("{name}: {:.1} s (best 5 s), {hits} requests", t.elapsed().as_secs_f64());
    assert!(hits <= 60, "{name}: {hits} requests");
    // One connection needs 20 s.
    assert!(t.elapsed() < Duration::from_secs(17), "{name}: {:?}, all but one connection given up", t.elapsed());
}

#[test]
fn a_short_text_instead_of_a_part() {
    odd_refusal("text", |_, r| {
        *r = Reply::new(200, vec![Piece::Text("too many connections".into())]);
        r.set("Content-Type", "text/plain");
    });
}

#[test]
fn a_short_text_in_chunks_instead_of_a_part() {
    odd_refusal("text in chunks", |_, r| {
        *r = Reply::new(200, vec![Piece::Text("too many connections".into())]);
        r.framing = Framing::Chunked;
        r.set("Content-Type", "text/plain");
    });
}

#[test]
fn extra_connections_are_forbidden() {
    odd_refusal("403", |_, r| *r = Reply::status(403));
}

/// The server allows one connection. It says so late, when the one that worked has just broken off.
#[test]
fn a_late_no_is_not_the_end_of_the_link() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(16 * MB).rate(2 * MB);
    let url = s.serve("/f.bin", &f, |q, r| {
        if q.live > 1 {
            *r = Reply::status(403);
            r.delay = Duration::from_secs(3);
        } else if q.n == 0 {
            r.cut_after = 4 * MB;
        }
    });
    rig.finish(rig.add(&url), 40.0, &f);
}

/// One connection at a time, and the server notices a bit late that the last one is gone.
#[test]
fn one_connection_and_no_more() {
    for linger in [0, 200, 600] {
        let (s, rig) = (Server::new(), Rig::new());
        let f = File::new(8 * MB).rate(2 * MB);
        let url = s.serve("/f.bin", &f, move |q, r| match q.live {
            1 => r.linger = Duration::from_millis(linger),
            _ => *r = Reply::status(403),
        });
        let t = Instant::now();
        rig.finish(rig.add(&url), 30.0, &f);
        let hits = s.hits("/f.bin").len();
        println!("one at a time, {linger} ms late: {:.1} s (best 4 s), {hits} requests", t.elapsed().as_secs_f64());
        assert!(hits <= 12, "{hits} requests");
    }
}

/// The range of a connection that never gets an answer goes to another one.
#[test]
fn one_connection_never_answers() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(40 * MB).rate(MB);
    let url = s.serve("/f.bin", &f, |q, r| {
        if q.n == 5 {
            r.delay = Duration::from_secs(60);
        }
    });
    let t = Instant::now();
    rig.finish(rig.add(&url), 40.0, &f);
    println!("one never answers: {:.1} s", t.elapsed().as_secs_f64());
    assert!(t.elapsed() < Duration::from_secs(14), "{:?}", t.elapsed());
}

/// And so does what is left of one that goes quiet at the very end.
#[test]
fn the_last_bytes_do_not_come() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(16 * MB).rate(MB);
    let url = s.serve("/f.bin", &f, |q, r| {
        if q.n == 3 {
            r.stall_after = 700_000;
        }
    });
    let t = Instant::now();
    rig.finish(rig.add(&url), 40.0, &f);
    println!("one goes quiet: {:.1} s", t.elapsed().as_secs_f64());
    assert!(t.elapsed() < Duration::from_secs(12), "{:?}", t.elapsed());
}

/// Every answer takes seconds. Nobody gives up a place in the line for a new one at its end.
#[test]
fn slow_first_bytes_are_waited_for() {
    // How long all of it takes when every connection waits for its answer, and with one request for each.
    let cases = [(30, 2 * MB, 5, 20.7), (30, 2 * MB, 10, 32.0), (6, MB, 20, 23.0)];
    thread::scope(|scope| {
        for (size, rate, delay, best) in cases {
            scope.spawn(move || {
                let (s, rig) = (Server::new(), Rig::new());
                let f = File::new(size * MB).rate(rate);
                let url = s.serve("/f.bin", &f, move |q, r| {
                    if q.n > 0 {
                        r.delay = Duration::from_secs(delay);
                    }
                });
                let t = Instant::now();
                rig.finish(rig.add(&url), 60.0, &f);
                let (took, mut starts) = (t.elapsed().as_secs_f64(), vec![]);
                starts.extend(s.hits("/f.bin").iter().map(|h| h.req.range.unwrap().0));
                let all = starts.len();
                starts.sort();
                starts.dedup();
                println!("{delay} s to the first byte: {took:.1} s (best {best}), {all} requests, {} twice", all - starts.len());
                assert!(took < best * 1.1 + 1.0, "{delay} s to the first byte: {took:.1} s");
                assert!(all - starts.len() <= 2, "{} requests for the same", all - starts.len());
            });
        }
    });
}

#[test]
fn extra_connections_wait_without_a_word() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(60 * MB).rate(MB);
    let t = Instant::now();
    rig.finish(rig.add(&s.serve("/f.bin", &f, |_, r| r.queue = 4)), 40.0, &f);
    let mut starts: Vec<_> = s.hits("/f.bin").iter().map(|h| h.req.range.unwrap().0).collect();
    println!("a queue behind 4 connections: {:.1} s (best 15 s), {} requests", t.elapsed().as_secs_f64(), starts.len());
    // Waiting is no reason to hang up and ask for the same again.
    starts.sort();
    assert!(starts.windows(2).all(|w| w[0] != w[1]), "asked twice: {starts:?}");
}

/// The same file on two computers, each with its own ETag for it.
#[test]
fn mirrors_with_different_etags() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(12 * MB).rate(2 * MB);
    let mirror = f.clone().validators(Some("\"mirror\""), None);
    let url = s.serve("/f.bin", &f, move |q, r| {
        if q.n % 2 == 1 {
            *r = mirror.reply(q);
        }
    });
    rig.finish(rig.add(&url), 30.0, &f);
    assert!(s.hits("/f.bin").iter().any(|h| h.req.middle()), "nothing was tested");
}

#[test]
fn windows_refuses_more_than_four_connections() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 50));
    s.max_conns(4);
    let f = File::new(24 * MB).rate(MB);
    let t = Instant::now();
    let id = rig.add(&s.file("/f.bin", &f));
    let mut live = vec![];
    while t.elapsed() < Duration::from_secs(45) && rig.get(id).unwrap().state != State::Finished {
        live.push(s.live("/f.bin"));
        thread::sleep(Duration::from_millis(500));
    }
    rig.finish(id, 1.0, &f);
    println!("4 connections, the rest refused: {:.1} s (best 6 s), live twice a second: {live:?}", t.elapsed().as_secs_f64());
    // With time for the ramp, for Windows, which takes 2 s to refuse, and for a busy machine.
    assert!(t.elapsed() < Duration::from_secs(12), "{:?}, live twice a second: {live:?}", t.elapsed());
}

#[test]
fn retry_after_is_honoured() {
    thread::scope(|t| {
        for status in [429, 503] {
            for date in [false, true] {
                t.spawn(move || {
                    let (s, rig) = (Server::new(), Rig::with(|s| s.max_connections = 1));
                    let f = File::new(3 * MB);
                    let url = s.serve("/f.bin", &f, move |q, r| match q.n {
                        0 => r.cut_after = MB,
                        1 | 2 => {
                            *r = Reply::busy(status, "4");
                            if date {
                                // A date has whole seconds, so 5 s is at least 4.
                                r.set("Retry-After", &httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(5)));
                            }
                        }
                        _ => {}
                    });
                    let id = rig.add(&url);
                    let d = rig.wait(id, 15.0, "busy", |d| matches!(d.state, State::Retrying { why: Why::ServerBusy, .. }));
                    let State::Retrying { at, .. } = d.state else { unreachable!() };
                    assert!((3..=6).contains(&(at.saturating_sub(now()))), "{status}, {date}: tells {at}, now {}", now());
                    rig.finish(id, 25.0, &f);
                    let hits = s.hits("/f.bin");
                    assert_eq!(hits.len(), 4, "{hits:#?}");
                    let gaps: Vec<_> = hits.windows(2).map(|w| (w[1].req.at - w[0].req.at).as_secs_f64()).collect();
                    println!("{status}, date {date}: gaps {gaps:.2?}, wanted 4 or 5 for the last two");
                    assert!(gaps[1..].iter().all(|g| (3.7..9.0).contains(g)), "{status}, {date}: gaps {gaps:.2?}");
                });
            }
        }
    });
}

#[test]
fn line_goes_away_and_comes_back() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.retries = 50));
    let f = File::new(12 * MB).rate(2 * MB);
    let id = rig.add(&s.file("/f.bin", &f));
    rig.wait(id, 10.0, "4 MB", |d| d.done > 4 * MB);
    s.down(true);
    let d = rig.wait(id, 25.0, "retrying", |d| matches!(d.state, State::Retrying { .. }));
    println!("{:?}", d.state);
    assert!(d.done > 3 * MB, "{d:?}");
    thread::sleep(Duration::from_secs(1));
    s.down(false);
    rig.send(Command::Resume(id));
    rig.finish(id, 40.0, &f);
    assert!(s.sent("/f.bin") < f.size * 14 / 10, "sent {}", s.sent("/f.bin"));
}

#[test]
fn empty_files() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(0);
    rig.finish(rig.add(&s.file("/plain.bin", &f.clone().no_ranges())), 10.0, &f);
    // Many servers answer 416 to `bytes=0-` for an empty file.
    match rig.offer(request(&s.file("/416.bin", &f)), Duration::from_secs(10)) {
        Err(why) => println!("416 for an empty file: refused, {why:?}"),
        Ok(id) => {
            rig.save(id, None);
            rig.finish(id, 10.0, &f);
        }
    }
}

#[test]
fn small_sizes_are_exact() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_active = 8));
    let sizes = [1, 2, 511, 4095, 4096, 4097, 65_535, (1 << 20) - 1, 1 << 20, (1 << 20) + 1, (2 << 20) + 1];
    let all: Vec<_> = sizes
        .iter()
        .map(|&n| {
            let f = File::new(n);
            (rig.add(&s.file(&format!("/{n}.bin"), &f)), f)
        })
        .collect();
    for (id, f) in all {
        rig.finish(id, 20.0, &f);
    }
    assert!(fs::read_dir(rig.dl()).unwrap().count() == sizes.len());
}
