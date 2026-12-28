//! Window of the app. Edits the files in the reminders folder, the engine loads them again itself.
//!
//! One window draws everything itself. Only text fields (`hero_edit`, `cell_edit`) and the open list (`list`) are
//! controls of Windows. Windows can call `window_proc` again while the app works (`with_app` returns None then), so
//! message boxes are never opened inside of a method: it sets `question`, and `ask_questions` opens the box after it.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::draw::*;
use crate::engine::{self, FileTime, Play};
use crate::file::ReminderFile;
use crate::rules::{COLUMNS, Cells, ROLES, Rule, Side, clean_percent, read_role, split_row};
use crate::{log, root, sound, voices};

const TITLE: &str = "Dota 2 reminders";
const TICK: u32 = 250; // milliseconds. How often the window looks for something new to draw
const TICK_TIMER: usize = 1;
const TIP_TIMER: usize = 2;
const ARROW_TIMER: usize = 3; // scrolls again while an arrow of a scrollbar is pressed
const GLOW_TIME: f32 = 4.0; // seconds that a rule glows after it played
const OTHERS: f32 = 0.7; // how much the rows of the other team and the other roles fade
const GLOW_STEPS: f32 = 16.0; // from full light to normal, one step per tick

const BANNER: i32 = 88;
const TOP: i32 = 146; // of the table
const HEADER: i32 = 37;
const BOTTOM: i32 = 58; // height below the table
const EDGE: i32 = 12; // space left and right
const ROW: i32 = 32;
const CHECK_WIDTH: i32 = 42;
const PLAY_WIDTH: i32 = 34; // column of the Play icons, after the first column
const ICONS_WIDTH: i32 = 74; // Duplicate and Delete beside the table
const ROW_ICONS: [(usize, i32, &str); 2] = [(1, 20, "Duplicate"), (2, 54, "Delete")]; // column in icons.png, x, name
const BAR: i32 = 12; // scrollbars
const ARROW: i32 = 17; // width of the arrow in fields with a list
const LIST_ROW: i32 = 22;
const VOLUME_WIDTH: i32 = 140;

const PLANET_STEPS: i32 = 4; // rows of planets.png: moved by 1/4 pixel right (4 times) and down
const PLANET_SIZE: i32 = 21;
const ORBITS: [f64; 3] = [13.5, 17.6, 21.5]; // distance of the planets from the middle: hour, minute, second
const MIDDLE: (i32, i32) = (50, 44); // of the orrery in the banner
const DIGIT_WIDTH: i32 = 48; // one digit with its light
const DIGIT_HEIGHT: i32 = 68;
const DIGIT_STEP: i32 = 24; // from one digit to the next, the light overlaps

/// Columns in the order of the window: number in `COLUMNS`, width, help while a cell is open.
const SHOWN: [(usize, i32, &str); COLUMNS.len()] = [
    (TEXT_CELL, 232, "text to speak, or [beep] or [ping] for a sound"),
    (VOLUME, 70, "percent of the volume at the top, 0 to 100%"),
    (SIDE, 92, "common, radiant or dire. Empty = common"),
    (ROLE, 132, "common, or one of the roles in the list. Empty = common"),
    (1, 68, "first time, mm:ss, empty = 00:00"),
    (3, 84, "play again after mm:ss, empty = once"),
    (END, 74, "last time, mm:ss or inf"),
    (COUNT, 72, "times in a row, 1 to 20"),
    (TTS, 236, "voice, empty = default TTS"),
    (SPEED, 128, "like x1.5 or x2, empty = x1"),
];
const TEXT_CELL: usize = 0;
const END: usize = 2;
const SPEED: usize = 4;
const COUNT: usize = 5;
const TTS: usize = 6;
const SIDE: usize = 7;
const VOLUME: usize = 8;
const ROLE: usize = 9;
const TEAM_AREA: RECT = rect(321, 101, 417, 132);
const ROLE_AREA: RECT = rect(475, 101, 608, 132);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Button {
    Reload,
    Mute,
    Add,
    Undo,
    Redo,
    Save,
}
const BUTTONS: [Button; 6] = [Button::Reload, Button::Mute, Button::Add, Button::Undo, Button::Redo, Button::Save];

/// Something under the mouse. Rows are numbers in `App::rows`, columns are numbers in `SHOWN`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    None,
    Hero,
    Team,
    Role,
    Voice,
    Button(Button),
    Volume,
    CheckAll,
    Border(usize), // right side of a column in the header
    Check(usize),
    Cell(usize, Option<usize>),
    Play(usize),        // row
    Icon(usize, usize), // row, number in ROW_ICONS
    EditorArrow,
    ScrollDown, // scrollbars
    ScrollRight,
    ScrollArrow(usize), // number in Layout::arrows
}

/// What the pressed mouse button does.
#[derive(Clone, Copy, PartialEq)]
enum Press {
    None,
    Button(Button),
    Volume,
    Border { column: usize, from: i32 }, // from = x of the mouse minus width
    Row { row: usize, y: i32, moved: bool },
    ScrollDown(i32), // place of the mouse on the bar
    ScrollRight(i32),
    ScrollArrow(usize),
}

/// Part of the window that gets the keys. The text fields have the focus of Windows.
#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Hero,
    Team,
    Role,
    Voice,
    Button(Button),
    Table,
}

#[derive(Clone, Copy, PartialEq)]
enum ListOf {
    Hero,
    Team,
    Role,
    Voice,
    Cell,
}

/// What to do after unsaved changes are saved or thrown away.
enum Next {
    Stay,
    Hero(String),
    Close,
}

enum Question {
    Delete(usize, String), // line number and its text
    Unsaved(Next),
    Overwrite(Next),
    Error(String),
}

/// One row of the table.
struct Row {
    line: usize, // in the file
    cells: Cells,
    disabled: bool,
    rule: Option<Rule>, // None = disabled or bad
    ended: bool,
}

struct Images {
    day: Image,
    night: Image,
    planets: Image,
    digits: Image, // light on top, white digits below it
    sun: Image,
    moon: Image,
    icons: Image, // rows: normal, dim, dark for gold buttons, red
    checked: Image,
    unchecked: Image,
    mixed: Image,
}

/// Places of the table for this window size.
struct Layout {
    table: RECT,
    body: RECT, // rows
    icons: RECT,
    down: RECT, // scrollbars, empty if not needed
    right: RECT,
    arrows: [RECT; 4], // at the ends of the scrollbars: up, down, left, right
    visible: usize,    // rows that fit
}

struct App {
    window: HWND,
    hero_edit: HWND,
    cell_edit: HWND,
    list: HWND,
    canvas: Canvas,
    images: Images,
    width: i32,
    height: i32,

    file: Option<ReminderFile>,
    file_time: Option<(String, FileTime)>, // hero, and the file on disk that the table shows
    file_name: String,
    changed: bool,          // true = not saved yet
    saved: Vec<String>,     // lines of the file on disk
    undo: Vec<Vec<String>>, // older versions of the lines
    redo: Vec<Vec<String>>,
    rows: Vec<Row>,
    selected: Option<usize>,          // line number
    glowing: HashMap<usize, Instant>, // line number -> time when the rule played
    playing: Option<usize>,           // line number of the rule that plays because the user clicked on Play
    widths: [i32; COLUMNS.len()],
    top: usize, // first visible row
    left: i32,  // pixels

    chosen: String,                 // hero
    team: Side,                     // of the player, Radiant or Dire
    role: String,                   // of the player, one of ROLES
    editor: Option<(usize, usize)>, // line number and column of the open cell
    opened: Option<(ListOf, RECT)>, // the open list and its place
    items: Vec<String>,             // of the list
    hover: Hit,
    press: Press,
    drop: Option<usize>, // the dragged row goes in front of this one
    tip: Option<Hit>,
    focus: Focus,
    status: (String, u32), // text and color

    clock: String,
    day: Option<bool>,
    planets: [(i32, i32); 3], // in 1/4 pixels
    searching: bool,          // for voices
    found: (Sender<bool>, Receiver<bool>),
    question: Option<Question>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static OLD_EDIT: Cell<WNDPROC> = const { Cell::new(None) };
    static OLD_LIST: Cell<WNDPROC> = const { Cell::new(None) };
}

/// "Nature's Prophet" -> "natures_prophet", the file name
fn hero_id(name: &str) -> String {
    let name = name.trim().to_lowercase().replace('\'', "");
    name.split([' ', '-']).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("_")
}

/// Default, then heroes with their own file, then all other heroes.
fn hero_list() -> Vec<String> {
    let text = include_str!("../assets/heroes.txt");
    let mut heroes: Vec<String> = text.lines().map(|name| name.trim().to_string()).filter(|name| !name.is_empty()).collect();
    let mut files: Vec<String> = std::fs::read_dir(root().join("reminders"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| file.file_name().to_str()?.strip_suffix(".txt").map(String::from))
        .filter(|name| name != "default")
        .collect();
    files.sort();
    let mut list = vec!["Default".to_string()];
    for file in files {
        match heroes.iter().position(|name| hero_id(name) == file) {
            Some(place) => list.push(heroes.remove(place)),
            None => list.push(file),
        }
    }
    list.extend(heroes);
    list
}

/// Heroes with this part in their name, best ones first: "ma" finds Magnus before Anti-Mage.
fn search(heroes: Vec<String>, part: &str) -> Vec<String> {
    let mut found: Vec<String> = heroes.into_iter().filter(|name| name.to_lowercase().contains(part)).collect();
    found.sort_by_key(|name| !name.to_lowercase().starts_with(part));
    found
}

/// "3 Microsoft Zira Desktop" -> "3". A name without id stays a name.
fn voice_id(text: &str) -> &str {
    let first = text.split(' ').next().unwrap_or("");
    if !first.is_empty() && first.bytes().all(|byte| byte.is_ascii_digit()) { first } else { text }
}

fn voice_list() -> Vec<String> {
    voices::read_options().iter().map(|(id, name)| format!("{id} {name}")).collect()
}

/// "3" -> "3 Microsoft Zira Desktop". Empty or unknown stays the same.
fn voice_name(text: &str) -> String {
    voice_list().into_iter().find(|voice| voice_id(voice) == text).unwrap_or_else(|| text.to_string())
}

fn clock_text(clock: Option<i64>) -> String {
    let Some(clock) = clock else { return "--:--".into() };
    format!("{}{:02}:{:02}", if clock < 0 { "-" } else { "" }, clock.abs() / 60, clock.abs() % 60)
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0.into()) < 0 }
}

fn read_text(field: HWND) -> String {
    let mut text = vec![0; unsafe { GetWindowTextLengthW(field) } as usize + 1];
    let size = unsafe { GetWindowTextW(field, &mut text) };
    String::from_utf16_lossy(&text[..size as usize])
}

fn send(window: HWND, message: u32, a: usize, b: isize) -> isize {
    unsafe { SendMessageW(window, message, Some(WPARAM(a)), Some(LPARAM(b))).0 }
}

fn write_text(field: HWND, text: &str) {
    let _ = unsafe { SetWindowTextW(field, &HSTRING::from(text)) };
}

fn select_all(field: HWND) {
    send(field, EM_SETSEL, 0, -1);
}

/// This and 1 pixel around it.
fn with_border(area: RECT) -> RECT {
    rect(area.left - 1, area.top - 1, area.right + 1, area.bottom + 1)
}

