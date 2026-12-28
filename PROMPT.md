Create a Dota 2 audio reminder app for Windows in Rust.
It reads the game clock from Dota 2 and plays beeps or speaks text at set times.

## Rules
- Simple code, basic features. Native Windows API with the `windows` crate, no GUI crate. Other crates only `serde_json`, `png`, and `winresource` for the build.
- Reminders are audio only: no overlay, no screen reading. One simple window to edit reminders.
- All reminders come from text files. The only one in code is "Clock is 0 seconds." at 0:00, to check sync.

## Files
Rust code in `src`, pictures and texts in `assets`. All of `assets` and the Dota config are inside the exe, so it works in any folder. All files that the user or the app changes are in `%APPDATA%\Dota2Reminder`: `reminders`, `last_hero.txt`, `last_team.txt`, `last_role.txt`, `volume.txt`, `TTS_options.txt`. The first start makes this folder, and copies these files if they are next to the exe.
- `src/main.rs`: start, `--setup` and `--voices`. `src/gui.rs`: the window
- `src/draw.rs`: colors, fonts and drawing. `assets/banner_day.png`, `assets/banner_night.png`: picture on top, `assets/planets.png`: three planets for hour, minute and second. Put all pictures inside the exe
- `src/engine.rs`: server and timing. `src/rules.rs`: reads one reminder line. `src/file.rs`: edits a reminder file
- `src/sound.rs`: sound and speech
- `reminders/default.txt`, `reminders/oracle.txt`: reminder files
- `assets/heroes.txt`: all Dota 2 hero names, one per line
- `last_hero.txt`: hero chosen last time, `last_team.txt`: team chosen last time (`radiant` or `dire`), `last_role.txt`: role chosen last time, `volume.txt`: volume of the app
- `TTS_options.txt`: installed voices with ids. Make it at the first start
- `assets/default.txt`: first `default.txt`, without a voice
- `src/voices.rs`, `tts_options.bat`: fill `TTS_options.txt`
- `gamestate_integration_runes.cfg`: Dota config
- `src/setup.rs`, `setup.bat`: install
- `build.bat`: makes `Dota2Reminder.exe` in the project folder with cargo: one file, no console. `build.rs` puts icon and manifest in it
- `icon.ico`: icon of the window, taskbar and exe, 16 to 256 px: orrery like the one of Oracle: gold sun with a moon crescent at its bottom left, teal plate, three orbits with one planet each, outer ring with six red gems, wide at the bottom, thin at the top with a gap (part of the design, not broken), gold pointer at the bottom. Simpler for small sizes
- `icon.svg`: the same icon, animated with CSS: the planets are the clock (inner = hour, middle = minute, outer = second) and show the PC time when opened in a browser. Show it on top of the README
- `README.md`: how to install and use the app
- `CLAUDE.md`: short docs: files, how it works, reminder format, rules
- `AGENTS.md`: one line that points to `CLAUDE.md`
- `.gitignore`: `TTS_options.txt`, `last_hero.txt`, `volume.txt`, `.root`, `target/`, `*.exe`

Every .bat file: `@echo off`, `cd /d "%~dp0"`, run the exe or cargo, `pause`.
`setup.bat` and `tts_options.bat` stop with a message if the exe is missing. The exe attaches to the console of the .bat file to show its messages.

## Data from Dota (Game State Integration)
Dota sends JSON with HTTP POST to `http://127.0.0.1:44444`. Config file:

```
"Rune reminder"
{
    "uri"        "http://127.0.0.1:44444"
    "timeout"    "5.0"
    "buffer"     "0.050"
    "throttle"   "0.1"
    "heartbeat"  "0.1"
    "data"
    {
        "map"    "1"
    }
}
```

