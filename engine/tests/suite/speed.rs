//! Points 1, 2 and 5 of "Done means".
use crate::{rig::*, server::*};
use std::{
    fs,
    process,
    thread,
    time::{Duration, Instant},
};
use swath_core::*;

/// Average bytes per second that the server sends in `secs`.
fn rate(s: &Server, paths: &[&str], secs: f64) -> f64 {
    let sum = || paths.iter().map(|p| s.sent(p)).sum::<u64>();
    let (t, from) = (Instant::now(), sum());
    thread::sleep(Duration::from_secs_f64(secs));
    (sum() - from) as f64 / t.elapsed().as_secs_f64()
}

#[test]
fn slow_connections_add_up() {
    let (s, rig) = (Server::new(), Rig::new());
    let each = MB * 12 / 10;
    let f = File::new(1000 * MB).rate(each);
    let t = Instant::now();
    let id = rig.add(&s.file("/1g.bin", &f));
    // What the windows draw must hold together at every moment.
    let mut last = (0, Instant::now());
    let mut best = 0.0f64;
    let mut full = None;
    let mut within = Instant::now();
    loop {
        let d = rig.get(id).unwrap();
        if d.state == State::Finished {
            break;
        }
        assert!(!matches!(d.state, State::Failed(_)) && t.elapsed() < Duration::from_secs(60), "{:?} {:?}", d.state, t.elapsed());
        for p in &d.parts {
            assert!(p.start < p.end && p.start + p.done <= p.end && p.end <= f.size, "{p:?}");
        }
        assert!(d.parts.windows(2).all(|w| w[0].end <= w[1].start), "parts overlap: {:?}", d.parts);
        // The server notices a closed connection a little later, but not a second later.
        if s.live("/1g.bin") <= 32 {
            within = Instant::now();
        }
        assert!(d.connections <= 32 && within.elapsed() < Duration::from_secs(1), "{} connections", s.live("/1g.bin"));
        assert!(t.elapsed().as_secs_f64() > 2.5 || d.eta_secs.is_none(), "time left after {:?}", t.elapsed());
        if d.connections == 32 {
            full.get_or_insert(t.elapsed());
        }
        if last.1.elapsed() > Duration::from_secs(3) {
            best = best.max((s.sent("/1g.bin") - last.0) as f64 / last.1.elapsed().as_secs_f64());
            last = (s.sent("/1g.bin"), Instant::now());
        }
        thread::sleep(Duration::from_millis(20));
    }
    let took = t.elapsed().as_secs_f64();
    let (goal, all) = (32.0 * each as f64, f.size as f64 / took);
    println!(
        "1 GB, 32 x 1.2 MB/s: {:.1} MB/s steady ({:.0}%), {:.1} MB/s over all {took:.1} s ({:.0}%), 32 connections after {full:?}",
        best / 1e6, best / goal * 100.0, all / 1e6, all / goal * 100.0
    );
    rig.finish(id, 1.0, &f);
    assert!(best > 0.9 * goal, "{best:.0} of {goal:.0} bytes a second");
    // The ramp and the last parts cost something, but not a quarter.
    assert!(all > 0.75 * goal, "{all:.0} of {goal:.0} bytes a second over all");
    let sent = s.sent("/1g.bin");
    assert!(sent < f.size * 104 / 100, "{sent} sent for {}", f.size);
}

/// Step by step costs over a second at every start.
#[test]
fn a_big_file_gets_all_connections_at_once() {
    // (size, speed limit, connections before the first look at the speed)
    for (size, limit_on, want) in [(300 * MB, false, 32), (20 * MB, false, 2), (10 * MB, false, 1), (300 * MB, true, 1)] {
        let (s, rig) = (Server::new(), Rig::with(|s| (s.limit_on, s.limit_mbps) = (limit_on, 100)));
        let f = File::new(size).rate(MB * 12 / 10);
        let id = rig.add(&s.file("/f.bin", &f));
        let first = until(5.0, "asked", || s.hits("/f.bin").first().cloned()).req.at;
        thread::sleep(Duration::from_millis(1000).saturating_sub(first.elapsed()));
        let hits = s.hits("/f.bin");
        let ms: Vec<_> = hits.iter().map(|h| (h.req.at - first).as_millis()).collect();
        println!("{} MB, limit {limit_on}: asked after {ms:?} ms", size / MB);
        assert!(ms.iter().filter(|t| **t < 200).count() <= want && ms.len() >= want, "{ms:?}");
        if want == 32 {
            // Each one asks for its part and no more, so nobody has to hang up on the server.
            let mut asked: Vec<_> = hits[1..].iter().map(|h| h.req.range.unwrap()).collect();
            asked.sort();
            assert!(asked.windows(2).all(|w| w[0].1 == Some(w[1].0 - 1)), "{asked:?}");
        }
        rig.send(Command::Cancel(id));
    }
}

