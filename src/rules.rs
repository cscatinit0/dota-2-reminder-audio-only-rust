//! Reads the lines of a reminder file.
use crate::voices;

/// Value of `end` if the reminder never ends.
pub const NEVER: i64 = i64::MAX;
/// Column names in the order of the file.
pub const COLUMNS: [&str; 10] =
    ["reminder", "start", "end", "interval", "reading speed", "count", "TTS", "side", "volume", "role"];
/// Roles of the player. A rule can also be for all of them: common, or empty.
pub const ROLES: [&str; 5] = ["hard support", "support", "mid lane", "safe lane", "off lane"];

pub type Cells = [String; 10];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sound {
    Beep,
    Ping,
}

/// Team that a rule is for. The team of the player is Radiant or Dire.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Common,
    Radiant,
    Dire,
}

impl Side {
    /// Empty = Common. None = wrong text.
    pub fn read(text: &str) -> Option<Side> {
        match text.trim().to_lowercase().as_str() {
            "" | "common" => Some(Side::Common),
            "radiant" => Some(Side::Radiant),
            "dire" => Some(Side::Dire),
            _ => None,
        }
    }
}

/// One reminder line.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub sound: Option<Sound>, // None = speak the text
    pub text: String,
    pub start: i64,
    pub end: i64,
    pub interval: i64, // 0 = once
    pub speed: f64,
    pub count: u32,    // play this many times in a row
    pub voice: String, // empty = voice of the TTS line
    pub side: Side,
    pub volume: u32,        // percent of the volume of the app, 0 to 100
    pub role: &'static str, // one of ROLES, empty = common
}

impl Rule {
    /// None = bad line.
    pub fn read(line: &str) -> Option<Rule> {
        if !line.contains('|') {
            return None;
        }
        let [text, start, end, interval, speed, count, voice, side, volume, role] = split_row(line);
        if text.is_empty() {
            return None;
        }
        let sound = match text.strip_prefix('[').and_then(|text| text.strip_suffix(']')) {
            None | Some("") => None,
            Some(name) => Some(match name.to_lowercase().as_str() {
                "beep" => Sound::Beep,
                "ping" => Sound::Ping,
                _ => return None,
            }),
        };
        let speed = speed.to_lowercase();
        let speed = speed.trim_matches(['x', ' ']);
        let rule = Rule {
            sound,
            text,
            start: if start.is_empty() { 0 } else { read_time(&start)? },
            end: if end.is_empty() || end == "inf" { NEVER } else { read_time(&end)? },
            interval: if interval.is_empty() { 0 } else { read_time(&interval)? },
            speed: if speed.is_empty() { 1.0 } else { speed.parse().ok()? },
            count: if count.is_empty() { 1 } else { count.parse().ok()? },
            voice: voices::read_voice(&voice)?,
            side: Side::read(&side)?,
            volume: if volume.is_empty() { 100 } else { read_percent(&volume)? },
            role: read_role(&role)?,
        };
        let good = rule.interval >= 0 && rule.speed > 0.0 && rule.speed < 100.0 && (1..=20).contains(&rule.count);
        good.then_some(rule)
    }

    /// True if this rule plays for a player of this team with this role.
    pub fn is_for(&self, team: Side, role: &str) -> bool {
        (self.side == Side::Common || self.side == team) && (self.role.is_empty() || self.role == role)
    }

    /// True if this rule will not play again in this match.
    pub fn is_ended(&self, clock: Option<i64>) -> bool {
        let Some(clock) = clock.filter(|&clock| clock >= self.start) else { return false };
        if self.interval == 0 {
            return clock > self.start; // only once
        }
        let times = (clock - self.start) / self.interval + 1;
        clock > self.end || self.start + times * self.interval > self.end
    }
}

/// "02:30" -> 150
pub fn read_time(text: &str) -> Option<i64> {
    let (minutes, seconds) = text.trim_start_matches('-').split_once(':')?;
    let total = i64::from(minutes.trim().parse::<u32>().ok()?) * 60 + i64::from(seconds.trim().parse::<u32>().ok()?);
    Some(if text.starts_with('-') { -total } else { total })
}

/// Empty = common. None = wrong text.
pub fn read_role(text: &str) -> Option<&'static str> {
    let name = text.trim().to_lowercase();
    if name.is_empty() || name == "common" {
        return Some("");
    }
    ROLES.into_iter().find(|&role| role == name)
}

/// "50%" or "50" -> 50. None = not 0 to 100.
pub fn read_percent(text: &str) -> Option<u32> {
    let number = text.strip_suffix('%').unwrap_or(text).trim();
    if !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None; // parse knows more, like "+5"
    }
    number.parse().ok().filter(|&number| number <= 100)
}

/// How the table and the file show a volume: "50" -> "50%", and 100 is empty. Wrong text stays.
pub fn clean_percent(text: &str) -> String {
    match read_percent(text) {
        None => text.to_string(),
        Some(100) => String::new(),
        Some(number) => format!("{number}%"),
    }
}

