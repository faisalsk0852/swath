//! Stands in for the app in tests and manual browser checks: takes links that contain
//! "take", is slow for "slow", refuses the rest. Ends when told to show itself, or after
//! a minute, or after the seconds given.
use std::{process::exit, thread, time::Duration};
use swath_link::{FromApp, ToApp, serve};

fn main() -> std::io::Result<()> {
    let seconds = std::env::args().filter_map(|a| a.parse().ok()).next().unwrap_or(60);
    let answer = |m| {
        println!("{m:?}"); // cookies stay out of this, see Request
        match m {
            ToApp::Show => {
                thread::spawn(|| {
                    thread::sleep(Duration::from_millis(300));
                    exit(0)
                });
                FromApp::Ok
            }
            ToApp::Hello { .. } => FromApp::Rules {
                catch: true,
                min_bytes: 1000,
                skip_sites: vec!["skipped.localhost".into()],
                video_button: true,
                version: env!("CARGO_PKG_VERSION").into(),
            },
            ToApp::Offer(r) => {
                if r.url.contains("slow") {
                    thread::sleep(Duration::from_secs(20));
                }
                if r.url.contains("take") { FromApp::Accepted { id: 1 } } else { FromApp::Refused }
            }
        }
    };
    let Some(_server) = serve(answer, |reply, written| println!("{reply:?} written: {written}"))? else {
        println!("another one owns the pipe");
        return Ok(());
    };
    thread::sleep(Duration::from_secs(seconds));
    Ok(())
}
