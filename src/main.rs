//! Dota 2 audio reminder. See CLAUDE.md.
#![windows_subsystem = "windows"] // no console window

mod draw;
mod engine;
mod file;
mod gui;
mod rules;
mod setup;
mod sound;
mod voices;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

/// Folder of the app: reminders and settings are next to the exe. In `target` of cargo: the project folder above it.
pub fn root() -> &'static Path {
    static ROOT: LazyLock<PathBuf> = LazyLock::new(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        let found = exe.ancestors().skip(1).find(|folder| folder.join("reminders").is_dir());
        found.or(exe.parent()).unwrap_or(Path::new(".")).to_path_buf()
    });
    &ROOT
}

/// Shows only if the app was started in a console.
pub fn log(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn main() {
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    match std::env::args().nth(1).as_deref() {
        Some("--setup") => setup::run(),
        Some("--voices") => std::process::exit(if voices::update() { 0 } else { 1 }),
        _ if engine::start_server() => gui::run(),
        _ => gui::show_error("Already running, or port is used by another program."),
    }
}