impl App {
    fn new(window: HWND, hero_edit: HWND, cell_edit: HWND, list: HWND) -> App {
        macro_rules! image {
            ($name:literal) => {
                Image::read(include_bytes!(concat!("../assets/", $name, ".png")))
            };
        }
        let images = Images {
            day: image!("banner_day"),
            night: image!("banner_night"),
            planets: image!("planets"),
            digits: image!("digits"),
            sun: image!("sun"),
            moon: image!("moon"),
            icons: image!("icons"),
            checked: image!("checked"),
            unchecked: image!("unchecked"),
            mixed: image!("mixed"),
        };
        let last = std::fs::read_to_string(root().join("last_hero.txt")).unwrap_or_default().trim().to_string();
        let chosen = if hero_list().contains(&last) { last } else { "Default".into() };
        let team = std::fs::read_to_string(root().join("last_team.txt")).unwrap_or_default();
        let team = if team.trim() == "dire" { Side::Dire } else { Side::Radiant };
        let role = std::fs::read_to_string(root().join("last_role.txt")).unwrap_or_default().trim().to_string();
        let role = if ROLES.contains(&role.as_str()) { role } else { ROLES[0].into() };
        {
            let mut engine = engine::lock();
            engine.hero = hero_id(&chosen);
            engine.team = team;
            engine.role = role.clone();
        }
        write_text(hero_edit, &chosen);
        App {
            window,
            hero_edit,
            cell_edit,
            list,
            canvas: Canvas::new(1, 1),
            images,
            width: 0,
            height: 0,
            file: None,
            file_time: None,
            file_name: String::new(),
            changed: false,
            saved: vec![],
            undo: vec![],
            redo: vec![],
            rows: vec![],
            selected: None,
            glowing: HashMap::new(),
            playing: None,
            widths: SHOWN.map(|column| column.1),
            top: 0,
            left: 0,
            chosen,
            team,
            role,
            editor: None,
            opened: None,
            items: vec![],
            hover: Hit::None,
            press: Press::None,
            drop: None,
            tip: None,
            focus: Focus::Table,
            status: (String::new(), RED),
            clock: clock_text(None),
            day: None,
            planets: [(0, 0); 3],
            searching: false,
            found: channel(),
            question: None,
        }
    }

    // ---------------------------------------------------------------- places

    fn button_area(&self, button: Button) -> RECT {
        let (x, y) = match button {
            Button::Reload => (self.voice_area().right + 6, 98),
            Button::Mute => (self.width - 56, 98),
            Button::Add => (12, self.height - 48),
            Button::Undo => (68, self.height - 48),
            Button::Redo => (118, self.height - 48),
            Button::Save => (174, self.height - 48),
        };
        rect(x, y, x + 44, y + 38)
    }

    fn hero_area(&self) -> RECT {
        rect(58, 101, 265, 132)
    }

    /// It gets smaller in a narrow window, so the volume bar has space.
    fn voice_area(&self) -> RECT {
        rect(732, 101, 987.min(self.width - 321), 132)
    }

    fn volume_area(&self) -> RECT {
        rect(self.width - 257, 105, self.width - 257 + VOLUME_WIDTH, 129)
    }

    fn status_area(&self) -> RECT {
        rect(226, self.height - 48, self.width - 14, self.height - 10)
    }

    fn table_width(&self) -> i32 {
        CHECK_WIDTH + self.widths.iter().sum::<i32>() + PLAY_WIDTH
    }

    fn layout(&self) -> Layout {
        let (mut down, mut right) = (0, 0); // space for the scrollbars
        for _ in 0..2 {
            // one bar takes space of the other one, so look twice
            let height = self.height - BOTTOM - TOP - HEADER - 2 - right;
            down = if self.rows.len() as i32 * ROW > height { BAR + 4 } else { 0 };
            let width = self.width - 2 * EDGE - ICONS_WIDTH - 4 - down;
            right = if self.table_width() > width { BAR + 4 } else { 0 };
        }
        let table = rect(EDGE, TOP, self.width - EDGE - ICONS_WIDTH - down, self.height - BOTTOM - right);
        let body = rect(table.left + 2, table.top + HEADER, table.right - 2, table.bottom - 2);
        let (x, y) = (self.width - EDGE - BAR, table.bottom + 4); // of the scrollbars
        let part = BAR + 2; // one arrow
        let (mut bar_down, mut bar_right, mut arrows) = (RECT::default(), RECT::default(), [RECT::default(); 4]);
        if down > 0 {
            bar_down = rect(x, body.top + part, x + BAR, body.bottom - part);
            arrows[0] = rect(x, body.top, x + BAR, body.top + BAR);
            arrows[1] = rect(x, body.bottom - BAR, x + BAR, body.bottom);
        }
        if right > 0 {
            bar_right = rect(table.left + part, y, table.right - part, y + BAR);
            arrows[2] = rect(table.left, y, table.left + BAR, y + BAR);
            arrows[3] = rect(table.right - BAR, y, table.right, y + BAR);
        }
        Layout {
            icons: rect(table.right, body.top, table.right + ICONS_WIDTH, table.bottom),
            down: bar_down,
            right: bar_right,
            arrows,
            visible: ((body.bottom - body.top) / ROW).max(1) as usize,
            table,
            body,
        }
    }

    /// Left side of a column.
    fn column_x(&self, column: usize) -> i32 {
        let play = if column > 0 { PLAY_WIDTH } else { 0 };
        EDGE + 2 + CHECK_WIDTH - self.left + self.widths[..column].iter().sum::<i32>() + play
    }

    /// Top of a row. It can be above or below the visible part.
    fn row_y(&self, row: usize) -> i32 {
        TOP + HEADER + (row as i32 - self.top as i32) * ROW
    }

    /// Place of the open cell, empty if it is not visible.
    fn editor_area(&self) -> RECT {
        let Some((line, column)) = self.editor else { return RECT::default() };
        let Some(row) = self.find_row(line) else { return RECT::default() };
        let (x, y) = (self.column_x(column), self.row_y(row));
        overlap(&rect(x, y, x + self.widths[column], y + ROW), &self.layout().body)
    }

    /// Number in `COLUMNS` of the open cell.
    fn editor_kind(&self) -> Option<usize> {
        self.editor.map(|(_, column)| SHOWN[column].0)
    }

    /// The open cell has a list, or arrows for the count.
    fn has_arrow(&self) -> bool {
        matches!(self.editor_kind(), Some(TEXT_CELL | SIDE | VOLUME | ROLE | END | SPEED | COUNT | TTS))
    }

    /// Bar of a scrollbar: start and size, if `shown` of `all` fit, and the first one is `first`.
    fn thumb(length: i32, first: i32, shown: i32, all: i32) -> (i32, i32) {
        let size = (length * shown / all.max(1)).clamp(24.min(length), length);
        (if all > shown { (length - size) * first.min(all - shown) / (all - shown) } else { 0 }, size)
    }

    fn thumbs(&self, layout: &Layout) -> (RECT, RECT) {
        let (down, right) = (layout.down, layout.right);
        let (y, height) = Self::thumb(down.bottom - down.top, self.top as i32, layout.visible as i32, self.rows.len() as i32);
        let (x, width) =
            Self::thumb(right.right - right.left, self.left, layout.body.right - layout.body.left, self.table_width());
        (
            rect(down.left, down.top + y, down.right, down.top + y + height),
            rect(right.left + x, right.top, right.left + x + width, right.bottom),
        )
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        let layout = self.layout();
        if self.has_arrow() {
            let area = self.editor_area();
            if contains(&rect(area.right - ARROW, area.top, area.right, area.bottom), x, y) {
                return Hit::EditorArrow;
            }
        }
        if let Some(&button) = BUTTONS.iter().find(|&&button| contains(&self.button_area(button), x, y)) {
            return Hit::Button(button);
        }
        for (area, hit) in [
            (self.hero_area(), Hit::Hero),
            (TEAM_AREA, Hit::Team),
            (ROLE_AREA, Hit::Role),
            (self.voice_area(), Hit::Voice),
            (self.volume_area(), Hit::Volume),
            (layout.down, Hit::ScrollDown),
            (layout.right, Hit::ScrollRight),
        ] {
            if contains(&area, x, y) {
                return hit;
            }
        }
        if let Some(arrow) = layout.arrows.iter().position(|area| contains(area, x, y)) {
            return Hit::ScrollArrow(arrow);
        }
        let row = self.top + ((y - layout.body.top).max(0) / ROW) as usize;
        if contains(&layout.icons, x, y) && row < self.rows.len() {
            let icon = ROW_ICONS.iter().position(|icon| (x - layout.icons.left - icon.1).abs() < 16);
            return icon.map_or(Hit::None, |icon| Hit::Icon(row, icon));
        }
        if !contains(&layout.table, x, y) {
            return Hit::None;
        }
        if y < layout.body.top {
            return match (0..SHOWN.len()).find(|&column| (self.column_x(column) + self.widths[column] - x).abs() <= 4) {
                Some(column) => Hit::Border(column),
                None if x < self.column_x(0) => Hit::CheckAll,
                None => Hit::None,
            };
        }
        match row < self.rows.len() {
            true if x < self.column_x(0) => Hit::Check(row),
            true if (self.column_x(0) + self.widths[0]..self.column_x(1)).contains(&x) => Hit::Play(row),
            true => Hit::Cell(row, (0..SHOWN.len()).find(|&column| x < self.column_x(column) + self.widths[column])),
            false => Hit::None,
        }
    }

    // ---------------------------------------------------------------- drawing

    fn redraw(&self, area: RECT) {
        let _ = unsafe { InvalidateRect(Some(self.window), Some(&area), false) };
    }

    fn redraw_all(&self) {
        self.redraw(rect(0, 0, self.width, self.height));
    }

    /// Table with its icons and scrollbars.
    fn redraw_table(&self) {
        self.redraw(rect(0, TOP, self.width, self.height - BOTTOM));
    }

    fn redraw_row(&self, row: usize) {
        let y = self.row_y(row);
        let area = overlap(&rect(0, y, self.width, y + ROW), &rect(0, TOP, self.width, self.height - BOTTOM));
        if !is_empty(&area) {
            self.redraw(area);
        }
    }

    fn redraw_hit(&self, hit: Hit) {
        match hit {
            Hit::Button(button) => self.redraw(self.button_area(button)),
            Hit::Play(row) | Hit::Icon(row, _) => self.redraw_row(row),
            Hit::ScrollDown => self.redraw(self.layout().down),
            Hit::ScrollRight => self.redraw(self.layout().right),
            Hit::ScrollArrow(arrow) => self.redraw(self.layout().arrows[arrow]),
            _ => {}
        }
    }

    /// Windows wants this part of the window.
    fn paint(&mut self) {
        let mut paint = PAINTSTRUCT::default();
        let dc = unsafe { BeginPaint(self.window, &mut paint) };
        let area = paint.rcPaint;
        self.canvas.set_clip(area);
        if area.top < BANNER {
            self.draw_banner();
        }
        if area.bottom > BANNER {
            self.canvas.fill(rect(0, BANNER, self.width, self.height), BACK);
            self.draw_bars();
            self.draw_table(area);
            self.draw_tip();
        }
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        unsafe {
            let _ = BitBlt(dc, area.left, area.top, width, height, Some(self.canvas.dc), area.left, area.top, SRCCOPY);
            let _ = EndPaint(self.window, &paint);
        }
    }

