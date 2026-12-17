#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chart;
mod disk;
mod graphics;
mod programs;
mod shell;
mod view;
mod window;

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn main() {
    let path = std::env::args_os().nth(1).map(startup_path);
    if let Err(error) = window::run(path) {
        shell::message(None, "Scanner RS", &error.to_string());
    }
}

fn startup_path(arg: OsString) -> PathBuf {
    // Explorer inserts a drive root into "%1". Windows parses the final
    // backslash and closing quote as a literal quote, turning C:\ into C:".
    if arg.as_encoded_bytes().ends_with(b"\"") {
        let mut units: Vec<_> = arg.encode_wide().collect();
        *units.last_mut().unwrap() = u16::from(b'\\');
        let repaired = PathBuf::from(OsString::from_wide(&units));
        if repaired.is_absolute() {
            return repaired;
        }
    }
    PathBuf::from(arg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_trailing_separator_in_explorer_paths() {
        assert_eq!(startup_path(r#"C:""#.into()), PathBuf::from(r"C:\"));
        assert_eq!(
            startup_path(r#"\\server\Папка с пробелами""#.into()),
            PathBuf::from(r"\\server\Папка с пробелами\"),
        );
        assert_eq!(
            startup_path(r"C:\Папка с пробелами".into()),
            PathBuf::from(r"C:\Папка с пробелами"),
        );
    }
}
