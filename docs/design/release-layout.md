# Release layout and the installer

One layout serves every download: GitHub Releases, the website, and a local test server. The
installer (`crates/installer`, `OpenHL-Setup.exe`) and the website both follow this page.

## Base URL

Everything hangs off ONE base URL, `<base>`, with no trailing slash:

| Where | `<base>` |
|---|---|
| GitHub Releases | `https://github.com/bobbyswhip/OpenHL/releases` |
| Website / local test | `http://127.0.0.1:<port>/releases` (any host; `https` in production) |

Two paths under it, the same ones GitHub serves:

- `<base>/latest/download/<asset>`: the newest release (on a static site, a copy of the newest tag folder);
- `<base>/download/<tag>/<asset>`: one release, `<tag>` = `v<version>`, e.g. `v1.0.0`.

## Assets of one release

Flat names (GitHub assets have no folders):

| Asset | What |
|---|---|
| `OpenHL-Setup.exe` | the installer; the website's download button is `<base>/latest/download/OpenHL-Setup.exe` |
| `OpenHL-windows-x64.json` | the release manifest (below); fixed name, so `latest/download/` finds it |
| `OpenHL-windows-x64.json.sig` | optional: Ed25519 signature of the manifest's exact bytes (64 raw bytes) |
| `OpenHL-<version>-windows-x64-player.zip` | the player bundle (the installer's archive) |
| `OpenHL-<version>-windows-x64-server.zip` | the server bundle (people who host; not used by the installer) |
| `SHA256SUMS.txt` | `<sha256>  <asset>` for every asset above |

## The manifest (`OpenHL-windows-x64.json`)

```json
{
  "format": 1,
  "name": "OpenHL",
  "version": "1.0.0",
  "tag": "v1.0.0",
  "build": "1.0.0+d27b359420cd",
  "protocol": "0x4f484c5f4d33003d",
  "launch": "openhl.exe",
  "archive": { "name": "OpenHL-1.0.0-windows-x64-player.zip", "size": 107156267, "sha256": "<64 hex>" },
  "setup": { "name": "OpenHL-Setup.exe", "size": 812032, "sha256": "<64 hex>" },
  "files": [
    { "path": "openhl.exe", "size": 123, "sha256": "<64 hex>" },
    { "path": "assets/animsets/biped.ron", "size": 45, "sha256": "<64 hex>" }
  ]
}
```

- `format`: 1. A reader refuses any other number (a future format gets a new number).
- `files`: every file of the install, relative to the install folder, `/`-separated. The archive's
  entries are exactly these paths with exactly these bytes. Unknown fields are ignored.
- `launch`: the file the installer starts afterwards; it is one of `files`.
- The archive is fetched from `<base>/download/<tag>/<archive.name>`.
- `setup` (optional): the release's installer, fetched the same way when the installed copy differs,
  so the copy the game runs for "Update OpenHL" is never older than the release.
- `notes` (optional, after `files`): the version's CHANGELOG.md section (Markdown, at most 8 KiB),
  which `release-layout.ps1` passes as `--pack ... --notes <file>`; the game's update popup shows it.

A path is refused (the whole manifest is) if it is empty, absolute, has a drive letter or `:`,
a `\`, an empty, `.` or `..` component, a component ending in `.` or space, a control character,
a Windows device name (`CON`, `NUL`, `COM1`...), more than 260 characters, a case-insensitive
duplicate, or names the installer's own files (`.openhl-setup/`, `openhl-install.json`,
`OpenHL-Setup.exe`).

## What the installer does

1. Reads `<base>/latest/download/OpenHL-windows-x64.json` (and `.sig` when a public key is built in).
2. Hashes the installed files; only files whose SHA-256 differs are replaced.
3. If anything differs: downloads the archive into `<install>/.openhl-setup/` (resumes a partial
   download), checks its size and SHA-256, extracts only the needed files by manifest path (never by
   the zip's own names), checks each file's SHA-256, then swaps them in. A failed swap puts every
   old file back; a crash mid-swap is rolled back on the next run. Files no longer in the release
   are removed; files the installer never wrote are never touched.
4. Writes `openhl-install.json` (the manifest it installed), puts the release's installer at
   `<install>/OpenHL-Setup.exe`, creates the Start-menu shortcut (and the desktop one on first
   install; deleting it keeps it deleted) and a Start-menu **Update OpenHL** that opens that copy
   of the installer (an update or repair that never starts the game, for a version that crashes
   at start), registers the per-user uninstall entry, and registers
   the `openhl://` URL protocol for the current user (website links open the game):
   `HKCU\Software\Classes\openhl` with the default value `URL:OpenHL`, an empty `URL Protocol`
   value, and `shell\open\command` = `"<install>\openhl.exe" "%1"` (exactly one quoted exe and one
   quoted argument; an update re-points it at the current install; uninstall removes the key). The
   game parses the link itself and strictly (docs/design/launcher.md "Links").
5. Starts `launch`, unless Hogwarts Legacy wasn't found (it says so; the game asks for the folder).

Install folder: `%LOCALAPPDATA%\Programs\OpenHL` (per-user, no admin). The player's data stays
in `%LOCALAPPDATA%\OpenHL` (settings, characters, cache); uninstall never touches it, nor the
Hogwarts Legacy install.

Re-running `OpenHL-Setup.exe` is the update. The game's "Update OpenHL" button runs
`<install>/OpenHL-Setup.exe --update`, which updates and starts the game again.

### Command line

`OpenHL-Setup.exe [--update] [--uninstall] [--quiet] [--source <base>] [--dir <folder>] [--no-launch]
[--no-shortcuts] [--start-menu <folder>] [--desktop <folder>] [--reg-key <HKCU subkey>] [--classes-key <HKCU subkey>]`

- `--quiet`: no window; progress on stdout; exit code 0 = done.
- `--source` or `OPENHL_RELEASE_URL`: the `<base>` (else the one built in, `release::DEFAULT_SOURCE`).
- `--dir`, `--start-menu`, `--desktop`, `--reg-key`, `--classes-key`: test locations instead of the
  real ones. With `--reg-key` the `openhl` protocol goes under `<reg-key>\Classes` (never the real
  `Software\Classes`) unless `--classes-key` names the key to use.
- `--pack <bundle> --out <folder> [--setup <exe>]`: writes the release assets from a `build-release.ps1` bundle
  (used by `tools/release/release-layout.ps1`).

## Signing

The manifest carries every file's SHA-256 and is fetched over HTTPS. A signature adds protection
against a compromised release host. `release::PUBLIC_KEY` is empty until the maintainers create a
key; while empty, `.sig` is not fetched. Once it is set, a missing or wrong `.sig` is refused.
The private key never enters the repository. See `crates/installer/src/release.rs` for the
commands.

## Code signing (SmartScreen, Smart App Control)

The exes are unsigned today. A browser marks a downloaded `OpenHL-Setup.exe` as from the internet:

- SmartScreen (Smart App Control off): "Windows protected your PC", unknown publisher;
  *More info* > *Run anyway* starts it.
- Smart App Control on: an unsigned app without Microsoft cloud reputation is blocked, with no
  *Run anyway*. Files the installer downloads carry no internet mark, but Smart App Control checks
  every exe and DLL it starts, so `openhl.exe`, `openhl-server.exe` and `binkhelper.exe` can be
  blocked the same way.

Signing every shipped exe and DLL with a certificate from a CA Windows trusts is what lets Smart
App Control allow them; SmartScreen's warning fades as the signed files build reputation. The
maintainers choose the certificate (a cloud signing service, an OV certificate on a hardware key,
or an open-source signing program); `signtool sign /fd sha256 /tr <timestamp URL> /td sha256` then
runs on the staged files before `tools/release/release-layout.ps1` packs them.

## Building the release assets

```
tools\release\build-release.ps1          # stages <version>\player, server, manifest.json, zips
tools\release\release-layout.ps1         # builds OpenHL-Setup.exe, writes <version>\release\
```

`release-layout.ps1` refuses a bundle whose files no longer match its manifest or whose zip holds
anything else. Upload `<version>\release\*` to the GitHub release `v<version>`.
