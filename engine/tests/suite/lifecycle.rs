//! Commands, queue, files on disk, restarts and point 3 of "Done means".
use crate::{rig::*, server::*};
use std::{
    fs,
    path::Path,
    process::{self, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use swath_core::*;
use swath_engine::{Engine, hooks};

const WAIT: Duration = Duration::from_secs(10);

#[test]
fn pause_and_resume_reuse_the_data() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_connections = 8));
    let f = File::new(24 * MB).rate(MB);
    let id = rig.add(&s.file("/f.bin", &f));
    for step in [6, 14] {
        rig.wait(id, 15.0, "enough data", |d| d.done > step * MB);
        rig.send(Command::Pause(id));
        let d = rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
        assert_eq!((d.connections, d.speed), (0, 0), "{d:?}");
        until(3.0, "connections closed", || (s.live("/f.bin") == 0).then_some(()));
        let sent = s.sent("/f.bin");
        thread::sleep(Duration::from_millis(500));
        assert_eq!(s.sent("/f.bin"), sent, "still downloading");
        assert!(rig.get(id).unwrap().done >= d.done, "lost data in a pause");
        rig.send(Command::Resume(id));
    }
    rig.finish(id, 30.0, &f);
    let sent = s.sent("/f.bin");
    println!("two pauses: {sent} sent for {}", f.size);
    assert!(sent < f.size * 12 / 10, "{sent} sent for {}", f.size);
}

#[test]
fn queue_runs_max_active_in_order() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_active = 2));
    let f: Vec<_> = (0..5).map(|_| File::new(3 * MB).rate(MB)).collect();
    let ids: Vec<_> = (0..5).map(|i| rig.add(&s.file(&format!("/{i}.bin"), &f[i]))).collect();
    let active = |d: &Download| matches!(d.state, State::Connecting | State::Downloading | State::Checking);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.get(ids[4]).unwrap().state, State::Waiting);
    // The last one goes before the third and the fourth.
    rig.send(Command::First(ids[4]));
    let mut order = vec![];
    until(40.0, "all finished", || {
        let snap = rig.snapshot();
        assert!(snap.downloads.iter().filter(|d| active(d)).count() <= 2, "{:#?}", snap.downloads);
        for d in snap.downloads.iter().filter(|d| active(d) || d.state == State::Finished) {
            if !order.contains(&d.id) {
                order.push(d.id);
            }
        }
        snap.downloads.iter().all(|d| d.state == State::Finished).then_some(())
    });
    let at = |i: usize| order.iter().position(|&x| x == ids[i]).unwrap();
    println!("order {order:?} of {ids:?}");
    assert!(at(4) < at(2) && at(2) < at(3), "order {order:?} of {ids:?}");
    for (id, f) in ids.iter().zip(&f) {
        rig.finish(*id, 1.0, f);
    }
    let listed: Vec<_> = rig.snapshot().downloads.iter().map(|d| d.id).collect();
    assert_eq!(listed, ids.iter().rev().copied().collect::<Vec<_>>(), "newest first");
}

#[test]
fn pause_all_and_resume_all() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_active = 2));
    let f = File::new(4 * MB).rate(MB);
    let ids: Vec<_> = (0..3).map(|i| rig.add(&s.file(&format!("/{i}.bin"), &f))).collect();
    rig.wait(ids[0], 5.0, "running", |d| d.done > 0);
    rig.send(Command::PauseAll);
    for &id in &ids {
        rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    }
    rig.send(Command::ResumeAll);
    for &id in &ids {
        rig.finish(id, 20.0, &f);
    }
}

#[test]
fn before_the_answer() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(3 * MB).rate(3 * MB);
    // It runs while the capture window is open, also to the very end.
    let id = rig.offer(request(&s.file("/a.bin", &f)), WAIT).unwrap();
    let d = rig.wait(id, 10.0, "data before the answer", |d| d.done == 3 * MB);
    assert!(!d.saved);
    thread::sleep(Duration::from_millis(300));
    let dir = rig.dl().join("new folder").join("deeper");
    rig.send(Command::Save { id, dir: dir.clone(), name: Some("other name.bin".into()) });
    rig.wait(id, 5.0, "saved", |d| d.saved);
    let d = rig.finish(id, 10.0, &f);
    assert_eq!(d.path(), dir.join("other name.bin"));
    assert_eq!(rig.files(), [d.path()]);

    // Without `start_before_save` nothing is fetched until the answer.
    rig.set(|s| s.start_before_save = false);
    let id = rig.offer(request(&s.file("/b.bin", &f)), WAIT).unwrap();
    thread::sleep(Duration::from_secs(1));
    let d = rig.get(id).unwrap();
    assert!(d.done == 0 && !d.saved, "{d:?}");
    assert_eq!(d.size, Some(3 * MB), "the capture window shows the size");
    rig.save(id, None);
    rig.finish(id, 10.0, &f);
}

