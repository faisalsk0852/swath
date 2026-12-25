//! Stands in for a browser in tests: starts a program with its own input and output, the way a browser starts
//! `swath-host`, and waits for it. What counts is the name of the file, so copy it to the name of a real browser.
use std::{env, process::Command, process::exit};

fn main() {
    let mut args = env::args_os().skip(1);
    let program = args.next().expect("the program to start");
    exit(Command::new(program).args(args).status().unwrap().code().unwrap_or(1));
}
