# Installs a build of a release channel on a Windows host from its
# windows-amd64 archive, once; every later update comes from the installed
# service itself. deploy/setup-windows.sh downloads and checks the archive,
# copies it and this script into C:\zeughaus\src and runs it over ssh as an
# administrator.
#
#   1. the archive unpacked into a temporary directory (tar.exe reads zip);
#   2. `zeughausd.exe install windows` of the unpacked build: zeughausd,
#      zh and the editor into C:\Program Files\zeughaus,
#      update.toml, install.toml and share\maintain.toml in the service's
#      %ProgramData%\<Service>, the service registered or updated, and
#      started, or stopped and started again;
#   3. a wait for the service's local.json.
#
# The archive is not checked against a signature here: setup-windows.sh
# checked it against SHA256SUMS fetched from the CI's pinned key. Every
# later update is checked against the key compiled into the binary
# installed here.
param(
    [Parameter(Mandatory)][string]$Archive,
    [string]$Channel = 'dev',
    [string]$Service = 'zeughausd'
)
$ErrorActionPreference = 'Stop'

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

$state = Join-Path $env:ProgramData $Service
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("zeughaus-bootstrap-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

try {
    Write-Host "[deploy] channel ${Channel}: $Archive"
    $unpacked = Join-Path $tmp 'unpacked'
    New-Item -ItemType Directory -Force -Path $unpacked | Out-Null
    Run 'tar.exe' @('-xf', $Archive, '-C', $unpacked)
    $top = Join-Path $unpacked ([IO.Path]::GetFileNameWithoutExtension($Archive))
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
