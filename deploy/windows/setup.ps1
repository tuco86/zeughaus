# One-time setup of a Windows host for the zeughausd service, run elevated
# over ssh as the account whose worker builds there
# (deploy/setup-windows.sh --setup). Idempotent. The toolchain is
# vm/win11/toolchain.ps1, run next to it with -CacheRoot set to the same
# root.
#
# The service (bootstrap.ps1 installs it) runs as LocalSystem from
# C:\Program Files\zeughaus, keeps its state in %ProgramData%\zeughausd
# (zeughausd.toml, the host key, every served user's workspace) and starts
# each served user's worker and terminals as that user. $Root holds what is
# this account's, readable by it and SYSTEM only: state\ (its worker's state
# directory: enlist.toml, ci\work; short paths for cargo, so
# ZEUGHAUS_STATE_DIR names it in the account's environment), src\
# (bootstrap.ps1, copied there by setup-windows.sh), cargo\ and rustup\.
#
# A host that ran the daemon as a boot task moves to the service here: the
# tasks, their wrappers and binaries go, and with them every process they
# started, terminals included; the daemon's configuration, host key and
# workspaces move to the service's directory, so the host keeps its
# fingerprint.
param(
    [string]$Root = 'C:\zeughaus',
    # The accounts the service serves: each needs "Log on as a batch job".
    [string[]]$Users = @('zeughaus')
)
$ErrorActionPreference = 'Stop'

# By SID for icacls: under ssh, USERDOMAIN can be the workgroup.
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$account = $identity.Name
$sid = $identity.User.Value
# The root: owned by this account, no inherited entries, nobody else in it.
New-Item -ItemType Directory -Force -Path $Root | Out-Null
foreach ($dir in 'state', 'src') {
    New-Item -ItemType Directory -Force -Path (Join-Path $Root $dir) | Out-Null
}
& icacls $Root /setowner "*$sid" /T /C /Q | Out-Null
& icacls $Root /inheritance:r /grant:r "*${sid}:(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' /Q | Out-Null
if ($LASTEXITCODE -ne 0) { throw "icacls $Root exited $LASTEXITCODE" }

# The daemon as a boot task, before the service: the tasks, the wrapper
# loops they ran and every process of the daemon's, the runner's and the
# client's binaries in $Root\bin. An editor at the console keeps running
# from there until it is closed.
$bin = Join-Path $Root 'bin'
foreach ($task in 'zeughausd', 'zeughaus-runner') {
    if (Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $task -Confirm:$false
    }
}
Get-CimInstance Win32_Process -Filter "Name = 'cmd.exe'" |
    Where-Object { $_.CommandLine -like "*$bin\*.cmd*" } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Get-Process -Name 'zeughausd', 'zeughaus-runner', 'zeughaus-cli' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -like "$bin\*" } |
    ForEach-Object { Stop-Process -Id $_.Id -Force; $_.WaitForExit(30000) | Out-Null }
Remove-Item -Recurse -Force $bin -ErrorAction SilentlyContinue

# What the worker's state directory kept for the old runner alone: its
# listener's key and pinned URL, its own updater's records, the keys of
# enlist.toml the worker refuses, and its listener's firewall rule.
$workerState = Join-Path $Root 'state'
$enlist = Join-Path $workerState 'enlist.toml'
if (Test-Path $enlist) {
    $kept = New-Object System.Collections.Generic.List[string]
    $top = $true
    foreach ($line in [IO.File]::ReadAllLines($enlist)) {
        if ($line.StartsWith('[')) { $top = $false }
        if ($top -and $line -match '^\s*(name|addresses)\s*=') { continue }
        $kept.Add($line)
    }
    # UTF-8 without a byte order mark, as the file came.
    [IO.File]::WriteAllLines($enlist, $kept)
}
foreach ($name in 'endpoint', 'runner.pem', 'update.toml', 'install.toml', 'updates') {
    Remove-Item -Recurse -Force (Join-Path $workerState $name) -ErrorAction SilentlyContinue
}
Get-NetFirewallRule -DisplayName 'zeughaus-runner' -ErrorAction SilentlyContinue | Remove-NetFirewallRule

# The service's directory, LocalSystem's and the administrators' alone (the
# service sets the same at every start); what the boot task's daemon kept
# moves there.
$service = Join-Path $env:ProgramData 'zeughausd'
New-Item -ItemType Directory -Force -Path $service | Out-Null
& icacls $service /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' /Q | Out-Null
if ($LASTEXITCODE -ne 0) { throw "icacls $service exited $LASTEXITCODE" }
$old = Join-Path $Root 'state\zeughausd'
if (Test-Path $old) {
    foreach ($item in 'zeughausd.toml', 'host.pem', 'users') {
        $from = Join-Path $old $item
        if ((Test-Path $from) -and -not (Test-Path (Join-Path $service $item))) {
            Move-Item -Path $from -Destination $service
        }
    }
    Remove-Item -Recurse -Force $old
    & icacls "$service\*" /reset /T /C /Q | Out-Null
}