    /// Orrery, hero, game clock in glowing digits, and sun or moon beside it. No match = night.
    fn draw_banner(&mut self) {
        let Self { canvas, images, .. } = self;
        let day = self.day == Some(true);
        canvas.fill(rect(0, 0, self.width, BANNER), BACK);
        canvas.image(if day { &images.day } else { &images.night }, 0, 0);
        for (column, (x, y)) in self.planets.into_iter().enumerate() {
            let row = x.rem_euclid(PLANET_STEPS) * PLANET_STEPS + y.rem_euclid(PLANET_STEPS);
            let (left, top) = (column as i32 * PLANET_SIZE, row * PLANET_SIZE);
            let from = rect(left, top, left + PLANET_SIZE, top + PLANET_SIZE);
            canvas.part(
                &images.planets,
                from,
                x.div_euclid(PLANET_STEPS) - PLANET_SIZE / 2,
                y.div_euclid(PLANET_STEPS) - PLANET_SIZE / 2,
            );
        }
        let title = if day { DAY_TITLE } else { GOLD };
        canvas.text(&self.chosen, rect(104, 14, self.width - 250, 54), Font::Title, title, LEFT);
        canvas.text(
            &format!("uses {}", self.file_name),
            rect(105, 53, self.width - 250, 74),
            Font::Text,
            if day { TEXT } else { DIM },
            LEFT,
        );

        let right = self.width - 24;
        let caption = if self.clock == "--:--" { "WAITING FOR MATCH" } else { "GAME TIME" };
        canvas.text(caption, rect(right - 200, 8, right, 28), Font::Caption, title, RIGHT);
        for row in [0, 1] {
            // light of all digits is behind the digits
            for (i, char) in self.clock.chars().rev().enumerate() {
                let column = "0123456789:-".find(char).unwrap_or(0) as i32;
                let from = rect(column * DIGIT_WIDTH, row * DIGIT_HEIGHT, (column + 1) * DIGIT_WIDTH, (row + 1) * DIGIT_HEIGHT);
                canvas.part(
                    &images.digits,
                    from,
                    right - DIGIT_STEP * i as i32 - (DIGIT_STEP + DIGIT_WIDTH) / 2,
                    51 - DIGIT_HEIGHT / 2,
                );
            }
        }
        if let Some(day) = self.day {
            let picture = if day { &images.sun } else { &images.moon };
            canvas.image(picture, right - self.clock.len() as i32 * DIGIT_STEP - 30 - picture.width / 2, 51 - picture.height / 2);
        }
    }

    /// Field with an arrow for its list.
    fn draw_field(canvas: &mut Canvas, area: RECT, text: &str, focused: bool) {
        canvas.fill(area, PANEL);
        canvas.fill(rect(area.right - ARROW, area.top, area.right, area.bottom), STRIPE);
        canvas.fill(rect(area.right - ARROW, area.top, area.right - ARROW + 1, area.bottom), LINE);
        canvas.arrow(area.right - ARROW / 2 - 1, (area.top + area.bottom) / 2 - 1, false, GOLD);
        canvas.frame(area, if focused { TEAL } else { LINE });
        canvas.text(text, rect(area.left + 6, area.top, area.right - ARROW - 2, area.bottom), Font::Text, TEXT, LEFT);
    }

    /// Everything above and below the table.
    fn draw_bars(&mut self) {
        let focused = unsafe { GetFocus() };
        let in_window = focused == self.window;
        let voice = self.file.as_ref().map_or(String::new(), |file| voice_name(file.voice()));
        let (hero_area, voice_area, volume_area) = (self.hero_area(), self.voice_area(), self.volume_area());
        let canvas = &mut self.canvas;
        canvas.text("Hero", rect(14, 101, 58, 132), Font::Text, TEXT, LEFT);
        Self::draw_field(canvas, hero_area, "", focused == self.hero_edit);
        canvas.text("Side", rect(283, 101, 321, 132), Font::Text, TEXT, LEFT);
        Self::draw_field(canvas, TEAM_AREA, team_name(self.team), in_window && self.focus == Focus::Team);
        canvas.text("Role", rect(435, 101, 475, 132), Font::Text, TEXT, LEFT);
        Self::draw_field(canvas, ROLE_AREA, &self.role, in_window && self.focus == Focus::Role);
        canvas.text("Default TTS", rect(626, 101, 730, 132), Font::Text, TEXT, LEFT);
        Self::draw_field(canvas, voice_area, &voice, in_window && self.focus == Focus::Voice);

        let volume = sound::volume();
        let (start, end) = (volume_area.left as f32 + 8.0, volume_area.right as f32 - 8.0);
        let x = start + (end - start) * volume as f32 / 100.0;
        canvas.round_line(start, end, 117.0, 3.0, LINE);
        canvas.round_line(start, x, 117.0, 3.0, GOLD);
        canvas.round_line(x, x, 117.0, 6.0, BACK);
        canvas.round_line(x, x, 117.0, 5.0, TEXT);
        canvas.text(&format!("{volume}%"), rect(volume_area.right, 98, self.width - 68, 136), Font::Text, DIM, RIGHT);

        let muted = sound::MUTED.load(Relaxed);
        for button in BUTTONS {
            let area = self.button_area(button);
            let red = button == Button::Mute && muted;
            let hover = self.hover == Hit::Button(button);
            let (back, border, icon_row) = if !self.is_enabled(button) {
                (BACK, STRIPE, 1)
            } else if button == Button::Save {
                (if hover { GOLD_HOVER } else { GOLD }, GOLD, 2)
            } else if red {
                (if hover { MUTED_HOVER } else { MUTED }, RED, 0)
            } else {
                (if hover { HOVER } else { STRIPE }, LINE, 0)
            };
            let icon = match button {
                Button::Add => 0,
                Button::Undo => 3,
                Button::Redo => 4,
                Button::Save => 5,
                Button::Mute => 6 + usize::from(red),
                Button::Reload => 8,
            };
            self.canvas.fill(area, back);
            self.canvas.frame(area, if in_window && self.focus == Focus::Button(button) { TEAL } else { border });
            self.draw_icon(icon, icon_row, area.left + 22, area.top + 19);
        }
        let area = self.status_area();
        let (text, ink) =
            if self.status.0.is_empty() && muted { ("MUTED", RED) } else { (self.status.0.as_str(), self.status.1) };
        self.canvas.text(text, area, Font::Text, ink, RIGHT);
    }

    /// One icon with its middle at this place.
    fn draw_icon(&mut self, column: usize, row: i32, x: i32, y: i32) {
        let left = column as i32 * 20;
        self.canvas.part(&self.images.icons, rect(left, row * 20, left + 20, row * 20 + 20), x - 10, y - 10);
    }

    /// The rule is for the other team or another role. This does not change its checkbox, and it can still be edited.
    fn is_for_others(&self, number: usize) -> bool {
        let row = &self.rows[number];
        if row.rule.is_none() && !row.disabled {
            return false; // bad rows stay red
        }
        Side::read(&row.cells[SIDE]).is_some_and(|side| side != Side::Common && side != self.team)
            || read_role(&row.cells[ROLE]).is_some_and(|role| !role.is_empty() && role != self.role)
    }

    /// Background and text color of a row.
    fn row_colors(&self, number: usize) -> (u32, u32) {
        let row = &self.rows[number];
        let selected = self.selected == Some(row.line);
        if let Some(start) = self.glowing.get(&row.line) {
            // rules that just played shine gold and fade out
            let part = ((1.0 - start.elapsed().as_secs_f32() / GLOW_TIME) * GLOW_STEPS).round() / GLOW_STEPS;
            if part > 0.0 {
                let (back, ink) = if selected { (SELECTED, WHITE) } else { (PANEL, TEXT) };
                return (mix(back, GOLD, part), mix(ink, BACK, (part * 1.6).min(1.0)));
            }
        }
        if self.is_for_others(number) {
            return if selected { (SELECTED, WHITE) } else { (BACK, TEXT) }; // the whole row fades
        }
        let dim = row.disabled || row.ended;
        if selected {
            return (SELECTED, if dim { SELECTED_DIM } else { WHITE });
        }
        let ink = if dim {
            FAINT
        } else if row.rule.is_none() {
            RED
        } else {
            TEXT
        };
        (if number % 2 == 1 { STRIPE } else { PANEL }, ink)
    }

    fn draw_table(&mut self, clip: RECT) {
        let layout = self.layout();
        let Layout { table, body, icons, .. } = layout;
        if !self.canvas.shows(&rect(0, table.top, self.width, self.height - BOTTOM)) {
            return;
        }
        self.canvas.fill(table, PANEL);
        self.canvas.fill(icons, PANEL);
        self.canvas.fill(rect(table.left, table.top, table.right, body.top), BACK);

        self.canvas.set_clip(overlap(&clip, &rect(body.left, table.top, body.right, body.bottom)));
        let off = self.rows.iter().filter(|row| row.disabled).count();
        let box_x = EDGE + 18 - self.left;
        let box_all = match off {
            0 => &self.images.checked,
            off if off == self.rows.len() => &self.images.unchecked,
            _ => &self.images.mixed,
        };
        self.canvas.image(box_all, box_x, table.top + 10);
        for (column, shown) in SHOWN.iter().enumerate() {
            let x = self.column_x(column);
            let right = x + self.widths[column];
            self.canvas.fill(rect(x - 1, table.top, x, body.top), LINE);
            self.canvas.fill(rect(right - 1, table.top, right, body.top), LINE);
            self.canvas.text(COLUMNS[shown.0], rect(x + 8, table.top + 1, right - 4, body.top - 1), Font::Heading, GOLD, LEFT);
        }
        self.canvas.fill(rect(body.left, body.top - 1, body.right, body.top), LINE);

        let last = (self.top + layout.visible + 1).min(self.rows.len());
        for number in self.top..last {
            let y = self.row_y(number);
            let (back, ink) = self.row_colors(number);
            self.canvas.set_clip(overlap(&clip, &body));
            self.canvas.fill(rect(body.left, y, body.right, y + ROW), back);
            let check = if self.rows[number].disabled { &self.images.unchecked } else { &self.images.checked };
            self.canvas.image(check, box_x, y + 7);
            for (column, shown) in SHOWN.iter().enumerate() {
                let x = self.column_x(column);
                let area = rect(x + 4, y, x + self.widths[column] - 4, y + ROW);
                self.canvas.text(&self.rows[number].cells[shown.0], area, Font::Text, ink, LEFT);
            }
            let plays = self.playing == Some(self.rows[number].line);
            let play_x = self.column_x(1) - PLAY_WIDTH / 2;
            if !plays {
                self.draw_icon(9, 0, play_x, y + ROW / 2);
            }
            let other = self.is_for_others(number);
            if other {
                self.canvas.fade(rect(body.left, y, body.right, y + ROW), back, OTHERS);
            }
            if plays {
                self.draw_icon(10, 3, play_x, y + ROW / 2);
            }
            self.canvas.set_clip(overlap(&clip, &icons));
            self.canvas.fill(rect(icons.left, y, icons.right, y + ROW), back);
            for (column, x, _) in ROW_ICONS {
                self.draw_icon(column, 0, icons.left + x, y + ROW / 2);
            }
            if other {
                self.canvas.fade(rect(icons.left, y, icons.right, y + ROW), back, OTHERS);
            }
            if self.hover == Hit::Icon(number, 1) {
                self.draw_icon(ROW_ICONS[1].0, 3, icons.left + ROW_ICONS[1].1, y + ROW / 2);
            }
        }
        self.canvas.set_clip(overlap(&clip, &body));
        if let Some(place) = self.drop {
            let y = self.row_y(place);
            self.canvas.fill(rect(body.left, y - 1, body.right, y + 1), GOLD);
        }
        self.draw_editor();
        self.canvas.set_clip(clip);
        self.canvas.fill(rect(icons.left, body.top - 1, icons.right, body.top), LINE);
        self.canvas.frame(table, LINE);
        let (down, right) = self.thumbs(&layout);
        for (bar, thumb, hit, pressed) in [
            (layout.down, down, Hit::ScrollDown, matches!(self.press, Press::ScrollDown(_))),
            (layout.right, right, Hit::ScrollRight, matches!(self.press, Press::ScrollRight(_))),
        ] {
            if !is_empty(&bar) {
                self.canvas.fill(thumb, if pressed || self.hover == hit { SELECTED } else { LINE });
            }
        }
        for (i, area) in layout.arrows.into_iter().enumerate().filter(|(_, area)| !is_empty(area)) {
            let active = self.press == Press::ScrollArrow(i) || self.hover == Hit::ScrollArrow(i);
            self.canvas.fill(area, if active { SELECTED } else { LINE });
            let (x, y) = (area.left + BAR / 2, area.top + BAR / 2);
            if i < 2 {
                self.canvas.arrow(x, y - 2, i == 0, GOLD);
            } else {
                self.canvas.side_arrow(x - 2, y, i == 2, GOLD);
            }
        }
        if let Some((_, area)) = self.opened {
            self.canvas.frame(with_border(area), TEAL);
        }
    }

