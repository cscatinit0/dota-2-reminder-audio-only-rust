//! Dota config, launch option check and autostart. Run setup.bat. Safe to run again.
use std::fs;
use std::io::{Write, stdin, stdout};
use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{HSTRING, PCWSTR, w};

const CONFIG: &str = "gamestate_integration_runes.cfg";
const OPTION: &str = "-gamestateintegration";
const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run"); // programs that start with Windows
const NAME: PCWSTR = w!("Dota2Reminder");

fn read(path: &Path) -> String {
    String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).into_owned()
}

fn find_steam() -> Option<PathBuf> {
    let mut text = [0u16; 1024];
    let mut size = size_of_val(&text) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Valve\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let path = String::from_utf16_lossy(&text[..(size as usize / 2).saturating_sub(1).min(text.len())]);
    (result.is_ok() && !path.is_empty()).then(|| PathBuf::from(path.replace('/', "\\")))
}

/// All Steam library folders of libraryfolders.vdf: lines like "path"  "D:\\Steam"
fn read_libraries(text: &str) -> Vec<PathBuf> {
    let path = |line: &str| Some(line.trim().strip_prefix("\"path\"")?.trim().trim_matches('"').replace("\\\\", "\\").into());
    text.lines().filter_map(path).collect()
}

/// The cfg folder of Dota.
fn find_dota(steam: &Path) -> Option<PathBuf> {
    let mut libraries = vec![steam.to_path_buf()];
    libraries.extend(read_libraries(&read(&steam.join(r"steamapps\libraryfolders.vdf"))));
    libraries.iter().map(|library| library.join(r"steamapps\common\dota 2 beta\game\dota\cfg")).find(|cfg| cfg.is_dir())
}

/// Only reads Steam settings, never changes them.
fn has_launch_option(steam: &Path) -> bool {
    let Ok(users) = fs::read_dir(steam.join("userdata")) else { return false };
    users.flatten().any(|user| read(&user.path().join(r"config\localconfig.vdf")).contains(OPTION))
}

fn install_config(cfg: &Path) -> std::io::Result<PathBuf> {
    let folder = cfg.join("gamestate_integration");
    fs::create_dir_all(&folder)?;
    let target = folder.join(CONFIG);
    fs::write(&target, include_str!("../gamestate_integration_runes.cfg"))?;
    Ok(target)
}

fn set_autostart() {
    // older versions of the app used files in the Startup folder
    if let Ok(data) = std::env::var("APPDATA") {
        for old in ["rune-reminder.pyw", "rune-reminder.bat"] {
            let _ = fs::remove_file(Path::new(&data).join(r"Microsoft\Windows\Start Menu\Programs\Startup").join(old));
        }
    }
    print!("Start with Windows? y/N (Enter = no): ");
    let _ = stdout().flush();
    let mut answer = String::new();
    let _ = stdin().read_line(&mut answer);
    if answer.trim().eq_ignore_ascii_case("y") {
        let command = HSTRING::from(format!("\"{}\"", std::env::current_exe().unwrap_or_default().display()));
        let size = (command.len() as u32 + 1) * 2; // with the 0 at the end
        let result = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(command.as_ptr().cast()), size) };
        println!("{}", if result.is_ok() { "OK    autostart is ON" } else { "ERROR can not turn autostart on" });
    } else {
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) }; // an error only means that it was off
        println!("OK    autostart is OFF");
    }
}

pub fn run() {
    let steam = find_steam();
    match steam.as_deref().and_then(find_dota).map(|cfg| install_config(&cfg)) {
        Some(Ok(path)) => println!("OK    Dota config: {}", path.display()),
        Some(Err(error)) => println!("ERROR can not write {CONFIG}: {error}"),
        None => {
            println!("ERROR Dota 2 not found. Copy {CONFIG} of the project by hand to:");
            println!(r"      dota 2 beta\game\dota\cfg\gamestate_integration");
        }
    }
    if steam.as_deref().is_some_and(has_launch_option) {
        println!("OK    launch option {OPTION}");
    } else {
        println!("TODO  Steam > Dota 2 > Properties > Launch Options, add: {OPTION}");
    }
    set_autostart();
    println!("Done. Restart Dota, then run Dota2Reminder.exe");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_libraries() {
        let text = "\"0\"\n{\n\t\"path\"\t\t\"D:\\\\Steam Games\"\n\t\"label\"\t\"\"\n}";
        assert_eq!(read_libraries(text), [PathBuf::from(r"D:\Steam Games")]);
    }
}