# The service logs each served user on without a password (S4U), which
# needs the right "Log on as a batch job".
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;

public static class ZeughausRights {
    [StructLayout(LayoutKind.Sequential)]
    struct LsaUnicodeString {
        public ushort Length;
        public ushort MaximumLength;
        [MarshalAs(UnmanagedType.LPWStr)] public string Buffer;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct LsaObjectAttributes {
        public int Length;
        public IntPtr RootDirectory;
        public IntPtr ObjectName;
        public uint Attributes;
        public IntPtr SecurityDescriptor;
        public IntPtr SecurityQualityOfService;
    }

    [DllImport("advapi32.dll")]
    static extern uint LsaOpenPolicy(IntPtr system, ref LsaObjectAttributes attributes, uint access, out IntPtr policy);
    [DllImport("advapi32.dll")]
    static extern uint LsaAddAccountRights(IntPtr policy, byte[] sid, LsaUnicodeString[] rights, uint count);
    [DllImport("advapi32.dll")]
    static extern uint LsaClose(IntPtr policy);
    [DllImport("advapi32.dll")]
    static extern int LsaNtStatusToWinError(uint status);

    public static void Grant(string account, string right) {
        var sid = (SecurityIdentifier)new NTAccount(account).Translate(typeof(SecurityIdentifier));
        var bytes = new byte[sid.BinaryLength];
        sid.GetBinaryForm(bytes, 0);
        var attributes = new LsaObjectAttributes();
        IntPtr policy;
        // POLICY_CREATE_ACCOUNT | POLICY_LOOKUP_NAMES
        uint status = LsaOpenPolicy(IntPtr.Zero, ref attributes, 0x10 | 0x800, out policy);
        if (status != 0) throw new Win32Exception(LsaNtStatusToWinError(status));
        try {
            var rights = new[] { new LsaUnicodeString {
                Buffer = right,
                Length = (ushort)(right.Length * 2),
                MaximumLength = (ushort)((right.Length + 1) * 2),
            } };
            status = LsaAddAccountRights(policy, bytes, rights, 1);
            if (status != 0) throw new Win32Exception(LsaNtStatusToWinError(status));
        } finally {
            LsaClose(policy);
        }
    }
}
'@
foreach ($user in $Users) {
    [ZeughausRights]::Grant($user, 'SeBatchLogonRight')
}

# This account's worker keeps its state under $Root: the service resolves
# the state directory from the account's own environment.
$state = Join-Path $Root 'state'
[Environment]::SetEnvironmentVariable('ZEUGHAUS_STATE_DIR', $state, 'User')
# Its maintenance tasks are the release's, which every update refreshes in
# the service's share\. Before the first install the target does not exist
# yet, which New-Item refuses and mklink does not.
$maintain = Join-Path $state 'maintain.toml'
Remove-Item -Force $maintain -ErrorAction SilentlyContinue
& cmd /c mklink $maintain (Join-Path $service 'share\maintain.toml') | Out-Null
if ($LASTEXITCODE -ne 0) { throw "mklink $maintain exited $LASTEXITCODE" }

# zh and the editor for every account's shells.
$programs = Join-Path $env:ProgramFiles 'zeughaus'
New-Item -ItemType Directory -Force -Path $programs | Out-Null
$path = [Environment]::GetEnvironmentVariable('Path', 'Machine')
if (-not (($path -split ';') -contains $programs)) {
    [Environment]::SetEnvironmentVariable('Path', "$path;$programs", 'Machine')
}

# ssh commands from the deploy script and the CI's tooling are PowerShell, as
# in the Windows VM.
New-Item -Path HKLM:\SOFTWARE\OpenSSH -Force | Out-Null
New-ItemProperty -Path HKLM:\SOFTWARE\OpenSSH -Name DefaultShell -PropertyType String -Force `
    -Value "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" | Out-Null

# Editors reach the service's listener (`listen` in zeughausd.toml) over
# WireGuard only.
$exe = Join-Path $programs 'zeughausd.exe'
Get-NetFirewallRule -DisplayName 'zeughausd' -ErrorAction SilentlyContinue | Remove-NetFirewallRule
New-NetFirewallRule -DisplayName 'zeughausd' -Direction Inbound -Action Allow -Program $exe `
    -RemoteAddress 10.8.0.0/24 -Profile Any | Out-Null

Write-Output "set up $Root for $account; the service reads $service\zeughausd.toml, which serves $($Users -join ', ')"
