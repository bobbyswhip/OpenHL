# Builds binkhelper.exe with Unreal Engine's UnrealBuildTool (Shipping, Win64) OUTSIDE the repo:
#   sources are staged to  %LOCALAPPDATA%\OpenHL\build\binkhelper   (UBT writes Intermediate/Binaries there)
#   the exe is copied to   %LOCALAPPDATA%\OpenHL\tools\binkhelper\binkhelper.exe
# Usage: powershell -File tools\binkhelper\build.ps1 [-Engine C:\E\UE_5.8] [-Config Shipping]
param(
    [string]$Engine = "C:\E\UE_5.8",
    [string]$Config = "Shipping"
)
$ErrorActionPreference = "Stop"
$src = $PSScriptRoot
$stage = Join-Path $env:LOCALAPPDATA "OpenHL\build\binkhelper"
$dest = Join-Path $env:LOCALAPPDATA "OpenHL\tools\binkhelper"
New-Item -ItemType Directory -Force $stage, $dest | Out-Null

# Stage our sources (only ours; the engine is referenced in place).
Copy-Item (Join-Path $src "BinkHelper.uproject") $stage -Force
$stageSrc = Join-Path $stage "Source"
New-Item -ItemType Directory -Force (Join-Path $stageSrc "BinkHelper\Private") | Out-Null
Copy-Item (Join-Path $src "Source\BinkHelper.Target.cs") $stageSrc -Force
Copy-Item (Join-Path $src "Source\BinkHelper\BinkHelper.Build.cs") (Join-Path $stageSrc "BinkHelper") -Force
Get-ChildItem (Join-Path $src "Source\BinkHelper\Private") -File | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $stageSrc "BinkHelper\Private") -Force
}

# Build.bat runs UnrealBuildTool on the engine's bundled .NET (Engine\Binaries\ThirdParty\DotNet).
$buildBat = Join-Path $Engine "Engine\Build\BatchFiles\Build.bat"
& cmd.exe /c "`"$buildBat`" BinkHelper Win64 $Config `"-Project=$(Join-Path $stage 'BinkHelper.uproject')`" -NoHotReloadFromIDE -WaitMutex -NoUBA"
if ($LASTEXITCODE -ne 0) { throw "UnrealBuildTool failed ($LASTEXITCODE)" }

$suffix = if ($Config -eq "Development") { "" } else { "-Win64-$Config" }
$exe = Join-Path $stage "Binaries\Win64\BinkHelper$suffix.exe"
if (-not (Test-Path $exe)) { $exe = Get-ChildItem (Join-Path $stage "Binaries\Win64") -Filter "BinkHelper*.exe" | Select-Object -First 1 -ExpandProperty FullName }
Copy-Item $exe (Join-Path $dest "binkhelper.exe") -Force
Copy-Item (Join-Path $src "README.md") (Join-Path $dest "README.md") -Force
Get-Item (Join-Path $dest "binkhelper.exe") | Select-Object FullName, Length
