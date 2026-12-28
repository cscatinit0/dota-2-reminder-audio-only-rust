//! The game clock and the reminders. A local server gets data from Dota, then the app beeps or speaks.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::rules::{self, ROLES, Rule, Side, Sound};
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
    pub volume: u32,  // percent of the volume of the app
    pub preview: u32, // number of this preview, 0 = reminder of the match
}

/// All times are seconds of the PC since the app started.
pub struct Engine {
    pub hero: String,       // chosen in the window
    pub team: Side,         // chosen in the window, Radiant or Dire
    pub role: String,       // chosen in the window, one of ROLES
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
    heard: f64,                // time of last data
    runs: bool,                // false = paused
    behind_since: Option<f64>, // Dota sends an older clock than ours since this time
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

/// Dota cuts off the decimals: 100 is 100.0 to 100.99, but in the countdown -49 is -49.99 to -49.0, and 0 is -0.99 to 0.99.
fn limits(clock: i64) -> (f64, f64) {
    let clock = clock as f64;
    (if clock > 0.0 { clock } else { clock - 1.0 }, if clock < 0.0 { clock } else { clock + 1.0 })
}

impl Engine {
    pub fn new(folder: PathBuf) -> Engine {
        Engine {
            hero: "default".into(),
            team: Side::Radiant,
            role: ROLES[0].into(),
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
            behind_since: None,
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
            plays.push(Play { sound: None, text, speed: 1.0, count: 1, voice: self.voice.clone(), volume: 100, preview: 0 });
        }
        for rule in self.rules.clone() {
            if clock < rule.start || !rule.is_for(self.team, &self.role) {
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
                volume: rule.volume,
                preview: 0,
            });
            self.fired.push(rule);
        }
        plays
    }

    /// Game clock right now, with parts of a second.
    fn exact_clock(&self, now: f64) -> f64 {
        self.sync_clock + if self.runs { now - self.sync_time } else { 0.0 }
    }

    /// Correct our own clock with the one of Dota. Every message only says between which times the clock is, and the first
    /// one after a new second makes it exact. It comes a bit late, so our clock can be 0.1 seconds ahead of it.
    fn set_clock(&mut self, clock: i64, stopped: bool, now: f64) {
        let (low, high) = limits(clock);
        let mut exact = self.exact_clock(now);
        if self.clock.is_none() || exact < low || exact > high + 1.0 {
            exact = low;
        }
        exact = exact.min(high + 0.1);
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
        // after 11 seconds of silence Dota first sends an old clock: ignore it. If it is still behind after 1 second, it is right
        self.heard = now;
        let behind = self.clock.is_some() && id == self.last_match && !paused && limits(clock).1 + 0.3 < self.exact_clock(now);
        if !behind {
            self.behind_since = None;
        } else if now - *self.behind_since.get_or_insert(now) < 1.0 {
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
            let now = (clock + 1000) as f64 + 0.5;
            let mut plays = engine.count_seconds(now);
            // in the middle of the second, -4.5 comes as -4
            plays.extend(engine.read_data(&data((clock as f64 + 0.5).trunc() as i64, id), now));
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
    fn plays_only_the_rules_of_the_team() {
        let mut engine = engine("team", "a | 00:10 | | | | | | | 40%\nr | 00:10 | | | | | | radiant\nd | 00:10 | | | | | | dire");
        engine.read_data(&data(5, "1"), 0.0);
        let plays = engine.count_seconds(5.5);
        assert_eq!(plays.iter().map(|play| play.volume).collect::<Vec<_>>(), [40, 100]);
        assert_eq!(texts(plays), ["a", "r"]);
        engine.team = Side::Dire; // during the match, the rule can be a bit late
        assert_eq!(texts(engine.count_seconds(6.5)), ["d"]);
        assert!(engine.count_seconds(7.5).is_empty());
    }

    #[test]
    fn plays_only_the_rules_of_the_role() {
        let text = "a | 00:10\nh | 00:10 | | | | | | | | hard support\nm | 00:10 | | | | | | | | mid lane\n";
        let mut engine = engine("role", &format!("{text}d | 00:10 | | | | | | dire | | mid lane"));
        engine.read_data(&data(5, "1"), 0.0);
        assert_eq!(texts(engine.count_seconds(5.5)), ["a", "h"]);
        engine.role = "mid lane".into();
        assert_eq!(texts(engine.count_seconds(6.5)), ["m"]);
        engine.team = Side::Dire; // a rule with both needs both
        assert_eq!(texts(engine.count_seconds(7.5)), ["d"]);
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

    /// Largest error of our clock from 2 seconds after the start, if Dota sends every `step` seconds and the first message
    /// comes `late` seconds after the clock changed.
    fn worst_error(step: f64, late: f64, ahead: f64) -> f64 {
        let mut engine = engine("sync", "a | 90:00");
        let mut worst: f64 = 0.0;
        for i in 0..400 {
            let time = late + f64::from(i) * step; // game clock is 100 + time
            engine.read_data(&data(100 + time.floor() as i64, "1"), time);
            if i == 0 {
                engine.sync_clock += ahead;
            }
            if time > 2.0 {
                worst = worst.max((engine.exact_clock(time) - 100.0 - time).abs());
            }
        }
        worst
    }

    #[test]
    fn clock_is_exact_soon() {
        // too far ahead is less exact: 0.1 seconds and the time between two messages
        for (step, late, ahead) in [(0.167, 0.5, 0.0), (0.167, 0.9, 0.0), (0.167, 0.0, 0.5)] {
            let worst = worst_error(step, late, ahead);
            assert!(worst < 0.1 + step + 0.01, "{step} {late} {ahead}: {worst}");
        }
    }

    #[test]
    fn countdown_is_exact() {
        let mut engine = engine("countdown", "a | -00:03");
        let mut said = vec![];
        for i in 0..200 {
            let time = -9.95 + f64::from(i) * 0.105; // of the game
            let plays = engine.read_data(&data(time.trunc() as i64, "1"), time + 100.0);
            said.extend(texts(plays).into_iter().map(|text| (time.floor() as i64, text)));
            if time > -8.0 {
                let error = engine.exact_clock(time + 100.0) - time;
                assert!(error.abs() < 0.12, "{time:.2}: {error:.2}");
            }
        }
        let right = [(-10, "default reminders ready."), (-3, "a"), (0, "Clock is 0 seconds.")];
        assert_eq!(said, right.map(|(clock, text)| (clock, text.to_string())));
    }
}