#[test]
fn files_are_sorted_by_type() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.sort_into_folders = true));
    let f = File::new(1000);
    for (name, folder) in [("a.zip", "Compressed"), ("b.MKV", "Video"), ("c.unknown", "")] {
        let id = rig.offer(request(&s.file(&format!("/{name}"), &f)), WAIT).unwrap();
        let dir = rig.get(id).unwrap().dir;
        assert_eq!(dir, rig.dl().join(folder), "{name}");
        rig.send(Command::Save { id, dir: dir.clone(), name: None });
        assert_eq!(rig.finish(id, 10.0, &f).path(), dir.join(name));
    }
}

#[test]
fn later_keeps_it_paused() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(6 * MB).rate(2 * MB);
    let id = rig.offer(request(&s.file("/f.bin", &f)), WAIT).unwrap();
    let dir = rig.dl().join("later");
    rig.send(Command::Later { id, dir: dir.clone() });
    let d = rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
    assert!(d.saved && d.dir == dir, "{d:?}");
    until(3.0, "connections closed", || (s.live("/f.bin") == 0).then_some(()));
    assert!(rig.files().iter().all(|p| p.extension().unwrap() == "swathpart"), "{:?}", rig.files());
    rig.send(Command::Resume(id));
    assert_eq!(rig.finish(id, 15.0, &f).path(), dir.join("f.bin"));
}

#[test]
fn cancel_and_remove_clean_up() {
    let (s, rig) = (Server::new(), Rig::new());
    let slow = File::new(30 * MB).rate(MB);
    let url = s.file("/slow.bin", &slow);
    let gone = |id: Id| {
        until(5.0, "gone from the list", || rig.get(id).is_none().then_some(()));
        until(5.0, "partial file deleted", || rig.files().is_empty().then_some(()));
        until(5.0, "connections closed", || (s.live("/slow.bin") == 0).then_some(()));
    };
    // Cancel before the answer, while running, while paused; then the same for Remove.
    for when in 0..6 {
        let id = rig.offer(request(&url), WAIT).unwrap();
        if when % 3 > 0 {
            rig.save(id, None);
        }
        rig.wait(id, 10.0, "running", |d| d.done > MB);
        if when % 3 == 2 {
            rig.send(Command::Pause(id));
            rig.wait(id, 5.0, "paused", |d| d.state == State::Paused);
        }
        rig.send(if when < 3 { Command::Cancel(id) } else { Command::Remove(id) });
        gone(id);
    }

    let f = File::new(1000);
    let done: Vec<_> = (0..3).map(|i| rig.finish(rig.add(&s.file(&format!("/{i}.bin"), &f)), 10.0, &f)).collect();
    rig.send(Command::Remove(done[0].id));
    until(5.0, "gone from the list", || rig.get(done[0].id).is_none().then_some(()));
    check(&done[0].path(), &f);
    let paused = rig.add(&url);
    rig.send(Command::Pause(paused));
    rig.wait(paused, 5.0, "paused", |d| d.state == State::Paused);
    rig.send(Command::ClearFinished);
    until(5.0, "only the paused one left", || {
        let s = rig.snapshot();
        (s.downloads.len() == 1 && s.downloads[0].id == paused).then_some(())
    });
    done.iter().for_each(|d| check(&d.path(), &f));
}

/// Cancel in the window for new downloads, at any moment of a download at full speed.
#[test]
fn cancel_at_full_speed_leaves_nothing() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let url = s.file("/f.bin", &File::new(400 * MB));
    let mut most = 0;
    for n in 0..60 {
        let id = rig.offer(request(&url), WAIT).unwrap();
        thread::sleep(Duration::from_millis(n * 5));
        most = most.max(rig.get(id).map_or(0, |d| d.done));
        rig.send(Command::Cancel(id));
        // Every third time the next one starts before this one is gone.
        if n % 3 > 0 {
            until(5.0, "gone", || (rig.get(id).is_none() && rig.files().is_empty()).then_some(()));
        }
    }
    until(5.0, "all gone", || (rig.snapshot().downloads.is_empty() && rig.files().is_empty()).then_some(()));
    assert!(most > 20 * MB, "only {most} bytes, so this tested nothing");
    // The program ends right after the click.
    for n in 0..15 {
        let id = rig.offer(request(&url), WAIT).unwrap();
        thread::sleep(Duration::from_millis(n * 20));
        rig.send(Command::Cancel(id));
        rig.restart(|r| assert!(r.files().is_empty(), "round {n}: {:?}", r.files()));
        assert!(rig.snapshot().downloads.is_empty());
    }
    // A virus scanner looks at the file at that moment.
    let id = rig.offer(request(&url), WAIT).unwrap();
    rig.wait(id, 5.0, "running", |d| d.done > MB);
    // Not before the file is on the list. Until then it goes with the program, and nobody can hold it.
    let held = until(5.0, "the file to hold", || hooks::hold(&rig.parts()[0]).ok());
    let scan = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    rig.send(Command::Cancel(id));
    rig.restart(|r| assert!(r.files().is_empty(), "{:?}", r.files()));
    scan.join().unwrap();
}

