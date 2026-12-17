#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chart;
mod disk;
mod graphics;
mod programs;
mod shell;
mod view;
mod window;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn main() {
    let path = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    if let Err(error) = window::run(path) {
        shell::message(None, "Scanner RS", &error.to_string());
    }
}
