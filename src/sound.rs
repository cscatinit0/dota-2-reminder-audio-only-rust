//! Beeps and speech.
use std::f64::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::Duration;

use windows::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SpVoice};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{HSTRING, PCWSTR};

use crate::engine::Play;
use crate::rules::Sound;
use crate::{log, root, voices};

// 0 to 1, at volume 100: as loud as the voices of Windows (-18 LUFS). High tones sound louder, so ping is smaller
const BEEP_VOLUME: f64 = 0.19;
const PING_VOLUME: f64 = 0.15;
const RATE: u32 = 44100;

pub static MUTED: AtomicBool = AtomicBool::new(false);
static PREVIEW: AtomicU32 = AtomicU32::new(0); // number of the rule that plays because the user clicked on Play, 0 = none
static LAST_PREVIEW: AtomicU32 = AtomicU32::new(0);
static VOLUME: LazyLock<AtomicU32> = LazyLock::new(|| AtomicU32::new(saved_volume())); // 0 to 100
static ONE_SOUND: Mutex<()> = Mutex::new(()); // one sound at a time
static SPEAKER: LazyLock<Mutex<Sender<Text>>> = LazyLock::new(|| {
    let (sender, texts) = channel();
    thread::spawn(move || run_speaker(texts));
    Mutex::new(sender)
});

struct Text {
    play: Play,
    done: Sender<()>,
}

/// True if this must be silent now: muted, or a preview that the user stopped. Reminders of the match have the number 0.
fn stops(preview: u32) -> bool {
    MUTED.load(Relaxed) || preview != 0 && preview != PREVIEW.load(Relaxed)
}

/// Play one rule because the user wants to hear it. Another preview stops.
pub fn start_preview(play: Play) {
    let preview = LAST_PREVIEW.fetch_add(1, Relaxed) + 1;
    PREVIEW.store(preview, Relaxed);
    play_all(vec![Play { preview, ..play }]);
}

pub fn stop_preview() {
    PREVIEW.store(0, Relaxed);
}

pub fn has_preview() -> bool {
    PREVIEW.load(Relaxed) != 0
}

pub fn volume() -> u32 {
    VOLUME.load(Relaxed)
}

/// The next sound or text uses the new volume.
pub fn set_volume(volume: u32) {
    VOLUME.store(volume.min(100), Relaxed);
}

pub fn saved_volume() -> u32 {
    let text = std::fs::read_to_string(root().join("volume.txt")).unwrap_or_default();
    text.trim().parse::<i64>().map_or(100, |volume| volume.clamp(0, 100) as u32)
}

pub fn save_volume() -> std::io::Result<()> {
    std::fs::write(root().join("volume.txt"), volume().to_string())
}

/// Volume of a rule: `percent` of the volume of the app. Never 0 by rounding.
fn part_of(volume: u32, percent: u32) -> u32 {
    if volume == 0 || percent == 0 { 0 } else { ((volume * percent + 50) / 100).max(1) }
}

/// Volume 0 to 100 -> 0 to 1. Speech of Windows gets 0.25 dB quieter with each step, so the sounds must do the same.
fn loudness(volume: u32) -> f64 {
    if volume == 0 { 0.0 } else { 10f64.powf((f64::from(volume) - 100.0) * 0.25 / 20.0) }
}

/// Play in the background, one after another, first one first.
pub fn play_all(plays: Vec<Play>) {
    if plays.is_empty() {
        return;
    }
    thread::spawn(move || {
        for play in plays {
            let preview = play.preview;
            match play.sound {
                Some(sound) => play_sound(sound, play.count, play.volume, preview),
                None => speak(play),
            }
            let _ = PREVIEW.compare_exchange(preview, 0, Relaxed, Relaxed); // ready, the window shows it
        }
    });
}

pub fn beep() {
    thread::spawn(|| play_sound(Sound::Beep, 1, 100, 0));
}

/// `percent` of the volume of the app.
fn play_sound(sound: Sound, count: u32, percent: u32, preview: u32) {
    let _one = ONE_SOUND.lock();
    for i in 0..count {
        if stops(preview) {
            return;
        }
        if i > 0 {
            thread::sleep(Duration::from_millis(200));
        }
        let loud = loudness(part_of(volume(), percent));
        let wav = match sound {
            Sound::Beep => make_sound(800.0, 0.25, 1, BEEP_VOLUME * loud),
            Sound::Ping => make_sound(1500.0, 0.15, 3, PING_VOLUME * loud),
        };
        // without SND_ASYNC it returns after the sound, so the data lives long enough
        if !unsafe { PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_NODEFAULT) }.as_bool() {
            log("Sound ERROR");
        }
    }
}

