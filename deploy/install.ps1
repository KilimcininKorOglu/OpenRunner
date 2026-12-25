<#
.SYNOPSIS
Installs the openrunner binary, its directories and the Windows service.

.DESCRIPTION
Prints what it would do and changes nothing unless -Apply is given. A second
run installs another version beside the first one: a running service then ends
its jobs and restarts itself.

.PARAMETER Apply
Apply the changes to the system (default: dry run).
.PARAMETER Binary
Path to the openrunner binary (required).
.PARAMETER Version
Version directory name (default: 1.4.0).
.PARAMETER ConfigDir
Directory of config.toml and of the service log (default: C:\ProgramData\openrunner).
.PARAMETER DataDir
Data directory (default: C:\ProgramData\openrunner).
.PARAMETER BinDir
Directory of the openrunner command, added to PATH (default: C:\Program Files\OpenRunner).
.PARAMETER Account
Account that runs the service and the jobs (default: the one of the installed
service, else NT AUTHORITY\NetworkService).
.PARAMETER Password
Password of that account. The script asks for it when it needs one.
.PARAMETER NoService
Leave out the service, its event log source and PATH.
#>
[CmdletBinding()]
param(
    [switch]$Apply,
    [string]$Binary,
    [string]$Version = '1.4.0',
    [string]$ConfigDir = 'C:\ProgramData\openrunner',
    [string]$DataDir = 'C:\ProgramData\openrunner',
    [string]$BinDir = 'C:\Program Files\OpenRunner',
    [string]$Account,
    [System.Security.SecureString]$Password,
    [switch]$NoService
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
# A program below another edition of PowerShell hands on a module path that
# leads to the modules of that edition first, and those do not load here.
$env:PSModulePath = "$PSHOME\Modules;$env:PSModulePath"

$ServiceName = 'openrunner'
$DefaultConfigDir = 'C:\ProgramData\openrunner'
$DefaultAccount = 'NT AUTHORITY\NetworkService'
$System = 'S-1-5-18'
$Administrators = 'S-1-5-32-544'
# The system, the local service and the network service have no password.
$WithoutPassword = @($System, 'S-1-5-19', 'S-1-5-20')
# Longer than the time that the service takes to end its jobs.
$ShutdownMilliseconds = 100000

function Invoke-Step([string]$Text, [scriptblock]$Step) {
    if (-not $Apply) {
        Write-Output "[dry-run] $Text"
        return
    }
    Write-Output $Text
    & $Step
}

function Assert-Path([string]$Name, [string]$Value) {
    if ($Value -notmatch '^[A-Za-z]:\\[^''"<>|*?/\r\n]*[^''"<>|*?/\r\n\\ .]$' -or $Value -match '\\\.{1,2}(\\|$)') {
        throw "$Name must be an absolute path of a directory below a drive: $Value"
    }
}

function Assert-Version([string]$Value) {
    if ($Value -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$' -or $Value -match '\.$' -or $Value -eq 'current') {
        throw "the version may only contain ASCII letters, digits, '.', '_' and '-': $Value"
    }
}

function Test-Administrator {
    $identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object System.Security.Principal.WindowsPrincipal($identity)
    $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-InstalledService {
    Get-CimInstance -ClassName Win32_Service -Filter "Name='$ServiceName'"
}

# The account with its full name and its security identifier.
function Resolve-ServiceAccount([string]$Name) {
    if ($Name -eq 'LocalSystem') {
        return @{ Name = $Name; Sid = $System }
    }
    if ($Name.StartsWith('.\')) {
        $Name = $Name.Substring(2)
    }
    if ($Name -notmatch '[\\@]') {
        $Name = "$env:COMPUTERNAME\$Name"
    }
    $found = New-Object System.Security.Principal.NTAccount($Name)
    try {
        $sid = $found.Translate([System.Security.Principal.SecurityIdentifier]).Value
    } catch {
        throw "the machine knows no account $Name"
    }
    @{ Name = $Name; Sid = $sid }
}

function Get-Owner($Acl) {
    $Acl.GetOwner([System.Security.Principal.SecurityIdentifier]).Value
}

# Any user can make a directory below C:\ProgramData. The owner of a file can
# always open it to others, so nothing that an untrusted account made may stay.
function Assert-Owners([string]$Directory, [string]$AccountSid) {
    if (-not (Test-Path -LiteralPath $Directory)) {
        return
    }
    $item = Get-Item -LiteralPath $Directory -Force
    if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "not a plain directory: $Directory"
    }
    $me = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $trusted = @($System, $Administrators, $AccountSid, $me)
    $acl = Get-Acl -LiteralPath $Directory
    $items = @($item)
    if (-not $acl.AreAccessRulesProtected) {
        $items += @(Get-ChildItem -LiteralPath $Directory -Recurse -Force)
    }
    foreach ($found in $items) {
        $owner = Get-Owner (Get-Acl -LiteralPath $found.FullName)
        if ($trusted -notcontains $owner) {
            throw "another account owns $($found.FullName): $owner. Check it and delete it, then run the script again."
        }
    }
}

# Only the system, the administrators and the service may use the directory.
# Its files take the same list.
function Protect-Directory([string]$Directory, [string]$AccountSid) {
    if (-not (Test-Path -LiteralPath $Directory)) {
        [void](New-Item -ItemType Directory -Path $Directory)
    }
    $acl = New-Object System.Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    $acl.SetOwner((New-Object System.Security.Principal.SecurityIdentifier($Administrators)))
    $rights = [ordered]@{ $AccountSid = 'Modify'; $Administrators = 'FullControl' }
    $rights[$System] = 'FullControl'
    foreach ($sid in $rights.Keys) {
        $who = New-Object System.Security.Principal.SecurityIdentifier($sid)
        $acl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule(
            $who, $rights[$sid], 'ContainerInherit, ObjectInherit', 'None', 'Allow')))
    }
    # A new list touches every file below, and the service then takes each
    # registration for a changed one.
    $old = (Get-Acl -LiteralPath $Directory).GetSecurityDescriptorSddlForm('Owner, Access')
    # The system marks a list that it handed on to the files.
    if ($old.Replace('D:PAI(', 'D:P(') -ne $acl.GetSecurityDescriptorSddlForm('Owner, Access')) {
        Set-Acl -LiteralPath $Directory -AclObject $acl
    }
}