/// Most editors save a new file and give it the old name.
#[test]
fn an_edited_file_is_the_persons() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.if_exists = IfExists::Replace));
    let f = File::new(100_000);
    let url = s.file("/report.docx", &f);
    let d = rig.finish(rig.add(&url), 10.0, &f);
    let id = d.id;
    let edited = rig.dl().join("~wrd.tmp");
    fs::write(&edited, "my own work").unwrap();
    fs::rename(&edited, d.path()).unwrap();
    let there = |text: Option<&str>| {
        assert_eq!(rig.get(id).unwrap(), d);
        assert_eq!(fs::read_to_string(d.path()).ok().as_deref(), text);
    };
    let refused = |c: Command, word: &str| {
        rig.send(c);
        let (whose, why) = until(5.0, "a reason", || rig.refused().pop());
        assert!(whose == id && matches!(&why, Why::Other(w) if w.contains(word)), "{why:?}");
    };
    let away = rig.dl().join("elsewhere");
    refused(Command::Move { id, dir: away.clone() }, "changed since the download");
    there(Some("my own work"));
    refused(Command::Delete(id), "changed since the download");
    there(Some("my own work"));
    let everything = |text| {
        let dir = rig.dl();
        for c in [
            Command::ResumeAll,
            Command::PauseAll,
            Command::ResumeAll,
            Command::Pause(id),
            Command::Resume(id),
            Command::First(id),
            Command::NewLink { id, url: url.clone() },
            Command::Choose { id, choice: 1 },
            Command::Later { id, dir: dir.clone() },
            Command::Save { id, dir, name: Some("other.docx".into()) },
        ] {
            rig.send(c);
        }
        thread::sleep(Duration::from_millis(500));
        there(text);
    };
    everything(Some("my own work"));
    fs::remove_file(d.path()).unwrap();
    refused(Command::Move { id, dir: away.clone() }, "no longer in this folder");
    everything(None);
    assert_eq!((s.hits("/report.docx").len(), rig.refused().len(), away.exists()), (1, 0, false));
}

/// Another program holds the partial file for longer than anyone waits.
#[test]
fn a_locked_file_goes_at_the_next_start() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let id = rig.offer(request(&s.file("/f.bin", &File::new(40 * MB).rate(MB))), WAIT).unwrap();
    rig.wait(id, 5.0, "running", |d| d.done > MB);
    let part = rig.parts()[0].clone();
    let mut held = Some(hooks::hold(&part).unwrap());
    rig.send(Command::Cancel(id));
    rig.restart(|r| {
        assert_eq!(r.parts(), [part]);
        // Nobody tries any more.
        thread::sleep(Duration::from_millis(2500));
        held.take();
    });
    assert!(rig.snapshot().downloads.is_empty());
    until(5.0, "deleted", || rig.files().is_empty().then_some(()));
}

/// Two entries for one link, and the partial file of the first is gone.
#[test]
fn a_lost_partial_file_is_not_replaced_by_another_ones() {
    for remove in [false, true] {
        let (s, rig) = (Server::new(), Rig::with(|s| s.max_connections = 4));
        let f = File::new(10 * MB).rate(MB);
        let url = s.file("/f.bin", &f);
        let a = rig.add(&url);
        rig.wait(a, 10.0, "3 MB", |d| d.done > 3 * MB);
        rig.send(Command::Pause(a));
        rig.wait(a, 5.0, "paused", |d| d.state == State::Paused);
        fs::remove_file(rig.parts().pop().unwrap()).unwrap();
        let b = rig.add(&url);
        rig.wait(b, 10.0, "1 MB", |d| d.done > MB);
        if remove {
            rig.send(Command::Remove(a));
            until(5.0, "gone from the list", || rig.get(a).is_none().then_some(()));
        } else {
            rig.send(Command::Resume(a));
            rig.finish(a, 30.0, &f);
        }
        rig.finish(b, 30.0, &f);
    }
}

#[test]
fn an_old_entry_leaves_a_newer_file_alone() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.if_exists = IfExists::Replace));
    let (old, new, other) = (File::new(5000), File::new(6000), rig.dl().join("other"));
    let refused = |id: Id, why: &str| {
        let reason = until(5.0, why, || rig.refused().pop());
        println!("{why}: {reason:?}");
        assert!(reason.0 == id && !other.join("f.bin").exists());
        assert_eq!(rig.get(id).unwrap().state, State::Finished);
        check(&rig.dl().join("f.bin"), &new);
        rig.send(Command::Remove(id));
        until(5.0, "gone from the list", || rig.get(id).is_none().then_some(()));
        check(&rig.dl().join("f.bin"), &new);
    };
    let entry = |f: &File| rig.finish(rig.add(&s.file("/f.bin", f)), 10.0, f).id;

    // A later download took the name.
    let (a, b, c) = (entry(&old), entry(&old), entry(&new));
    rig.send(Command::Move { id: a, dir: other.clone() });
    refused(a, "move after another download");
    rig.send(Command::Delete(b));
    refused(b, "delete after another download");
    // The person put another file there. It has the size of the first, but it is not the same.
    let path = rig.dl().join("f.bin");
    fs::copy(&path, rig.dl().join("copy")).unwrap();
    fs::remove_file(&path).unwrap();
    fs::rename(rig.dl().join("copy"), &path).unwrap();
    rig.send(Command::Delete(c));
    refused(c, "delete after the person replaced it");
    // A file that is really its own still moves, also after a restart.
    let mut rig = rig;
    let d = rig.finish(rig.add(&s.file("/g.bin", &old)), 10.0, &old);
    rig.restart(|_| {});
    rig.send(Command::Move { id: d.id, dir: rig.dl().join("other") });
    let d = rig.wait(d.id, 5.0, "moved", |d| d.dir.ends_with("other"));
    check(&d.path(), &old);
}

