# Installs the latest build of a release channel on a Windows host, once;
# every later update comes from the installed service itself.
# deploy/setup-windows.sh copies this into C:\zeughaus\src and runs it over
# ssh as an administrator.
#
#   1. the build number from <Url>/<Channel>/latest, SHA256SUMS of that
#      build, and the windows-amd64 archive checked against its line;
#   2. the archive unpacked into a temporary directory (tar.exe reads zip);
#   3. `zeughausd.exe install windows` of the unpacked build: zeughausd,
#      zeughaus-cli and the editor into C:\Program Files\zeughaus,
#      update.toml, install.toml and share\maintain.toml in the service's
#      %ProgramData%\<Service>, the service registered or updated, and
#      started, or stopped and started again;
#   4. a wait for the service's local.json.
#
# This is the only download that is not checked against a signature: it
# trusts HTTPS to our own host. Every later update is checked against the
# key compiled into the binary installed here.
param(
    [string]$Channel = 'dev',
    [string]$Url = 'https://zeughaus.doodleshnookie.net/updates',
    [string]$Service = 'zeughausd'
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

$state = Join-Path $env:ProgramData $Service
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

    # The service writes local.json anew at every start, once it is bound.
    $local = Join-Path $state 'local.json'
    $before = if (Test-Path $local) { (Get-Item $local).LastWriteTimeUtc } else { [DateTime]::MinValue }
    Run $new @('install', 'windows', '--channel', $Channel, '--service', $Service)

    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline) {
        if ((Test-Path $local) -and (Get-Item $local).LastWriteTimeUtc -gt $before) {
            Write-Host "[deploy] serving: $((Get-Content -Raw $local).Trim())"
            exit 0
        }
        Start-Sleep -Seconds 1
    }
    Write-Host "[deploy] the service did not come up; see $(Join-Path $state 'zeughausd.log')"
    exit 1
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
