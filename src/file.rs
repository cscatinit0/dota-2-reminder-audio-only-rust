//! Edits the lines of one reminder file. Comments and other lines stay as they are.
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use crate::rules::{Cells, is_header, read_tts, split_row, strip_comments};

/// For files without a header line.
const HEADER_LINE: &str = "reminder | start | end | interval | reading speed | count | TTS |";

pub struct ReminderFile {
    path: PathBuf,
    newline: &'static str,
    pub lines: Vec<String>,
    pub rows: BTreeMap<usize, Cells>, // line number -> cells
    pub disabled: BTreeSet<usize>,    // line numbers of rows with // in front
    header: Option<usize>,
    tts: Option<usize>,
}

impl ReminderFile {
    /// `source` is default.txt if this hero has no file yet.
    pub fn open(path: PathBuf, source: &Path) -> io::Result<ReminderFile> {
        let text = std::fs::read_to_string(source)?;
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let lines = text.trim_start_matches('\u{feff}').lines().map(String::from).collect();
        let mut file =
            ReminderFile { path, newline, lines, rows: BTreeMap::new(), disabled: BTreeSet::new(), header: None, tts: None };
        file.read_rows();
        Ok(file)
    }

    pub fn read_rows(&mut self) {
        self.rows.clear();
        self.disabled.clear();
        self.header = None;
        self.tts = None;
        for (number, line) in strip_comments(&self.lines.join("\n")).split('\n').enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(line) = line.strip_prefix("//") {
                // a comment, or a disabled row if it has all the cells
                if line.matches('|').count() >= 6 && !is_header(line.trim()) {
                    self.rows.insert(number, split_row(line));
                    self.disabled.insert(number);
                }
            } else if is_header(line) {
                self.header = Some(number);
            } else if read_tts(line).is_some() {
                self.tts = Some(number);
            } else {
                self.rows.insert(number, split_row(line));
            }
        }
    }

    pub fn voice(&self) -> &str {
        self.tts.and_then(|number| read_tts(self.lines[number].trim())).unwrap_or("")
    }

    pub fn set_voice(&mut self, voice: &str) {
        let line = format!("TTS: {voice}");
        match self.tts {
            Some(number) => self.lines[number] = line,
            None => {
                let place = self.header.or(self.rows.keys().next().copied()).unwrap_or(self.lines.len());
                self.lines.insert(place, line);
            }
        }
        self.read_rows();
    }

    /// Text of one row. Same column widths as the header line. Side, volume and role are only there if the row or the
    /// header line has them, so older files stay as they are.
    fn make_line(&self, cells: &Cells) -> String {
        let header = self.header.map_or(HEADER_LINE, |number| &self.lines[number]);
        let count = header.matches('|').count().clamp(used_cells(cells), cells.len());
        let mut widths = header.split('|').map(|cell| cell.chars().count());
        let mut line = String::new();
        for (i, cell) in cells.iter().take(count).enumerate() {
            let space = if i > 0 { " " } else { "" };
            let width = widths.next().unwrap_or(0).saturating_sub(1);
            line += &format!("{:<width$} |", format!("{space}{cell}"));
        }
        line
    }

    /// Older files have no side, volume and role: write the names of these columns in the header line.
    fn name_columns(&mut self, wanted: usize) {
        let Some(line) = self.header.map(|number| &mut self.lines[number]) else { return };
        let mut count = line.matches('|').count();
        if !line.trim_end().ends_with('|') || !(7..wanted).contains(&count) {
            return;
        }
        line.truncate(line.trim_end().len());
        if count == 7 {
            line.push_str(" side    |");
            count = 8;
        }
        if count == 8 && wanted > 8 {
            line.push_str(" volume |");
            count = 9;
        }
        if count == 9 && wanted > 9 {
            line.push_str(" role         |");
        }
    }

    /// Line number below the last row.
    pub fn end(&self) -> usize {
        self.rows.keys().next_back().copied().max(self.header).map_or(self.lines.len(), |number| number + 1)
    }

    /// New row without text at this line. It is disabled, the app can not play it.
    pub fn add(&mut self, number: usize) {
        let cells = ["", "00:00", "inf", "", "", "", "", "", "", ""].map(String::from);
        self.lines.insert(number, format!("//{}", self.make_line(&cells)));
        self.read_rows();
    }

    /// A row without text is always disabled. It turns on when it gets its text.
    pub fn edit(&mut self, number: usize, cells: &Cells) {
        self.name_columns(used_cells(cells));
        let had_text = !self.rows[&number][0].is_empty();
        let off = cells[0].is_empty() || self.disabled.contains(&number) && had_text;
        self.lines[number] = format!("{}{}", if off { "//" } else { "" }, self.make_line(cells));
        self.read_rows();
    }

    /// Put a row in front of another line.
    pub fn shift(&mut self, number: usize, place: usize) {
        let line = self.lines.remove(number);
        self.lines.insert(place - usize::from(place > number), line);
        self.read_rows();
    }

    /// Disabled row = comment, the app skips it.
    pub fn toggle(&mut self, numbers: &[usize]) {
        for number in numbers {
            let mut line = self.lines[*number].trim().to_string();
            if line.matches('|').count() < 6 {
                line = self.make_line(&self.rows[number]); // a short row needs all cells, or it looks like a comment
            }
            self.lines[*number] = match line.strip_prefix("//") {
                Some(row) if self.disabled.contains(number) => row.trim_start().to_string(),
                _ => format!("//{line}"),
            };
        }
        self.read_rows();
    }

    /// All rules on. If they are all on already: all off. Rows without text stay off.
    pub fn toggle_all(&mut self) {
        let mut rows: Vec<usize> = self.disabled.iter().copied().filter(|number| !self.rows[number][0].is_empty()).collect();
        if rows.is_empty() {
            rows = self.rows.keys().copied().filter(|number| !self.disabled.contains(number)).collect();
        }
        self.toggle(&rows);
    }

    pub fn duplicate(&mut self, number: usize) {
        self.lines.insert(number + 1, self.lines[number].clone());
        self.read_rows();
    }

    pub fn delete(&mut self, number: usize) {
        self.lines.remove(number);
        self.read_rows();
    }

    /// Write a new file, then swap. So the app never reads half a file.
    pub fn save(&self) -> io::Result<()> {
        let temp = self.path.with_extension("tmp");
        std::fs::write(&temp, self.lines.join(self.newline) + self.newline)?;
        std::fs::rename(temp, &self.path)
    }
}