function Install-Binary([string]$Target) {
    if ((Test-Path -LiteralPath $Target) -and
        (Get-FileHash -LiteralPath $Target).Hash -eq (Get-FileHash -LiteralPath $Binary).Hash) {
        return
    }
    [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Target))
    $new = "$Target.new"
    Copy-Item -LiteralPath $Binary -Destination $new -Force
    # The mark of a downloaded file would come along.
    Unblock-File -LiteralPath $new
    Move-Item -LiteralPath $new -Destination $Target -Force
}

# Removes only the link itself, never what it leads to.
function Remove-Link([string]$Link, [string]$Kind) {
    $item = Get-Item -LiteralPath $Link -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) {
        return
    }
    if ($item.LinkType -ne $Kind) {
        throw "not a link of this script: $Link"
    }
    $item.Delete()
}

function Set-Junction([string]$Link, [string]$Target) {
    $item = Get-Item -LiteralPath $Link -Force -ErrorAction SilentlyContinue
    if ($null -ne $item -and $item.LinkType -eq 'Junction' -and @($item.Target)[0] -eq $Target) {
        return
    }
    Remove-Link $Link 'Junction'
    [void](New-Item -ItemType Junction -Path $Link -Target $Target)
}

function Set-CommandLink([string]$Link, [string]$Target) {
    [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Link))
    Remove-Link $Link 'SymbolicLink'
    [void](New-Item -ItemType SymbolicLink -Path $Link -Target $Target)
}

function Write-DefaultConfig([string]$Path, [string]$BinLink) {
    $text = "data_dir = '$DataDir'`nbin_link = '$BinLink'`n"
    [IO.File]::WriteAllText("$Path.new", $text, (New-Object System.Text.UTF8Encoding($false)))
    Move-Item -LiteralPath "$Path.new" -Destination $Path
}

function Add-ToPath([string]$Directory) {
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey(
        'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', $true)
    try {
        # Read as it is written: the entries hold names of variables.
        $old = $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if (($old -split ';') -contains $Directory) {
            return
        }
        $key.SetValue('Path', "$($old.TrimEnd(';'));$Directory", [Microsoft.Win32.RegistryValueKind]::ExpandString)
    } finally {
        $key.Close()
    }
    # A change through this call tells the running programs to read PATH again.
    [Environment]::SetEnvironmentVariable('OPENRUNNER_INSTALL', $null, 'Machine')
}

