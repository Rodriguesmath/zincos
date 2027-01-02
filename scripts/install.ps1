<#
.SYNOPSIS
    Installs the zincos CLI on Windows (x86_64).

.DESCRIPTION
    Tarball name contract, produced by .github/workflows/release.yml and used
    verbatim here, in scripts/install.sh and in action.yml:

        zincos-<tag>-<target>.tar.gz
        zincos-<tag>-<target>.tar.gz.sha256      (sha256sum format)

      <tag>    the git tag WITH its leading "v", e.g. v1.7.0  (GITHUB_REF_NAME)
      <target> x86_64-pc-windows-msvc here;
               x86_64-unknown-linux-gnu / aarch64-unknown-linux-gnu /
               x86_64-unknown-linux-musl in the Linux installers

      e.g. zincos-v1.7.0-x86_64-pc-windows-msvc.tar.gz

    The tarball holds exactly one member, "zincos.exe", at its root and the
    .sha256 file holds "<hex digest>  <tarball name>".

    Design constraints honoured on purpose:
      * PowerShell 5.1 compatible: no ternaries, no "??", no .NET 5+ APIs.
      * Set-StrictMode -Version Latest and $ErrorActionPreference = 'Stop', so
        an empty or misspelled variable fails loudly instead of silently
        resolving to $null.
      * Zero external runtime dependencies: no jq, no python, no node. Uses
        only Invoke-WebRequest, Get-FileHash and the tar.exe that ships with
        Windows 10 1803+.

.PARAMETER Version
    Tag to install, e.g. v1.7.0. Defaults to $env:ZINCOS_VERSION, then to the
    latest release (resolved from the /releases/latest redirect, no API call).

.PARAMETER Dir
    Install directory. Defaults to $env:ZINCOS_INSTALL_DIR, then to
    $env:LOCALAPPDATA\zincos\bin.

.EXAMPLE
    iwr -useb https://github.com/Rodriguesmath/zincos/releases/latest/download/install.ps1 | iex

.EXAMPLE
    .\install.ps1 -Version v1.7.0 -Dir C:\tools\bin
