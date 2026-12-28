//! Voices of this computer and TTS_options.txt.
use std::sync::Mutex;
use std::time::SystemTime;

use windows::Win32::Globalization::LCIDToLocaleName;
use windows::Win32::Media::Speech::{ISpObjectToken, ISpObjectTokenCategory, ISpVoice, SpObjectTokenCategory, SpVoice};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::core::{PCWSTR, w};

use crate::{log, root};

/// Normal voices, and the newer ones of Windows 10. Most programs find only the normal ones.
const PLACES: [PCWSTR; 2] = [
    w!(r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Speech\Voices"),
    w!(r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Speech_OneCore\Voices"),
];

type Options = Vec<(u32, String)>;
/// The file is read again only if it changed.
static CACHE: Mutex<(Option<SystemTime>, Options)> = Mutex::new((None, vec![]));

/// Ids and names of TTS_options.txt.
pub fn read_options() -> Options {
    let path = root().join("TTS_options.txt");
    let changed = path.metadata().and_then(|data| data.modified()).ok();
    let mut cache = CACHE.lock().unwrap();
    if cache.0 != changed || changed.is_none() {
        *cache = (changed, parse_options(&String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default())));
    }
    cache.1.clone()
}

fn parse_options(text: &str) -> Options {
    let row = |line: &str| {
        let mut cells = line.trim_start_matches('\u{feff}').split('|').map(str::trim);
        Some((cells.next()?.parse().ok()?, cells.next()?.to_string()))
    };
    text.lines().filter_map(row).collect()
}

/// Voice id -> voice name. A name stays a name. None = unknown id.
pub fn read_voice(text: &str) -> Option<String> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(text.to_string());
    }
    let id: u32 = text.parse().ok()?;
    read_options().into_iter().find(|(number, _)| *number == id).map(|(_, name)| name)
}

unsafe fn read_value(token: &ISpObjectToken, name: PCWSTR) -> Option<String> {
    unsafe {
        let text = token.OpenKey(w!("Attributes")).ok()?.GetStringValue(name).ok()?;
        let result = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        result
    }
}

/// All installed voices with their names. COM must be started in this thread.
fn tokens() -> Vec<(String, ISpObjectToken)> {
    let mut found: Vec<(String, ISpObjectToken)> = vec![];
    for place in PLACES {
        unsafe {
            let Ok(category) = CoCreateInstance::<_, ISpObjectTokenCategory>(&SpObjectTokenCategory, None, CLSCTX_ALL) else {
                continue;
            };
            if category.SetId(place, false).is_err() {
                continue;
            }
            let Ok(list) = category.EnumTokens(PCWSTR::null(), PCWSTR::null()) else { continue };
            loop {
                let mut token = None;
                if list.Next(1, &mut token, None).is_err() {
                    break;
                }
                let Some(token) = token else { break };
                if let Some(name) = read_value(&token, w!("Name")).filter(|name| found.iter().all(|(other, _)| other != name)) {
                    found.push((name, token));
                }
            }
        }
    }
    found
}

pub fn find_token(name: &str) -> Option<ISpObjectToken> {
    tokens().into_iter().find(|(other, _)| other.eq_ignore_ascii_case(name)).map(|(_, token)| token)
}

/// "809" -> "en-GB"
fn language(code: &str) -> String {
    let id = code.split(';').next().and_then(|code| u32::from_str_radix(code.trim(), 16).ok()).unwrap_or(0);
    let mut name = [0; 85];
    let size = unsafe { LCIDToLocaleName(id, Some(&mut name), 0) };
    String::from_utf16_lossy(&name[..(size as usize).saturating_sub(1)])
}

/// Fill TTS_options.txt with voices that really work. Old ids stay. Return false if it did not work.
pub fn update() -> bool {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().ok();
    let Ok(voice) = (unsafe { CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_ALL) }) else {
        log("ERROR Windows can not speak");
        return false;
    };
    let mut voices = vec![];
    for (name, token) in tokens() {
        unsafe {
            if voice.SetVoice(&token).is_ok() {
                let gender = read_value(&token, w!("Gender")).unwrap_or_default();
                voices.push([name, language(&read_value(&token, w!("Language")).unwrap_or_default()), gender]);
            }
        }
    }
    if voices.is_empty() {
        log("ERROR no voices found.");
        return false;
    }
    let text = make_table(&read_options(), voices);
    log(&text);
    match std::fs::write(root().join("TTS_options.txt"), text) {
        Ok(()) => true,
        Err(error) => {
            log(&format!("ERROR {error}"));
            false
        }
    }
}

fn make_table(old: &Options, voices: Vec<[String; 3]>) -> String {
    let mut last = old.iter().map(|(id, _)| *id).max().unwrap_or(0);
    let mut rows: Vec<_> = voices
        .into_iter()
        .map(|voice| {
            let id = old.iter().find(|(_, name)| *name == voice[0]).map(|(id, _)| *id);
            let id = id.unwrap_or_else(|| {
                last += 1;
                last
            });
            (id, voice)
        })
        .collect();
    rows.sort();
    let mut text =
        String::from("// Voices of this computer. Run tts_options.bat to fill again.\n// Use id in reminder files.\n\n");
    text += &format!("{:<3}| {:<30}| {:<9}| gender\n", "id", "voice", "language");
    for (id, [name, language, gender]) in rows {
        text += &format!("{id:<3}| {name:<30}| {language:<9}| {gender}\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_ids_stay() {
        let old = parse_options("// x\nid | voice\n1  | Hazel | en-GB | Female\n7 | Gone | |\n");
        assert_eq!(old, [(1, "Hazel".to_string()), (7, "Gone".to_string())]);
        let voice = |name: &str| [name.to_string(), "en-GB".to_string(), "Female".to_string()];
        let new = parse_options(&make_table(&old, vec![voice("New"), voice("Hazel")]));
        assert_eq!(new, [(1, "Hazel".to_string()), (8, "New".to_string())]);
        assert_eq!(language("809"), "en-GB");
        assert_eq!(language("409;9"), "en-US");
    }
}
