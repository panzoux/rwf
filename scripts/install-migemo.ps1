<#
.SYNOPSIS
    Installs C/Migemo (migemo.dll + dictionary) for rwf from the official cmigemo release.

.DESCRIPTION
    rwf prefers C/Migemo for romaji -> Japanese file-name search and falls back to its
    built-in engine (plan/8.10). The dictionary is derived from the SKK dictionary (GPL),
    so rwf does not ship it; this script downloads it from the cmigemo project instead:

        https://github.com/koron/cmigemo/releases

    It downloads one pinned release (version and SHA-256 are fixed below), verifies the
    hash, and copies the files rwf searches for by default:

        <Destination>\migemo.dll
        <Destination>\dict\utf-8\migemo-dict
        <Destination>\dict\utf-8\{roma2hira,hira2kata,han2zen,zen2han}.dat

    <Destination> defaults to %APPDATA%\rwf. A file that already exists with different
    contents is left alone unless -Force is given; with -Force it is renamed to
    <name>.bak-<timestamp> first. Nothing is run: the script only downloads and copies.

    Windows x64 only. On Linux install the distribution package instead
    (Debian/Ubuntu: apt install cmigemo), which rwf finds on its own.

.PARAMETER Destination
    rwf's settings folder. Default: %APPDATA%\rwf.

.PARAMETER ArchivePath
    Use an already downloaded cmigemo-1.8.0-windows-msvc-amd64.zip instead of
    downloading it. The SHA-256 is still checked.

.PARAMETER Force
    Replace files that exist with different contents (the old file is kept as .bak-*).

.EXAMPLE
    .\install-migemo.ps1 -WhatIf     # show what would be downloaded and copied
    .\install-migemo.ps1             # install into %APPDATA%\rwf
    .\install-migemo.ps1 -Force      # also replace an existing, different dictionary
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [string]$Destination = (Join-Path $env:APPDATA 'rwf'),
    [string]$ArchivePath,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'

# One pinned release. To move to a newer one, change all four values together
# (the hash is that of the .zip asset on the release page).
$Version = '1.8.0'
$AssetName = "cmigemo-$Version-windows-msvc-amd64.zip"
$AssetUrl = "https://github.com/koron/cmigemo/releases/download/v$Version/$AssetName"
$AssetSha256 = '9147445cdff8c15f8cd06126b1afb1fbecefc55c4a5ccba9a3d0d1c5f9d15ad1'

if ($PSVersionTable.PSEdition -eq 'Core' -and -not $IsWindows) {
    throw 'This script installs the Windows build. On Linux/macOS use your package manager (Debian/Ubuntu: apt install cmigemo).'
}
if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'The cmigemo release is built for 64-bit Windows (x64) only.'
}

Write-Host "C/Migemo $Version for rwf"
Write-Host "  source : $AssetUrl"
Write-Host '  license: cmigemo itself is MIT. migemo-dict is generated from the SKK dictionary'
Write-Host '           and is distributed under the GPL; rwf does not bundle it.'
Write-Host "  target : $Destination"

# archive-relative path -> destination-relative path
$root = "cmigemo-$Version-windows-msvc-amd64"
$files = [ordered]@{
    "$root/bin/migemo.dll"                       = 'migemo.dll'
    "$root/share/cmigemo/utf-8/migemo-dict"      = 'dict\utf-8\migemo-dict'
    "$root/share/cmigemo/utf-8/roma2hira.dat"    = 'dict\utf-8\roma2hira.dat'
    "$root/share/cmigemo/utf-8/hira2kata.dat"    = 'dict\utf-8\hira2kata.dat'
    "$root/share/cmigemo/utf-8/han2zen.dat"      = 'dict\utf-8\han2zen.dat'
    "$root/share/cmigemo/utf-8/zen2han.dat"      = 'dict\utf-8\zen2han.dat'
}

if (-not $PSCmdlet.ShouldProcess($Destination, "download $AssetName and install $($files.Count) files")) {
    foreach ($rel in $files.Values) { Write-Host "  would install $(Join-Path $Destination $rel)" }
    return
}

$work = Join-Path ([IO.Path]::GetTempPath()) ("rwf-migemo-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
try {
    if ($ArchivePath) {
        $zip = (Resolve-Path -LiteralPath $ArchivePath).ProviderPath
        Write-Host "Using $zip"
    } else {
        $zip = Join-Path $work $AssetName
        Write-Host "Downloading $AssetName ..."
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $ProgressPreference = 'SilentlyContinue'   # progress rendering makes Windows PowerShell 5.1 very slow
        Invoke-WebRequest -Uri $AssetUrl -OutFile $zip -UseBasicParsing
    }

    $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
    if ($actual -ne $AssetSha256) {
        throw "SHA-256 mismatch for $AssetName`n  expected $AssetSha256`n  actual   $actual`nNothing was installed."
    }
    Write-Host 'SHA-256 verified.'

    $extract = Join-Path $work 'x'
    Expand-Archive -LiteralPath $zip -DestinationPath $extract

    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $installed = 0; $skipped = 0
    foreach ($entry in $files.GetEnumerator()) {
        $src = Join-Path $extract ($entry.Key -replace '/', '\')
        if (-not (Test-Path -LiteralPath $src)) { throw "The archive does not contain $($entry.Key)." }
        $dst = Join-Path $Destination $entry.Value
        New-Item -ItemType Directory -Path (Split-Path $dst) -Force | Out-Null

        if (Test-Path -LiteralPath $dst) {
            if ((Get-FileHash -LiteralPath $dst -Algorithm SHA256).Hash -eq (Get-FileHash -LiteralPath $src -Algorithm SHA256).Hash) {
                Write-Host "  up to date  $dst"
                continue
            }
            if (-not $Force) {
                Write-Warning "exists and differs, left alone (use -Force to replace): $dst"
                $skipped++
                continue
            }
            $backup = "$dst.bak-$stamp"
            Move-Item -LiteralPath $dst -Destination $backup
            Write-Host "  backed up   $backup"
        }
        Copy-Item -LiteralPath $src -Destination $dst
        Write-Host "  installed   $dst"
        $installed++
    }

    Write-Host ''
    Write-Host "Done: $installed installed, $skipped left alone."
    if ($Destination -ne (Join-Path $env:APPDATA 'rwf')) {
        Write-Host 'rwf looks in %APPDATA%\rwf by default. For another folder set Search.MigemoLibrary / Search.DictPath in config.json'
        Write-Host '(or the RWF_MIGEMO_LIBRARY / RWF_MIGEMO_DICT environment variables).'
    }
    Write-Host 'Restart rwf. Press F2 to see the engine in use; the log lists every path it checked.'
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
