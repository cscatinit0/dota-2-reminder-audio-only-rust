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

const BEEP_VOLUME: f64 = 0.5; // 0 to 1, at volume 100
const RATE: u32 = 44100;

pub static MUTED: AtomicBool = AtomicBool::new(false);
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

/// Play in the background, one after another, first one first.
pub fn play_all(plays: Vec<Play>) {
    if plays.is_empty() {
        return;
    }
    thread::spawn(move || {
        for play in plays {
            match play.sound {
                Some(sound) => play_sound(sound, play.count),
                None => speak(play),
            }
        }
    });
}

pub fn beep() {
    thread::spawn(|| play_sound(Sound::Beep, 1));
}

fn play_sound(sound: Sound, count: u32) {
    let _one = ONE_SOUND.lock();
    for i in 0..count {
        if MUTED.load(Relaxed) {
            return;
        }
        if i > 0 {
            thread::sleep(Duration::from_millis(200));
        }
        let wav = match sound {
            Sound::Beep => make_sound(800.0, 0.25, 1, volume()),
            Sound::Ping => make_sound(1500.0, 0.15, 3, volume()),
        };
        // without SND_ASYNC it returns after the sound, so the data lives long enough
        if !unsafe { PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_NODEFAULT) }.as_bool() {
            log("Sound ERROR");
        }
    }
}

/// A small wav sound in memory: count beeps with short pauses.
fn make_sound(tone: f64, seconds: f64, count: usize, volume: u32) -> Vec<u8> {
    let loud = BEEP_VOLUME * f64::from(volume) / 100.0 * 32767.0;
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
            if MUTED.load(Relaxed) {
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
        voice.SetVolume(volume() as u16)?;
        voice.Speak(&HSTRING::from(&play.text), (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32, None)?;
        while voice.WaitUntilDone(100).is_ok() && !is_done(voice)? {
            if MUTED.load(Relaxed) {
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
    fn makes_sounds() {
        assert_eq!([rate(1.0), rate(3.0), rate(2.0), rate(50.0), rate(0.01)], [0, 10, 6, 10, -10]);
        let wav = make_sound(1500.0, 0.15, 3, 100);
        assert_eq!(wav.len(), 44 + (6615 + 3528) * 2 * 3);
        assert!(make_sound(800.0, 0.25, 1, 0)[44..].iter().all(|&byte| byte == 0));
    }
}
