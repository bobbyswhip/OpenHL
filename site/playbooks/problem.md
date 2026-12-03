---
name: openhl-report
title: Report an OpenHL problem
description: Writes a bug report for a player in Markdown and sends it to the OpenHL team with openhl report.
---

# Report an OpenHL problem

You are helping a player send a bug report to the OpenHL team. OpenHL is a multiplayer game built on
the player's own copy of Hogwarts Legacy. The report goes to the team as written, so be accurate.

## How to run

- Do every step yourself in PowerShell. Pause only where a step says **Human**.
- Write only what you saw or the player told you. Say "not checked" otherwise.
- Never put passwords, sign-in tokens, email addresses or other players' names in the report.

## 1. Find OpenHL

The installer puts it in `%LOCALAPPDATA%\Programs\OpenHL`:

```powershell
$openhl = "$env:LOCALAPPDATA\Programs\OpenHL\openhl.exe"
Test-Path $openhl
& $openhl --version
& $openhl report --help
```

If it is not there, ask the **Human** where `openhl.exe` is (a player zip unpacks it anywhere).

## 2. Gather

- **Human:** what happened, what they expected, and the steps to make it happen again.
- The newest log: `Get-ChildItem "$env:LOCALAPPDATA\OpenHL\logs" | Sort-Object LastWriteTime | Select-Object -Last 3`.
  Copy the `ERROR` and `WARN` lines near the problem (a few, not the whole log).
- The PC: Windows version, CPU, RAM, GPU (`Get-CimInstance Win32_VideoController | Select-Object Name, DriverVersion`).

## 3. Write

Save it as UTF-8 Markdown, at most 48 KB. The first line is the title:

```markdown
# Lumos goes dark after entering the Great Hall

## What happened
...

## Steps
1. ...

## Expected
...

## PC
Windows 11 26200, Ryzen 7 5800X, 32 GB, RTX 3070 (driver 566.36)

## Log lines
    ERROR client::...
```

```powershell
Set-Content -Path "$env:TEMP\openhl-report.md" -Value $text -Encoding utf8
```

## 4. Send

Show the player the file, then:

```powershell
& $openhl report "$env:TEMP\openhl-report.md"
$LASTEXITCODE
```

Add `--attach-log` to also send the end of the newest log and the hardware summary (names and
addresses are taken out).

- `Report sent.`: done. `Already received.` or `Already sent.`: the team has this text already.
- Exit code 1 prints why: too large (shorten it), too many reports (try again when it says),
  or no connection (try again later).

## 5. Report

Tell the human:

```
Sent:     <Report sent. / Already received. / not sent: reason>
Title:    <the first line>
Log:      <attached / not attached>
```