    /// Border and arrows of the open cell.
    fn draw_editor(&mut self) {
        let area = self.editor_area();
        if is_empty(&area) {
            return;
        }
        if self.has_arrow() {
            Self::draw_field(&mut self.canvas, area, "", true);
        } else {
            self.canvas.fill(area, PANEL);
            self.canvas.frame(area, TEAL);
        }
        if self.editor_kind() == Some(COUNT) {
            let x = area.right - ARROW / 2 - 1;
            self.canvas.fill(rect(area.right - ARROW + 1, area.top + 1, area.right - 1, area.bottom - 1), STRIPE);
            self.canvas.arrow(x, area.top + 7, true, GOLD);
            self.canvas.arrow(x, area.bottom - 11, false, GOLD);
        }
    }

    /// Name of the button under the mouse, because the buttons show only icons.
    fn tip_box(&self) -> Option<(RECT, &'static str)> {
        let (area, text) = match self.tip? {
            Hit::Volume => (self.volume_area(), "Volume"),
            Hit::Button(button) => {
                let text = match button {
                    Button::Reload => "Reload voices",
                    Button::Mute if sound::MUTED.load(Relaxed) => "Unmute",
                    Button::Mute => "Mute",
                    Button::Add => "Add",
                    Button::Undo => "Undo (Ctrl+Z)",
                    Button::Redo => "Redo (Ctrl+Y)",
                    Button::Save => "Save and apply",
                };
                (self.button_area(button), text)
            }
            _ => return None,
        };
        let width = text.len() as i32 * 8 + 18;
        let x = area.left.min(self.width - width);
        let y = if area.bottom + 30 < self.height { area.bottom + 4 } else { area.top - 28 };
        Some((rect(x, y, x + width, y + 24), text))
    }

    fn draw_tip(&mut self) {
        if let Some((area, text)) = self.tip_box() {
            self.canvas.fill(area, PANEL);
            self.canvas.frame(area, GOLD);
            self.canvas.text(text, rect(area.left + 8, area.top, area.right, area.bottom), Font::Tip, TEXT, LEFT);
        }
    }

    fn show_tip(&mut self, tip: Option<Hit>) {
        let old = self.tip_box();
        self.tip = tip;
        for (area, _) in [old, self.tip_box()].into_iter().flatten() {
            self.redraw(area);
        }
    }

    // ---------------------------------------------------------------- news from the engine

    /// Four times per second. Draws nothing while nobody can see the window, because Dota needs the CPU.
    fn tick(&mut self) {
        let (wait, fired, clock, day) = {
            let mut engine = engine::lock();
            (engine.next_second(engine::now()), take(&mut engine.fired), engine.clock, engine.day)
        };
        // look right after the game clock changed, so it is never late
        let wait = wait.map_or(TICK, |seconds| TICK.min((seconds * 1000.0) as u32 + 20));
        unsafe { SetTimer(Some(self.window), TICK_TIMER, wait, None) };
        for rule in fired {
            for row in self.rows.iter().filter(|row| row.rule.as_ref() == Some(&rule)) {
                self.glowing.insert(row.line, Instant::now());
            }
        }
        if let Ok(found) = self.found.1.try_recv() {
            self.show_voices(found);
        }
        if !sound::has_preview() {
            self.show_playing(None);
        }
        if self.is_covered() {
            return;
        }
        self.move_planets();
        self.show_clock(clock, day);
        for (number, row) in self.rows.iter().enumerate() {
            if self.glowing.contains_key(&row.line) {
                self.redraw_row(number);
            }
        }
        self.glowing.retain(|_, start| start.elapsed().as_secs_f32() < GLOW_TIME);
        if !self.changed && self.editor.is_none() {
            self.load_file(); // never throw away unsaved work
        }
    }