/// Everything is there, but nobody has chosen a folder yet when the program dies.
#[test]
fn a_complete_download_survives_a_crash() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let f = File::new(9 * MB);
    let id = rig.offer(request(&s.file("/f.bin", &f)), WAIT).unwrap();
    rig.wait(id, 10.0, "complete", |d| d.state == State::Checking && d.done == f.size);
    let list = rig.data().join("downloads.json");
    let crashed = until(12.0, "saved", || {
        // What a crash at this moment would leave.
        let now = fs::read_to_string(&list).ok()?;
        (now.contains("Checking") && now.contains("\"clean\": false")).then_some(now)
    });
    rig.restart(|_| fs::write(&list, crashed).unwrap());
    let sent = s.sent("/f.bin");
    let d = rig.wait(id, 5.0, "in the list", |d| d.state == State::Checking);
    assert_eq!(d.done, f.size, "{d:?}");
    rig.save(id, None);
    rig.finish(id, 10.0, &f);
    assert_eq!(s.sent("/f.bin"), sent, "fetched again");
}

/// The file goes to the real Recycle Bin or Trash, so it is one tiny file.
#[test]
#[ignore = "fills the person's Recycle Bin"]
fn delete_uses_the_recycle_bin() {
    hooks::REAL_BIN.store(true, SeqCst);
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(16);
    let d = rig.finish(rig.add(&s.file("/swath-test-delete-me.bin", &f)), 10.0, &f);
    rig.send(Command::Delete(d.id));
    until(10.0, "gone", || (rig.get(d.id).is_none() && !d.path().exists()).then_some(()));
    assert!(rig.files().is_empty());
}

#[test]
fn finished_entries_can_go_at_once() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.remove_finished = RemoveFinished::AtOnce));
    let f = File::new(5000);
    let id = rig.add(&s.file("/f.bin", &f));
    until(10.0, "gone from the list", || rig.get(id).is_none().then_some(()));
    check(&rig.dl().join("f.bin"), &f);
}

#[test]
fn move_during_and_after() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(10 * MB).rate(MB);
    let (one, two) = (rig.dl().join("one"), rig.dl().join("two"));
    let id = rig.add(&s.file("/f.bin", &f));
    rig.wait(id, 10.0, "2 MB", |d| d.done > 2 * MB);
    rig.send(Command::Move { id, dir: one.clone() });
    rig.wait(id, 5.0, "moved", |d| d.dir == one);
    let d = rig.finish(id, 20.0, &f);
    assert_eq!(rig.files(), [one.join("f.bin")]);
    assert_eq!(d.path(), one.join("f.bin"));
    assert!(s.sent("/f.bin") < 14 * MB, "a move started again: {}", s.sent("/f.bin"));

    // The target has a file of that name.
    fs::create_dir_all(&two).unwrap();
    fs::write(two.join("f.bin"), "mine").unwrap();
    rig.send(Command::Move { id, dir: two.clone() });
    let d = rig.wait(id, 5.0, "moved", |d| d.dir == two && d.path().exists() && !one.join("f.bin").exists());
    check(&d.path(), &f);
    assert_eq!(fs::read(two.join("f.bin")).unwrap(), b"mine");
}

#[test]
fn existing_files_are_never_overwritten() {
    let (s, rig) = (Server::new(), Rig::with(|s| s.max_active = 8));
    let mine = |n: &str| fs::read(rig.dl().join(n)).unwrap() == b"mine";
    let put = |n: &str| fs::write(rig.dl().join(n), "mine").unwrap();
    put("f.zip");
    put("f (1).zip");
    // Six at once under the same name, and another program takes the name of one on the way.
    let files: Vec<_> = (0..6).map(|_| File::new(2 * MB).rate(2 * MB)).collect();
    let ids: Vec<_> =
        files.iter().enumerate().map(|(i, f)| {
            let url = s.serve(&format!("/{i}"), f, |_, r| r.set("Content-Disposition", "attachment; filename=\"f.zip\""));
            rig.add(&url)
        }).collect();
    let taken = rig.get(ids[3]).unwrap().name;
    let took = !rig.dl().join(&taken).exists();
    if took {
        put(&taken);
    }
    let mut names: Vec<_> = ids.iter().zip(&files).map(|(&id, f)| rig.finish(id, 20.0, f).name).collect();
    println!("{names:?}, taken on the way: {taken}, {took}");
    assert!(mine("f.zip") && mine("f (1).zip") && (!took || mine(&taken)));
    assert!(names.iter().all(|n| n.starts_with("f (") && n.ends_with(").zip")), "{names:?}");
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 6, "{names:?}");

    rig.set(|s| s.if_exists = IfExists::Replace);
    let f = File::new(5000);
    assert_eq!(rig.finish(rig.add(&s.file("/f.zip", &f)), 10.0, &f).name, "f.zip");
}

