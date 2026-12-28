//! The game clock and the reminders. A local server gets data from Dota, then the app beeps or speaks.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::rules::{self, Rule, Sound};
use crate::{log, root, sound, voices};

const PORT: u16 = 44444;
const LOST: f64 = 15.0; // seconds without data from Dota until the match counts as over. Dota can be silent for 12 seconds
const LOST_PAUSED: f64 = 45.0; // the same while paused: with an old .cfg Dota sends only every 30 seconds then
const MAX_BODY: u64 = 1 << 20; // Dota sends less than 1 KB

/// File on disk and its last change.
pub type FileTime = (PathBuf, Option<SystemTime>);

/// Something to play now.
#[derive(Clone, Debug, PartialEq)]
pub struct Play {
    pub sound: Option<Sound>,
    pub text: String,
    pub speed: f64,
    pub count: u32,
    pub voice: String,
}

/// All times are seconds of the PC since the app started.
pub struct Engine {
    pub hero: String,       // chosen in the window
    pub clock: Option<i64>, // None = no match
    pub day: Option<bool>,
    pub fired: Vec<Rule>, // rules that just played, the window takes them out and lets them glow
    folder: PathBuf,
    rules: Vec<Rule>, // of the loaded file
    voice: String,    // of the TTS line
    file: Option<FileTime>,
    said: Vec<(Option<Rule>, i64)>, // what was played, None = "Clock is 0 seconds."
    last_clock: i64,
    last_match: String,
    // exact clock at a PC time
    sync_clock: f64,
    sync_time: f64,
    heard: f64, // time of last data
    runs: bool, // false = paused
    old: bool,  // last data was too old
}

static ENGINE: LazyLock<Mutex<Engine>> = LazyLock::new(|| Mutex::new(Engine::new(root().join("reminders"))));
static NEW_DATA: Condvar = Condvar::new();
static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

pub fn lock() -> MutexGuard<'static, Engine> {
    ENGINE.lock().unwrap()
}

pub fn now() -> f64 {
    STARTED.elapsed().as_secs_f64()
}

/// File of this hero, or default.txt.
pub fn find_file(folder: &Path, hero: &str) -> FileTime {
    let changed = |path: &Path| path.metadata().and_then(|data| data.modified()).ok();
    let path = folder.join(format!("{hero}.txt"));
    if let Some(time) = changed(&path) {
        return (path, Some(time));
    }
    let path = folder.join("default.txt");
    let time = changed(&path);
    (path, time)
}

impl Engine {
    pub fn new(folder: PathBuf) -> Engine {
        Engine {
            hero: "default".into(),
            clock: None,
            day: None,
            fired: vec![],
            folder,
            rules: vec![],
            voice: String::new(),
            file: None,
            said: vec![],
            last_clock: 0,
            last_match: "0".into(),
            sync_clock: 0.0,
            sync_time: 0.0,
            heard: 0.0,
            runs: false,
            old: false,
        }
    }

    /// Read the file again with the next data from Dota.
    pub fn forget_file(&mut self) {
        self.file = None;
    }

    /// Load the file of the hero, or default.txt. Return text to speak, and if all is right.
    fn load(&mut self) -> (String, bool) {
        let file = find_file(&self.folder, &self.hero);
        let path = file.0.clone();
        self.file = Some(file);
        self.rules.clear();
        self.voice.clear();
        let Ok(data) = std::fs::read(&path) else { return ("No reminder file.".into(), false) };
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        if name != self.hero {
            log(&format!("No {}.txt, using default.txt", self.hero));
        }
        let text = String::from_utf8_lossy(&data);
        let mut good = true;
        for line in rules::strip_comments(text.trim_start_matches('\u{feff}')).lines().map(str::trim) {
            if line.is_empty() || line.starts_with("//") || rules::is_header(line) {
                continue;
            }
            let read = match rules::read_tts(line) {
                Some(voice) => voices::read_voice(voice).map(|voice| self.voice = voice),
                None => Rule::read(line).map(|rule| self.rules.push(rule)),
            };
            if read.is_none() {
                log(&format!("BAD LINE: {line}"));
                good = false;
            }
        }
        log(&format!("Loaded {name}.txt: {} reminders", self.rules.len()));
        (format!("{name} reminders {}", if good { "ready." } else { "have a bad line." }), good)
    }