/// A small wav sound in memory: count beeps with short pauses. `volume` is 0 to 1.
fn make_sound(tone: f64, seconds: f64, count: usize, volume: f64) -> Vec<u8> {
    let loud = volume * 32767.0;
    let beep =
        (0..(f64::from(RATE) * seconds) as u32).map(|n| ((TAU * tone * f64::from(n) / f64::from(RATE)).sin() * loud) as i16);
    let mut samples: Vec<u8> = beep.flat_map(i16::to_le_bytes).collect();
    samples.resize(samples.len() + (f64::from(RATE) * 0.08) as usize * 2, 0);
    let samples = samples.repeat(count);
    let size = samples.len() as u32;
    let mut wav = vec![];
    wav.extend(b"RIFF");
    wav.extend((36 + size).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes()); // PCM
    wav.extend(1u16.to_le_bytes()); // mono
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes()); // bytes per second
    wav.extend(2u16.to_le_bytes()); // bytes per sample
    wav.extend(16u16.to_le_bytes()); // bits per sample
    wav.extend(b"data");
    wav.extend(size.to_le_bytes());
    wav.extend(samples);
    wav
}

/// Returns when the text was spoken.
fn speak(play: Play) {
    let (done, wait) = channel();
    let sent = SPEAKER.lock().is_ok_and(|speaker| speaker.send(Text { play, done }).is_ok());
    if sent {
        let _ = wait.recv();
    }
}

/// One thread speaks all texts, so two texts never sound at the same time.
fn run_speaker(texts: Receiver<Text>) {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().ok();
    let mut voice = None;
    for Text { play, done } in texts {
        for _ in 0..play.count {
            if stops(play.preview) {
                break;
            }
            log(&play.text);
            if let Err(error) = speak_now(&mut voice, &play) {
                log(&format!("Speech ERROR: {error}"));
                voice = None; // start again with the next text
            }
        }
        let _ = done.send(());
    }
}

fn speak_now(voice: &mut Option<(ISpVoice, String)>, play: &Play) -> windows::core::Result<()> {
    unsafe {
        if voice.as_ref().is_none_or(|(_, name)| *name != play.voice) {
            let new: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_ALL)?; // starts with the default voice of Windows
            let mut name = play.voice.clone();
            if !name.is_empty() && !voices::find_token(&name).is_some_and(|token| new.SetVoice(&token).is_ok()) {
                log(&format!("Voice not found: {name}"));
                name = "?".into(); // look for it again next time
            }
            *voice = Some((new, name));
        }
        let Some((voice, _)) = voice else { return Ok(()) };
        voice.SetOutput(None, true)?; // the default device, it can change while the app runs
        voice.SetRate(rate(play.speed))?;
        voice.SetVolume(part_of(volume(), play.volume) as u16)?;
        voice.Speak(&HSTRING::from(&play.text), (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32, None)?;
        while voice.WaitUntilDone(100).is_ok() && !is_done(voice)? {
            if stops(play.preview) {
                voice.Speak(PCWSTR::null(), SPF_PURGEBEFORESPEAK.0 as u32, None)?; // silence at once
                break;
            }
        }
    }
    Ok(())
}

fn is_done(voice: &ISpVoice) -> windows::core::Result<bool> {
    let mut status = Default::default();
    unsafe { voice.GetStatus(&mut status, std::ptr::null_mut())? };
    Ok(status.dwRunningState & windows::Win32::Media::Speech::SPRS_DONE.0 as u32 != 0)
}

/// Speed of Windows is -10 to 10, 10 = 3 times faster.
fn rate(speed: f64) -> i32 {
    (10.0 * speed.log(3.0)).round().clamp(-10.0, 10.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_only_the_preview() {
        assert!(!stops(0) && stops(1));
        PREVIEW.store(2, Relaxed); // the user clicked on another one
        assert!(!stops(0) && stops(1) && !stops(2));
        MUTED.store(true, Relaxed);
        assert!(stops(0) && stops(2));
        MUTED.store(false, Relaxed);
        stop_preview();
        assert!(stops(2) && !has_preview());
    }

    #[test]
    fn makes_sounds() {
        assert_eq!([rate(1.0), rate(3.0), rate(2.0), rate(50.0), rate(0.01)], [0, 10, 6, 10, -10]);
        let wav = make_sound(1500.0, 0.15, 3, 0.5);
        assert_eq!(wav.len(), 44 + (6615 + 3528) * 2 * 3);
        assert!(make_sound(800.0, 0.25, 1, 0.0)[44..].iter().all(|&byte| byte == 0));
        let loudest = wav[44..].chunks(2).map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]])).max().unwrap();
        assert!((16000..16400).contains(&loudest));
    }

    #[test]
    fn follows_the_volume_of_speech() {
        assert!(loudness(100) == 1.0 && loudness(0) == 0.0 && (loudness(20) - 0.1).abs() < 0.001);
        assert_eq!([part_of(33, 100), part_of(80, 50), part_of(1, 10), part_of(50, 0)], [33, 40, 1, 0]);
    }
}
