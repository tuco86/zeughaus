# Installs the latest build of a release channel on a Windows host, once;
# every later update comes from the installed daemon itself.
# deploy/setup-windows.sh copies this into $Root\src and runs it over ssh as
# the daemon's account.
#
#   1. the build number from <Url>/<Channel>/latest, SHA256SUMS of that
#      build, and the windows-amd64 archive checked against its line;
#   2. the archive unpacked into a temporary directory (tar.exe reads zip);
#   3. the boot task, its wrapper and the daemon stopped;
#   4. `zeughausd.exe install windows` of the unpacked build: zeughausd,
#      zeughaus-cli and the editor into $Root\bin, update.toml and
#      install.toml in the daemon's $Root\state\zeughausd, maintain.toml in
#      the worker's $Root\state;
#   5. the boot task started, and a wait for the daemon's local.json.
#
# This is the only download that is not checked against a signature: it
# trusts HTTPS to our own host. Every later update is checked against the
# key compiled into the binary installed here.
param(
    [string]$Channel = 'dev',
    [string]$Url = 'https://zeughaus.doodleshnookie.net/updates',
    [string]$Root = 'C:\zeughaus'
)
$ErrorActionPreference = 'Stop'
# Windows PowerShell 5.1 negotiates TLS 1.0 by default.
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

# Runs a native command and stops with its exit code when it fails. Its
# stderr is shown, not turned into an error (Windows PowerShell 5.1 does that
# to the stderr of native commands under 'Stop').
function Run([string]$Command, [string[]]$Arguments = @()) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Command @Arguments 2>&1 | ForEach-Object { Write-Host "$_" }
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($code -ne 0) {
        Write-Host "$Command $($Arguments -join ' ') failed with exit code $code"
        exit $code
    }
}

# The body of a small text file. Caddy serves `latest` and SHA256SUMS without
# a text content type, for which Invoke-WebRequest answers bytes.
function Get-Text([string]$Uri) {
    $content = (Invoke-WebRequest -UseBasicParsing -Uri $Uri).Content
    if ($content -is [byte[]]) {
        $content = [Text.Encoding]::UTF8.GetString($content)
    }
    return $content
}

$bin = Join-Path $Root 'bin'
$exe = Join-Path $bin 'zeughausd.exe'
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("zeughaus-bootstrap-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

try {
    Write-Host "[deploy] channel $Channel at $Url"
    $build = (Get-Text "$Url/$Channel/latest").Trim()
    if (-not $build) {
        throw "$Url/$Channel/latest is empty"
    }
    $sums = Get-Text "$Url/$Channel/$build/SHA256SUMS"
    $line = $sums -split "`n" |
        ForEach-Object { $_.Trim() } |
        Where-Object { $_ -match '-windows-amd64\.zip$' } |
        Select-Object -First 1
    if (-not $line) {
        throw "build $build has no archive for windows-amd64"
    }
    $parts = $line -split '\s+', 2
    $hash = $parts[0].ToLowerInvariant()
    $file = $parts[1].TrimStart('*')
    Write-Host "[deploy] build ${build}: $file"
    $archive = Join-Path $tmp $file
    Invoke-WebRequest -UseBasicParsing -Uri "$Url/$Channel/$build/$file" -OutFile $archive
    $actual = (Get-FileHash -Algorithm SHA256 $archive).Hash.ToLowerInvariant()
    if ($actual -ne $hash) {
        throw "$file has the SHA-256 $actual, SHA256SUMS says $hash"
    }

    $unpacked = Join-Path $tmp 'unpacked'
    New-Item -ItemType Directory -Force -Path $unpacked | Out-Null
    Run 'tar.exe' @('-xf', $archive, '-C', $unpacked)
    $top = Join-Path $unpacked ([IO.Path]::GetFileNameWithoutExtension($file))
    $new = Join-Path $top 'zeughausd.exe'
    if (-not (Test-Path $new)) {
        throw "the archive has no $new"
    }

    # The boot task's wrapper starts the daemon again whenever it exits, so
    # the wrapper goes first; then the daemon, found by its path.
    Write-Host '[deploy] stopping the daemon'
    Stop-ScheduledTask -TaskName 'zeughausd'
    Get-CimInstance Win32_Process -Filter "Name = 'cmd.exe'" |
        Where-Object { $_.CommandLine -like '*\bin\zeughausd.cmd*' } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Get-Process -Name 'zeughausd' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $exe } |
        ForEach-Object { Stop-Process -Id $_.Id -Force; $_.WaitForExit(30000) | Out-Null }

    # The account's state directory, as the boot task's wrapper sets it: the
    # daemon's is its zeughausd\, the worker's the directory itself.
    $env:ZEUGHAUS_STATE_DIR = Join-Path $Root 'state'
    Run $new @('install', 'windows', '--bin-dir', $bin, '--channel', $Channel)

    # The daemon writes local.json anew at every start, once it is bound.
    Write-Host '[deploy] starting the daemon'
    $local = Join-Path $Root 'state\zeughausd\local.json'
    $before = if (Test-Path $local) { (Get-Item $local).LastWriteTimeUtc } else { [DateTime]::MinValue }
    Start-ScheduledTask -TaskName 'zeughausd'
    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline) {
        if ((Test-Path $local) -and (Get-Item $local).LastWriteTimeUtc -gt $before) {
            Write-Host "[deploy] serving: $((Get-Content -Raw $local).Trim())"
            exit 0
        }
        Start-Sleep -Seconds 1
    }
    Write-Host "[deploy] the daemon did not come up; see $(Join-Path $Root 'state\zeughausd.log')"
    exit 1
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
