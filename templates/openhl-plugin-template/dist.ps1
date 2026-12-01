# Builds the plugin and packages it as dist\<id>-<version>.ohlp (a zip of plugin.toml,
# plugin.wasm, config.default.toml, README.md and LICENSE*). Drop the .ohlp into the server's
# plugins\ folder, or unzip it there as a folder.
$ErrorActionPreference = 'Stop'
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
$m = Get-Content plugin.toml -Raw
$id = [regex]::Match($m, '(?m)^id\s*=\s*"([^"]+)"').Groups[1].Value
$ver = [regex]::Match($m, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
$stage = Join-Path 'dist' $id
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item plugin.toml $stage
Copy-Item ("target\wasm32-wasip2\release\" + ($id -replace '-', '_') + ".wasm") (Join-Path $stage 'plugin.wasm')
foreach ($f in @('config.default.toml', 'README.md')) { if (Test-Path $f) { Copy-Item $f $stage } }
Get-ChildItem LICENSE* -ErrorAction SilentlyContinue | Copy-Item -Destination $stage
$out = Join-Path 'dist' "$id-$ver.ohlp"
$zip = "$out.zip"
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -Force
Move-Item -Force $zip $out
"wrote $out"
