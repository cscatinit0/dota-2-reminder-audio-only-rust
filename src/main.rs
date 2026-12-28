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

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

/// Folder of all files that the user or the app changes: %APPDATA%\Dota2Reminder. So the exe works in any folder.
pub fn root() -> &'static Path {
    static ROOT: LazyLock<PathBuf> =
        LazyLock::new(|| PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Dota2Reminder"));
    &ROOT
}

/// Make the folder at the first start. Older versions had these files next to the exe: copy them, never replace newer ones.
fn prepare(folder: &Path, exe_folder: &Path) -> std::io::Result<()> {
    let reminders = folder.join("reminders");
    if !reminders.is_dir() {
        fs::create_dir_all(&reminders)?;
        for file in fs::read_dir(exe_folder.join("reminders")).into_iter().flatten().flatten() {
            if file.path().extension().is_some_and(|end| end == "txt") {
                fs::copy(file.path(), reminders.join(file.file_name()))?;
            }
        }
        for name in ["TTS_options.txt", "last_hero.txt", "volume.txt"] {
            if exe_folder.join(name).is_file() && !folder.join(name).exists() {
                fs::copy(exe_folder.join(name), folder.join(name))?;
            }
        }
    }
    if !reminders.join("default.txt").exists() {
        fs::write(reminders.join("default.txt"), include_str!("../assets/default.txt"))?;
    }
    Ok(())
}

/// Shows only if the app was started in a console.
pub fn log(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn main() {
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    let argument = std::env::args().nth(1);
    if argument.as_deref() == Some("--setup") {
        return setup::run(); // it needs no files
    }
    let exe = std::env::current_exe().unwrap_or_default();
    if let Err(error) = prepare(root(), exe.parent().unwrap_or(Path::new("."))) {
        return gui::show_error(&format!("Can not make the folder {}\n\n{error}", root().display()));
    }
    if argument.as_deref() == Some("--voices") {
        std::process::exit(if voices::update() { 0 } else { 1 });
    }
    if !root().join("TTS_options.txt").exists() {
        let _ = std::thread::spawn(voices::update).join(); // its own thread, because it starts COM
    }
    if engine::start_server() {
        gui::run();
    } else {
        gui::show_error("Already running, or port is used by another program.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_the_folder_once() {
        let base = std::env::temp_dir().join(format!("reminder_folder_{}", std::process::id()));
        let (old, new) = (base.join("old"), base.join("new"));
        fs::create_dir_all(old.join("reminders")).unwrap();
        fs::write(old.join("reminders/pudge.txt"), "1").unwrap();
        fs::write(old.join("volume.txt"), "30").unwrap();
        prepare(&new, &old).unwrap();
        assert_eq!(fs::read_to_string(new.join("volume.txt")).unwrap(), "30");
        assert!(new.join("reminders/default.txt").exists());
        // the next start changes nothing
        fs::write(new.join("reminders/pudge.txt"), "2").unwrap();
        fs::write(old.join("reminders/axe.txt"), "3").unwrap();
        prepare(&new, &old).unwrap();
        assert_eq!(fs::read_to_string(new.join("reminders/pudge.txt")).unwrap(), "2");
        assert!(!new.join("reminders/axe.txt").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn default_file_is_right() {
        let lines = include_str!("../assets/default.txt").lines().filter(|line| line.contains('|') && !line.starts_with("//"));
        let rules: Vec<_> = lines.filter(|line| !rules::is_header(line)).map(rules::Rule::read).collect();
        assert!(rules.len() == 2 && rules.iter().all(Option::is_some));
    }
}