#>
[CmdletBinding()]
param(
    [Parameter(HelpMessage = 'Release tag to install, e.g. v1.7.0. Default: latest.')]
    [string]$Version = $env:ZINCOS_VERSION,

    [Parameter(HelpMessage = 'Directory to install zincos.exe into.')]
    [string]$Dir = $env:ZINCOS_INSTALL_DIR
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# ------------------------------------------------------------------ platform

if (($env:OS -ne 'Windows_NT') -or
    ([System.Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT)) {
    throw ("zincos does not run here: this installer is Windows-only. " +
        "macOS is not supported at all (no prebuilt binaries) - build from source there " +
        "with 'cargo install --path .'. On Linux use scripts/install.sh instead.")
}

if (-not [System.Environment]::Is64BitOperatingSystem) {
    throw 'zincos needs 64-bit Windows: only the x86_64-pc-windows-msvc build is published.'
}

if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') {
    Write-Warning ('Windows on ARM detected: installing the x86_64 build, ' +
        'which runs under emulation.')
}

$Repo = 'Rodriguesmath/zincos'
$Homepage = "https://github.com/$Repo"
$Target = 'x86_64-pc-windows-msvc'

# GitHub dropped TLS 1.0/1.1; PS 5.1 on older Windows still defaults to them.
try {
    $current = [Net.ServicePointManager]::SecurityProtocol
    [Net.ServicePointManager]::SecurityProtocol = $current -bor [Net.SecurityProtocolType]::Tls12
}
catch {
    Write-Verbose "could not raise the TLS version, leaving the default: $($_.Exception.Message)"
}

# ------------------------------------------------------------------- helpers

function Save-RemoteFile {
    param(
        [Parameter(Mandatory = $true)][string]$Url,
        [Parameter(Mandatory = $true)][string]$Path
    )
    # IWR, not .NET WebClient: gives a real HTTP status in the exception text.
    Invoke-WebRequest -Uri $Url -OutFile $Path -UseBasicParsing -MaximumRedirection 5
}

function Get-LatestTag {
    # No REST API and no jq equivalent: read the Location of /releases/latest.
    $url = "$Homepage/releases/latest"
    $request = [System.Net.HttpWebRequest]::Create($url)
    $request.Method = 'HEAD'
    $request.AllowAutoRedirect = $false
    $request.UserAgent = 'zincos-installer'
    $request.Timeout = 30000

    $response = $null
    $location = $null
    try {
        $response = $request.GetResponse()
        $location = $response.Headers['Location']
    }
    catch {
        throw ("could not resolve the latest release: HEAD $url failed " +
            "($($_.Exception.Message)). Pass -Version vX.Y.Z to pin a version instead.")
    }
    finally {
        if ($null -ne $response) { $response.Close() }
    }

    if ([string]::IsNullOrWhiteSpace($location)) {
        throw "could not resolve the latest release: $url returned no Location header"
    }

    $tag = ($location -split '[?#]')[0] -replace '.*/tag/', ''

    if ($tag -notmatch '^v\d') {
        throw ("could not read a release tag from '$location'. " +
            'Pass -Version vX.Y.Z to pin a version instead.')
    }

    return $tag
}

# --------------------------------------------------------------- resolve URL

$pinned = (-not [string]::IsNullOrWhiteSpace($Version)) -and ($Version -ne 'latest')

if ($pinned) {
    $Tag = $Version
    if ($Tag -notlike 'v*') { $Tag = "v$Tag" }
    $BaseUrl = "$Homepage/releases/download/$Tag"
}
else {
    $Tag = Get-LatestTag
    $BaseUrl = "$Homepage/releases/latest/download"
}

$Asset = "zincos-$Tag-$Target.tar.gz"
$AssetUrl = "$BaseUrl/$Asset"
$ShaUrl = "$AssetUrl.sha256"

# ------------------------------------------------------------- install target

if ([string]::IsNullOrWhiteSpace($Dir)) {
    if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        throw 'LOCALAPPDATA is not set: pass -Dir D or set ZINCOS_INSTALL_DIR.'
    }
    $InstallDir = Join-Path -Path $env:LOCALAPPDATA -ChildPath 'zincos\bin'
}
else {
    $InstallDir = $Dir
}
# Normalise a trailing slash/backslash without depending on TrimEnd overloads.
$InstallDir = $InstallDir -replace '[\\/]+$', ''
if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    throw "invalid install directory: '$Dir'"
}

$Dest = Join-Path -Path $InstallDir -ChildPath 'zincos.exe'

Write-Host "zincos $Tag ($Target)"

# ------------------------------------------------------------------ download

