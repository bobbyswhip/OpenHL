<#
.SYNOPSIS
  Writes the release assets the installer and the website download (docs/design/release-layout.md)
  from a bundle build-release.ps1 staged.

.DESCRIPTION
  1. builds OpenHL-Setup.exe (`cargo build --release --locked -p installer`, target\agents), unless
     -Setup names an exe or -SkipBuild;
  2. runs `OpenHL-Setup.exe --pack <Bundle> --out <Out> --notes <CHANGELOG.md's section for the
     version>`, which checks every staged file and the player zip against the bundle's
     manifest.json and writes, flat:
       OpenHL-windows-x64.json, OpenHL-<version>-windows-x64-player.zip,
       OpenHL-<version>-windows-x64-server.zip, OpenHL-Setup.exe, SHA256SUMS.txt
  Upload those files to the GitHub release tagged v<version> (or copy them to
  <site>/releases/download/v<version>/ and <site>/releases/latest/download/). Nothing is uploaded here.

.PARAMETER Bundle   The staged <version> folder. Default: %LOCALAPPDATA%\OpenHL\scratch\release\<workspace version>.
.PARAMETER Out      Default: <Bundle>\release (must not exist or be empty).
.PARAMETER Setup    An OpenHL-Setup.exe to publish instead of building one.
.PARAMETER SkipBuild Use target\agents\release\OpenHL-Setup.exe as it is.
#>
param(
    [string]$Bundle,
    [string]$Out,
    [string]$Setup,
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$Target = Join-Path $Repo 'target\agents'
function Say($m) { Write-Host "[release-layout] $m" }

if (-not $Bundle) {
    $m = [regex]::Match([IO.File]::ReadAllText((Join-Path $Repo 'Cargo.toml')), '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw 'no [workspace.package] version in Cargo.toml' }
    $Bundle = Join-Path $env:LOCALAPPDATA "OpenHL\scratch\release\$($m.Groups[1].Value)"
}
if (-not (Test-Path (Join-Path $Bundle 'manifest.json'))) { throw "$Bundle has no manifest.json (run build-release.ps1 first)" }
if (-not $Out) { $Out = Join-Path $Bundle 'release' }

if (-not $Setup) {
    $Setup = Join-Path $Target 'release\OpenHL-Setup.exe'
    if (-not $SkipBuild) {
        $quiet = Join-Path $env:LOCALAPPDATA 'OpenHL\scratch\testqueue\QUIET.lock'
        while (Test-Path $quiet) { Say 'QUIET.lock present; waiting 60 s'; Start-Sleep -Seconds 60 }
        Say 'cargo build --release --locked -p installer'
        $psi = New-Object Diagnostics.ProcessStartInfo
        $psi.FileName = 'cargo'
        $psi.Arguments = 'build --release --locked -p installer'
        $psi.WorkingDirectory = $Repo
        $psi.UseShellExecute = $false
        $psi.EnvironmentVariables['CARGO_TARGET_DIR'] = $Target
        $psi.EnvironmentVariables['CARGO_BUILD_JOBS'] = '4'
        $proc = [Diagnostics.Process]::Start($psi)
        try { $proc.PriorityClass = 'BelowNormal' } catch { }
        $proc.WaitForExit()
        if ($proc.ExitCode -ne 0) { throw "cargo build -p installer failed (exit $($proc.ExitCode))" }
    }
}
if (-not (Test-Path $Setup)) { throw "missing $Setup" }

# The manifest's `notes`: CHANGELOG.md's `## [<version>]` section, without its heading (UTF-8 both ways).
$version = (ConvertFrom-Json ([IO.File]::ReadAllText((Join-Path $Bundle 'manifest.json')))).version
$changelog = [IO.File]::ReadAllText((Join-Path $Repo 'CHANGELOG.md'), [Text.Encoding]::UTF8)
$m = [regex]::Match($changelog, '(?ms)^## \[' + [regex]::Escape($version) + '\][^\n]*\n(.*?)(?=^## \[|\z)')
$notesArgs = @()
$notesFile = $null
if ($m.Success -and $m.Groups[1].Value.Trim()) {
    $notesFile = Join-Path ([IO.Path]::GetTempPath()) ("openhl-notes-{0}.md" -f [guid]::NewGuid())
    [IO.File]::WriteAllText($notesFile, $m.Groups[1].Value, (New-Object Text.UTF8Encoding $false))
    $notesArgs = @('--notes', $notesFile)
} else {
    Say "CHANGELOG.md has no [$version] section: no release notes"
}

Say "packing $Bundle -> $Out"
# Piped: OpenHL-Setup.exe is a windowed exe, which PowerShell would not wait for otherwise.
try {
    & $Setup --pack $Bundle --out $Out --setup $Setup @notesArgs | ForEach-Object { Say $_ }
    if ($LASTEXITCODE -ne 0) { throw "OpenHL-Setup --pack failed (exit $LASTEXITCODE)" }
} finally {
    if ($notesFile) { Remove-Item -LiteralPath $notesFile -ErrorAction SilentlyContinue }
}
Get-ChildItem -LiteralPath $Out | ForEach-Object { Say ("  {0,-48} {1,12:N0} bytes" -f $_.Name, $_.Length) }