#[test]
fn limit_of_100_mbps_holds() {
    let (s, rig) = (Server::new(), Rig::with(|s| (s.limit_on, s.limit_mbps) = (true, 100)));
    // One shared limit for two downloads; one with many slow connections, one fast.
    let a = File::new(200 * MB).rate(MB);
    let b = File::new(400 * MB);
    let ids = [rig.add(&s.file("/a.bin", &a)), rig.add(&s.file("/b.bin", &b))];
    assert_eq!(rig.snapshot().limit, Some(12_500_000));
    // Buffers along the way fill first.
    thread::sleep(Duration::from_secs(4));
    let done = || rig.snapshot().downloads.iter().map(|d| d.done).sum::<u64>();
    let (t, from) = (Instant::now(), done());
    let got = rate(&s, &["/a.bin", "/b.bin"], 20.0);
    let counted = (done() - from) as f64 / t.elapsed().as_secs_f64();
    println!("limit 12.5 MB/s: {:.2} MB/s sent, {:.2} MB/s counted", got / 1e6, counted / 1e6);
    assert!((0.95..=1.05).contains(&(got / 12.5e6)), "{got:.0} bytes a second sent");
    assert!((0.95..=1.05).contains(&(counted / 12.5e6)), "{counted:.0} bytes a second counted");
    for id in ids {
        rig.send(Command::Cancel(id));
    }
}

/// What counts is the person's line: what the server sends, not what the engine takes.
#[test]
fn a_limit_holds_at_the_server() {
    for (each, before) in [(MB / 4, 32), (2 * MB, 32)] {
        let (s, rig) = (Server::new(), Rig::with(|s| (s.limit_on, s.limit_mbps) = (false, 8)));
        let f = File::new(4000 * MB).rate(each);
        let id = rig.add(&s.file("/f.bin", &f));
        rig.wait(id, 15.0, "all connections", |d| d.connections == before);
        thread::sleep(Duration::from_secs(2));
        rig.set(|s| s.limit_on = true);
        let (t, at) = (Instant::now(), s.sent("/f.bin"));
        let mut sent = vec![];
        for secs in [4, 12, std::env::var("SWATH_LONG").map_or(12, |_| 40)] {
            thread::sleep(Duration::from_secs(secs).saturating_sub(t.elapsed()));
            sent.push((s.sent("/f.bin") - at) as f64 / 1e6);
        }
        let d = rig.get(id).unwrap();
        let hits = s.hits("/f.bin").len();
        println!("{} KB/s each: sent {sent:.1?} MB, {} connections, {hits} requests", each / 1000, d.connections);
        assert!(d.connections <= 6, "{}", d.connections);
        // At the switch half a second at full speed, and what the open connections still hold.
        let full = (before as u64 * each) as f64 / 1e6;
        assert!(sent[0] < 8.0 + full / 2.0 && sent[1] - sent[0] < 8.0 * 1.5, "{sent:?} MB, but 1 MB/s is allowed");
        assert!((0.9..1.1).contains(&(d.speed as f64 / 1e6)), "{}", d.speed);
        // A higher limit needs more of them, and none needs all.
        rig.set(|s| s.limit_mbps = 24);
        rig.wait(id, 8.0, "3 MB/s", |d| d.speed > 27 * MB / 10);
        rig.set(|s| s.limit_on = false);
        rig.wait(id, 4.0, "all connections again", |d| d.connections == before);
        rig.send(Command::Cancel(id));
    }
}

#[test]
fn own_limit_of_one_download() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(60 * MB);
    let url = s.file("/f.bin", &f.clone().rate(10 * MB));
    let id = rig.offer(request(&url), Duration::from_secs(10)).unwrap();
    rig.send(Command::SetLimit { id, mbps: Some(16) });
    rig.save(id, None);
    rig.wait(id, 5.0, "limit", |d| d.limit_mbps == Some(16));
    // (sent, counted by the engine, connections), twice a second
    let look = || rig.get(id).map(|d| (s.sent("/f.bin"), d.done, d.connections, Instant::now())).unwrap();
    let trace: Vec<_> = std::iter::repeat_with(|| {
        thread::sleep(Duration::from_millis(500));
        look()
    })
    .take(14)
    .collect();
    // What the server has sent says less: a Mac keeps more and more of it on the way, several MB in the end.
    let got = (trace[13].1 - trace[3].1) as f64 / (trace[13].3 - trace[3].3).as_secs_f64();
    println!("own limit 2 MB/s: {:.2} MB/s", got / 1e6);
    assert!((1.89e6..2.11e6).contains(&got), "{got:.0} bytes a second: {trace:?}\n{:#?}", s.hits("/f.bin"));
    // For each connection it holds up to 4 MB. Without the limit it would be the whole file by now.
    assert!(trace[13].0 - trace[13].1 < 4 * MB * trace[13].2 as u64, "{trace:?}");
    // Off again: the rest comes at full speed.
    rig.send(Command::SetLimit { id, mbps: None });
    rig.finish(id, 10.0, &f);
}