#[test]
fn restart_keeps_list_settings_and_data() {
    let (s, mut rig) = (Server::new(), Rig::with(|s| {
        s.max_connections = 8;
        s.line_mbps = 123;
        s.skip_sites = vec!["example.org".into()];
        s.theme = Theme::Dark;
    }));
    let f = File::new(20 * MB).rate(MB);
    let small = File::new(2000);
    let done = rig.finish(rig.add(&s.file("/small.pdf", &small)), 10.0, &small);
    let id = rig.add(&s.file("/f.bin", &f));
    let before = rig.wait(id, 15.0, "10 MB", |d| d.done > 10 * MB);
    let settings = rig.settings();
    rig.restart(|_| {});
    assert_eq!(*rig.settings(), *settings);
    let d = rig.get(done.id).unwrap();
    assert_eq!((&d.name, &d.dir, &d.state, d.size), (&done.name, &done.dir, &State::Finished, Some(2000)));
    let d = rig.get(id).unwrap();
    assert!(d.saved && d.name == "f.bin" && d.size == Some(f.size) && d.added == before.added, "{d:?}");
    assert!(d.done >= before.done, "lost data in a clean stop: {} of {}", d.done, before.done);
    rig.send(Command::Resume(id));
    rig.finish(id, 20.0, &f);
    let sent = s.sent("/f.bin");
    assert!(sent < f.size * 13 / 10, "{sent} sent for {}", f.size);
}

/// `restart` checks the time.
#[test]
fn stop_does_not_wait_for_a_silent_server() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let f = File::new(4 * MB);
    let quiet = rig.add(&s.serve("/quiet.bin", &f, |_, r| r.stall_after = MB));
    rig.wait(quiet, 5.0, "some data", |d| d.done > MB / 2);
    let late = s.serve("/late.bin", &f, |_, r| r.delay = Duration::from_secs(8));
    let e = (*rig).clone();
    thread::spawn(move || e.offer(request(&late), WAIT));
    until(3.0, "asked", || (s.live("/late.bin") == 1).then_some(()));
    rig.restart(|_| {});
    assert!(rig.get(quiet).unwrap().done > MB / 2);
}

#[test]
fn damaged_state_never_stops_the_start() {
    let s = Server::new();
    let f = File::new(6 * MB).rate(2 * MB);
    for (i, damage) in [&b"{ not json"[..], b"", b"\0\0\0\0\0\0\0\0", b"[1, 2, 3]", b"null"].iter().enumerate() {
        // An older list counts as a crash, and then each connection steps back 1 MiB.
        let mut rig = Rig::with(|s| s.max_connections = 2);
        let id = rig.add(&s.file("/f.bin", &f));
        rig.wait(id, 10.0, "4 MB", |d| d.done > 4 * MB);
        let spoil = |rig: &Rig, names: &[&str]| {
            for name in names {
                fs::read(rig.data().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
                fs::write(rig.data().join(name), damage).unwrap();
            }
        };
        // The version before has everything but the last change.
        let settings = rig.settings();
        until(10.0, "written down", || rig.data().join("settings.json").exists().then_some(()));
        rig.set(|s| s.line_mbps = 5);
        rig.restart(|rig| spoil(rig, &["downloads.json", "settings.json"]));
        let bad = files(&rig.data()).iter().filter(|p| p.to_string_lossy().contains(".bad")).count();
        assert_eq!(bad, 2, "damage {i}: {:?}", files(&rig.data()));
        assert_eq!(*rig.settings(), *settings);
        let d = rig.get(id).unwrap();
        assert!(d.done > 0 && d.state == State::Paused, "damage {i}: {d:#?}");
        rig.send(Command::Resume(id));
        rig.finish(id, 15.0, &f);
        // Without that one it starts all the same.
        rig.set(|s| s.line_mbps = 7);
        rig.restart(|rig| spoil(rig, &["downloads.json", "downloads.json.bak", "settings.json", "settings.json.bak"]));
        assert!(rig.snapshot().downloads.is_empty());
        // The damaged settings pointed here; now they are the defaults again.
        rig.set(|s| s.base_dir = rig.dl());
        rig.finish(rig.add(&s.file("/again.bin", &f)), 30.0, &f);
    }
}

/// The copy from before the last save does not know what was cancelled since.
#[test]
fn an_older_list_starts_nothing() {
    for lost in [true, false] {
        let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_active = 1));
        let f = File::new(20 * MB).rate(MB);
        let (runs, waits) = (rig.add(&s.file("/runs.bin", &f)), rig.add(&s.file("/waits.bin", &f)));
        rig.wait(runs, 10.0, "running", |d| d.done > MB);
        let list = rig.data().join("downloads.json");
        let old = until(10.0, "written down", || {
            let text = fs::read_to_string(&list).ok()?;
            let both = text.matches("\"saved\": true").count() == 2;
            (both && text.contains("swathpart")).then_some(text)
        });
        rig.send(Command::Cancel(waits));
        rig.send(Command::Cancel(runs));
        until(5.0, "cancelled", || (rig.snapshot().downloads.is_empty() && rig.files().is_empty()).then_some(()));
        rig.restart(|r| {
            if lost { fs::remove_file(&list).unwrap() } else { fs::write(&list, "\0\0\0").unwrap() }
            fs::write(r.data().join("downloads.json.bak"), &old).unwrap();
        });
        let asked = |s: &Server| s.hits("/runs.bin").len() + s.hits("/waits.bin").len();
        let before = asked(&s);
        thread::sleep(Duration::from_millis(700));
        let states: Vec<_> = rig.snapshot().downloads.iter().map(|d| d.state.clone()).collect();
        assert_eq!(states, [State::Paused, State::Paused], "main list lost: {lost}");
        assert!(asked(&s) == before && rig.files().is_empty());
        rig.send(Command::Resume(waits));
        rig.finish(waits, 20.0, &f);
    }
}

