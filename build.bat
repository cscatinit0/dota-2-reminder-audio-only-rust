@echo off
rem Makes Dota2Reminder.exe in this folder. Close the app first.
cd /d "%~dp0"
cargo --version || (echo Install Rust from https://rustup.rs first & pause & exit /b 1)
rem Without this the exe contains the name of your Windows user
set "CARGO_ENCODED_RUSTFLAGS=--remap-path-prefix=%USERPROFILE%=user"
cargo build --release || (echo Build failed. & pause & exit /b 1)
copy /y target\release\Dota2Reminder.exe . >nul || (echo Can not replace Dota2Reminder.exe. If the app is open, close it and try again. & pause & exit /b 1)
rem Explorer remembers old icons, this refreshes them
ie4uinit.exe -show
echo Done: Dota2Reminder.exe
pause