$WorkDir = Join-Path -Path ([System.IO.Path]::GetTempPath()) -ChildPath ("zincos-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $WorkDir -Force | Out-Null

try {
    $TarPath = Join-Path -Path $WorkDir -ChildPath $Asset
    $ShaPath = Join-Path -Path $WorkDir -ChildPath "$Asset.sha256"

    try {
        Save-RemoteFile -Url $AssetUrl -Path $TarPath
    }
    catch {
        throw ("download failed: $AssetUrl`n$($_.Exception.Message)`n" +
            "No such asset in release $Tag? See $Homepage/releases, or build from " +
            "source: git clone $Homepage.git; cd zincos; cargo install --path .")
    }

    try {
        Save-RemoteFile -Url $ShaUrl -Path $ShaPath
    }
    catch {
        throw ("download failed: $ShaUrl`n$($_.Exception.Message)`n" +
            'Every release publishes a .sha256 next to its tarball and this installer ' +
            'will not run an unverified binary.')
    }

    # ------------------------------------------------------------- checksum

    $sumText = (Get-Content -LiteralPath $ShaPath -Raw).Trim()
    $expected = (($sumText -split '\s+')[0]).ToLowerInvariant()

    if ($expected -notmatch '^[0-9a-f]{64}$') {
        throw "malformed checksum file: $ShaUrl does not start with a SHA-256 digest"
    }

    $actual = (Get-FileHash -LiteralPath $TarPath -Algorithm SHA256).Hash.ToLowerInvariant()

    if ($expected -ne $actual) {
        throw ("checksum verification FAILED for $Asset`n" +
            "expected: $expected`nactual:   $actual`nNothing was installed.")
    }
    Write-Host "checksum ok: $Asset"

    # -------------------------------------------------------------- unpack

    $tarCommand = Get-Command -Name 'tar.exe' -ErrorAction SilentlyContinue
    if ($null -eq $tarCommand) {
        $tarCommand = Get-Command -Name 'tar' -ErrorAction SilentlyContinue
    }
    if ($null -eq $tarCommand) {
        throw 'tar.exe is required to unpack the release (Windows 10 1803+ ships it).'
    }

    $ExtractDir = Join-Path -Path $WorkDir -ChildPath 'extract'
    New-Item -ItemType Directory -Path $ExtractDir -Force | Out-Null
    & $tarCommand.Source -xzf $TarPath -C $ExtractDir
    if ($LASTEXITCODE -ne 0) {
        throw "could not unpack $Asset (tar exited with $LASTEXITCODE)"
    }

    $NewExe = Join-Path -Path $ExtractDir -ChildPath 'zincos.exe'
    if (-not (Test-Path -LiteralPath $NewExe -PathType Leaf)) {
        throw "unexpected archive layout: $Asset does not contain 'zincos.exe' at its root"
    }

    # ------------------------------------------------------------- install

    if (-not (Test-Path -LiteralPath $InstallDir -PathType Container)) {
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    }

    $hadPrevious = Test-Path -LiteralPath $Dest -PathType Leaf
    $previous = ''
    if ($hadPrevious) {
        try {
            $printed = & $Dest --version 2>$null
            if ($LASTEXITCODE -eq 0 -and $null -ne $printed) {
                $previous = ([string]($printed | Select-Object -First 1)).Trim()
            }
        }
        catch {
            $previous = ''
        }
    }

    $Staging = "$Dest.new"
    Copy-Item -LiteralPath $NewExe -Destination $Staging -Force
    Move-Item -LiteralPath $Staging -Destination $Dest -Force

    if (-not [string]::IsNullOrEmpty($previous)) {
        Write-Host "replaced $previous"
    }
    elseif ($hadPrevious) {
        Write-Host "replaced the previous binary at $Dest (its version could not be read)"
    }
    else {
        Write-Host "installed to $Dest"
    }

    # ----------------------------------------------------------------- PATH

    $userPath = [Environment]::GetEnvironmentVariable('PATH', 'User')
    if ([string]::IsNullOrEmpty($userPath)) { $userPath = '' }

    $onUserPath = $false
    foreach ($segment in ($userPath -split ';')) {
        if ([string]::IsNullOrWhiteSpace($segment)) { continue }
        if (($segment -replace '[\\/]+$', '') -ieq $InstallDir) { $onUserPath = $true }
    }

    if (-not $onUserPath) {
        $newPath = $InstallDir
        if (-not [string]::IsNullOrWhiteSpace($userPath)) {
            $newPath = "$userPath;$InstallDir"
        }
        [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User')
        Write-Host "added $InstallDir to your user PATH (open a new terminal to pick it up)"
    }
    else {
        Write-Host "$InstallDir is already on your user PATH"
    }

    $onProcessPath = $false
    foreach ($segment in ($env:PATH -split ';')) {
        if ([string]::IsNullOrWhiteSpace($segment)) { continue }
        if (($segment -replace '[\\/]+$', '') -ieq $InstallDir) { $onProcessPath = $true }
    }
    if (-not $onProcessPath) {
        $env:PATH = "$($env:PATH);$InstallDir"
    }

    & $Dest --version
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "the installed binary did not run cleanly: check '$Dest --version'"
    }
}
finally {
    if (Test-Path -LiteralPath $WorkDir) {
        Remove-Item -LiteralPath $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