/// Killed right after it began: only the list knows whose the partial file is.
#[test]
fn a_new_partial_file_is_on_the_list_at_once() {
    let (s, rig) = (Server::new(), Rig::new());
    let id = rig.add(&s.serve("/f.bin", &File::new(5 * MB), |_, r| r.stall_after = 1000));
    let part = until(5.0, "a partial file", || rig.parts().pop());
    // Every two seconds it is written anyway.
    until(1.0, "written down", || {
        let all: serde_json::Value = serde_json::from_slice(&fs::read(rig.data().join("downloads.json")).ok()?).ok()?;
        (all["downloads"][0]["part_file"].as_str()? == part.to_str()?).then_some(())
    });
    rig.send(Command::Cancel(id));
}

#[test]
fn a_partial_file_that_changed_is_not_trusted() {
    let s = Server::new();
    thread::scope(|t| {
        for cut in [None, Some(0), Some(MB)] {
            let s = &s;
            t.spawn(move || {
                let mut rig = Rig::with(|s| s.retries = 3);
                let f = File::new(8 * MB).rate(MB);
                let id = rig.add(&s.file(&format!("/{cut:?}.bin"), &f));
                rig.wait(id, 10.0, "3 MB", |d| d.done > 3 * MB);
                rig.restart(|rig| {
                    let part = rig.parts().pop().expect("a .swathpart file");
                    match cut {
                        None => fs::remove_file(part).unwrap(),
                        Some(n) => fs::OpenOptions::new().write(true).open(part).unwrap().set_len(n).unwrap(),
                    }
                });
                rig.send(Command::Resume(id));
                let state = rig.never_wrong(id, 20.0, &[&f]);
                println!("partial file cut to {cut:?}: {state:?}");
            });
        }
    });
}

#[test]
fn wake_is_called_but_not_too_often() {
    let s = Server::new();
    let root = new_root();
    let n = Arc::new(AtomicU32::new(0));
    let m = n.clone();
    let e = Engine::start(root.join("data"), move || _ = m.fetch_add(1, SeqCst)).unwrap();
    let mut set = Settings { sort_into_folders: false, base_dir: root.join("a"), ..(*e.settings()).clone() };
    set.max_connections = 8;
    e.send(Command::SetSettings(Box::new(set)));
    until(5.0, "settings applied", || (e.settings().base_dir == root.join("a")).then_some(()));
    let id = e.offer(request(&s.file("/f.bin", &File::new(30 * MB).rate(MB))), WAIT).unwrap();
    e.send(Command::Save { id, dir: root.join("a"), name: None });
    thread::sleep(Duration::from_millis(500));
    let (from, t) = (n.load(SeqCst), Instant::now());
    thread::sleep(Duration::from_secs(2));
    let rate = (n.load(SeqCst) - from) as f64 / t.elapsed().as_secs_f64();
    e.send(Command::Pause(id));
    until(10.0, "paused", || (e.snapshot().downloads[0].state == State::Paused).then_some(()));
    thread::sleep(Duration::from_secs(1));
    let from = n.load(SeqCst);
    thread::sleep(Duration::from_secs(1));
    let idle = n.load(SeqCst) - from;
    e.stop();
    fs::remove_dir_all(root).unwrap();
    println!("wake: {rate:.1} a second, {idle} in an idle second");
    assert!((2.0..=10.6).contains(&rate), "{rate:.1} a second");
    assert!(idle <= 1, "{idle} in a second without any change");
}