- Used fields: `map.clock_time`, `map.matchid`, `map.game_state`, `map.paused`. `map` can be missing.
- Clock is negative before 0:00. Dota cuts off the decimals: -49.5 comes as -49, and 0 comes for 2 seconds.
- Run reminders only when `game_state` is `DOTA_GAMERULES_STATE_PRE_GAME` or `DOTA_GAMERULES_STATE_GAME_IN_PROGRESS`.
- Answer 200 first, then do the work.

## Which file is loaded
- The user chooses the hero in the window, Dota does not send it. Use the choice at once, also during a match. Remember it for the next start.
- File name is the hero name in small letters, `_` for spaces and hyphens, no apostrophes: Shadow Fiend is `reminders/shadow_fiend.txt`.
- No file for this hero: load `reminders/default.txt`.
- Load at match start and when another hero is chosen. At match start say "oracle reminders ready."
- No `default.txt` too: say "No reminder file."
- File changed on disk during a match: load it again with the next Dota data, without app restart. Say something only if it has a bad line. Do not play reminders again that were already played.

## Reminder file format
```
// comment line
/* comment block */
TTS: 1

reminder     | start | end | interval  | reading speed | count | voice |
[beep]       | 00:00 | inf | 00:15     |               |       |       |
ping runes   | 00:00 | inf | 02:00     | x2            |       | 2     |
```

- `[beep]` and `[ping]` = sound. All other text is spoken, without quotes. Ignore quotes of old files.
- `start`, `end`, `interval` are mm:ss of game time. Start can be negative, like -01:00.
- `end` is `inf` or a time. A reminder exactly at the end time still plays.
- `count`: how many times in a row the text or sound plays each time, 1 to 20.
- `voice`: id from `TTS_options.txt`, only for this row.
- `side`: `common`, `radiant` or `dire`, one more cell at the end. Old files do not have this column, add its name to the header line with the first rule that has a side.
- `volume`: 0% to 100% of the volume of the app, only for this row, the cell after `side`. Like `side`, old files do not have it.
- `role`: `common`, `hard support`, `support`, `mid lane`, `safe lane` or `off lane`, the last cell. Like `side`, old files do not have it.
- `TTS:` line: voice of the whole file, id or full voice name.
- Empty cells: start = 00:00, end = inf, interval = play once, speed = x1, count = 1, voice = voice of the `TTS:` line, side = common, volume = 100%, role = common.
- Missing cells at the end of a row are fine. Skip the header row.
- Bad row (bad time, unknown id, unknown sound in [ ], no text): skip it, print it, and say "oracle reminders have a bad line."

## Timing
- Dota sends late, and sometimes nothing for 11 seconds while the game goes on. Count the seconds in the app in its own thread, play reminders from this clock, and correct it with every message. The first message after such a hole has an old clock: ignore a clock that is behind, unless it is still behind after 1 second. Stop it while `map.paused` is true, or if Dota repeats the same clock. No data for 15 seconds (45 while paused): no match.
- Rules with the side of the other team, or with another role than the one of the player, do not play. The user chooses team and role in the window, it works at once.
- Every reminder plays once per due time. Remember what was already played.
- The clock can jump: speech can be up to 5 seconds late, a sound only 2 seconds. Later than that: skip it.
- New match id: forget what was played. Same id after a disconnect: keep it.
- Bot and demo games have match id 0. There, a clock that goes back more than 5 seconds means a new match.

## Sound
- `beep`: 800 Hz, 0.25 sec, once. `ping`: 1500 Hz, 0.15 sec, 3 times with 0.08 sec pauses.
- Beeps are as loud as speech at every volume: 0.19 (beep) and 0.15 (ping) at volume 100, and 0.25 dB quieter for each step below, because SAPI does the same with speech. Volume 0 = silent.
- Make the wav data in memory, and play it with `PlaySoundW`.
- Play in a thread, so the server never waits. Rules of the same second play one after another, top row first: wait until a text was spoken.

## Speech
- Use SAPI (`ISpVoice`). Look for voices in `Speech` and also in `Speech_OneCore` of the registry, there are more voices.
- One thread speaks all texts. Mute stops the text that is being spoken.
- Wrong voice name: use the Windows default voice.
- Speed x1 is rate 0 and x3 is rate 10: `rate = round(10 * log(speed, 3))`, limited to -10..10.

