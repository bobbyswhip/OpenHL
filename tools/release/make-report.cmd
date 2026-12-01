@echo off
rem Writes one text file to send with a bug report, then opens its folder.
"%~dp0openhl.exe" report
if exist "%LOCALAPPDATA%\OpenHL\reports" start "" "%LOCALAPPDATA%\OpenHL\reports"
pause
