@echo off
rem Sends a bug report you wrote (a text or Markdown file): drop the file on this, or run
rem send-report.cmd <file>. See: openhl report --help
if "%~1"=="" (
  "%~dp0openhl.exe" report --help
) else (
  "%~dp0openhl.exe" report %1
)
set rc=%errorlevel%
rem Opened from Explorer: keep the window open to read the result.
echo %cmdcmdline% | find /i "%~0" >nul && pause
exit /b %rc%