function Add-EventSource {
    $key = 'HKLM:\SYSTEM\CurrentControlSet\Services\EventLog\Application\OpenRunner'
    [void](New-Item -Path $key -Force)
    # This file of the system shows the text of an entry as it is.
    [void](New-ItemProperty -Path $key -Name EventMessageFile -PropertyType ExpandString `
        -Value '%SystemRoot%\System32\EventCreate.exe')
    [void](New-ItemProperty -Path $key -Name TypesSupported -PropertyType DWord -Value 7)
}

function Add-NativeCalls {
    Add-Type -Namespace OpenRunner -Name Native -MemberDefinition @'
[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
struct Text { public ushort Length; public ushort Size; [MarshalAs(UnmanagedType.LPWStr)] public string Value; }
[DllImport("advapi32.dll")]
static extern uint LsaOpenPolicy(IntPtr system, byte[] attributes, uint access, out IntPtr policy);
[DllImport("advapi32.dll")]
static extern uint LsaAddAccountRights(IntPtr policy, byte[] sid, Text[] rights, uint count);
[DllImport("advapi32.dll")]
static extern uint LsaClose(IntPtr policy);
[DllImport("advapi32.dll")]
static extern int LsaNtStatusToWinError(uint status);
[DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
static extern bool ChangeServiceConfig2W(SafeHandle service, uint level, ref uint value);

static void Check(uint status) {
    if (status != 0) throw new System.ComponentModel.Win32Exception(LsaNtStatusToWinError(status));
}
public static void AllowServiceLogon(byte[] sid) {
    IntPtr policy;
    Check(LsaOpenPolicy(IntPtr.Zero, new byte[48], 0x810, out policy));
    try {
        string name = "SeServiceLogonRight";
        Text right = new Text();
        right.Length = (ushort)(name.Length * 2);
        right.Size = (ushort)(name.Length * 2 + 2);
        right.Value = name;
        Check(LsaAddAccountRights(policy, sid, new Text[] { right }, 1));
    } finally { LsaClose(policy); }
}
public static void SetShutdownTime(SafeHandle service, uint milliseconds) {
    if (!ChangeServiceConfig2W(service, 7, ref milliseconds)) throw new System.ComponentModel.Win32Exception();
}
'@
}

function Invoke-ServiceControl([string[]]$Arguments) {
    $output = & "$env:SystemRoot\System32\sc.exe" @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "sc.exe $($Arguments[0]) failed: $output"
    }
}

function New-ServiceCredential($Who) {
    if ($WithoutPassword -contains $Who.Sid) {
        $secret = New-Object System.Security.SecureString
    } elseif ($Password) {
        $secret = $Password
    } else {
        $secret = Read-Host -AsSecureString "Password of $($Who.Name)"
    }
    New-Object System.Management.Automation.PSCredential($Who.Name, $secret)
}

function New-InstalledService($Who, [string]$Command) {
    $arguments = @{
        Name           = $ServiceName
        DisplayName    = 'OpenRunner'
        Description    = 'Runs the jobs of GitHub Actions on this machine.'
        BinaryPathName = $Command
        StartupType    = 'Automatic'
    }
    if ($Who.Name -ne 'LocalSystem') {
        $arguments.Credential = New-ServiceCredential $Who
    }
    [void](New-Service @arguments)
}

# Changes the command and, when one is given, the account.
function Update-InstalledService($Service, $Who, [string]$Command) {
    $arguments = @{ PathName = $Command }
    if ($Account) {
        $arguments.StartName = $Who.Name
        $arguments.StartPassword = (New-ServiceCredential $Who).GetNetworkCredential().Password
    }
    $result = Invoke-CimMethod -InputObject $Service -MethodName Change -Arguments $arguments
    if ($result.ReturnValue -ne 0) {
        throw "the service could not be changed: error $($result.ReturnValue)"
    }
}

# The variables of the service. Those that the administrator added stay.
function Set-ServiceEnvironment {
    $key = "HKLM:\SYSTEM\CurrentControlSet\Services\$ServiceName"
    $old = @((Get-Item -Path $key).GetValue('Environment', @()))
    $new = @($old | Where-Object { $_ -notlike 'OPENRUNNER_CONFIG=*' })
    if (-not ($new -like 'PSExecutionPolicyPreference=*')) {
        # Windows for desktops runs no PowerShell script by default, so every
        # step without a shell would fail. This holds for the jobs only.
        $new += 'PSExecutionPolicyPreference=RemoteSigned'
    }
    if ($ConfigDir -ne $DefaultConfigDir) {
        $new += "OPENRUNNER_CONFIG=$ConfigDir\config.toml"
    }
    [void](New-ItemProperty -Path $key -Name Environment -PropertyType MultiString -Force -Value ([string[]]$new))
}

function Install-Service($Service, $Who, [string]$Command) {
    Add-NativeCalls
    if ($WithoutPassword -notcontains $Who.Sid) {
        $sid = New-Object System.Security.Principal.SecurityIdentifier($Who.Sid)
        $bytes = New-Object byte[] $sid.BinaryLength
        $sid.GetBinaryForm($bytes, 0)
        [OpenRunner.Native]::AllowServiceLogon($bytes)
    }
    if ($Service) {
        Update-InstalledService $Service $Who $Command
    } else {
        New-InstalledService $Who $Command
    }
    Set-ServiceEnvironment
    Invoke-ServiceControl @('config', $ServiceName, 'start=', 'delayed-auto')
    Invoke-ServiceControl @('failure', $ServiceName, 'reset=', '86400', 'actions=', 'restart/0/restart/60000/restart/60000')
    # Also after an end with an error, not only after a crash.
    Invoke-ServiceControl @('failureflag', $ServiceName, '1')
    $controller = Get-Service -Name $ServiceName
    [OpenRunner.Native]::SetShutdownTime($controller.ServiceHandle, $ShutdownMilliseconds)
    if ($controller.Status -eq 'Running') {
        Write-Output 'The service runs. It restarts itself on a new version. After a change of its account or directories run: Restart-Service openrunner'
    } else {
        Start-Service -Name $ServiceName
    }
}

function Install-OpenRunner {
    if (-not $Binary) {
        throw '-Binary is required'
    }
    if (-not (Test-Path -LiteralPath $Binary -PathType Leaf)) {
        throw "the binary does not exist: $Binary"
    }
    Assert-Version $Version
    Assert-Path '-ConfigDir' $ConfigDir
    Assert-Path '-DataDir' $DataDir
    Assert-Path '-BinDir' $BinDir
    if ($Apply -and -not (Test-Administrator)) {
        throw 'run the script as an administrator'
    }

    $service = if ($NoService) { $null } else { Get-InstalledService }
    $name = $DefaultAccount
    if ($service) { $name = $service.StartName }
    if ($Account) { $name = $Account }
    $who = Resolve-ServiceAccount $name

    $versions = "$DataDir\versions"
    $link = "$versions\current"
    $binLink = "$link\openrunner.exe"
    $config = "$ConfigDir\config.toml"
    $directories = @($DataDir, $ConfigDir) | Select-Object -Unique
    foreach ($directory in $directories) {
        Assert-Owners $directory $who.Sid
    }
    foreach ($directory in $directories) {
        Invoke-Step "protect $directory for $($who.Name)" { Protect-Directory $directory $who.Sid }
    }
    Invoke-Step "install $versions\$Version\openrunner.exe" { Install-Binary "$versions\$Version\openrunner.exe" }
    Invoke-Step "junction $link -> $versions\$Version" { Set-Junction $link "$versions\$Version" }
    Invoke-Step "link $BinDir\openrunner.exe -> $binLink" { Set-CommandLink "$BinDir\openrunner.exe" $binLink }
    if (Test-Path -LiteralPath $config) {
        Write-Output "config already exists, keeping: $config"
    } else {
        Invoke-Step "write default $config" { Write-DefaultConfig $config $binLink }
    }
    if (-not $NoService) {
        Invoke-Step "add $BinDir to PATH" { Add-ToPath $BinDir }
        Invoke-Step 'add the event log source OpenRunner' { Add-EventSource }
        Invoke-Step "service $ServiceName as $($who.Name)" { Install-Service $service $who "`"$binLink`" service" }
    }
    if ($Apply) {
        Write-Output "Installed openrunner $Version."
    } else {
        Write-Output 'Dry run complete. Run again with -Apply to install.'
    }
}

Install-OpenRunner