/// The slider in the window sends every step.
#[test]
fn a_limit_that_changes_all_the_time_holds() {
    for pause in [100, 1000] {
        let (s, rig) = (Server::new(), Rig::new());
        // Many connections first, so that many wait for their turn later.
        let f = File::new(800 * MB).rate(MB / 4);
        let id = rig.add(&s.file("/f.bin", &f));
        rig.wait(id, 10.0, "many connections", |d| d.connections >= 16);
        rig.set(|s| (s.limit_on, s.limit_mbps) = (true, 8));
        thread::sleep(Duration::from_secs(2));
        let (t, from) = (Instant::now(), rig.get(id).unwrap().done);
        for n in 0..8000 / pause {
            rig.set(|s| s.limit_mbps = 7 + n as u32 % 2);
            thread::sleep(Duration::from_millis(pause));
        }
        let got = (rig.get(id).unwrap().done - from) as f64 / t.elapsed().as_secs_f64() / 937_500.0;
        println!("a limit of 7.5 Mbps on average, another one every {pause} ms: {got:.2} times that");
        assert!((0.85..1.12).contains(&got), "{got:.2}");
        rig.send(Command::Cancel(id));
    }
}

#[test]
fn a_crawling_connection_is_replaced() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(40 * MB).rate(3 * MB / 2);
    let url = s.serve("/f.bin", &f, |q, r| {
        if q.n == 1 {
            r.rate = 20_000;
        }
    });
    let t = Instant::now();
    rig.finish(rig.add(&url), 60.0, &f);
    println!("one connection at 20 kB/s: {:.1} s", t.elapsed().as_secs_f64());
    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
}

/// Point 2. Run alone, in a release build: see main.rs.
#[test]
#[ignore = "2 GB, needs an idle machine and a release build"]
fn not_slower_than_curl() {
    let s = Server::new();
    let f = File::new(2000 * MB);
    let url = s.file("/2g.bin", &f);
    let (one, many) = (Rig::with(|s| s.max_connections = 1), Rig::new());
    // (seconds until the last byte is written, seconds until it is also flushed to the disk)
    let curl = || {
        let out = one.root.join("curl.bin");
        let t = Instant::now();
        let ok = process::Command::new(if cfg!(windows) { "curl.exe" } else { "curl" }).args(["-s", "--http1.1", "-o"]).arg(&out).arg(&url).status().unwrap();
        let written = t.elapsed().as_secs_f64();
        assert!(ok.success());
        fs::OpenOptions::new().write(true).open(&out).unwrap().sync_all().unwrap();
        let flushed = t.elapsed().as_secs_f64();
        check(&out, &f);
        fs::remove_file(&out).unwrap();
        (written, flushed)
    };
    let engine = |rig: &Rig| {
        let t = Instant::now();
        let id = rig.add(&url);
        rig.wait(id, 120.0, "all bytes", |d| d.done == f.size);
        let written = t.elapsed().as_secs_f64();
        let d = rig.wait(id, 120.0, "finished", |d| d.state == State::Finished);
        let flushed = t.elapsed().as_secs_f64();
        check(&d.path(), &f);
        fs::remove_file(d.path()).unwrap();
        rig.send(Command::Remove(id));
        (written, flushed)
    };
    let mut times = [vec![], vec![], vec![]];
    // The other one starts each round: what comes after a big write is slower. Single runs differ by
    // 15%, so 5% needs many of them, and an odd number has a true middle.
    for round in 0..15 {
        for turn in 0..2 {
            match (round + turn) % 2 {
                0 => times[0].push(curl()),
                _ => times[1].push(engine(&one)),
            }
        }
    }
    (0..3).for_each(|_| times[2].push(engine(&many)));
    let middle = |i: usize, name: &str| {
        let sorted = |pick: fn(&(f64, f64)) -> f64| {
            let mut v: Vec<_> = times[i].iter().map(pick).collect();
            v.sort_by(f64::total_cmp);
            v
        };
        let (w, a) = (sorted(|t| t.0), sorted(|t| t.1));
        println!("{name}: written {:.0} MB/s {w:.2?}, flushed {:.0} MB/s {a:.2?}", 2000.0 / w[w.len() / 2], 2000.0 / a[a.len() / 2]);
        (w[w.len() / 2], a[a.len() / 2])
    };
    let (curl, one) = (middle(0, "curl"), middle(1, "engine, 1 connection"));
    middle(2, "engine, up to 32");
    println!("engine against curl: written {:+.1}%, flushed {:+.1}%", (one.0 / curl.0 - 1.0) * 100.0, (one.1 / curl.1 - 1.0) * 100.0);
    // curl leaves the flush to Windows, so like is compared with like.
    assert!(one.0 < curl.0 * 1.05 && one.1 < curl.1 * 1.05);
}
