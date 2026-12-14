//! nui-yalij: session state is authoritative; decoration is layered per viewer.
//! One coordinator hosts one single-writer server/runtime for each session.

#[cfg(not(unix))]
compile_error!("nui-yalij currently requires Unix (macOS or Linux)");

mod activity;
mod agent;
mod app;
mod cli;
mod client;
mod config;
mod container;
mod decoration;
mod editing;
mod folders;
mod gestures;
mod git_status;
mod global;
mod global_search;
mod help;
mod input;
mod ipc;
mod kdl;
mod keys;
mod layout;
mod lifecycle;
mod line_input;
mod nav;
mod notification;
mod panels;
mod plugin;
mod runtime;
mod search;
mod server;
mod session;
mod split;
mod state;
mod store;
mod ui;
mod visual;

use std::{env, process::ExitCode};

fn shell() -> String {
    env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into())
}

fn main() -> ExitCode {
    match cli::Options::parse(env::args().skip(1).collect()).and_then(cli::run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("nui-yalij: {error}");
            ExitCode::FAILURE
        }
    }
}