/// The first 7 cells are always there, side, volume and role only if they or a later one are not empty.
fn used_cells(cells: &Cells) -> usize {
    if !cells[9].is_empty() {
        10
    } else if !cells[8].is_empty() {
        9
    } else if !cells[7].is_empty() {
        8
    } else {
        7
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "// note\r\n/* a\r\nb | c */\r\n\r\nreminder | start | end   | interval | reading speed | count | voice |\r\n[beep]   | 00:00 | inf\r\n//off    | 00:10 | inf   |          |               |       |       |\r\nlast     | 00:20 | inf   |          |               |       |       |\r\n";

    fn file(name: &str) -> ReminderFile {
        let path = std::env::temp_dir().join(format!("reminder_file_{}_{name}.txt", std::process::id()));
        std::fs::write(&path, TEXT).unwrap();
        ReminderFile::open(path.clone(), &path).unwrap()
    }

    #[test]
    fn keeps_other_lines() {
        let file = file("keep");
        assert_eq!(file.rows.keys().copied().collect::<Vec<_>>(), [5, 6, 7]);
        assert_eq!(file.disabled.iter().copied().collect::<Vec<_>>(), [6]);
        file.save().unwrap();
        assert_eq!(std::fs::read_to_string(&file.path).unwrap(), TEXT);
        std::fs::remove_file(&file.path).unwrap();
    }

    fn edit_cell(file: &mut ReminderFile, number: usize, column: usize, text: &str) {
        let mut cells = file.rows[&number].clone();
        cells[column] = text.into();
        file.edit(number, &cells);
    }

    #[test]
    fn adds_a_side_column_to_old_files() {
        let mut file = file("side");
        std::fs::remove_file(&file.path).unwrap();
        edit_cell(&mut file, 7, 7, "dire");
        assert_eq!(file.lines[4], "reminder | start | end   | interval | reading speed | count | voice | side    |");
        assert_eq!(file.lines[7], "last     | 00:20 | inf   |          |               |       |       | dire    |");
        assert_eq!(file.lines[5], "[beep]   | 00:00 | inf");
        file.toggle(&[7]);
        assert!(file.disabled.contains(&7) && file.rows[&7][7] == "dire");
        edit_cell(&mut file, 7, 7, "");
        assert_eq!(file.lines[7], "//last     | 00:20 | inf   |          |               |       |       |         |");
    }

    #[test]
    fn adds_a_volume_column_to_old_files() {
        let mut file = file("volume");
        std::fs::remove_file(&file.path).unwrap();
        edit_cell(&mut file, 7, 8, "50%");
        assert!(file.lines[4].ends_with("| voice | side    | volume |"));
        assert!(file.lines[7].ends_with("|       |         | 50%    |"));
    }

    #[test]
    fn adds_a_role_column_to_old_files() {
        let mut file = file("role");
        std::fs::remove_file(&file.path).unwrap();
        edit_cell(&mut file, 7, 9, "hard support");
        assert!(file.lines[4].ends_with("| voice | side    | volume | role         |"));
        assert!(file.lines[7].ends_with("|       |         |        | hard support |"));
        assert_eq!(file.rows[&7][9], "hard support");
    }

    #[test]
    fn edits_rows() {
        let mut file = file("edit");
        std::fs::remove_file(&file.path).unwrap();
        file.toggle(&[5]);
        assert_eq!(file.lines[5], "//[beep]   | 00:00 | inf   |          |               |       |       |");
        file.toggle(&[5, 6]);
        assert!(file.disabled.is_empty() && file.lines[6].starts_with("off "));
        file.toggle_all();
        assert_eq!(file.disabled.len(), 3);
        file.toggle_all();
        assert!(file.disabled.is_empty());

        file.add(6);
        assert!(file.disabled.contains(&6));
        let mut cells = file.rows[&6].clone();
        cells[0] = "new".into();
        file.edit(6, &cells);
        assert!(!file.disabled.contains(&6));
        assert_eq!(file.lines[6], "new      | 00:00 | inf   |          |               |       |       |");

        file.shift(5, file.end());
        assert_eq!(file.rows[&8][0], "[beep]");
        file.shift(8, 5);
        assert_eq!(file.rows[&5][0], "[beep]");
        file.duplicate(5);
        file.delete(5);
        assert_eq!(file.rows.len(), 4);

        file.set_voice("4");
        assert_eq!((file.voice(), file.lines[4].as_str()), ("4", "TTS: 4"));
        file.set_voice("5");
        assert_eq!((file.voice(), file.rows.len()), ("5", 4));
    }
}