/// Cells of a table line. Missing cells are empty, and so are side and role "common" and the volume "100%".
pub fn split_row(line: &str) -> Cells {
    let mut cells = line.split('|').map(|cell| cell.trim().to_string());
    let mut row: Cells = std::array::from_fn(|_| cells.next().unwrap_or_default());
    row[0] = row[0].trim_matches(['"', '\u{201c}', '\u{201d}']).to_string(); // old files have quotes
    for i in [7, 9] {
        if row[i].eq_ignore_ascii_case("common") {
            row[i].clear();
        }
    }
    row[8] = clean_percent(&row[8]);
    row
}

/// The line with the column names.
pub fn is_header(line: &str) -> bool {
    let mut cells = line.split('|').map(str::trim_end);
    cells.next() == Some("reminder") && cells.next().map(str::trim_start) == Some("start") && cells.next().is_some()
}

/// "TTS: 1" -> "1"
pub fn read_tts(line: &str) -> Option<&str> {
    let start = line.get(..4)?;
    (start.eq_ignore_ascii_case("TTS:") && !line.contains('|')).then(|| line[4..].trim())
}

/// Empty lines instead of comment blocks, so line numbers stay the same.
pub fn strip_comments(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        let Some(size) = rest[start + 2..].find("*/") else { break };
        let end = start + 2 + size + 2;
        result.push_str(&rest[..start]);
        result.extend(rest[start..end].chars().filter(|&char| char == '\n'));
        rest = &rest[end..];
    }
    result + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times() {
        assert_eq!(read_time("02:30"), Some(150));
        assert_eq!(read_time("001:48"), Some(108));
        assert_eq!(read_time("-01:00"), Some(-60));
        for bad in ["", "5", "a:b", "1:2:3", ":"] {
            assert_eq!(read_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn reads_rules() {
        let rule = Rule::read("\u{201c}ping runes\u{201d} | | | 02:00 | X2").unwrap();
        assert_eq!((rule.text.as_str(), rule.sound), ("ping runes", None));
        assert_eq!((rule.start, rule.end, rule.interval, rule.speed, rule.count), (0, NEVER, 120, 2.0, 1));
        assert_eq!(Rule::read("[PING] | 01:00 | 05:00 | | | 3 | |").unwrap().sound, Some(Sound::Ping));
        for bad in [
            "text",
            " | 00:00",
            "[boop] | 00:00",
            "a | 5",
            "a | | | -1:00",
            "a | | | | x0",
            "a | | | | nan",
            "a | | | | x100",
            "a | | | | | 0",
            "a | | | | | 21",
            "a | | | | | | 999999",
            "a | | | | | | | top",
            "a | | | | | | | | 101",
            "a | | | | | | | | x%",
            "a | | | | | | | | | jungle",
        ] {
            assert_eq!(Rule::read(bad), None, "{bad}");
        }
    }

    #[test]
    fn reads_side_and_volume() {
        let dire = Rule::read("a | | | | | | | Dire |").unwrap();
        assert!(dire.side == Side::Dire && dire.is_for(Side::Dire, "support") && !dire.is_for(Side::Radiant, "support"));
        let common = Rule::read("a | 00:10").unwrap();
        assert!(common.is_for(Side::Radiant, "support") && common.is_for(Side::Dire, "mid lane"));
        assert!(common.volume == 100 && common.role.is_empty());
        assert_eq!(Rule::read("a | | | | | | | | 50 |").unwrap().volume, 50);
        assert_eq!(split_row("a | | | | | | | Common |")[7], "");
        assert_eq!(split_row("a | | | | | | | | 50")[8], "50%");
        assert_eq!(split_row("a | | | | | | | | 100 %")[8], "");
    }

    #[test]
    fn reads_role() {
        let mid = Rule::read("a | | | | | | | dire | | Mid Lane |").unwrap();
        assert!(mid.role == "mid lane" && mid.is_for(Side::Dire, "mid lane"));
        assert!(!mid.is_for(Side::Dire, "support") && !mid.is_for(Side::Radiant, "mid lane"));
        assert_eq!(split_row("a | | | | | | | | | COMMON |")[9], "");
        assert_eq!(split_row("a||||||||5|mid lane")[8..], ["5%", "mid lane"]);
    }

    #[test]
    fn knows_ended_rules() {
        let rule = Rule::read("a | 01:00 | 05:00 | 02:00").unwrap();
        assert!(!rule.is_ended(None) && !rule.is_ended(Some(0)) && !rule.is_ended(Some(299)));
        assert!(rule.is_ended(Some(300)));
        let once = Rule::read("a | 01:00").unwrap();
        assert!(!once.is_ended(Some(60)) && once.is_ended(Some(61)));
    }

    #[test]
    fn finds_other_lines() {
        assert!(is_header("reminder   | start | end") && !is_header("reminder | 00:00 |") && !is_header("reminder | start"));
        assert_eq!(read_tts("tts:  4 "), Some("4"));
        assert_eq!(read_tts("TTS: a | b"), None);
        assert_eq!(read_tts("äöü"), None);
        assert_eq!(strip_comments("a /* b\nc */ d\n/* open"), "a \n d\n/* open");
    }
}