## TTS_options.txt
`Dota2Reminder.exe --voices` finds all voices, keeps only voices that can be selected, and writes:

```
id | voice                         | language | gender
1  | Microsoft Hazel Desktop       | en-GB    | Female
2  | Microsoft Zira Desktop        | en-US    | Female
```

When it runs again, old voices keep their id and new voices get the next free id.

## App start
- Set the process to below normal priority, Dota goes first.
- If the port is used, show "Already running, or port is used by another program." and exit.
- Play 1 beep as a sound test, then print "Waiting for match...".

## Speed
The app runs beside a game, so it must use very little CPU.
- The server sleeps until Dota sends data.
- One timer for the window, 4 times per second. Draw only what changed.
- Draw nothing while the window is minimized, or while one other window, like Dota, is on all 4 corners of it. Show the right state again within 250 ms after that.
- Read files again only if their time of last change is new.

## Window
One native window that draws everything itself in a bitmap, text fields and lists are controls of Windows. The server runs in a background thread. Closing the window stops the app.
- Top: hero combobox, "Side" combobox with radiant and dire for the team of the player (works at once, remember it, not part of the file), role combobox with the 5 roles (the same, hard support at the first start), "Default TTS" (the `TTS:` line of the file), a button beside it that looks for the voices again in the background and updates all voice lists, and on the right a Mute / Unmute button. Mute silences all sounds and speech at once, is not saved, and missed reminders are not played later. Show "MUTED" next to the clock. Left of the button a volume bar, 0 to 100%, for beeps and speech. Click, drag or mouse wheel. Remember it, and beep once after a change.
- Hero combobox: "Default", then heroes with their own file, then all other heroes. Type a part of the name to search: show a list of matches below it. Enter, arrows and click choose. Escape goes back to the chosen hero.
- Look: modern dark theme like the Dota 2 hero Oracle: night blue, teal, gold, flat buttons, dark title bar, Consolas for all text (it is part of Windows, do not include the font file). Banner on top with own drawn orrery, day sky with clouds or night sky with stars like in the game (night if no match), hero name and file on the left, big game clock in Consolas on the right with a small caption (GAME TIME, or WAITING FOR MATCH and --:--). White digits with a teal glow, from pictures. Sun or moon beside it: night if `nightstalker_night` is true or `daytime` is false in Dota's `map` data, never count minutes, because some heroes change day and night. The planets of the orrery move and show hour, minute and second of the PC time.
- All table columns can be resized freely with the mouse, also the first one. Show a horizontal scrollbar if they do not fit.
- Middle: table with all reminders, same columns as the file. Bad rows are red.
- Bottom: Add, Undo, Redo, "Save and apply", and on the right "MUTED" while muted.
- Edit in the table: one click on a cell, or Enter, opens a field over the cell: Enter = ready, Tab = next cell, Escape = cancel. Show a short hint at the bottom right, in red if the value is wrong. `count` is a number control, reminder, volume (100% to 10%), side (common, radiant, dire), role (common and the 5 roles), end, TTS and speed have a list.
- Column with a play icon right after the reminder column: reads the text once (or plays the sound once), with the voice, speed and volume of the row, as the table shows it, also if the rule is off or not saved. While it plays the icon is a red stop icon, a click stops it. Play on another row, or a change of the table, stops the old one. Never stop reminders of the match with it.
- Icons at the end of each row: duplicate and delete, delete turns red under the mouse. The Delete key works too. Ask before deleting. Rows can be dragged to another place, a gold line shows where.
- Add makes an empty rule below the selected one and opens its text. A rule without text is always disabled, it turns on when it gets a text.
- Changes stay in the table until "Save and apply" writes the file. Unsaved changes: show it in the title, and ask before choosing another hero or closing.
- All buttons show only an icon, the name shows as a tip under the mouse.
- Columns in the window: checkbox, reminder, play icon, volume, side, role, start, interval, end, count, TTS, reading speed. The file keeps its own order. TTS shows id and name of the voice.
- One line is called a rule. Each rule has a checkbox on the left, click or Space key: on / off. The checkbox in the header turns all rules on, or all off if all are on. It shows a line if only some are on.
- Rules for the other team or another role: fade the whole row by 70%, also its checkbox and icons, on the darker window color, so it looks different from a rule that is off. This is a second way of being off: it does not change the checkbox, and these rules can still be edited.
- Dim the rules that are off, and rules that will not play again in this match.
- When a rule plays, its row glows gold and fades out in 4 seconds, also if it is selected or the app is muted.
- The checkbox turns a row off by putting `//` in front of it in the file, and on again. A commented line with at least 6 `|` is a disabled row, other comments are not shown in the table.
- Duplicate puts a copy below the selected row and selects it. Rows that differ in any column all play.
- Undo and Redo (also Ctrl+Z, Ctrl+Y): for add, edit, duplicate, delete, enable, disable and default TTS. History stays after saving, and is cleared when another hero is chosen or the file changed in another program.
- Hero without a file: show a copy of `default.txt`. Save makes the file of this hero.
- The window only edits the text files, and keeps comments, empty lines and all other rows as they are. Save to a temp file, then replace the old file.
- Files edited in another program: refresh the table. If there are unsaved changes, keep them and ask before overwriting.