    /// True once, in the 5 seconds after `time`.
    fn is_due(&mut self, rule: Option<&Rule>, time: i64, clock: i64) -> bool {
        if !(time..time + 5).contains(&clock) || self.said.iter().any(|(said, at)| *at == time && said.as_ref() == rule) {
            return false;
        }
        self.said.push((rule.cloned(), time));
        true
    }

    /// What to play now, in the order of the file.
    fn play_due(&mut self, clock: i64, mut text: String) -> Vec<Play> {
        if self.is_due(None, 0, clock) {
            // read the real clock at game start, to confirm sync
            text = format!("{text} Clock is {clock} seconds.").trim().to_string();
        }
        let mut plays = vec![];
        if !text.is_empty() {
            plays.push(Play { sound: None, text, speed: 1.0, count: 1, voice: self.voice.clone() });
        }
        for rule in self.rules.clone() {
            if clock < rule.start {
                continue;
            }
            let number = if rule.interval > 0 { (clock - rule.start) / rule.interval } else { 0 };
            let due = rule.start + number * rule.interval;
            if due > rule.end || !self.is_due(Some(&rule), due, clock) {
                continue;
            }
            if rule.sound.is_some() && clock - due > 2 {
                continue; // late beep is wrong beep
            }
            let voice = if rule.voice.is_empty() { &self.voice } else { &rule.voice };
            plays.push(Play {
                sound: rule.sound,
                text: rule.text.clone(),
                speed: rule.speed,
                count: rule.count,
                voice: voice.clone(),
            });
            self.fired.push(rule);
        }
        plays
    }

    /// Game clock right now, with parts of a second.
    fn exact_clock(&self, now: f64) -> f64 {
        self.sync_clock + if self.runs { now - self.sync_time } else { 0.0 }
    }

    /// Correct our own clock with the one of Dota. 100 from Dota means 100.0 to 100.99, and it comes a bit late.
    fn set_clock(&mut self, clock: i64, stopped: bool, now: f64) {
        let mut exact = self.exact_clock(now);
        let clock = clock as f64;
        if stopped || self.clock.is_none() || exact < clock || exact >= clock + 1.3 {
            exact = clock;
        }
        self.sync_clock = exact;
        self.sync_time = now;
        self.runs = !stopped;
    }

    /// Seconds until the game clock changes, or None if it does not run.
    pub fn next_second(&self, now: f64) -> Option<f64> {
        (self.clock.is_some() && self.runs).then(|| 1.0 - self.exact_clock(now).rem_euclid(1.0))
    }

    /// Dota sometimes sends nothing for more than 10 seconds. So count the seconds here, Dota only corrects them.
    fn count_seconds(&mut self, now: f64) -> Vec<Play> {
        let Some(old) = self.clock else { return vec![] };
        if now - self.heard > if self.runs { LOST } else { LOST_PAUSED } {
            self.clock = None; // disconnected, or Dota was closed
            self.day = None;
            return vec![];
        }
        let clock = self.exact_clock(now).floor() as i64;
        if clock == old {
            return vec![];
        }
        self.clock = Some(clock);
        self.play_due(clock, String::new())
    }

