# Zips a staged bundle folder with portable entry names (dot-sourced by build-release.ps1).
#
# Compress-Archive (Windows PowerShell 5.1) writes entry names with backslashes (`assets\animsets\...`);
# Info-ZIP `unzip` on Linux/macOS (Proton players, CI) then extracts flat files literally named
# `assets\animsets\biped.ron` (docs/release/readiness-audit.md P3). The zip spec (APPNOTE 4.4.17)
# requires forward slashes, so each entry is added explicitly with a '/'-separated relative name.
# Entries are sorted, so the same staged folder always gives the same entry order.

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

function New-BundleZip([string]$Dir, [string]$Zip) {
    $Dir = (Resolve-Path -LiteralPath $Dir).Path.TrimEnd('\')
    if (Test-Path -LiteralPath $Zip) { throw "$Zip already exists" }
    $fs = [IO.File]::Open($Zip, [IO.FileMode]::CreateNew)
    try {
        $archive = New-Object IO.Compression.ZipArchive($fs, [IO.Compression.ZipArchiveMode]::Create)
        try {
            Get-ChildItem -LiteralPath $Dir -Recurse -File | Sort-Object FullName | ForEach-Object {
                $name = $_.FullName.Substring($Dir.Length + 1).Replace('\', '/')
                [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $_.FullName, $name, [IO.Compression.CompressionLevel]::Optimal)
            }
        } finally { $archive.Dispose() }
    } finally { $fs.Dispose() }
}