/// A cancelled file that somebody holds costs neither time nor the progress of the others.
#[test]
fn a_locked_file_holds_up_nobody() {
    let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_connections = 8));
    let (f, other) = (File::new(60 * MB).rate(MB), File::new(5 * MB).rate(MB));
    let id = rig.add(&s.file("/f.bin", &f));
    rig.wait(id, 15.0, "16 MB", |d| d.done > 16 * MB);
    let held = rig.add(&s.file("/held.bin", &other));
    rig.wait(held, 10.0, "running", |d| d.done > MB);
    let part = rig.parts().into_iter().find(|p| p.to_string_lossy().contains("held")).unwrap();
    // Reading and writing is fine, deleting is not.
    let lock = hooks::hold(&part).unwrap();
    rig.send(Command::Cancel(held));
    until(5.0, "off the list", || rig.get(held).is_none().then_some(()));
    let before = rig.get(id).unwrap().done;
    let t = Instant::now();
    rig.restart(|_| {
        println!("stopped after {:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
        drop(lock);
    });
    let d = rig.get(id).unwrap();
    assert!(d.done >= before, "{before} before, {} after", d.done);
    until(5.0, "deleted at the next start", || (!part.exists()).then_some(()));
}

/// Cancel is the last word, although the entry is still there for a moment.
#[test]
fn nothing_brings_a_cancelled_one_back() {
    let (s, rig) = (Server::new(), Rig::new());
    let f = File::new(30 * MB).rate(MB);
    let (url, new) = (s.file("/f.bin", &f), s.file("/new.bin", &f));
    let after: [fn(Id, &str) -> Command; 6] = [
        |id, url| Command::NewLink { id, url: url.into() },
        |id, _| Command::NewLink { id, url: "nonsense".into() },
        |id, _| Command::Resume(id),
        |id, _| Command::First(id),
        |id, _| Command::Pause(id),
        |_, _| Command::ResumeAll,
    ];
    for (n, then) in after.iter().enumerate() {
        let id = rig.add(&url);
        rig.wait(id, 10.0, "running", |d| d.done > MB);
        rig.send(Command::Cancel(id));
        rig.send(then(id, &new));
        until(5.0, "gone", || rig.get(id).is_none().then_some(()));
        until(5.0, "nothing left", || rig.files().is_empty().then_some(()));
        thread::sleep(Duration::from_millis(200));
        assert!(rig.snapshot().downloads.is_empty(), "command {n}");
    }
    assert!(s.hits("/new.bin").is_empty());
}

/// Switched on, which is the default, a download goes on by itself after a restart, a power cut too.
/// Switched off it waits, with everything it has.
#[test]
fn only_those_that_may_go_on_by_themselves() {
    let f = File::new(12 * MB).rate(MB);
    for crash in [false, true] {
        let (s, mut rig) = (Server::new(), Rig::with(|s| s.max_connections = 4));
        let list = rig.data().join("downloads.json");
        let (on, off) = (rig.add(&s.file("/on.bin", &f)), rig.add(&s.file("/off.bin", &f)));
        assert!(rig.get(on).unwrap().carry_on);
        rig.send(Command::CarryOn { id: off, on: false });
        let saved = || fs::read_to_string(&list).unwrap_or_default();
        until(5.0, "written down", || saved().contains("\"carry_on\": false").then_some(()));
        rig.wait(on, 15.0, "5 MB", |d| d.done > 5 * MB);
        rig.wait(off, 15.0, "5 MB", |d| d.done > 5 * MB);
        // What a power cut at this moment would leave.
        let now = saved();
        rig.restart(|_| {
            // Versions before this one did not write the field.
            let old = if crash { now } else { saved() }.replace("\"carry_on\": true,", "");
            fs::write(&list, old).unwrap();
        });
        until(5.0, "the server has noticed", || (s.live("/off.bin") == 0).then_some(()));
        let (d, sent) = (rig.get(off).unwrap(), s.sent("/off.bin"));
        assert!(d.state == State::Paused && !d.carry_on && d.done > 0, "{d:#?}");
        assert!(rig.get(on).unwrap().carry_on);
        rig.finish(on, 20.0, &f);
        assert_eq!((rig.get(off).unwrap().done, s.sent("/off.bin")), (d.done, sent));
        rig.send(Command::Resume(off));
        rig.finish(off, 20.0, &f);
        assert!(s.sent("/off.bin") - sent < f.size - d.done + 2 * MB, "received data was fetched again");
    }
}

