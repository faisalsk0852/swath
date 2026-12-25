//! Black-box tests of the engine against a local server that misbehaves on purpose.
//! Written from docs/SPEC.md, not from the engine's code.
//!
//! Many tests measure time, and flushing takes seconds when all of them write at once. On a slow or busy
//! machine: `cargo test -p swath-engine -- --test-threads 6`.
//!
//! The comparison with curl needs a release build and an idle machine:
//! `cargo test --release -p swath-engine --test suite -- not_slower --ignored --nocapture`
mod answers;
mod gaps;
mod hostile;
mod lifecycle;
mod post;
mod rig;
mod server;
mod sites;
mod speed;
mod video;