## Setup
`Dota2Reminder.exe --setup`, safe to run again:
1. Find Steam in the registry (`HKCU\Software\Valve\Steam`, `SteamPath`). Look for `dota 2 beta` in all libraries from `steamapps\libraryfolders.vdf`.
2. Copy the config to `dota 2 beta\game\dota\cfg\gamestate_integration`. If Dota is not found, print where to copy it by hand.
3. Check if Steam has the Dota launch option `-gamestateintegration`. Only read Steam files, never change them. If it is missing, print how to add it.
4. Ask "Start with Windows? y/N (Enter = no)". y: write the exe in the registry key `Run` of the user. Enter or anything else: delete it, so it is off by default.
5. Print "Restart Dota, then run Dota2Reminder.exe".

## First reminders
`default.txt`:

```
TTS: 1

reminder     | start | end | interval  | reading speed | count | voice |
[beep]       | 00:00 | inf | 00:15     |               |       |       |
ping runes   | 00:00 | inf | 02:00     | x2            |       |       |
```

`oracle.txt`:

```
TTS: 4

reminder                   | start | end   | interval  | reading speed | count | voice |
60  Ping  Prognosticate!   | 05:00 | inf   | 02:00     |               |       | 1     |
30  Ping  Prognosticate!   | 05:30 | inf   | 02:00     |               |       | 1     |
15  Ping  Prognosticate!   | 05:45 | inf   | 02:00     |               |       | 1     |
[beep]                     | 01:59 | inf   | 02:00     |               |       |       |
now Ping  Prognosticate!   | 06:00 | inf   | 02:00     |               |       | 3     |
Gank mid.                  | 05:00 | 13:00 | 02:00     |               |       | 3     |
30  Lotus.                 | 02:30 | 10:00 | 03:00     |               |       |       |
10  Lotus.                 | 02:50 | 10:00 | 03:00     |               |       |       |
now Lotus.                 | 02:55 | 10:00 | 03:00     |               |       |       |
```

Voice ids can be different on another computer. Run `tts_options.bat` first, then use ids that exist.
Put a short comment about the format at the top of both files.

## Test
Send fake Dota data for a whole match with sound muted. Check:
- file of the chosen hero and default file are loaded correctly
- times, end, count and speed are correct
- only [beep] and [ping] play a sound
- every row uses the right voice
- bad rows are skipped
- add, edit and delete in the window work during a match, and comments in the file stay