/// The power went while the capture window was open. Its answer still counts.
#[test]
fn the_answer_starts_what_did_not_go_on_by_itself() {
    let (s, mut rig) = (Server::new(), Rig::new());
    let (f, small) = (File::new(6 * MB).rate(2 * MB), File::new(5000));
    let id = rig.offer(request(&s.file("/f.bin", &f)), WAIT).unwrap();
    let done = rig.offer(request(&s.file("/small.bin", &small)), WAIT).unwrap();
    for id in [id, done] {
        rig.send(Command::CarryOn { id, on: false });
    }
    rig.wait(id, 5.0, "1 MB", |d| d.done > MB);
    rig.wait(done, 5.0, "everything there", |d| d.state == State::Checking);
    rig.restart(|_| {});
    assert_eq!(rig.get(id).unwrap().state, State::Paused);
    rig.wait(done, 5.0, "everything there", |d| d.state == State::Checking && !d.saved);
    rig.save(done, None);
    rig.save(id, None);
    rig.finish(done, 5.0, &small);
    rig.finish(id, 15.0, &f);
    assert_eq!(s.hits("/small.bin").len(), 1);
}

/// Not a test of its own: the tests below run it in another process.
#[test]
fn child() {
    let (Ok(root), Ok(url)) = (std::env::var("SWATH_TEST_ROOT"), std::env::var("SWATH_TEST_URL")) else { return };
    let rig = Rig::open(root.into());
    if url.ends_with(".m3u8") || url.ends_with("new.bin") {
        rig.set(|s| (s.base_dir, s.sort_into_folders) = (rig.dl(), false));
        // So that the kill always comes between the new file and the list.
        hooks::SLOW_SAVE.lock().unwrap().push((rig.data(), Duration::from_millis(1500)));
        let video = url.ends_with(".m3u8");
        _ = rig.offer(Request { video, file_name: video.then(|| "film".into()), ..request(&url) }, WAIT);
        thread::sleep(Duration::from_secs(30));
        return;
    }
    match rig.snapshot().downloads.first() {
        Some(d) => rig.send(Command::Resume(d.id)),
        None => {
            rig.set(|s| {
                (s.base_dir, s.sort_into_folders, s.max_connections) = (rig.dl(), false, 4);
            });
            rig.add(&url);
        }
    }
    thread::sleep(Duration::from_secs(120));
}

fn start_child(root: &Path, url: &str) -> process::Child {
    process::Command::new(std::env::current_exe().unwrap())
        .args(["lifecycle::child", "--exact", "--nocapture"])
        .env("SWATH_TEST_ROOT", root)
        .env("SWATH_TEST_URL", url)
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

/// Only Windows deletes a file when the program that made it is killed, see `New` in `os/mac.rs`.
#[cfg(windows)]
#[test]
fn killed_before_the_list_knows_the_partial_file() {
    let s = Server::new();
    s.file("/0.ts", &File::new(MB).rate(1000));
    let list = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n0.ts\n#EXTINF:1,\n0.ts\n#EXT-X-ENDLIST\n";
    for url in [s.file("/new.bin", &File::new(5 * MB).rate(1000)), s.file("/list.m3u8", &File::of(list))] {
        let root = new_root();
        let mut child = start_child(&root, &url);
        let parts = || {
            let all = fs::read_dir(root.join("a").join("b").join("dl")).into_iter().flatten().flatten();
            all.map(|e| e.path()).filter(|p| p.to_string_lossy().ends_with(".swathpart")).collect::<Vec<_>>()
        };
        let made = until(20.0, "a partial file", || parts().pop());
        let text = fs::read_to_string(root.join("data").join("downloads.json")).unwrap_or_default();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!text.contains("swathpart"), "the list was quicker");
        until(2.0, &format!("{} gone", made.display()), || parts().is_empty().then_some(()));
        drop(Rig::open(root));
    }
}

#[test]
fn kill_and_carry_on() {
    let s = Server::new();
    let f = File::new(60 * MB).rate(MB);
    let url = s.file("/f.bin", &f);
    let root = new_root();
    // Killed twice, at different moments of the 2 s between two saves.
    for sent in [20 * MB, 41 * MB + MB / 2] {
        let mut child = start_child(&root, &url);
        let end = Instant::now() + Duration::from_secs(30);
        while s.sent("/f.bin") < sent && Instant::now() < end && child.try_wait().unwrap().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        let early = child.try_wait().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(early.is_none() && s.sent("/f.bin") >= sent, "child: {early:?}, {} sent", s.sent("/f.bin"));
    }
    let before = s.sent("/f.bin");
    let rig = Rig::open(root);
    let d = rig.snapshot().downloads.first().cloned().expect("still in the list");
    assert!(d.saved && d.dir == rig.dl() && d.name == "f.bin", "{d:?}");
    println!("killed twice: {before} sent, {} kept", d.done);
    // Each kill may cost what came since the last save and 1 MiB of each of the 4 parts. A save every
    // 2 s would make that 8 MB; a busy disk makes saves rarer, so allow three times as much.
    let cost = 2 * (3 * 2 * 4 * MB + 4 * (1 << 20));
    assert!(d.done > 0 && d.done + cost > before, "{before} sent, but {} kept", d.done);
    rig.send(Command::Resume(d.id));
    rig.finish(d.id, 60.0, &f);
    let after = s.sent("/f.bin") - before;
    println!("after the restart {after} more were sent for {}", f.size - d.done);
    assert!(after < f.size - d.done + 4 * MB, "received data was fetched again");
}
