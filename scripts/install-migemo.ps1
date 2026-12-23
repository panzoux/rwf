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

    Before downloading, each file is compared with the SHA-256 it has in the release,
    and the plan (install / up to date / left alone / replace) is printed. So -WhatIf
    shows exactly what would change, and when nothing would, nothing is downloaded.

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
# .NET file APIs resolve relative paths against the process directory, not PowerShell's.
$Destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)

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

# What gets installed: path inside the archive, path under -Destination, and the
# SHA-256 of that file in the pinned release. The hashes let the script tell, before
# downloading anything, which files are missing, current or different (so -WhatIf
# can report it, and an up-to-date install downloads nothing).
$root = "cmigemo-$Version-windows-msvc-amd64"
$files = @(
    [pscustomobject]@{ Archive = "$root/bin/migemo.dll"; Dest = 'migemo.dll'
                       Sha256 = '7cd4e7926cce73763344209250d712677dd6500fdb7f8bf2589a0f2e71988199' }
    [pscustomobject]@{ Archive = "$root/share/cmigemo/utf-8/migemo-dict"; Dest = 'dict\utf-8\migemo-dict'
                       Sha256 = '4b4ccbd4057643bfbc9fe8596da8cd422e513550b4b9520f9a9823d7abb7145d' }
    [pscustomobject]@{ Archive = "$root/share/cmigemo/utf-8/roma2hira.dat"; Dest = 'dict\utf-8\roma2hira.dat'
                       Sha256 = 'c4e9fde83ce80410d9623a1913944c1cd0119313008bc2d963dd46ee89fe775a' }
    [pscustomobject]@{ Archive = "$root/share/cmigemo/utf-8/hira2kata.dat"; Dest = 'dict\utf-8\hira2kata.dat'
                       Sha256 = '6bc2febb36fe15d5143447cc3fa116d4d1e358e7f6af8ba4bf1996b1afe10eb5' }
    [pscustomobject]@{ Archive = "$root/share/cmigemo/utf-8/han2zen.dat"; Dest = 'dict\utf-8\han2zen.dat'
                       Sha256 = '3b0c367a49327ec1f56dc201288162779202196c3f1fc98311d74a2d4d539ef3' }
    [pscustomobject]@{ Archive = "$root/share/cmigemo/utf-8/zen2han.dat"; Dest = 'dict\utf-8\zen2han.dat'
                       Sha256 = 'f0570006209c292da829cddc1f9a9f29c8d280d8445021a45b31076b5adf176b' }
)

# 'missing' | 'current' | 'differs' for what is at the destination now.
function Get-Sha256Hex([string]$path) {
    # Not Get-FileHash: under -WhatIf, Windows PowerShell 5.1's version logs "What if:" noise.
    $sha = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($path)
    try { return ([BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '').ToLowerInvariant() }
    finally { $stream.Dispose(); $sha.Dispose() }
}

function Get-InstallState($file) {
    $path = Join-Path $Destination $file.Dest
    if (-not (Test-Path -LiteralPath $path)) { return 'missing' }
    if ((Get-Sha256Hex $path) -eq $file.Sha256) { return 'current' }
    return 'differs'
}

Write-Host ''
$pending = 0
foreach ($file in $files) {
    $path = Join-Path $Destination $file.Dest
    switch (Get-InstallState $file) {
        'missing' { Write-Host "  install     $path"; $pending++ }
        'current' { Write-Host "  up to date  $path" }
        'differs' {
            if ($Force) { Write-Host "  replace     $path (the old file is kept as .bak-*)"; $pending++ }
            else { Write-Host "  left alone  $path (differs from the release; -Force replaces it)" }
        }
    }
}
Write-Host ''

if ($pending -eq 0) {
    Write-Host 'Nothing to do.'
    return
}
if (-not $PSCmdlet.ShouldProcess($Destination, "download $AssetName and install $pending file(s)")) {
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

    $actual = Get-Sha256Hex $zip
    if ($actual -ne $AssetSha256) {
        throw "SHA-256 mismatch for $AssetName`n  expected $AssetSha256`n  actual   $actual`nNothing was installed."
    }
    Write-Host 'SHA-256 verified.'

    $extract = Join-Path $work 'x'
    Expand-Archive -LiteralPath $zip -DestinationPath $extract

    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $installed = 0; $kept = 0
    foreach ($file in $files) {
        $state = Get-InstallState $file
        if ($state -eq 'current' -or ($state -eq 'differs' -and -not $Force)) { $kept++; continue }

        $src = Join-Path $extract ($file.Archive -replace '/', '\')
        if (-not (Test-Path -LiteralPath $src)) { throw "The archive does not contain $($file.Archive)." }
        if ((Get-Sha256Hex $src) -ne $file.Sha256) {
            throw "Unexpected contents for $($file.Archive) in the archive. Nothing more was installed."
        }
        $dst = Join-Path $Destination $file.Dest
        New-Item -ItemType Directory -Path (Split-Path $dst) -Force | Out-Null
        if ($state -eq 'differs') {
            $backup = "$dst.bak-$stamp"
            Move-Item -LiteralPath $dst -Destination $backup
            Write-Host "  backed up   $backup"
        }
        Copy-Item -LiteralPath $src -Destination $dst
        Write-Host "  installed   $dst"
        $installed++
    }

    Write-Host ''
    Write-Host "Done: $installed installed, $kept left as they were."
    if ($Destination -ne (Join-Path $env:APPDATA 'rwf')) {
        Write-Host 'rwf looks in %APPDATA%\rwf by default. For another folder set Search.MigemoLibrary / Search.DictPath in config.json'
        Write-Host '(or the RWF_MIGEMO_LIBRARY / RWF_MIGEMO_DICT environment variables).'
    }
    Write-Host 'Restart rwf. Press F2 to see the engine in use; the log lists every path it checked.'
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
