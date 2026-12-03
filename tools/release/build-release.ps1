<#
.SYNOPSIS
  Builds the OpenHL player and server bundles (docs/release/RELEASE.md).

.DESCRIPTION
  From the source tree this script sits in:
    1. hashes the sources (crates, vendor, Cargo.toml/lock, .cargo/config.toml, assets) into a
       source id; the build stamp is <version>+<first 12 hex digits>;
    2. builds `openhl` and `openhl-server` in release mode with `--locked` (the shared
       target\agents dir, 4 jobs, below-normal priority), unless -SkipBuild;
    3. stages:
         <Out>\<version>\player\  openhl.exe, assets\ (our own data files, no game content),
                                  tools\binkhelper\ (the Unreal-built portrait sidecar + its
                                  app-local VC++ runtime, if available), licences, README.txt,
                                  make-report.cmd, send-report.cmd, openhl-build.txt
         <Out>\<version>\server\  openhl-server.exe, licences, README-SERVER.txt,
                                  start-server.cmd, openhl-build.txt
    4. writes manifest.json (version, stamp, protocol id, toolchain, every file's size + SHA-256)
       and zips each bundle (+ SHA256SUMS.txt).
  No game files are ever copied. Nothing is downloaded. An existing <version> folder is moved
  aside (renamed), never deleted.

.PARAMETER Version   Defaults to [workspace.package] version in Cargo.toml.
.PARAMETER Out       Defaults to %LOCALAPPDATA%\OpenHL\scratch\release.
.PARAMETER SkipBuild Package the exes already in target\agents\release (stamp still recorded).
.PARAMETER BinkHelper Path to binkhelper.exe (default: %LOCALAPPDATA%\OpenHL\tools\binkhelper\binkhelper.exe).
.PARAMETER NoZip     Stage folders only.
#>
param(
    [string]$Version,
    [string]$Out = (Join-Path $env:LOCALAPPDATA 'OpenHL\scratch\release'),
    [switch]$SkipBuild,
    [string]$BinkHelper = (Join-Path $env:LOCALAPPDATA 'OpenHL\tools\binkhelper\binkhelper.exe'),
    [switch]$NoZip
)
$ErrorActionPreference = 'Stop'
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$Target = Join-Path $Repo 'target\agents'
$Quiet = Join-Path $env:LOCALAPPDATA 'OpenHL\scratch\testqueue\QUIET.lock'

function Say($m) { Write-Host "[release] $m" }
. (Join-Path $PSScriptRoot 'zip-bundle.ps1')

function Get-Sha256($path) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $fs = [IO.File]::OpenRead($path)
    try { return ([BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-', '').ToLower() } finally { $fs.Dispose(); $sha.Dispose() }
}

function Get-TextSha256([string]$text) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text))) -replace '-', '').ToLower() } finally { $sha.Dispose() }
}