    /// One message of Dota.
    fn read_data(&mut self, data: &Value, now: f64) -> Vec<Play> {
        let game = &data["map"];
        // pre game = 90 seconds before 0:00
        if !matches!(game["game_state"].as_str(), Some("DOTA_GAMERULES_STATE_PRE_GAME" | "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS"))
        {
            self.clock = None;
            self.day = None;
            return vec![];
        }
        let clock = game["clock_time"].as_i64().unwrap_or(0);
        let paused = game["paused"].as_bool().unwrap_or(false);
        let id = match &game["matchid"] {
            Value::String(id) if !id.is_empty() => id.clone(),
            Value::Number(id) => id.to_string(),
            _ => "0".into(),
        };
        // after 11 seconds of silence Dota first sends an old clock: ignore it. If the next one is behind too, it is right
        self.heard = now;
        let behind = self.clock.is_some() && id == self.last_match && !paused && (clock as f64) < self.exact_clock(now) - 1.3;
        self.old = behind && !self.old;
        if self.old {
            return vec![];
        }
        // Dota repeats the same clock: it does not run
        let stopped = paused || clock == self.last_clock && (behind || !self.runs);
        // same id after disconnect: keep everything. Bot and demo games have match id 0: new match = clock went back
        if id != self.last_match || id == "0" && clock < self.last_clock - 5 {
            self.said.clear();
        }
        self.last_match = id;
        self.last_clock = clock;
        let mut text = String::new();
        if self.clock.is_none() {
            text = self.load().0; // match start
        } else if self.file.as_ref() != Some(&find_file(&self.folder, &self.hero)) {
            // other hero or edited file: load again, speak only if something is wrong
            let (say, good) = self.load();
            if !good {
                text = say;
            }
        }
        self.set_clock(clock, stopped, now);
        let clock = self.exact_clock(now).floor() as i64;
        self.clock = Some(clock);
        // Dota says if it is day. Do not count minutes: Night Stalker and other heroes change day and night
        self.day = game["daytime"].as_bool().map(|day| day && !game["nightstalker_night"].as_bool().unwrap_or(false));
        self.play_due(clock, text)
    }
}

fn run_clock() {
    let mut engine = lock();
    loop {
        // paused: look every 5 seconds, no match: sleep
        let wait = engine.next_second(now()).or(engine.clock.map(|_| 5.0));
        engine = match wait {
            Some(seconds) => NEW_DATA.wait_timeout(engine, Duration::from_secs_f64(seconds)).unwrap().0,
            None => NEW_DATA.wait(engine).unwrap(),
        };
        sound::play_all(engine.count_seconds(now()));
    }
}

