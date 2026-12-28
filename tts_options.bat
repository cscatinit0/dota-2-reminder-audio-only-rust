@echo off
cd /d "%~dp0"
if not exist Dota2Reminder.exe (echo Dota2Reminder.exe is missing, run build.bat first & pause & exit /b 1)
"%~dp0Dota2Reminder.exe" --voices
pause
