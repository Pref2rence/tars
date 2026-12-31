[CmdletBinding()]
param(
    [string]$Version = $env:TARS_VERSION,
    [string]$InstallDir = $env:TARS_INSTALL_DIR,
    [string]$BaseUrl = $env:TARS_RELEASE_BASE_URL,
    [switch]$NoModifyPath,
    [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$DefaultBaseUrl = 'https://github.com/Pref2rence/tars'
$MaxExtractedBytes = 128 * 1024 * 1024
$MaxRedirects = 8

function Show-Usage {
    @'
Usage: install.ps1 [OPTIONS]

Install or upgrade the TARS (`tars.exe`) binary on Windows with mandatory SHA-256 verification.

Options:
  -Version <vX.Y.Z>    Release tag to install (default: latest release)
  -InstallDir <dir>    Target bin directory (default: %LOCALAPPDATA%\Programs\tars\bin)
  -BaseUrl <url>       Release base URL (default: https://github.com/Pref2rence/tars)
  -NoModifyPath        Do not add the install directory to the user PATH
  -Help                Show this help message and exit

Environment variables:
  TARS_VERSION           Same as -Version
  TARS_INSTALL_DIR       Same as -InstallDir
  TARS_RELEASE_BASE_URL  Same as -BaseUrl
  TARS_INSTALL_ARCH      Override detected architecture (e.g. x86_64 / AMD64)
  TARS_NO_MODIFY_PATH    Set to 1 to skip modifying user PATH

Supported targets:
  Windows  x86_64 / AMD64  (x86_64-pc-windows-msvc)
'@ | Write-Output
}

function Fail([string]$Message) {
    throw "install.ps1: error: $Message"
}

function Test-VersionTag([string]$Tag) {
    return $Tag -match '^v[A-Za-z0-9._-]+$'
}

function Trim-TrailingSeparators([string]$PathValue) {
    $trimmed = $PathValue.TrimEnd('\', '/')
    if ([string]::IsNullOrEmpty($trimmed)) {
        return $PathValue
    }
    return $trimmed
}

function Resolve-LatestVersion([string]$RootUrl) {
    $currentUrl = "$RootUrl/releases/latest"
    $useGet = $false
    for ($hop = 0; $hop -le $MaxRedirects; $hop++) {
        $request = [System.Net.HttpWebRequest]::Create($currentUrl)
        $request.AllowAutoRedirect = $false
        $request.UserAgent = 'tars-installer-ps1'
        if ($useGet) {
            $request.Method = 'GET'
        } else {
            $request.Method = 'HEAD'
        }

        $response = $null
        try {
            $response = [System.Net.HttpWebResponse]$request.GetResponse()
        } catch [System.Net.WebException] {
            if ($null -ne $_.Exception.Response) {
                $response = [System.Net.HttpWebResponse]$_.Exception.Response
            } else {
                throw
            }
        }

        try {
            $statusCode = [int]$response.StatusCode
            if ((-not $useGet) -and (($statusCode -eq 405) -or ($statusCode -eq 501))) {
                $useGet = $true
                continue
            }

            $location = $response.Headers['Location']
            if (($statusCode -ge 300) -and ($statusCode -lt 400) -and (-not [string]::IsNullOrEmpty($location))) {
                $nextUri = New-Object System.Uri((New-Object System.Uri($currentUrl)), $location)
                if (($nextUri.Scheme -ne 'https') -and ($nextUri.Scheme -ne 'http')) {
                    Fail "redirect target uses unsupported scheme: $($nextUri.Scheme)"
                }
                $currentUrl = $nextUri.AbsoluteUri
                if ($nextUri.AbsolutePath -match '/releases/tag/([^/]+)') {
                    $tag = $Matches[1]
                    if (-not (Test-VersionTag $tag)) {
                        Fail "resolved release tag '$tag' is invalid"
                    }
                    return $tag
                }
                continue
            }

            if ($statusCode -ge 200 -and $statusCode -lt 300) {
                $finalUri = $response.ResponseUri
                if ($finalUri.AbsolutePath -match '/releases/tag/([^/]+)') {
                    $tag = $Matches[1]
                    if (-not (Test-VersionTag $tag)) {
                        Fail "resolved release tag '$tag' is invalid"
                    }
                    return $tag
                }
                Fail "final URL '$($finalUri.AbsoluteUri)' did not point to a /releases/tag/<tag> page"
            }

            Fail "release server returned HTTP status $statusCode while resolving latest tag"
        } finally {
            if ($null -ne $response) {
                $response.Close()
            }
        }
    }
    Fail "too many redirects while resolving latest release tag"
}

function Get-ExpectedChecksum([string]$SumsPath, [string]$ArchiveName) {
    $lines = [System.IO.File]::ReadAllLines($SumsPath)
    $matched = $null
    $count = 0
    foreach ($rawLine in $lines) {
        $line = $rawLine.TrimEnd("`r")
        if ([string]::IsNullOrEmpty($line)) {
            continue
        }
        $match = [System.Text.RegularExpressions.Regex]::Match($line, '^(\S+)[ \t]+(.+)$')
        if (-not $match.Success) {
            continue
        }
        $hashPart = $match.Groups[1].Value
        $filePart = $match.Groups[2].Value
        if ($filePart -cne $ArchiveName) {
            continue
        }
        if ($hashPart -notmatch '^[0-9A-Fa-f]{64}$') {
            Fail "malformed SHA-256 entry for $ArchiveName in SHA256SUMS.txt"
        }
        $matched = $hashPart.ToLowerInvariant()
        $count++
    }
    if ($count -eq 0) {
        Fail "SHA256SUMS.txt does not contain an entry for $ArchiveName"
    }
    if ($count -gt 1) {
        Fail "SHA256SUMS.txt contains multiple entries for $ArchiveName"
    }
    return $matched
}

function Extract-SafeZipBinary([string]$ZipPath, [string]$ExpectedEntry, [string]$OutputPath) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        $matchedEntry = $null
        foreach ($entry in $zip.Entries) {
            $name = $entry.FullName
            if ([string]::IsNullOrEmpty($name) -or
                $name.Contains([char]0) -or
                $name.Contains('\') -or
                $name.StartsWith('/') -or
                $name.Contains(':')) {
                Fail "unsafe path in archive: $name"
            }
            $segments = $name.Split('/')
            foreach ($segment in $segments) {
                if ($segment -eq '..') {
                    Fail "unsafe path traversal in archive: $name"
                }
            }
            $unixMode = (($entry.ExternalAttributes -shr 16) -band 0xF000)
            if ($unixMode -eq 0xA000) {
                Fail "archive contains a symbolic link entry: $name"
            }
            if (($entry.ExternalAttributes -band 0x0400) -ne 0) {
                Fail "archive contains a reparse point entry: $name"
            }
            if ($name.EndsWith('/')) {
                continue
            }
            if ($name -ceq $ExpectedEntry) {
                if ($null -ne $matchedEntry) {
                    Fail "archive contains duplicate entries for $ExpectedEntry"
                }
                $matchedEntry = $entry
            }
        }

        if ($null -eq $matchedEntry) {
            Fail "archive does not contain $ExpectedEntry"
        }
        if ($matchedEntry.Length -gt $MaxExtractedBytes) {
            Fail "extracted binary exceeds safety size limit"
        }

        $inStream = $matchedEntry.Open()
        try {
            $outStream = [System.IO.File]::Create($OutputPath)
            try {
                $buffer = New-Object byte[] 65536
                $total = [int64]0
                while (($read = $inStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                    $total += $read
                    if ($total -gt $MaxExtractedBytes) {
                        Fail "extracted binary exceeds safety size limit"
                    }
                    $outStream.Write($buffer, 0, $read)
                }
                if ($total -eq 0) {
                    Fail "extracted binary $ExpectedEntry is empty"
                }
            } finally {
                $outStream.Dispose()
            }
        } finally {
            $inStream.Dispose()
        }
    } finally {
        $zip.Dispose()
    }
}

function Add-ToUserPath([string]$DirToAdd) {
    $cleanTarget = Trim-TrailingSeparators $DirToAdd
    $currentUserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = @()
    if (-not [string]::IsNullOrEmpty($currentUserPath)) {
        $parts = @($currentUserPath.Split(';') | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    }
    $alreadyPresent = $false
    foreach ($part in $parts) {
        if ((Trim-TrailingSeparators $part.Trim()) -ieq $cleanTarget) {
            $alreadyPresent = $true
            break
        }
    }
    if (-not $alreadyPresent) {
        $updated = (@($parts) + $cleanTarget) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $updated, 'User')
        Write-Output "Added $cleanTarget to your user PATH. Restart your terminal if tars is not recognized."
    }

    $processParts = @()
    if (-not [string]::IsNullOrEmpty($env:Path)) {
        $processParts = @($env:Path.Split(';') | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    }
    $inProcess = $false
    foreach ($part in $processParts) {
        if ((Trim-TrailingSeparators $part.Trim()) -ieq $cleanTarget) {
            $inProcess = $true
            break
        }
    }
    if (-not $inProcess) {
        $env:Path = "$cleanTarget;$env:Path"
    }
}

if ($Help) {
    Show-Usage
    return
}

if ([string]::IsNullOrEmpty($BaseUrl)) {
    $BaseUrl = $DefaultBaseUrl
}
$BaseUrl = Trim-TrailingSeparators $BaseUrl
if (($BaseUrl -notmatch '^https://') -and ($BaseUrl -notmatch '^http://')) {
    Fail "base URL must start with http:// or https://: $BaseUrl"
}

if ([string]::IsNullOrEmpty($InstallDir)) {
    if ([string]::IsNullOrEmpty($env:LOCALAPPDATA)) {
        Fail "LOCALAPPDATA is not set; pass -InstallDir or set TARS_INSTALL_DIR"
    }
    $InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\tars\bin'
}
$InstallDir = Trim-TrailingSeparators $InstallDir

if (-not [string]::IsNullOrEmpty($Version) -and (-not (Test-VersionTag $Version))) {
    Fail "invalid version tag '$Version' (must start with 'v' and contain only [A-Za-z0-9._-])"
}

$arch = $env:TARS_INSTALL_ARCH
if ([string]::IsNullOrEmpty($arch)) {
    $arch = $env:PROCESSOR_ARCHITECTURE
}
if ([string]::IsNullOrEmpty($arch)) {
    $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
}

switch ($arch.ToLowerInvariant()) {
    'amd64' { $target = 'x86_64-pc-windows-msvc' }
    'x86_64' { $target = 'x86_64-pc-windows-msvc' }
    'x64' { $target = 'x86_64-pc-windows-msvc' }
    default {
        Fail "unsupported Windows architecture '$arch'; supported target is x86_64 (x86_64-pc-windows-msvc). Build from source with: cargo build --workspace --locked --release"
    }
}

if (([Net.ServicePointManager]::SecurityProtocol -band [Net.SecurityProtocolType]::Tls12) -eq 0) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
}

$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("tars-install-" + [System.Guid]::NewGuid().ToString('N'))
$tmpBin = $null
New-Item -ItemType Directory -Path $tempDir | Out-Null

try {
    if ([string]::IsNullOrEmpty($Version)) {
        $Version = Resolve-LatestVersion $BaseUrl
    }

    $stem = "tars-$Version-$target"
    $archive = "$stem.zip"
    $archiveUrl = "$BaseUrl/releases/download/$Version/$archive"
    $sumsUrl = "$BaseUrl/releases/download/$Version/SHA256SUMS.txt"
    $archivePath = Join-Path $tempDir $archive
    $sumsPath = Join-Path $tempDir 'SHA256SUMS.txt'
    $extractedBin = Join-Path $tempDir 'tars.exe'

    Write-Output "Downloading $archive ($Version)..."
    Invoke-WebRequest -Uri $archiveUrl -OutFile $archivePath -UseBasicParsing
    Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsPath -UseBasicParsing

    $expectedSum = Get-ExpectedChecksum $sumsPath $archive
    $actualSum = (Get-FileHash -Path $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualSum -cne $expectedSum) {
        Fail "SHA-256 checksum mismatch for ${archive}: expected $expectedSum, got $actualSum"
    }

    Extract-SafeZipBinary $archivePath "$stem/tars.exe" $extractedBin

    if (-not (Test-Path -LiteralPath $InstallDir)) {
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    }

    $tmpBin = Join-Path $InstallDir (".tars.install." + [System.Guid]::NewGuid().ToString('N') + '.exe')
    Copy-Item -LiteralPath $extractedBin -Destination $tmpBin -Force

    try {
        $null = (& $tmpBin --version 2>&1)
        $tmpExit = $LASTEXITCODE
    } catch {
        Fail "downloaded binary failed verification check (--version): $($_.Exception.Message)"
    }
    if ($tmpExit -ne 0) {
        Fail "downloaded binary failed verification check (--version)"
    }

    # Remove stale backup binaries from previous upgrades (a running .exe cannot be deleted immediately).
    Get-ChildItem -LiteralPath $InstallDir -Filter '.tars-old-*.exe' -File -ErrorAction SilentlyContinue |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }

    $targetBin = Join-Path $InstallDir 'tars.exe'
    $backupBin = $null
    if (Test-Path -LiteralPath $targetBin) {
        $backupBin = Join-Path $InstallDir (".tars-old-$PID-" + [DateTime]::UtcNow.Ticks + '.exe')
        Move-Item -LiteralPath $targetBin -Destination $backupBin -Force
    }
    try {
        Move-Item -LiteralPath $tmpBin -Destination $targetBin -Force
        $tmpBin = $null
    } catch {
        if ($null -ne $backupBin -and (Test-Path -LiteralPath $backupBin)) {
            Move-Item -LiteralPath $backupBin -Destination $targetBin -Force
        }
        throw
    }
    if ($null -ne $backupBin -and (Test-Path -LiteralPath $backupBin)) {
        Remove-Item -LiteralPath $backupBin -Force -ErrorAction SilentlyContinue
    }

    $installedVersion = (& $targetBin --version)
    if ($LASTEXITCODE -ne 0) {
        Fail "installed binary failed to report --version"
    }
    Write-Output "Installed $targetBin ($installedVersion)"

    if ((-not $NoModifyPath) -and ($env:TARS_NO_MODIFY_PATH -ne '1')) {
        Add-ToUserPath $InstallDir
    }
} finally {
    if (($null -ne $tmpBin) -and (Test-Path -LiteralPath $tmpBin)) {
        Remove-Item -LiteralPath $tmpBin -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $tempDir) {
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