    /// True if the window is minimized, or one other window, like Dota, is on all 4 corners.
    fn is_covered(&self) -> bool {
        unsafe {
            if IsIconic(self.window).as_bool() {
                return true;
            }
            let mut start = POINT::default();
            let _ = ClientToScreen(self.window, &mut start);
            let (right, bottom) = (start.x + self.width - 1, start.y + self.height - 1);
            let corners = [(start.x, start.y), (right, start.y), (start.x, bottom), (right, bottom)]
                .map(|(x, y)| GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT));
            // invalid = outside of the screen
            !corners[0].is_invalid() && corners[0] != self.window && corners.iter().all(|&corner| corner == corners[0])
        }
    }

    /// The orrery in the banner is a clock: its planets are hour, minute and second of the PC. 12 is at the top.
    /// The seconds would wiggle on whole pixels, so there are pictures for the places between the pixels.
    fn move_planets(&mut self) {
        let time = unsafe { GetLocalTime() };
        let second = f64::from(time.wSecond) + f64::from(time.wMilliseconds) / 1000.0;
        let minute = f64::from(time.wMinute) + second / 60.0;
        let hour = f64::from(time.wHour % 12) + minute / 60.0;
        let parts = [hour / 12.0, minute / 60.0, second / 60.0];
        let planets = std::array::from_fn(|i| {
            let (sin, cos) = (parts[i] * TAU).sin_cos();
            let place = |middle: i32, far: f64| ((f64::from(middle) + far * ORBITS[i]) * f64::from(PLANET_STEPS)).round() as i32;
            (place(MIDDLE.0, sin), place(MIDDLE.1, -cos))
        });
        if planets != self.planets {
            self.planets = planets;
            self.redraw(rect(MIDDLE.0 - 35, MIDDLE.1 - 35, MIDDLE.0 + 36, MIDDLE.1 + 36));
        }
    }

    fn show_clock(&mut self, clock: Option<i64>, day: Option<bool>) {
        let text = clock_text(clock);
        if text != self.clock {
            self.clock = text;
            self.redraw(rect(self.width - 260, 0, self.width, BANNER));
            self.show_ended(clock);
        }
        if day != self.day {
            self.day = day;
            self.redraw(rect(0, 0, self.width, BANNER));
        }
    }

    /// Dim the rules that will not play again in this match.
    fn show_ended(&mut self, clock: Option<i64>) {
        for number in 0..self.rows.len() {
            let row = &mut self.rows[number];
            let ended = row.rule.as_ref().is_some_and(|rule| rule.is_ended(clock));
            if ended != row.ended {
                row.ended = ended;
                self.redraw_row(number);
            }
        }
    }

    // ---------------------------------------------------------------- file and table

    fn find_file(&self) -> (String, FileTime) {
        let hero = hero_id(&self.chosen);
        let file = engine::find_file(&root().join("reminders"), &hero);
        (hero, file)
    }

    /// Read the file, only if it is new or changed.
    fn load_file(&mut self) {
        let file_time = self.find_file();
        if self.file_time.as_ref() == Some(&file_time) {
            return;
        }
        self.stop_playing();
        let path = root().join("reminders").join(format!("{}.txt", file_time.0));
        let source = &file_time.1.0;
        match ReminderFile::open(path, source) {
            Ok(file) => {
                self.file = Some(file);
                self.show_status("", RED);
            }
            Err(error) => {
                self.file = None;
                let name = source.file_name().unwrap_or_default().to_string_lossy();
                self.show_status(&format!("Can not read {name}: {}", error.kind()), RED);
            }
        }
        self.file_time = Some(file_time); // also after an error: try again when the file changes
        self.saved = self.file.as_ref().map_or(vec![], |file| file.lines.clone());
        self.undo.clear();
        self.redo.clear();
        self.glowing.clear(); // other lines now
        self.show_file();
    }

    /// Fill the table.
    fn show_file(&mut self) {
        self.close_editor();
        self.close_list();
        self.changed = self.file.as_ref().is_some_and(|file| file.lines != self.saved);
        write_text(self.window, &format!("{TITLE}{}", if self.changed { " - not saved" } else { "" }));
        self.file_name = self.find_file().1.0.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let clock = engine::lock().clock;
        self.rows.clear();
        if let Some(file) = &self.file {
            for (&line, cells) in &file.rows {
                let disabled = file.disabled.contains(&line);
                let rule = if disabled { None } else { Rule::read(file.lines[line].trim()) };
                let mut cells = cells.clone();
                cells[TTS] = voice_name(&cells[TTS]);
                for (kind, usual) in [(SIDE, "common"), (VOLUME, "100%"), (ROLE, "common")] {
                    if cells[kind].is_empty() {
                        cells[kind] = usual.into();
                    }
                }
                let ended = rule.as_ref().is_some_and(|rule| rule.is_ended(clock));
                self.rows.push(Row { line, cells, disabled, rule, ended });
            }
        }
        let rows = &self.rows;
        self.glowing.retain(|line, _| rows.iter().any(|row| row.line == *line));
        self.selected = self.selected.filter(|&line| self.find_row(line).is_some());
        self.scroll(self.top as i32, self.left);
        self.redraw_all();
    }

    fn find_row(&self, line: usize) -> Option<usize> {
        self.rows.iter().position(|row| row.line == line)
    }

    /// Number of the selected row.
    fn selected_row(&self) -> Option<usize> {
        self.find_row(self.selected?)
    }

    fn select(&mut self, line: usize) {
        for row in [self.selected_row(), self.find_row(line)].into_iter().flatten() {
            self.redraw_row(row);
        }
        self.selected = Some(line);
    }

    /// Scroll until this row is visible.
    fn see(&mut self, line: usize) {
        if let Some(row) = self.find_row(line) {
            let first = (row + 1).saturating_sub(self.layout().visible);
            self.scroll(self.top.clamp(first, row) as i32, self.left);
        }
    }

    fn scroll(&mut self, top: i32, left: i32) {
        let layout = self.layout();
        let top = top.clamp(0, self.rows.len().saturating_sub(layout.visible) as i32) as usize;
        let left = left.clamp(0, (self.table_width() - (layout.body.right - layout.body.left)).max(0));
        if (top, left) != (self.top, self.left) {
            (self.top, self.left) = (top, left);
            self.redraw_table();
        }
        self.place_editor();
    }

    /// Change the table only. The file changes with Save and apply.
    fn change(&mut self, action: impl FnOnce(&mut ReminderFile)) {
        self.stop_playing(); // the line numbers change
        if let Some(file) = &mut self.file {
            self.undo.push(file.lines.clone());
            self.redo.clear();
            action(file);
            self.show_file();
        }
    }

    fn go_back(&mut self, redo: bool) {
        if self.editor.is_some() {
            return self.close_editor(); // Ctrl+Z in an open cell only closes it
        }
        self.stop_playing();
        let (from, to) = if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        if let Some(file) = &mut self.file
            && let Some(lines) = from.pop()
        {
            to.push(std::mem::replace(&mut file.lines, lines));
            file.read_rows();
            self.show_file();
        }
    }

    /// New empty rule below the selected one, or at the end.
    fn add(&mut self) {
        let Some(file) = &self.file else { return };
        let place = self.selected.map_or(file.end(), |line| line + 1);
        self.change(|file| file.add(place));
        self.select(place);
        self.edit(0);
    }

    fn toggle(&mut self) {
        let Some(row) = self.selected_row() else { return };
        let line = self.rows[row].line;
        if self.rows[row].cells[0].is_empty() {
            self.edit(0); // needs a text first
        } else {
            self.change(|file| file.toggle(&[line]));
        }
    }

    /// Read this text now, once, also if the rule is off or not saved. If it plays already: stop it.
    fn play_row(&mut self, row: usize) {
        let line = self.rows[row].line;
        let stop = self.playing == Some(line);
        self.stop_playing();
        if stop {
            return;
        }
        if sound::MUTED.load(Relaxed) {
            return self.show_status("MUTED", RED);
        }
        let Some(file) = &self.file else { return };
        let Some(rule) = Rule::read(&file.rows[&line].join("|")) else {
            return self.show_status("Can not play this rule", RED);
        };
        let voice = if rule.voice.is_empty() { voices::read_voice(file.voice()).unwrap_or_default() } else { rule.voice };
        let Rule { sound, text, speed, volume, .. } = rule;
        sound::start_preview(Play { sound, text, speed, count: 1, voice, volume, preview: 0 });
        self.show_playing(Some(line));
    }

    fn stop_playing(&mut self) {
        sound::stop_preview();
        self.show_playing(None);
    }

    /// Stop instead of Play on the icon of this line.
    fn show_playing(&mut self, line: Option<usize>) {
        if line == self.playing {
            return;
        }
        for row in [self.playing, line].into_iter().flatten().filter_map(|line| self.find_row(line)) {
            self.redraw_row(row);
        }
        self.playing = line;
        if let Hit::Play(row) = self.hover
            && self.editor.is_none()
        {
            self.show_status(self.play_name(row), DIM);
        }
    }

    /// Name of the Play icon.
    fn play_name(&self, row: usize) -> &'static str {
        let plays = self.rows.get(row).is_some_and(|row| self.playing == Some(row.line));
        if plays { "Stop" } else { "Play" }
    }

    fn duplicate(&mut self) {
        if let Some(line) = self.selected {
            self.change(|file| file.duplicate(line));
            self.select(line + 1); // ready to edit the copy
            self.see(line + 1);
        }
    }

    fn delete(&mut self) {
        if let (Some(line), Some(file)) = (self.selected, &self.file) {
            self.question = Some(Question::Delete(line, file.lines[line].clone()));
        }
    }

    // ---------------------------------------------------------------- open cell

    /// Open one cell of the selected row. Enter = ready, Tab = next cell, Escape = cancel.
    fn edit(&mut self, column: usize) {
        let Some(row) = self.selected_row() else { return };
        self.close_editor();
        let line = self.rows[row].line;
        let (kind, _, help) = SHOWN[column];
        self.see(line);
        // scroll until the column is visible, its left side is more important
        let body = self.layout().body;
        let x = self.column_x(column);
        let hidden = (x + self.widths[column] - body.right).max(0);
        self.scroll(self.top as i32, self.left + hidden.min(x - body.left));

        let text = self.rows[row].cells[kind].clone();
        write_text(self.cell_edit, if text.is_empty() && kind == COUNT { "1" } else { &text });
        self.editor = Some((line, column));
        self.place_editor();
        unsafe {
            let _ = ShowWindow(self.cell_edit, SW_SHOW);
            let _ = SetFocus(Some(self.cell_edit));
        }
        select_all(self.cell_edit);
        self.show_status(help, DIM);
        self.redraw_row(row);
    }

    /// Keep the open field over its cell, also after scrolling.
    fn place_editor(&self) {
        if self.editor.is_some() {
            let area = self.editor_area();
            let width = area.right - area.left - 8 - if self.has_arrow() { ARROW } else { 0 };
            let hidden = is_empty(&area) || width < 1 || area.bottom - area.top < ROW;
            let y = if hidden { -100 } else { area.top + 6 }; // not SW_HIDE, it would lose the focus
            let _ = unsafe { MoveWindow(self.cell_edit, area.left + 5, y, width.max(1), 19, true) };
        }
    }

    fn close_editor(&mut self) {
        if let Some((line, _)) = self.editor.take() {
            self.close_list();
            let _ = unsafe { ShowWindow(self.cell_edit, SW_HIDE) };
            self.focus_on(Focus::Table);
            self.show_status("", RED);
            if let Some(row) = self.find_row(line) {
                self.redraw_row(row);
            }
        }
    }

    fn next_cell(&mut self, back: bool) {
        let Some((_, column)) = self.editor else { return };
        let next = if back { column.checked_sub(1) } else { Some(column + 1).filter(|&next| next < SHOWN.len()) };
        if self.finish_edit()
            && let Some(next) = next
        {
            self.edit(next);
        }
    }

    /// Put the text of the open field in the table. Return false if it is wrong.
    fn finish_edit(&mut self) -> bool {
        let Some((line, column)) = self.editor else { return true };
        let (kind, _, help) = SHOWN[column];
        let text = read_text(self.cell_edit).trim().to_string();
        let text = match kind {
            TTS => voice_id(&text).to_string(),
            COUNT if text == "1" => String::new(), // empty = 1
            SIDE | ROLE if text.eq_ignore_ascii_case("common") => String::new(),
            SIDE | ROLE => text.to_lowercase(),
            VOLUME => clean_percent(&text),
            _ => text,
        };
        let mut test = [""; COLUMNS.len()];
        test[TEXT_CELL] = "text";
        if !text.is_empty() {
            test[kind] = &text;
        }
        if text.contains('|') || text.contains("/*") || text.starts_with("//") || Rule::read(&test.join("|")).is_none() {
            self.show_status(&format!("Wrong {}: {help}", COLUMNS[kind]), RED);
            return false;
        }
        let Some(old) = self.file.as_ref().and_then(|file| file.rows.get(&line)) else { return true };
        let mut cells = old.clone();
        cells[kind] = text;
        if cells == *old {
            self.close_editor();
        } else {
            self.change(|file| file.edit(line, &cells));
        }
        true
    }

    /// Up and down for the count.
    fn step_count(&mut self, step: i32) {
        let count: i32 = read_text(self.cell_edit).trim().parse().unwrap_or(1);
        write_text(self.cell_edit, &count.saturating_add(step).clamp(1, 20).to_string());
        select_all(self.cell_edit);
    }

    // ---------------------------------------------------------------- lists

    /// Open a list below its field, or above if there is more space.
    fn open_list(&mut self, owner: ListOf, items: Vec<String>, marked: &str, most: i32) {
        self.close_list();
        let field = match owner {
            ListOf::Hero => self.hero_area(),
            ListOf::Team => TEAM_AREA,
            ListOf::Role => ROLE_AREA,
            ListOf::Voice => self.voice_area(),
            ListOf::Cell => self.editor_area(),
        };
        let (above, below) = (field.top - 4, self.height - 4 - field.bottom);
        let wanted = (items.len() as i32).min(most) * LIST_ROW;
        let up = wanted > below && above > below;
        let height = wanted.min(if up { above } else { below } / LIST_ROW * LIST_ROW);
        if height <= 0 {
            return;
        }
        let y = if up { field.top - 1 - height } else { field.bottom + 1 };
        let least = if owner == ListOf::Voice { 255 } else { 120 }; // width
        let area = rect(field.left + 1, y, field.right.max(field.left + least) - 1, y + height);
        send(self.list, WM_SETREDRAW, 0, 0);
        send(self.list, LB_RESETCONTENT, 0, 0);
        for item in &items {
            send(self.list, LB_ADDSTRING, 0, HSTRING::from(item).as_ptr() as isize);
        }
        send(self.list, WM_SETREDRAW, 1, 0);
        unsafe {
            let _ = SetWindowPos(
                self.list,
                Some(HWND_TOP),
                area.left,
                area.top,
                area.right - area.left,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(self.list), None, true);
        }
        let place = items.iter().position(|item| item == marked).unwrap_or(0);
        send(self.list, LB_SETCURSEL, place, 0);
        self.items = items;
        self.opened = Some((owner, area));
        self.redraw(with_border(area));
    }

    fn close_list(&mut self) {
        if let Some((_, area)) = self.opened.take() {
            let _ = unsafe { ShowWindow(self.list, SW_HIDE) };
            self.redraw(with_border(area));
        }
    }

    /// The arrow of a field, or Down in it: open the full list. Again: close it.
    fn toggle_list(&mut self, owner: ListOf) {
        if self.opened.is_some_and(|(opened, _)| opened == owner) {
            return self.close_list();
        }
        let texts = |texts: &[&str]| texts.iter().map(|text| text.to_string()).collect::<Vec<_>>();
        let (items, marked) = match owner {
            ListOf::Hero => (hero_list(), self.chosen.clone()),
            ListOf::Team => (texts(&["radiant", "dire"]), team_name(self.team).into()),
            ListOf::Role => (texts(&ROLES), self.role.clone()),
            ListOf::Voice => (voice_list(), self.file.as_ref().map_or(String::new(), |file| voice_name(file.voice()))),
            ListOf::Cell => {
                let items = match self.editor_kind() {
                    Some(TEXT_CELL) => texts(&["[beep]", "[ping]"]),
                    Some(SIDE) => texts(&["common", "radiant", "dire"]),
                    Some(ROLE) => [texts(&["common"]), texts(&ROLES)].concat(),
                    Some(VOLUME) => (1..=10).rev().map(|step| format!("{}%", step * 10)).collect(),
                    Some(END) => texts(&["inf"]),
                    Some(SPEED) => texts(&["", "x1.5", "x2", "x3"]),
                    Some(TTS) => [vec![String::new()], voice_list()].concat(),
                    _ => return,
                };
                (items, read_text(self.cell_edit))
            }
        };
        self.open_list(owner, items, &marked, 10);
    }

    fn move_in_list(&mut self, step: isize) {
        let place = send(self.list, LB_GETCURSEL, 0, 0) + step;
        send(self.list, LB_SETCURSEL, place.clamp(0, self.items.len() as isize - 1) as usize, 0);
    }

    /// Take the marked item of the open list.
    fn choose_item(&mut self) {
        let Some((owner, _)) = self.opened else { return };
        let Some(item) = self.items.get(send(self.list, LB_GETCURSEL, 0, 0) as usize).cloned() else { return };
        self.close_list();
        match owner {
            ListOf::Hero => self.choose_hero(item),
            ListOf::Team => self.choose_team(if item == "dire" { Side::Dire } else { Side::Radiant }),
            ListOf::Role => self.choose_role(item),
            ListOf::Voice => self.change(|file| file.set_voice(voice_id(&item))),
            ListOf::Cell => {
                write_text(self.cell_edit, &item);
                self.finish_edit();
            }
        }
    }

    /// Enter, Escape and arrows work in an open list. Return true if the key was used.
    fn list_key(&mut self, key: VIRTUAL_KEY) -> bool {
        if self.opened.is_none() {
            return false;
        }
        match key {
            VK_RETURN => self.choose_item(),
            VK_ESCAPE => self.close_list(),
            VK_DOWN => self.move_in_list(1),
            VK_UP => self.move_in_list(-1),
            VK_NEXT => self.move_in_list(9),
            VK_PRIOR => self.move_in_list(-9),
            _ => return false,
        }
        true
    }

    // ---------------------------------------------------------------- hero

    /// The user typed in the hero field: show the names with this text.
    fn search_hero(&mut self) {
        let text = read_text(self.hero_edit);
        let part = text.trim().to_lowercase();
        if part.is_empty() || text == self.chosen {
            return self.close_list();
        }
        self.open_list(ListOf::Hero, search(hero_list(), &part), "", 8);
    }

    fn choose_hero(&mut self, name: String) {
        self.focus_on(Focus::Table);
        if name != self.chosen {
            self.leave(Next::Hero(name));
        }
    }

    /// Rules of the other team do not play. Works at once, also with unsaved changes, and is remembered for the next start.
    fn choose_team(&mut self, team: Side) {
        if team == self.team {
            return;
        }
        self.team = team;
        engine::lock().team = team;
        if let Err(error) = std::fs::write(root().join("last_team.txt"), team_name(team)) {
            log(&format!("Team ERROR: {error}"));
        }
        self.redraw(rect(0, BANNER, self.width, TOP));
        self.redraw_table();
    }

    /// The same for the role: rules of other roles do not play.
    fn choose_role(&mut self, role: String) {
        if role == self.role {
            return;
        }
        if let Err(error) = std::fs::write(root().join("last_role.txt"), &role) {
            log(&format!("Role ERROR: {error}"));
        }
        engine::lock().role = role.clone();
        self.role = role;
        self.redraw(rect(0, BANNER, self.width, TOP));
        self.redraw_table();
    }

    /// Hide the search and show the chosen hero again.
    fn close_hero(&mut self) {
        if self.opened.is_some_and(|(owner, _)| owner == ListOf::Hero) {
            self.close_list();
        }
        if read_text(self.hero_edit) != self.chosen {
            write_text(self.hero_edit, &self.chosen);
        }
        self.redraw(self.hero_area());
    }

    fn focus_on(&mut self, focus: Focus) {
        self.focus = focus;
        let _ = unsafe { SetFocus(Some(if focus == Focus::Hero { self.hero_edit } else { self.window })) };
        if focus == Focus::Hero {
            select_all(self.hero_edit);
        } else {
            self.close_hero();
        }
        self.redraw(rect(0, BANNER, self.width, TOP));
        self.redraw(rect(0, self.height - BOTTOM, self.width, self.height));
    }

    /// Tab goes through all parts of the window.
    fn next_focus(&mut self) {
        let mut all = vec![Focus::Hero, Focus::Team, Focus::Role, Focus::Voice];
        all.extend(BUTTONS.into_iter().filter(|&button| self.is_enabled(button)).map(Focus::Button));
        all.push(Focus::Table);
        let place = all.iter().position(|&focus| focus == self.focus).unwrap_or(all.len() - 1);
        let step = if is_down(VK_SHIFT) { all.len() - 1 } else { 1 };
        self.close_list();
        self.focus_on(all[(place + step) % all.len()]);
    }

    // ---------------------------------------------------------------- buttons

    fn is_enabled(&self, button: Button) -> bool {
        match button {
            Button::Reload => !self.searching,
            Button::Undo => !self.undo.is_empty(),
            Button::Redo => !self.redo.is_empty(),
            Button::Save => self.changed,
            Button::Mute | Button::Add => true,
        }
    }

    fn use_button(&mut self, button: Button) {
        if !self.is_enabled(button) {
            return;
        }
        match button {
            Button::Reload => self.reload_voices(),
            Button::Mute => {
                // works at once, for all sounds and speech. Reminders missed while muted are not played later
                sound::MUTED.fetch_xor(true, Relaxed);
                self.show_status("", RED);
                self.redraw(self.button_area(button));
            }
            Button::Add => self.add(),
            Button::Undo => self.go_back(false),
            Button::Redo => self.go_back(true),
            Button::Save => self.save(Next::Stay),
        }
    }

    fn set_volume(&mut self, volume: i32) {
        sound::set_volume(volume.clamp(0, 100) as u32);
        self.redraw(rect(self.width - 260, 98, self.width - 60, 136));
    }

    fn drag_volume(&mut self, x: i32) {
        self.set_volume((100.0 * f64::from(x - self.volume_area().left - 8) / f64::from(VOLUME_WIDTH - 16)).round() as i32);
    }

    /// Keep it for the next start, and beep to hear how loud it is.
    fn save_volume(&mut self) {
        if sound::volume() != sound::saved_volume() {
            if let Err(error) = sound::save_volume() {
                log(&format!("Volume ERROR: {error}"));
            }
            sound::beep();
        }
    }

    /// Help is DIM, problems are RED. Without text it shows if the app is muted.
    fn show_status(&mut self, text: &str, ink: u32) {
        self.status = (text.to_string(), ink);
        self.redraw(self.status_area());
    }

    /// Look for the voices of Windows again. It takes some time, so the window does not wait for it.
    fn reload_voices(&mut self) {
        self.searching = true;
        self.redraw(self.button_area(Button::Reload));
        self.show_status("Looking for voices...", DIM);
        let found = self.found.0.clone();
        std::thread::spawn(move || {
            let good = voices::update();
            if good {
                engine::lock().forget_file();
            }
            let _ = found.send(good); // tick() shows it
        });
    }

    /// Put the new voices in all lists and in the table. A cell that the user edits stays open.
    fn show_voices(&mut self, found: bool) {
        self.searching = false;
        let open = self.editor.map(|(line, column)| (line, column, read_text(self.cell_edit)));
        self.show_file();
        if let Some((line, column, text)) = open {
            self.select(line);
            self.edit(column);
            write_text(self.cell_edit, &text);
        }
        if found {
            self.show_status(&format!("{} voices found", voice_list().len()), DIM);
        } else {
            self.show_status("Can not load the voices", RED);
        }
    }

    // ---------------------------------------------------------------- saving

    /// Ask about unsaved changes, then go on.
    fn leave(&mut self, next: Next) {
        if self.changed {
            self.question = Some(Question::Unsaved(next));
        } else {
            self.go_on(next);
        }
    }

    fn go_on(&mut self, next: Next) {
        match next {
            Next::Stay => {}
            Next::Hero(name) => {
                engine::lock().hero = hero_id(&name); // the engine uses this hero at once
                if let Err(error) = std::fs::write(root().join("last_hero.txt"), &name) {
                    log(&format!("Hero ERROR: {error}"));
                }
                self.chosen = name;
                self.selected = None;
                (self.top, self.left) = (0, 0);
                self.close_editor();
                self.close_hero();
                self.load_file();
            }
            Next::Close => {
                let _ = unsafe { DestroyWindow(self.window) };
            }
        }
    }

    /// Write the file. The engine loads it with the next Dota data.
    fn save(&mut self, next: Next) {
        if !self.changed {
            self.go_on(next);
        } else if self.file_time.as_ref() != Some(&self.find_file()) {
            self.question = Some(Question::Overwrite(next)); // changed in another program
        } else {
            self.write_file(next);
        }
    }

    fn write_file(&mut self, next: Next) {
        let Some(file) = &self.file else { return };
        if let Err(error) = file.save() {
            self.question = Some(Question::Error(error.to_string()));
            return;
        }
        self.saved = file.lines.clone();
        self.file_time = Some(self.find_file());
        self.show_file();
        self.go_on(next);
    }

    /// The user closed the message box of this question.
    fn answer(&mut self, question: Question, answer: MESSAGEBOX_RESULT) {
        match question {
            Question::Delete(line, text) if answer == IDYES => {
                // the file can change on disk while the box is open
                if self.file.as_ref().is_some_and(|file| file.rows.contains_key(&line) && file.lines[line] == text) {
                    self.change(|file| file.delete(line));
                }
            }
            Question::Unsaved(next) if answer == IDYES => self.save(next),
            Question::Unsaved(next) if answer == IDNO => self.go_on(next),
            Question::Overwrite(next) if answer == IDYES => self.write_file(next),
            _ => {}
        }
    }

    // ---------------------------------------------------------------- mouse and keys

    fn mouse_down(&mut self, x: i32, y: i32) {
        self.show_tip(None);
        let hit = self.hit(x, y);
        self.point(hit);
        if hit == Hit::EditorArrow {
            if self.editor_kind() == Some(COUNT) {
                let area = self.editor_area();
                self.step_count(if y < (area.top + area.bottom) / 2 { 1 } else { -1 });
            } else {
                self.toggle_list(ListOf::Cell);
            }
            return;
        }
        let opened = self.opened.map(|(owner, _)| owner);
        let own = match hit {
            Hit::Hero => Some(ListOf::Hero),
            Hit::Team => Some(ListOf::Team),
            Hit::Role => Some(ListOf::Role),
            Hit::Voice => Some(ListOf::Voice),
            _ => None,
        };
        if own.is_none() || own != opened {
            self.close_list();
        }
        if !self.finish_edit() && matches!(hit, Hit::Check(_) | Hit::Cell(..) | Hit::Play(_) | Hit::Icon(..) | Hit::CheckAll) {
            return; // wrong value, stay in the cell
        }
        if hit != Hit::Hero && unsafe { GetFocus() } == self.hero_edit {
            self.focus_on(Focus::Table);
        }
        let layout = self.layout();
        let (down, right) = self.thumbs(&layout);
        self.press = match hit {
            Hit::Button(button) => Press::Button(button),
            Hit::Volume => Press::Volume,
            Hit::Border(column) => Press::Border { column, from: x - self.widths[column] },
            Hit::ScrollDown if contains(&down, x, y) => Press::ScrollDown(y - down.top),
            Hit::ScrollDown => Press::ScrollDown((down.bottom - down.top) / 2),
            Hit::ScrollRight if contains(&right, x, y) => Press::ScrollRight(x - right.left),
            Hit::ScrollRight => Press::ScrollRight((right.right - right.left) / 2),
            Hit::ScrollArrow(arrow) => Press::ScrollArrow(arrow),
            Hit::Cell(row, _) => Press::Row { row, y, moved: false },
            _ => Press::None,
        };
        if self.press != Press::None {
            unsafe { SetCapture(self.window) };
        }
        if let Hit::Check(row) | Hit::Cell(row, _) | Hit::Play(row) | Hit::Icon(row, _) = hit {
            self.focus_on(Focus::Table);
            self.select(self.rows[row].line);
        }
        match hit {
            Hit::Hero => {
                self.focus_on(Focus::Hero);
                self.toggle_list(ListOf::Hero);
            }
            Hit::Team => {
                self.focus_on(Focus::Team);
                self.toggle_list(ListOf::Team);
            }
            Hit::Role => {
                self.focus_on(Focus::Role);
                self.toggle_list(ListOf::Role);
            }
            Hit::Voice => {
                self.focus_on(Focus::Voice);
                self.toggle_list(ListOf::Voice);
            }
            Hit::CheckAll if !self.rows.is_empty() => self.change(ReminderFile::toggle_all),
            Hit::Check(_) => self.toggle(),
            Hit::Play(row) => self.play_row(row),
            Hit::Icon(_, 0) => self.duplicate(),
            Hit::Icon(..) => self.delete(),
            Hit::Volume | Hit::ScrollDown | Hit::ScrollRight => self.mouse_move(x, y),
            Hit::ScrollArrow(_) => self.scroll_arrow(300), // a short click scrolls only once
            _ => {}
        }
    }

    fn mouse_move(&mut self, x: i32, y: i32) {
        match self.press {
            Press::None | Press::Button(_) | Press::ScrollArrow(_) => self.point(self.hit(x, y)),
            Press::Volume => self.drag_volume(x),
            Press::Border { column, from } => {
                self.widths[column] = (x - from).max(40);
                self.scroll(self.top as i32, self.left);
                self.redraw_table();
            }
            Press::Row { row, y: start, moved } if moved || (y - start).abs() > 6 => {
                self.press = Press::Row { row, y: start, moved: true };
                let body = self.layout().body;
                let step = if y < body.top { -1 } else { i32::from(y > body.bottom) };
                self.scroll(self.top as i32 + step, self.left);
                let place = self.top as i32 + (y - body.top + ROW / 2).div_euclid(ROW);
                self.drop = Some(place.clamp(0, self.rows.len() as i32) as usize);
                self.redraw_table();
                unsafe { SetCursor(LoadCursorW(None, IDC_SIZEALL).ok()) };
            }
            Press::Row { .. } => {}
            Press::ScrollDown(grab) => {
                let layout = self.layout();
                let (thumb, bar) = (self.thumbs(&layout).0, layout.down);
                let space = f64::from((bar.bottom - bar.top - (thumb.bottom - thumb.top)).max(1));
                let more = self.rows.len().saturating_sub(layout.visible) as f64;
                self.scroll((f64::from(y - grab - bar.top) * more / space).round() as i32, self.left);
            }
            Press::ScrollRight(grab) => {
                let layout = self.layout();
                let (thumb, bar) = (self.thumbs(&layout).1, layout.right);
                let space = (bar.right - bar.left - (thumb.right - thumb.left)).max(1);
                let more = self.table_width() - (layout.body.right - layout.body.left);
                self.scroll(self.top as i32, (x - grab - bar.left) * more / space);
            }
        }
    }

    /// Scroll one step while an arrow is pressed and the mouse is on it. Again after `wait` milliseconds.
    fn scroll_arrow(&mut self, wait: u32) {
        let Press::ScrollArrow(arrow) = self.press else {
            let _ = unsafe { KillTimer(Some(self.window), ARROW_TIMER) };
            return;
        };
        if self.hover == Hit::ScrollArrow(arrow) {
            let (down, right) = [(-1, 0), (1, 0), (0, -30), (0, 30)][arrow];
            self.scroll(self.top as i32 + down, self.left + right);
        }
        unsafe { SetTimer(Some(self.window), ARROW_TIMER, wait, None) };
    }

    /// The mouse is over something else now: light it, and show its name.
    fn point(&mut self, hit: Hit) {
        if hit == self.hover {
            return;
        }
        let old = std::mem::replace(&mut self.hover, hit);
        self.redraw_hit(old);
        self.redraw_hit(hit);
        self.show_tip(None);
        unsafe {
            if matches!(hit, Hit::Button(_) | Hit::Volume) && self.press == Press::None {
                SetTimer(Some(self.window), TIP_TIMER, 400, None);
            } else {
                let _ = KillTimer(Some(self.window), TIP_TIMER);
            }
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.window,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut track);
        }
        if self.editor.is_none() {
            match (old, hit) {
                (_, Hit::Play(row)) => self.show_status(self.play_name(row), DIM),
                (_, Hit::Icon(_, icon)) => self.show_status(ROW_ICONS[icon].2, DIM),
                (Hit::Play(_) | Hit::Icon(..), _) => self.show_status("", RED),
                _ => {}
            }
        }
    }

    fn mouse_up(&mut self, x: i32, y: i32) {
        let press = std::mem::replace(&mut self.press, Press::None);
        let _ = unsafe { ReleaseCapture() };
        let hit = self.hit(x, y);
        match press {
            Press::Button(button) if hit == Hit::Button(button) => self.use_button(button),
            Press::Volume => self.save_volume(),
            Press::Row { row, moved: true, .. } => {
                self.redraw_table();
                if let Some(place) = self.drop.take() {
                    self.drop_row(row, place);
                }
            }
            // a click without dragging
            Press::Row { row, .. } => {
                if let Hit::Cell(now, Some(column)) = hit
                    && now == row
                {
                    self.edit(column);
                }
            }
            Press::ScrollDown(_) | Press::ScrollRight(_) | Press::ScrollArrow(_) => self.redraw_table(),
            _ => {}
        }
        self.point(hit);
    }

    /// Put a dragged row in front of another one.
    fn drop_row(&mut self, row: usize, place: usize) {
        let (Some(from), Some(file)) = (self.rows.get(row), &self.file) else { return };
        if place == row || place == row + 1 {
            return; // the same place
        }
        let from = from.line;
        let to = self.rows.get(place).map_or(file.end(), |row| row.line);
        self.change(|file| file.shift(from, to));
        let line = to - usize::from(to > from);
        self.select(line);
        self.see(line);
    }

    /// Another window took the mouse: forget the dragging.
    fn mouse_lost(&mut self) {
        if self.press != Press::None {
            self.press = Press::None;
            self.drop = None;
            self.redraw_table();
        }
    }

    fn wheel(&mut self, x: i32, y: i32, up: bool) {
        let step = if up { -1 } else { 1 };
        if self.hit(x, y) == Hit::Volume {
            self.set_volume(sound::volume() as i32 - step * 5);
            self.save_volume();
        } else if self.opened.is_none() && is_down(VK_SHIFT) {
            self.scroll(self.top as i32, self.left + step * 60);
        } else if self.opened.is_none() {
            self.scroll(self.top as i32 + step, self.left);
        }
    }

    /// Ctrl+Z and Ctrl+Y work everywhere.
    fn undo_key(&mut self, key: VIRTUAL_KEY) -> bool {
        let used = is_down(VK_CONTROL) && (key == VK_Z || key == VK_Y);
        if used {
            self.go_back(key == VK_Y);
        }
        used
    }

    /// Keys while no text field is open.
    fn window_key(&mut self, key: VIRTUAL_KEY) {
        if self.undo_key(key) || self.list_key(key) {
            return;
        }
        match (self.focus, key) {
            (_, VK_TAB) => self.next_focus(),
            (Focus::Team, VK_DOWN | VK_SPACE | VK_RETURN) => self.toggle_list(ListOf::Team),
            (Focus::Role, VK_DOWN | VK_SPACE | VK_RETURN) => self.toggle_list(ListOf::Role),
            (Focus::Voice, VK_DOWN | VK_SPACE | VK_RETURN) => self.toggle_list(ListOf::Voice),
            (Focus::Button(button), VK_SPACE | VK_RETURN) => self.use_button(button),
            (Focus::Table, VK_RETURN) => self.edit(0),
            (Focus::Table, VK_SPACE) => self.toggle(),
            (Focus::Table, VK_DELETE) => self.delete(),
            (Focus::Table, VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT) if !self.rows.is_empty() => {
                let page = self.layout().visible as i32;
                let step = match key {
                    VK_UP => -1,
                    VK_DOWN => 1,
                    VK_PRIOR => -page,
                    _ => page,
                };
                let row = self.selected_row().map_or(0, |row| row as i32 + step).clamp(0, self.rows.len() as i32 - 1);
                let line = self.rows[row as usize].line;
                self.select(line);
                self.see(line);
            }
            _ => {}
        }
    }

    /// Keys in a text field. Return true if the field must not get the key.
    fn field_key(&mut self, field: HWND, key: VIRTUAL_KEY) -> bool {
        if self.undo_key(key) || self.list_key(key) {
            return true;
        }
        if field == self.hero_edit {
            match key {
                VK_DOWN => self.toggle_list(ListOf::Hero),
                VK_TAB => self.next_focus(),
                VK_ESCAPE => self.focus_on(Focus::Table),
                _ => return false,
            }
            return true;
        }
        let count = self.editor_kind() == Some(COUNT);
        match key {
            VK_RETURN => {
                self.finish_edit();
            }
            VK_ESCAPE => self.close_editor(),
            VK_TAB => self.next_cell(is_down(VK_SHIFT)),
            VK_UP if count => self.step_count(1),
            VK_DOWN if count => self.step_count(-1),
            VK_DOWN => self.toggle_list(ListOf::Cell),
            _ => return false,
        }
        true
    }

    fn resize(&mut self, width: i32, height: i32) {
        self.close_list();
        self.canvas = Canvas::new(width, height);
        (self.width, self.height) = (width, height);
        self.scroll(self.top as i32, self.left);
        self.redraw_all();
    }

    fn cursor(&self, x: i32, y: i32) -> PCWSTR {
        match self.hit(x, y) {
            Hit::Volume | Hit::Play(_) | Hit::Icon(..) => IDC_HAND,
            Hit::Border(_) => IDC_SIZEWE,
            _ => IDC_ARROW,
        }
    }

    /// The window has the keys again, for example after another program. An open cell gets them back.
    fn got_focus(&mut self) {
        if self.editor.is_some() {
            let _ = unsafe { SetFocus(Some(self.cell_edit)) };
        } else if self.focus == Focus::Hero {
            self.focus = Focus::Table;
        }
    }
}