# ---- version, protocol ----------------------------------------------------------------------
$cargoToml = [IO.File]::ReadAllText((Join-Path $Repo 'Cargo.toml'))
if (-not $Version) {
    $m = [regex]::Match($cargoToml, '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw 'no [workspace.package] version in Cargo.toml' }
    $Version = $m.Groups[1].Value
}
$net = [IO.File]::ReadAllText((Join-Path $Repo 'crates\shared\src\net.rs'))
$pm = [regex]::Match($net, 'pub const PROTOCOL_ID: u64 = (0x[0-9a-fA-F_]+);')
if (-not $pm.Success) { throw 'PROTOCOL_ID not found in crates\shared\src\net.rs' }
$Protocol = '0x' + ($pm.Groups[1].Value.Substring(2) -replace '_', '').ToLower()

# ---- source id + build ------------------------------------------------------------------------
# The bundle is a snapshot of the tree at build START: the source hash is taken then, and the build
# must not see an edit while it runs (cargo could compile a half-edited file). If a source changes
# between build start and build end, it rebuilds once; edits after the build ended don't matter.
function Get-SourceFiles {
    $list = New-Object System.Collections.Generic.List[string]
    foreach ($r in @('crates', 'vendor', 'assets', 'tools\release', 'plugins')) {
        $d = Join-Path $Repo $r
        if (Test-Path $d) {
            Get-ChildItem -LiteralPath $d -Recurse -File | Where-Object {
                $_.FullName -notmatch '\\(target|node_modules|obj|bin)\\' -and $_.Extension -notin @('.log', '.png', '.tmp')
            } | ForEach-Object { $list.Add($_.FullName) }
        }
    }
    foreach ($f in @('Cargo.toml', 'Cargo.lock', '.cargo\config.toml', 'rust-toolchain.toml', 'rust-toolchain')) {
        $p = Join-Path $Repo $f
        if (Test-Path $p) { $list.Add($p) }
    }
    return , $list
}

function Invoke-Cargo([string]$cargoArgs, [string]$failHint) {
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = 'cargo'
    $psi.Arguments = $cargoArgs
    $psi.WorkingDirectory = $Repo
    $psi.UseShellExecute = $false
    $psi.EnvironmentVariables['CARGO_TARGET_DIR'] = $Target
    $psi.EnvironmentVariables['CARGO_BUILD_JOBS'] = '4'
    $proc = [Diagnostics.Process]::Start($psi)
    try { $proc.PriorityClass = 'BelowNormal' } catch { }
    $proc.WaitForExit()
    if ($proc.ExitCode -ne 0) { throw "cargo $cargoArgs failed (exit $($proc.ExitCode)). $failHint" }
}

$BuildStart = $null
for ($attempt = 1; ; $attempt++) {
    if (-not $SkipBuild) {
        while (Test-Path $Quiet) { Say 'QUIET.lock present (a timing run); waiting 60 s'; Start-Sleep -Seconds 60 }
    }
    $BuildStart = (Get-Date).ToUniversalTime()
    Say 'hashing sources'
    $files = Get-SourceFiles
    $lines = $files | ForEach-Object { $_.Substring($Repo.Length + 1).Replace('\', '/') + ' ' + (Get-Sha256 $_) } | Sort-Object
    $SourceHash = Get-TextSha256 (($lines -join "`n") + "`n")
    $Stamp = "$Version+$($SourceHash.Substring(0, 12))"
    Say "version $Version, stamp $Stamp, protocol $Protocol ($($files.Count) source files), build start $($BuildStart.ToString('u'))"
    if ($SkipBuild) { break }
    Say 'cargo build --release --locked -p client -p server (target\agents, 4 jobs, below normal)'
    Invoke-Cargo 'build --release --locked -p client -p server' ''
    # First-party server plugins (docs/design/plugins.md §19): WebAssembly components.
    Say 'cargo build --release --locked --manifest-path plugins\Cargo.toml --target wasm32-wasip2'
    Invoke-Cargo 'build --release --locked --manifest-path plugins\Cargo.toml --target wasm32-wasip2' "Usual causes: plugins\Cargo.lock out of date after a workspace change (the plugin owner refreshes it; --locked never does), or the 'wasm32-wasip2' target missing ('rustup target add wasm32-wasip2')."
    $BuildEnd = (Get-Date).ToUniversalTime()
    $during = Get-SourceFiles | Where-Object { $t = (Get-Item -LiteralPath $_).LastWriteTimeUtc; $t -ge $BuildStart -and $t -le $BuildEnd }
    if (-not $during) { break }
    $names = ($during | ForEach-Object { $_.Substring($Repo.Length + 1) } | Select-Object -First 5) -join ', '
    if ($attempt -ge 2) { throw "sources changed during the build again ($names): ask for a short code freeze, then re-run" }
    Say "sources changed during the build ($names); rebuilding once"
}
$clientExe = Join-Path $Target 'release\openhl.exe'
$serverExe = Join-Path $Target 'release\openhl-server.exe'
foreach ($e in @($clientExe, $serverExe)) { if (-not (Test-Path $e)) { throw "missing $e (build first or drop -SkipBuild)" } }
if ($SkipBuild) {
    # No build here, so no snapshot guarantee: say so loudly (the manifest records it too).
    Write-Warning '-SkipBuild: the exes were not built by this run; the source hash is the tree NOW, which may not match them. Never use -SkipBuild for a release candidate.'
}

# The generated property docs must match the server's registry. Checked before anything is staged,
# so a stale-docs failure never leaves a half-staged bundle (the previous one stays in place).
& $serverExe props dump --out (Join-Path $Repo 'docs\properties') --check
if ($LASTEXITCODE -ne 0) { throw 'docs/properties is stale: run `openhl-server props dump --out docs/properties` to regenerate it (nothing was staged)' }

# ---- stage ----------------------------------------------------------------------------------
$Dest = Join-Path $Out $Version
if (Test-Path $Dest) {
    $aside = "$Dest.old-$(Get-Date -Format 'yyyyMMdd-HHmmss')"
    Say "moving the previous $Version bundle aside to $aside"
    Move-Item -LiteralPath $Dest -Destination $aside
}
$Player = Join-Path $Dest 'player'
$Server = Join-Path $Dest 'server'
New-Item -ItemType Directory -Force -Path $Player, $Server | Out-Null

Copy-Item $clientExe $Player
Copy-Item $serverExe $Server
# RC83: the launcher's Servers > Host starts openhl-server from the player's own folder when the
# server bundle isn't unzipped beside it (crates/client/src/launcher/host.rs).
Copy-Item $serverExe $Player
Copy-Item -Recurse (Join-Path $Repo 'assets') (Join-Path $Player 'assets')
# Licence texts of every crate statically linked into the exes (MIT/Apache/BSD/Zlib notices must
# travel with the binaries): collected from Cargo.lock and the local crate sources, no network.
$crateLic = Join-Path $Dest 'THIRD_PARTY-CRATES.txt'
# The exact build graph (normal deps of client + server for this target, resolved features), offline.
$crateTree = Join-Path $Dest 'cargo-tree.txt'
Push-Location $Repo
try { & cargo tree --locked --offline -p client -p server -e normal --target x86_64-pc-windows-msvc --prefix none -f 'CRATE#{p}#{l}' | Out-File -Encoding utf8 $crateTree }
finally { Pop-Location }
if ($LASTEXITCODE -ne 0) { throw 'cargo tree failed (the bundle is incomplete; do not use it)' }
& python (Join-Path $PSScriptRoot 'crate_licenses.py') --tree $crateTree --out $crateLic
if ($LASTEXITCODE -ne 0 -or -not (Test-Path $crateLic)) { throw 'crate licence collection failed (the bundle is incomplete; do not use it)' }
foreach ($b in @($Player, $Server)) {
    [IO.File]::WriteAllText((Join-Path $b 'openhl-build.txt'), "$Stamp`n")
    $lic = Join-Path $b 'licenses'
    New-Item -ItemType Directory -Force -Path $lic | Out-Null
    Copy-Item (Join-Path $Repo 'THIRD_PARTY.md') $lic
    Copy-Item (Join-Path $PSScriptRoot 'NOTICE.txt') $lic
    Copy-Item $crateLic $lic
}

# Portrait sidecar (T02): the Unreal-built binkhelper + the VC++ runtime it links (app-local,
# Microsoft's redistributable files from the Build Tools' Redist folder).
$bink = 'not shipped'
if (Test-Path $BinkHelper) {
    $bdir = Join-Path $Player 'tools\binkhelper'
    New-Item -ItemType Directory -Force -Path $bdir | Out-Null
    Copy-Item $BinkHelper $bdir
    Copy-Item (Join-Path $Repo 'tools\binkhelper\README.md') (Join-Path $bdir 'README.md')
    Copy-Item (Join-Path $Repo 'tools\binkhelper\LICENSE') (Join-Path $bdir 'LICENSE.txt')
    $crt = Get-ChildItem -Directory -ErrorAction SilentlyContinue `
        "${env:ProgramFiles(x86)}\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT", `
        "$env:ProgramFiles\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT" |
        Sort-Object FullName | Select-Object -Last 1
    if ($crt) {
        foreach ($dll in @('msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')) { Copy-Item (Join-Path $crt.FullName $dll) $bdir }
        $bink = "shipped (+ VC++ runtime from $($crt.FullName))"
    } else {
        $bink = 'shipped WITHOUT the VC++ runtime DLLs (no Build Tools Redist folder found): needs the VC++ 2015-2022 x64 runtime, which Hogwarts Legacy itself installs'
        Write-Warning $bink
    }
} else {
    Write-Warning "binkhelper not found at $BinkHelper (build it with tools\binkhelper\build.ps1): paintings will stay stills"
}

Copy-Item (Join-Path $PSScriptRoot 'README-PLAYER.txt') (Join-Path $Player 'README.txt')
Copy-Item (Join-Path $PSScriptRoot 'README-SERVER.txt') (Join-Path $Server 'README-SERVER.txt')
Copy-Item (Join-Path $PSScriptRoot 'make-report.cmd') $Player
Copy-Item (Join-Path $PSScriptRoot 'send-report.cmd') $Player
Copy-Item (Join-Path $PSScriptRoot 'start-server.cmd') $Server
# Server hosting guide (docs/release/server-hosting.md: public hosting, ports, backups, db check).
Copy-Item (Join-Path $Repo 'docs\release\server-hosting.md') (Join-Path $Server 'server-hosting.md')

# Server plugins (docs/design/plugins.md §19.1): plugins\<id>\{plugin.toml, plugin.wasm,
# config.default.toml}.
$wasmDir = Join-Path $Target 'wasm32-wasip2\release'
# The SDK sample (hello-world) is for plugin authors, not a server feature: it stays out of the bundle.
# openhl-schedules is held back from 1.0: it still places students by the pre-rc183 rule.
# pack-demo is the content-pack sample: its own workspace, built by whoever tries it.
$samples = @('hello-world', 'sdk-examples', 'openhl-schedules', 'pack-demo')
foreach ($p in Get-ChildItem -Directory (Join-Path $Repo 'plugins') | Where-Object { (Test-Path (Join-Path $_.FullName 'plugin.toml')) -and ($samples -notcontains $_.Name) }) {
    $wasm = Join-Path $wasmDir (($p.Name -replace '-', '_') + '.wasm')
    if (-not (Test-Path $wasm)) { throw "missing $wasm (plugin build)" }
    $pd = Join-Path $Server "plugins\$($p.Name)"
    New-Item -ItemType Directory -Force -Path $pd | Out-Null
    Copy-Item (Join-Path $p.FullName 'plugin.toml') $pd
    Copy-Item $wasm (Join-Path $pd 'plugin.wasm')
    $cfg = Join-Path $p.FullName 'config.default.toml'
    if (Test-Path $cfg) { Copy-Item $cfg $pd }
}
foreach ($l in @('LICENSE', 'LICENSE-PLUGINS.md')) {
    $src = Join-Path $Repo $l
    if (Test-Path $src) { foreach ($b in @($Player, $Server)) { Copy-Item $src (Join-Path $b 'licenses') } }
}

# Guard: nothing from the game may be in a bundle.
$forbidden = Get-ChildItem -Recurse -File $Dest | Where-Object { $_.Extension -in @('.pak', '.utoc', '.ucas', '.uasset', '.uexp', '.bk2', '.sqlite', '.glb', '.ktx2', '.wem', '.bnk', '.ogg') }
if ($forbidden) { throw "game-derived file types in the bundle: $($forbidden.FullName -join ', ')" }

# ---- manifest -------------------------------------------------------------------------------
function Get-Tool($cmd) { try { return (& $cmd -V 2>$null | Out-String).Trim() } catch { return '' } }
$entries = Get-ChildItem -Recurse -File $Dest | Sort-Object FullName | ForEach-Object {
    [ordered]@{ path = $_.FullName.Substring($Dest.Length + 1).Replace('\', '/'); size = $_.Length; sha256 = (Get-Sha256 $_.FullName) }
}
$manifest = [ordered]@{
    name         = 'OpenHL'
    version      = $Version
    build        = $Stamp
    protocol     = $Protocol
    cache_format = ([regex]::Match([IO.File]::ReadAllText((Join-Path $Repo 'crates\hlassets\src\cache.rs')), 'pub const FORMAT_VERSION: u32 = (\d+);').Groups[1].Value)
    source_sha256 = $SourceHash
    build_start_utc = $(if ($SkipBuild) { 'unknown (-SkipBuild: exes not built by this run)' } else { $BuildStart.ToString('yyyy-MM-ddTHH:mm:ssZ') })
    built_utc    = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    target       = 'x86_64-pc-windows-msvc (static CRT)'
    rustc        = (Get-Tool 'rustc')
    cargo        = (Get-Tool 'cargo')
    binkhelper   = $bink
    files        = @($entries)
}
[IO.File]::WriteAllText((Join-Path $Dest 'manifest.json'), ($manifest | ConvertTo-Json -Depth 5))

# ---- archives -------------------------------------------------------------------------------
if (-not $NoZip) {
    $sums = @()
    foreach ($kind in @('player', 'server')) {
        $zip = Join-Path $Dest "OpenHL-$Version-windows-x64-$kind.zip"
        # Forward-slash entry names (zip-bundle.ps1): Compress-Archive's backslashes flatten on unzip.
        New-BundleZip (Join-Path $Dest $kind) $zip
        $sums += "$(Get-Sha256 $zip)  $(Split-Path $zip -Leaf)"
    }
    [IO.File]::WriteAllText((Join-Path $Dest 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"))
}
Say "done: $Dest"
Say "  player: $Player"
Say "  server: $Server"
Say "  binkhelper: $bink"