/// Read one POST of Dota. Answer first, then do the work.
fn read_request(stream: TcpStream) -> std::io::Result<Vec<u8>> {
    let limit = Some(Duration::from_secs(5)); // a broken program can not block Dota
    stream.set_read_timeout(limit)?;
    stream.set_write_timeout(limit)?;
    let mut reader = BufReader::new(stream).take(MAX_BODY);
    let mut size = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim().split_once(':') else {
            if line.trim().is_empty() {
                break; // the headers end with an empty line
            }
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            size = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![];
    reader.by_ref().take(size).read_to_end(&mut body)?;
    reader.into_inner().get_mut().write_all(b"HTTP/1.0 200 OK\r\n\r\n")?;
    Ok(body)
}

fn serve(listener: TcpListener) {
    for stream in listener.incoming().flatten() {
        let Ok(body) = read_request(stream) else { continue };
        let Ok(data) = serde_json::from_slice(&body) else { continue };
        let plays = lock().read_data(&data, now());
        sound::play_all(plays);
        NEW_DATA.notify_all();
    }
}

/// Listen to Dota in the background. Return false if the port is used.
pub fn start_server() -> bool {
    // another port is only for tests, Dota uses the one of the .cfg
    let port = std::env::var("REMINDER_PORT").ok().and_then(|port| port.parse().ok()).unwrap_or(PORT);
    let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else { return false }; // it runs already
    log("Sound test: you should hear 1 beep");
    sound::beep();
    log("Waiting for match...");
    thread::spawn(run_clock);
    thread::spawn(move || serve(listener));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn engine(name: &str, text: &str) -> Engine {
        let folder = std::env::temp_dir().join(format!("reminder_test_{}_{name}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("default.txt"), text).unwrap();
        Engine::new(folder)
    }

    fn data(clock: i64, id: &str) -> Value {
        json!({"map": {"clock_time": clock, "matchid": id, "game_state": "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS", "daytime": true}})
    }

    fn texts(plays: Vec<Play>) -> Vec<String> {
        plays.into_iter().map(|play| play.text).collect()
    }

    /// Text and game time of everything that plays while Dota sends data every second.
    fn play_match(engine: &mut Engine, from: i64, to: i64, id: &str) -> Vec<(i64, String)> {
        let mut all = vec![];
        for clock in from..=to {
            let now = (clock + 1000) as f64;
            let mut plays = engine.count_seconds(now);
            plays.extend(engine.read_data(&data(clock, id), now));
            all.extend(texts(plays).into_iter().map(|text| (clock, text)));
        }
        all
    }

    #[test]
    fn plays_a_match() {
        let mut engine = engine(
            "match",
            "/* x\n*/\nreminder | start | end |\n[beep] | 00:00 | 01:00 | 00:30\n//off | 00:00 | | | | | |\nonce | -00:05\nb | 00:30",
        );
        let expected = [
            (-10, "default reminders ready."),
            (-5, "once"),
            (0, "Clock is 0 seconds."),
            (0, "[beep]"),
            (30, "[beep]"),
            (30, "b"),
            (60, "[beep]"),
        ];
        let got = play_match(&mut engine, -10, 200, "7");
        assert_eq!(got.iter().map(|(clock, text)| (*clock, text.as_str())).collect::<Vec<_>>(), expected);
        assert_eq!(engine.fired.len(), 5);
        assert_eq!(engine.day, Some(true));
        // disconnect with the same id plays nothing again, another id does
        engine.clock = None;
        assert_eq!(play_match(&mut engine, 30, 32, "7").len(), 1);
        assert_eq!(play_match(&mut engine, 30, 32, "8").len(), 2);
    }

    #[test]
    fn counts_alone_and_ignores_one_old_clock() {
        let mut engine = engine("silent", "a | 01:45");
        engine.read_data(&data(100, "1"), 0.0);
        assert_eq!(texts(engine.count_seconds(5.01)), ["a"]);
        engine.count_seconds(11.0);
        engine.read_data(&data(100, "1"), 11.5); // old
        assert_eq!(engine.clock, Some(111));
        engine.read_data(&data(112, "1"), 12.2);
        assert_eq!((engine.clock, engine.runs), (Some(112), true));
        engine.read_data(&data(50, "1"), 13.0);
        engine.read_data(&data(51, "1"), 14.0); // behind again: it is right
        assert_eq!(engine.clock, Some(51));
        engine.count_seconds(30.0);
        assert_eq!(engine.clock, None);
    }

    #[test]
    fn stops_while_paused() {
        let mut engine = engine("paused", "a | 05:00");
        engine.read_data(&data(10, "1"), 0.0);
        let mut paused = data(10, "1");
        paused["map"]["paused"] = json!(true);
        engine.read_data(&paused, 0.5);
        assert_eq!(engine.next_second(5.0), None);
        engine.count_seconds(40.0);
        assert_eq!(engine.clock, Some(10));
        engine.count_seconds(46.0);
        assert_eq!(engine.clock, None);
    }

    #[test]
    fn late_speech_plays_but_late_beep_does_not() {
        let mut engine = engine("late", "[beep] | 01:00\na | 01:00\nb | 00:55");
        assert_eq!(texts(engine.read_data(&data(63, "0"), 0.0)), ["default reminders ready.", "a"]);
        // bot game: clock went back = new match
        engine.clock = None;
        assert_eq!(texts(engine.read_data(&data(55, "0"), 9.0)), ["default reminders ready.", "b"]);
    }

    #[test]
    fn says_what_is_wrong() {
        let mut engine = engine("bad", "a | x");
        assert_eq!(texts(engine.read_data(&data(63, "0"), 0.0)), ["default reminders have a bad line."]);
        engine.folder.push("nothing");
        assert_eq!(texts(engine.read_data(&data(64, "0"), 1.0)), ["No reminder file."]);
        assert!(engine.read_data(&json!({}), 2.0).is_empty() && engine.clock.is_none());
    }
}