// -------------------------------------------------------------------- messages of Windows

/// Radiant or Dire, as in the list and in last_team.txt.
fn team_name(team: Side) -> &'static str {
    if team == Side::Dire { "dire" } else { "radiant" }
}

/// None if the app is already working: Windows called us from inside of one of its functions.
fn with_app<T>(action: impl FnOnce(&mut App) -> T) -> Option<T> {
    let result = APP.with(|app| app.try_borrow_mut().ok()?.as_mut().map(action));
    ask_questions();
    result
}

/// Message boxes, after the app is ready with its work. The window lives on while one is open.
fn ask_questions() {
    let next = || {
        APP.with(|app| {
            let mut app = app.try_borrow_mut().ok()?;
            let app = app.as_mut()?;
            Some((app.window, app.question.take()?))
        })
    };
    while let Some((window, question)) = next() {
        let (title, text, style) = match &question {
            Question::Delete(_, line) => {
                let [text, ..] = split_row(line.trim().trim_start_matches("//"));
                let text = if text.is_empty() { "(empty)" } else { &text };
                ("Delete rule", format!("Delete this rule?\n\n{text}"), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2)
            }
            Question::Unsaved(_) => ("Not saved", "Save changes?".into(), MB_YESNOCANCEL | MB_ICONQUESTION),
            Question::Overwrite(_) => {
                ("File changed", "This file was changed in another program. Overwrite it?".into(), MB_YESNO | MB_ICONQUESTION)
            }
            Question::Error(error) => ("Not saved", error.clone(), MB_OK | MB_ICONERROR),
        };
        let answer = unsafe { MessageBoxW(Some(window), &HSTRING::from(text), &HSTRING::from(title), style) };
        APP.with(|app| {
            if let Ok(mut app) = app.try_borrow_mut()
                && let Some(app) = app.as_mut()
            {
                app.answer(question, answer);
            }
        });
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    let (x, y) = (i32::from(b.0 as i16), i32::from((b.0 >> 16) as i16)); // of a mouse message
    let to_client = |x, y| {
        let mut point = POINT { x, y };
        let _ = unsafe { ScreenToClient(window, &mut point) };
        (point.x, point.y)
    };
    let done = match message {
        // these can come while the app works, so they do not use it
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            Some(())
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => return field_colors(HDC(a.0 as *mut _)),
        WM_DRAWITEM => {
            draw_item(unsafe { &*(b.0 as *const DRAWITEMSTRUCT) });
            return LRESULT(1);
        }
        WM_GETMINMAXINFO => {
            let (x, y) = window_size(1138, 380);
            unsafe { (*(b.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x, y } };
            Some(())
        }

        WM_PAINT => with_app(App::paint),
        WM_SIZE if a.0 != SIZE_MINIMIZED as usize => with_app(|app| app.resize(x, y)),
        WM_TIMER if a.0 == TICK_TIMER => with_app(App::tick),
        WM_TIMER if a.0 == ARROW_TIMER => with_app(|app| app.scroll_arrow(50)),
        WM_TIMER => with_app(|app| {
            let _ = unsafe { KillTimer(Some(window), TIP_TIMER) };
            app.show_tip(Some(app.hover));
        }),
        WM_LBUTTONDOWN => with_app(|app| app.mouse_down(x, y)),
        WM_MOUSEMOVE => with_app(|app| app.mouse_move(x, y)),
        WM_LBUTTONUP => with_app(|app| app.mouse_up(x, y)),
        WM_CAPTURECHANGED => with_app(App::mouse_lost),
        WM_MOUSELEAVE => with_app(|app| app.point(Hit::None)),
        WM_MOUSEWHEEL => {
            let (x, y) = to_client(x, y);
            with_app(|app| app.wheel(x, y, (a.0 >> 16) as i16 > 0))
        }
        WM_SETCURSOR if HWND(a.0 as *mut _) == window && b.0 as u32 & 0xffff == HTCLIENT => {
            let mut point = POINT::default();
            let _ = unsafe { GetCursorPos(&mut point) };
            let (x, y) = to_client(point.x, point.y);
            let cursor = with_app(|app| app.cursor(x, y)).unwrap_or(IDC_ARROW);
            unsafe { SetCursor(LoadCursorW(None, cursor).ok()) };
            return LRESULT(1);
        }
        WM_KEYDOWN => with_app(|app| app.window_key(VIRTUAL_KEY(a.0 as u16))),
        WM_SETFOCUS => with_app(App::got_focus),
        WM_COMMAND => with_app(|app| {
            if HWND(b.0 as *mut _) == app.hero_edit {
                match (a.0 >> 16) as u32 {
                    EN_CHANGE => app.search_hero(),
                    EN_KILLFOCUS => app.close_hero(),
                    _ => {}
                }
            }
        }),
        WM_CLOSE => with_app(|app| app.leave(Next::Close)),
        _ => None,
    };
    match done {
        Some(()) => LRESULT(0),
        None => unsafe { DefWindowProcW(window, message, a, b) },
    }
}

/// Text fields: some keys belong to the window.
unsafe extern "system" fn field_proc(field: HWND, message: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    let used = match message {
        WM_KEYDOWN => with_app(|app| app.field_key(field, VIRTUAL_KEY(a.0 as u16))) == Some(true),
        // Tab, Enter, Escape, Ctrl+Y, Ctrl+Z: Windows would only beep, or undo itself
        WM_CHAR => matches!(a.0, 9 | 13 | 27 | 25 | 26),
        // first click in the hero field: select all, ready to type
        WM_LBUTTONDOWN if unsafe { GetFocus() } != field => {
            with_app(|app| {
                if field == app.hero_edit {
                    app.close_list();
                    app.finish_edit();
                    app.focus_on(Focus::Hero);
                }
                field == app.hero_edit
            }) == Some(true)
        }
        _ => false,
    };
    if used {
        return LRESULT(0);
    }
    unsafe { CallWindowProcW(OLD_EDIT.get(), field, message, a, b) }
}

/// Open list: the mouse marks an item, a click takes it. The text field keeps the focus.
unsafe extern "system" fn list_proc(list: HWND, message: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    match message {
        WM_MOUSEMOVE => {
            let found = send(list, LB_ITEMFROMPOINT, 0, b.0);
            if found >> 16 == 0 && found != send(list, LB_GETCURSEL, 0, 0) {
                send(list, LB_SETCURSEL, found as usize, 0);
            }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {}
        WM_LBUTTONUP => {
            with_app(App::choose_item);
        }
        _ => return unsafe { CallWindowProcW(OLD_LIST.get(), list, message, a, b) },
    }
    LRESULT(0)
}

fn field_colors(dc: HDC) -> LRESULT {
    thread_local!(static BRUSH: HBRUSH = unsafe { CreateSolidBrush(color(PANEL)) });
    unsafe {
        SetTextColor(dc, color(TEXT));
        SetBkColor(dc, color(PANEL));
    }
    LRESULT(BRUSH.with(|brush| brush.0 as isize))
}

/// One item of the open list.
fn draw_item(item: &DRAWITEMSTRUCT) {
    if item.itemID == u32::MAX {
        return; // empty list
    }
    let marked = item.itemState.0 & ODS_SELECTED.0 != 0;
    let mut text = vec![0u16; send(item.hwndItem, LB_GETTEXTLEN, item.itemID as usize, 0).max(0) as usize + 1];
    send(item.hwndItem, LB_GETTEXT, item.itemID as usize, text.as_mut_ptr() as isize);
    text.pop(); // the 0 at the end
    let mut area = item.rcItem;
    unsafe {
        let brush = CreateSolidBrush(color(if marked { SELECTED } else { PANEL }));
        FillRect(item.hDC, &area, brush);
        let _ = DeleteObject(brush.into());
        area.left += 5;
        let old = SelectObject(item.hDC, font(Font::Text).into());
        SetBkMode(item.hDC, TRANSPARENT);
        SetTextColor(item.hDC, color(if marked { WHITE } else { TEXT }));
        if !text.is_empty() {
            DrawTextW(item.hDC, &mut text, &mut area, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        }
        SelectObject(item.hDC, old);
    }
}

/// Size of the window with its borders.
fn window_size(width: i32, height: i32) -> (i32, i32) {
    let mut area = rect(0, 0, width, height);
    let _ = unsafe { AdjustWindowRectEx(&mut area, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0)) };
    (area.right - area.left, area.bottom - area.top)
}

pub fn show_error(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(TITLE), MB_OK | MB_ICONERROR) };
}

/// Open the window. Returns when the user closed it.
pub fn run() {
    if let Err(error) = open_window() {
        return show_error(&error.to_string());
    }
    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn open_window() -> windows::core::Result<()> {
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS); // Dota goes first
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let icon =
            |size| LoadImageW(Some(instance), PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, size, size, LR_DEFAULTCOLOR);
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: HICON(icon(32)?.0),
            lpszClassName: w!("Dota2Reminder"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let (width, height) = window_size(1382, 640);
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let title = HSTRING::from(TITLE);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            &title,
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )?;
        send(window, WM_SETICON, ICON_SMALL as usize, icon(16)?.0 as isize);
        let dark = 1i32;
        let _ = DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), 4); // old Windows versions ignore it

        let child = |class: PCWSTR, style: WINDOW_STYLE| {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                None,
                WS_CHILD | WS_CLIPSIBLINGS | style,
                0,
                0,
                10,
                10,
                Some(window),
                None,
                Some(instance),
                None,
            )
        };
        let hero_edit = child(w!("EDIT"), WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))?;
        let cell_edit = child(w!("EDIT"), WINDOW_STYLE(ES_AUTOHSCROLL as u32))?;
        for field in [hero_edit, cell_edit] {
            send(field, WM_SETFONT, font(Font::Text).0 as usize, 0);
            send(field, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
            let old = SetWindowLongPtrW(field, GWLP_WNDPROC, field_proc as *const () as isize);
            OLD_EDIT.set(std::mem::transmute::<isize, WNDPROC>(old));
        }
        MoveWindow(hero_edit, 64, 107, 180, 19, false)?;
        let list =
            child(w!("LISTBOX"), WS_VSCROLL | WINDOW_STYLE((LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT) as u32))?;
        send(list, LB_SETITEMHEIGHT, 0, LIST_ROW as isize);
        let _ = SetWindowTheme(list, w!("DarkMode_Explorer"), None); // dark scrollbar
        let old = SetWindowLongPtrW(list, GWLP_WNDPROC, list_proc as *const () as isize);
        OLD_LIST.set(std::mem::transmute::<isize, WNDPROC>(old));

        let mut size = RECT::default();
        GetClientRect(window, &mut size)?;
        let mut app = App::new(window, hero_edit, cell_edit, list);
        app.resize(size.right, size.bottom);
        app.load_file();
        APP.set(Some(app));
        with_app(App::tick); // starts the timer
        let _ = ShowWindow(window, SW_SHOWDEFAULT);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(hero_id("Nature's Prophet"), "natures_prophet");
        assert_eq!(hero_id("Anti-Mage"), "anti_mage");
        assert_eq!([voice_id("3 Microsoft Zira"), voice_id("Microsoft Zira"), voice_id("")], ["3", "Microsoft Zira", ""]);
        assert_eq!([None, Some(-65), Some(3661)].map(clock_text), ["--:--", "-01:05", "61:01"]);
        let heroes = ["Anti-Mage", "Magnus", "Pudge"].map(String::from).to_vec();
        assert_eq!(search(heroes, "ma"), ["Magnus", "Anti-Mage"]);
    }

    #[test]
    fn scrollbars() {
        assert_eq!(App::thumb(100, 0, 5, 10), (0, 50));
        assert_eq!(App::thumb(100, 5, 5, 10), (50, 50));
        assert_eq!(App::thumb(100, 0, 10, 5), (0, 100));
    }
}
