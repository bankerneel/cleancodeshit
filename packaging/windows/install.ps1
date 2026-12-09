<#
.SYNOPSIS
Installs or removes the Clean Code Shit command line cleaner (Windows preview)
for the current user. No administrator rights are needed or used.

.DESCRIPTION
Install: downloads the release ZIP for this machine and the release's
SHA256SUMS, checks the ZIP against the published sum, extracts only the
expected files, and installs them to
%LOCALAPPDATA%\Programs\cleancodeshit\bin. That folder is added to the USER
PATH, never the machine PATH. It also installs ccsh.exe, a copy of
cleancodeshit.exe, unless a different command named ccsh already exists.

The installer verifies a checksum, not a signature. The preview is unsigned, so
Windows SmartScreen may ask before it runs a file you downloaded in a browser.
This installer downloads with PowerShell, so the files it installs carry no
internet-zone mark, and it never removes one that is there.

The install record. One file, %LOCALAPPDATA%\cleancodeshit\install-record.json,
is the only thing that says what this installer owns. It lists each file the
installer created with its SHA-256, the folders it created, the PATH segment it
added, and a random install id. Before each change the installer writes the
change into the record as pending, and marks it done afterwards, so an
interrupted run can be finished by running the installer or the uninstaller
again. The record is written to a new file with a random name next to it (never
to a name that could already exist), protected, written through and flushed, and
then moved over the old one with replace and write-through. It is only trusted
when it belongs to you, has a protected access list and lets no one else write
to it.

The install id is also the proof of ownership. Every folder the installer
creates gets a small marker file, .ccs-owner, that holds the id. A folder is
recorded before it is made, but if another account makes it first, or the
installer cannot create it, the entry is dropped and the folder is never claimed.
When an interrupted run is finished, a folder is removed only if it belongs to
you and holds the marker with the record's id. The command line program writes
the same id into the first line of every run log, and -RemoveLogs deletes only
logs whose first line carries it.

  - A file that is already in the install folder and is not in the record is
    never overwritten. If it is cleancodeshit.exe the install stops. LICENSE,
    README.txt and ccsh.exe are left alone and skipped.
  - Uninstall removes only recorded files whose current SHA-256 still matches
    the record. A file that changed is kept and reported. A file that cannot be
    removed now (it is running) stays in the record, and the record stays until
    everything in it is gone, so running -Uninstall again finishes the job.

Folders it trusts. Before it writes or deletes anything the installer checks
EVERY folder from the drive root down to the install folder (and the same for
the record folder and, with -RemoveLogs, the log folder). It refuses a link,
junction or other reparse point, a folder owned by an account other than you,
SYSTEM, Administrators or TrustedInstaller, and a folder whose access list lets
any other account delete it, delete what it holds, change its permissions or
take ownership. The folders it writes into also must not let another account
add files. An entry that only adds names to a folder above (a drive root lets
every signed-in account add a folder) cannot replace anything and is allowed,
and entries that only pass down to what a folder holds do not apply to the
folder itself. Because no other account can then swap a folder, nothing has to
be held open. The folders the installer creates get a protected access list for
you, SYSTEM and Administrators only. The ZIP is checked and unpacked in a
private staging folder inside the install folder and the files are then moved
into place.

A program running as you is outside this threat model: it already has your
rights and can replace your files directly. The checks defend against other
accounts and against links planted where this installer expects real folders.

PATH. It reads the user PATH without expanding %VARIABLES%, appends exactly one
segment, keeps every other segment byte for byte (empty and trailing ones
included, quoted ones too) and writes the value back with its original type
(REG_SZ or REG_EXPAND_SZ). A PATH that did not exist is created as
REG_EXPAND_SZ. A PATH whose last segment has a double quote that is never closed
is not edited at all, because appending would change that segment; the installer
says how to add the folder by hand. Names and segments are compared exactly (an
invisible character such as a soft hyphen makes a different name). It decides whether the install folder is already on PATH the way
Windows reads the value: quotes are removed, and %VARIABLES% are expanded only
in a REG_EXPAND_SZ value, so a literal %NAME% in a REG_SZ value is just text. An
equivalent entry that is already there is never added again and never removed.
It will not make the value longer than 32767 characters. Uninstall removes the
one segment it added, and only when exactly one segment matches that text
exactly. Otherwise it leaves PATH alone and says what to remove.

Trusting other accounts. The checks are strict: only you, SYSTEM, Administrators
and TrustedInstaller may own or change the folders on the way. If a folder
grants rights to another LOCAL account or group that you control (for example
the group a coding agent sandbox runs under), say so with -TrustAccount or the
per-user environment variable CLEANCODESHIT_TRUSTED_ACCOUNTS, names or SIDs
separated by semicolons, for example MACHINE\CodexSandboxUsers. A trusted
account counts like you in every folder and access check. The installer refuses
to trust Everyone, Users, Authenticated Users, Interactive, Guests, Anonymous,
any domain account or group, any app capability SID (S-1-15-*) and any other
well-known principal. It prints "Trusting local accounts: ..." whenever a list
is in use, and a refusal names the account and its SID and says how to trust it.

Uninstall: run with -Uninstall. It removes the recorded files, the PATH segment
it added, and the folders it created that are now empty. Run logs stay unless
-RemoveLogs is given; then only plain files in the checked log folder whose
first line carries this install's id are removed, and the rest are listed and
left.

.PARAMETER Version
The release to install, such as 2.0.0-alpha.1. A copy of this script attached to
a release already has its version filled in. Otherwise pass -Version or set
CLEANCODESHIT_VERSION.

.PARAMETER Source
Where the release files are. A folder that holds the ZIP and SHA256SUMS installs
offline. An https address replaces the GitHub release address. Checksums are
checked either way.

.PARAMETER InstallDir
The folder for the programs. The default is
%LOCALAPPDATA%\Programs\cleancodeshit\bin. It must be on a local drive. With
-Uninstall the folder in the install record is used when this is left out.

.PARAMETER NoPath
Do not change the user PATH.

.PARAMETER Uninstall
Remove the installed files and the PATH entry instead of installing.

.PARAMETER RemoveLogs
With -Uninstall, also remove the run logs this install wrote: the files in the
log folder whose first line carries the install id from the install record. Any
other file in that folder is listed and left alone.

.PARAMETER TrustAccount
One or more local accounts or groups to trust like yourself when checking the
folders on the way, by name (MACHINE\Name) or SID. Entries may also be separated
by semicolons. See CLEANCODESHIT_TRUSTED_ACCOUNTS above. Refused: broad groups,
domain accounts and groups, capability SIDs and well-known principals.

.PARAMETER UserEnvironmentKey
The registry key under HKEY_CURRENT_USER that holds the user PATH. It exists so
tests can use a scratch key. Leave it alone.

.PARAMETER LocalDataRoot
The folder that stands in for %LOCALAPPDATA%: it holds the install record and
the logs. It exists so tests can use a scratch folder. Leave it alone.

.EXAMPLE
irm https://github.com/bankerneel/cleancodeshit/releases/download/v2.0.0-alpha.1/install.ps1 | iex

.EXAMPLE
.\install.ps1 -Version 2.0.0-alpha.1 -Source C:\Downloads\cleancodeshit

.EXAMPLE
.\install.ps1 -Uninstall
#>
[CmdletBinding()]
param(
    [string] $Version,
    [string] $Source,
    [string] $InstallDir,
    [switch] $NoPath,
    [switch] $Uninstall,
    [switch] $RemoveLogs,
    [string[]] $TrustAccount,
    [string] $UserEnvironmentKey = 'Environment',
    [string] $LocalDataRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# A copy attached to a release has this line rewritten with its version.
$StampedVersion = '@VERSION@'
$Repository = 'bankerneel/cleancodeshit'
$Expected = @('cleancodeshit.exe', 'LICENSE', 'README.txt')
# Every file name the installer can own. A record that names anything else is
# refused, so a forged record cannot point a delete at another file.
$OwnedNames = @('cleancodeshit.exe', 'ccsh.exe', 'LICENSE', 'README.txt')
$RecordName = 'install-record.json'
# Written inside every folder this installer creates. It holds the install id
# from the record, which is the evidence that the installer made the folder.
$MarkerName = '.ccs-owner'
$LogNamePattern = '^cleancodeshit-\d{8}-\d{6}\.[0-9a-z]{6}$'
# The first line of a run log the CLI wrote under this install. The id is the
# install id in the record.
$LogHeaderPattern = '^cleancodeshit \S+ run at \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} UTC install ([0-9a-f]{32})$'
$TrustedInstallerSid = 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
# Rights that let an account swap a folder or what it holds: delete child,
# delete, change permissions, take ownership, and the generic write and all bits.
$ReplaceMask = 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x40000000 -bor 0x10000000
# For a folder the installer writes into: the same, plus add file and add folder.
$ContentMask = $ReplaceMask -bor 0x2 -bor 0x4
# The longest value Windows accepts for an environment variable.
$MaxPathLength = 32767
# The opt-in trust list: local accounts the person says are theirs. The rules
# match crates/cleancodeshit/src/trust.rs and the tool trust in ccs-core.
$TrustVariable = 'CLEANCODESHIT_TRUSTED_ACCOUNTS'
$BroadPrincipals = @{
    'S-1-1-0' = 'Everyone'
    'S-1-5-32-545' = 'Users'
    'S-1-5-11' = 'Authenticated Users'
    'S-1-5-4' = 'Interactive'
    'S-1-5-32-546' = 'Guests'
    'S-1-5-7' = 'Anonymous'
}
$script:TrustedAccounts = $null
$script:ProblemSid = $null
$script:Trust = $null
$script:Win32 = $null
$script:LastErrorWorks = $false
$script:InstallationStarted = $false

# ---- Native calls -----------------------------------------------------------
#
# A few Win32 calls are defined in memory with Reflection.Emit instead of being
# compiled from C#: compiling costs seconds on every run. They create a folder
# with a protected access list in one step, move a file over another one, tell
# running programs that the environment changed, and read this computer's
# account domain for the trust list.
#
# Each call that can fail carries SetLastError, and the error is read in the
# statement right after the call with Marshal.GetLastWin32Error(). Reading it
# through a function would let PowerShell's own work overwrite it. Whether this
# works depends on the runtime, so Initialize-Native checks it once with a call
# that must fail with ERROR_FILE_NOT_FOUND, and falls back to plain
# DefinePInvokeMethod declarations, which work everywhere but report no error
# code. Then a failure is classified by asking the file system instead.

function New-NativeType([bool] $WithLastError) {
    $name = New-Object Reflection.AssemblyName ('CleanCodeShitNative' + [guid]::NewGuid().ToString('N'))
    $access = [Reflection.Emit.AssemblyBuilderAccess]::Run
    $builder = [Reflection.Emit.AssemblyBuilder]
    if ($null -ne $builder.GetMethod('DefineDynamicAssembly', [Type[]] @([Reflection.AssemblyName], [Reflection.Emit.AssemblyBuilderAccess]))) {
        $assembly = $builder::DefineDynamicAssembly($name, $access)
    } else {
        $assembly = [AppDomain]::CurrentDomain.DefineDynamicAssembly($name, $access)
    }
    $module = $assembly.DefineDynamicModule('CleanCodeShitNative')
    $type = $module.DefineType('Win32', [Reflection.TypeAttributes] 'Public, Abstract, Sealed')
    $import = [Runtime.InteropServices.DllImportAttribute]
    $constructor = $import.GetConstructor([Type[]] @([string]))
    $fields = [Reflection.FieldInfo[]] @($import.GetField('EntryPoint'), $import.GetField('SetLastError'), $import.GetField('CharSet'))
    $calls = @(
        @('kernel32.dll', 'CreateDirectoryW', [bool], @([string], [IntPtr]), $true),
        @('kernel32.dll', 'MoveFileExW', [bool], @([string], [string], [uint32]), $true),
        @('kernel32.dll', 'LocalFree', [IntPtr], @([IntPtr]), $false),
        @('advapi32.dll', 'ConvertStringSecurityDescriptorToSecurityDescriptorW', [bool], @([string], [uint32], [IntPtr].MakeByRefType(), [IntPtr]), $true),
        @('user32.dll', 'SendMessageTimeoutW', [IntPtr], @([IntPtr], [uint32], [UIntPtr], [string], [uint32], [uint32], [UIntPtr].MakeByRefType()), $false),
        @('netapi32.dll', 'NetUserModalsGet', [uint32], @([string], [uint32], [IntPtr].MakeByRefType()), $false),
        @('netapi32.dll', 'NetApiBufferFree', [uint32], @([IntPtr]), $false)
    )
    foreach ($call in $calls) {
        if ($WithLastError) {
            $method = $type.DefineMethod($call[1], [Reflection.MethodAttributes] 'Public, Static', $call[2], [Type[]] $call[3])
            $values = [object[]] @($call[1], [bool] $call[4], [Runtime.InteropServices.CharSet]::Unicode)
            $method.SetCustomAttribute((New-Object Reflection.Emit.CustomAttributeBuilder($constructor, [object[]] @($call[0]), $fields, $values)))
        } else {
            $method = $type.DefinePInvokeMethod(
                $call[1], $call[0],
                [Reflection.MethodAttributes] 'Public, Static, PinvokeImpl',
                [Reflection.CallingConventions]::Standard,
                $call[2], [Type[]] $call[3],
                [Runtime.InteropServices.CallingConvention]::Winapi,
                [Runtime.InteropServices.CharSet]::Unicode)
        }
        $method.SetImplementationFlags([Reflection.MethodImplAttributes]::PreserveSig)
    }
    return $type.CreateType()
}

function Initialize-Native {
    if ($null -ne $script:Win32) { return }
    try {
        $candidate = New-NativeType $true
        $missing = Join-Path ([IO.Path]::GetTempPath()) ('ccs-missing-' + [guid]::NewGuid().ToString('N'))
        $moved = $candidate::MoveFileExW($missing, ($missing + '.x'), [uint32] 0)
        $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
        if ((-not $moved) -and ($code -eq 2)) {
            $script:Win32 = $candidate
            $script:LastErrorWorks = $true
            return
        }
    } catch {
        # Fall through to the declarations that work on every runtime.
    }
    $script:Win32 = New-NativeType $false
    $script:LastErrorWorks = $false
}

function New-PrivateDirectory([string] $Path, [string] $Sddl) {
    # Creates one folder with a protected access list that is not inherited from
    # its parent. $true when created, $false when it already existed.
    Initialize-Native
    $descriptor = [IntPtr]::Zero
    $converted = $script:Win32::ConvertStringSecurityDescriptorToSecurityDescriptorW($Sddl, [uint32] 1, [ref] $descriptor, [IntPtr]::Zero)
    if (-not $converted) {
        throw ('Building the access list for ' + $Path + ' failed.')
    }
    $size = 3 * [IntPtr]::Size
    $attributes = [Runtime.InteropServices.Marshal]::AllocHGlobal($size)
    $created = $false
    $code = 0
    try {
        # SECURITY_ATTRIBUTES: length, descriptor pointer, inherit flag.
        [Runtime.InteropServices.Marshal]::WriteInt32($attributes, 0, $size)
        [Runtime.InteropServices.Marshal]::WriteIntPtr($attributes, [IntPtr]::Size, $descriptor)
        [Runtime.InteropServices.Marshal]::WriteInt32($attributes, 2 * [IntPtr]::Size, 0)
        $created = $script:Win32::CreateDirectoryW('\\?\' + $Path, $attributes)
        $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    } finally {
        [Runtime.InteropServices.Marshal]::FreeHGlobal($attributes)
        [void] $script:Win32::LocalFree($descriptor)
    }
    if ($created) { return $true }
    if ($script:LastErrorWorks) {
        # Only ERROR_ALREADY_EXISTS means the folder was there already.
        if ($code -eq 183) { return $false }
        throw ('Creating ' + $Path + ' failed (Windows error ' + $code + ').')
    }
    if ($null -ne (Get-Attributes $Path 'Checking')) { return $false }
    throw ('Creating ' + $Path + ' failed.')
}

function Move-NewFile([string] $From, [string] $To) {
    # Moves a file to a name that must not exist yet.
    try {
        [IO.File]::Move($From, $To)
    } catch {
        throw ('Moving ' + $From + ' to ' + $To + ' failed: ' + (Get-ErrorText $_))
    }
}

function Move-ReplaceFile([string] $From, [string] $To) {
    # Moves a file over an existing one, or to a free name:
    # MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH.
    Initialize-Native
    $moved = $script:Win32::MoveFileExW($From, $To, [uint32] 9)
    $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if ($moved) { return }
    $detail = if ($script:LastErrorWorks) { ' (Windows error ' + $code + ')' } else { '' }
    throw ('Replacing ' + $To + ' with ' + $From + ' failed' + $detail + '.')
}

function Send-EnvironmentChange {
    # Tell running programs the environment changed, so a new terminal sees it.
    try {
        Initialize-Native
        $result = [UIntPtr]::Zero
        [void] $script:Win32::SendMessageTimeoutW((New-Object IntPtr 0xffff), [uint32] 0x1A, [UIntPtr]::Zero, 'Environment', [uint32] 2, [uint32] 5000, [ref] $result)
    } catch {
        # Best effort. A new sign-in always picks the change up.
    }
}

# ---- Small helpers ----------------------------------------------------------

function Write-Step([string] $Text) {
    Write-Host ('  ' + $Text)
}

function Get-ErrorText($ErrorRecord) {
    $inner = $ErrorRecord.Exception
    while ($null -ne $inner.InnerException) { $inner = $inner.InnerException }
    return $inner.Message
}

function Test-IsNotFound($ErrorRecord) {
    # True only for "file not found" and "path not found". Anything else, such as
    # access denied or a bad name, is a real failure and must not look like an
    # absent file.
    $inner = $ErrorRecord.Exception
    while ($null -ne $inner.InnerException) { $inner = $inner.InnerException }
    return (($inner -is [IO.FileNotFoundException]) -or ($inner -is [IO.DirectoryNotFoundException]))
}

function Get-Attributes([string] $Path, [string] $Operation) {
    # The attributes of a name, without following a link at its last component.
    # $null when it does not exist. Any other failure stops with the operation
    # and the path.
    try {
        return [IO.File]::GetAttributes($Path)
    } catch {
        if (Test-IsNotFound $_) { return $null }
        throw ($Operation + ' ' + $Path + ' failed: ' + (Get-ErrorText $_))
    }
}

function Test-SameText([string] $First, [string] $Second) {
    # Ordinal. PowerShell's -eq, -ceq and -contains compare by culture, where a
    # soft hyphen or a zero width character counts for nothing, so two different
    # names can compare equal. A name, a folder or a PATH segment is never
    # compared that way.
    return [string]::Equals($First, $Second, [StringComparison]::Ordinal)
}

function Test-SameName([string] $First, [string] $Second) {
    # Ordinal, ignoring case: how Windows compares file and registry names.
    return [string]::Equals($First, $Second, [StringComparison]::OrdinalIgnoreCase)
}

function Test-InList([string[]] $List, [string] $Value) {
    foreach ($item in $List) {
        if ([string]::Equals($item, $Value, [StringComparison]::Ordinal)) { return $true }
    }
    return $false
}

function New-RandomHex([int] $Bytes) {
    $buffer = New-Object byte[] $Bytes
    $generator = [Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $generator.GetBytes($buffer)
    } finally {
        $generator.Dispose()
    }
    return ([BitConverter]::ToString($buffer).Replace('-', '').ToLowerInvariant())
}

function Read-FileHead([string] $Path, [int] $Limit) {
    # At most $Limit bytes from the start of a plain file as text, or $null when
    # it cannot be read.
    try {
        $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
        try {
            $buffer = New-Object byte[] $Limit
            $count = $stream.Read($buffer, 0, $Limit)
            return ((New-Object System.Text.UTF8Encoding $false).GetString($buffer, 0, $count))
        } finally {
            $stream.Dispose()
        }
    } catch {
        return $null
    }
}

function Format-Dir([string] $Path) {
    # A full path with no trailing separator, for comparing folders.
    return ([IO.Path]::GetFullPath([Environment]::ExpandEnvironmentVariables($Path))).TrimEnd('\')
}

function Assert-DrivePath([string] $Path, [string] $What) {
    if ($Path -notmatch '^[A-Za-z]:\\[^\\]') {
        throw ('The ' + $What + ' must be a folder on a local drive, such as C:\Tools. It is "' + $Path + '".')
    }
    if ($Path.Length -gt 240) {
        throw ('The ' + $What + ' path is too long.')
    }
}

function Get-LocalRoot {
    if (-not [string]::IsNullOrWhiteSpace($LocalDataRoot)) {
        return (Format-Dir $LocalDataRoot)
    }
    $local = [Environment]::GetFolderPath('LocalApplicationData')
    if ([string]::IsNullOrWhiteSpace($local)) {
        throw 'Could not find your local application data folder.'
    }
    return (Format-Dir $local)
}

function Get-DefaultInstallDir([string] $Local) {
    return (Join-Path $Local 'Programs\cleancodeshit\bin')
}

function Test-FolderWithin([string] $Folder, [string] $Directory) {
    # $Directory is $Folder itself or one of its parents.
    return ((Test-SameName $Folder $Directory) -or $Folder.StartsWith($Directory.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase))
}

# ---- The trust list ---------------------------------------------------------
#
# Strict by default. The person can say that named LOCAL accounts or groups are
# theirs, with -TrustAccount (one or more names, or SIDs) and the per-user
# environment variable CLEANCODESHIT_TRUSTED_ACCOUNTS (names or SIDs separated by
# semicolons). Each entry becomes a SID and counts like the current account in
# every chain and access check. Refused: Everyone, Users, Authenticated Users,
# Interactive, Guests, Anonymous, anything S-1-15-* (an app capability), every
# other well-known principal, a domain account or group, and the well-known
# local accounts below RID 1000. A SID with no name (a deleted sandbox account)
# is fine when it belongs to this computer.

function Get-TrustEntries {
    # The value of the environment variable first, then each -TrustAccount value.
    # Values are split on semicolons, blanks are dropped, entries are trimmed and
    # a repeat (ignoring case) is kept once.
    $values = New-Object System.Collections.Generic.List[string]
    $fromEnvironment = [Environment]::GetEnvironmentVariable($TrustVariable)
    if (-not [string]::IsNullOrEmpty($fromEnvironment)) { $values.Add($fromEnvironment) }
    foreach ($flag in @($TrustAccount)) {
        if ($null -ne $flag) { $values.Add([string] $flag) }
    }
    $found = New-Object System.Collections.Generic.List[string]
    foreach ($value in $values) {
        foreach ($part in $value.Split(';')) {
            $entry = $part.Trim()
            if ($entry.Length -eq 0) { continue }
            $seen = $false
            foreach ($other in $found) { if (Test-SameName $other $entry) { $seen = $true } }
            if (-not $seen) { $found.Add($entry) }
        }
    }
    return , $found.ToArray()
}

function Test-DomainController {
    # True when this computer is a domain controller. On one, the account
    # domain above is the directory's, so a domain group can look like a local
    # one, and the trust list must not be used at all.
    try {
        $operatingSystem = Get-CimInstance -ClassName Win32_OperatingSystem
        if (($null -ne $operatingSystem) -and ([int] $operatingSystem.ProductType -eq 2)) { return $true }
    } catch { }
    try {
        $computerSystem = Get-CimInstance -ClassName Win32_ComputerSystem
        if (($null -ne $computerSystem) -and ($null -ne $computerSystem.DomainRole) -and ([int] $computerSystem.DomainRole -ge 4)) { return $true }
    } catch { }
    return $false
}

function Get-MachineDomainSid {
    # S-1-5-21-a-b-c: the account domain of this computer, which every local
    # account's SID starts with. $null when it cannot be read.
    try {
        Initialize-Native
        $buffer = [IntPtr]::Zero
        $status = $script:Win32::NetUserModalsGet($null, [uint32] 2, [ref] $buffer)
        if (($status -ne 0) -or ($buffer -eq [IntPtr]::Zero)) { return $null }
        try {
            # USER_MODALS_INFO_2: the domain name, then a pointer to the domain SID.
            $pointer = [Runtime.InteropServices.Marshal]::ReadIntPtr($buffer, [IntPtr]::Size)
            return ((New-Object Security.Principal.SecurityIdentifier($pointer)).Value.ToUpperInvariant())
        } finally {
            [void] $script:Win32::NetApiBufferFree($buffer)
        }
    } catch {
        return $null
    }
}

function Get-AccountName([string] $Sid) {
    try {
        return ((New-Object Security.Principal.SecurityIdentifier($Sid)).Translate([Security.Principal.NTAccount]).Value)
    } catch {
        return $null
    }
}

function Get-TrustRefusal([string] $Sid, [string] $Machine) {
    # Why a SID cannot be trusted, or $null when it can.
    $upper = $Sid.Trim().ToUpperInvariant()
    if ($upper -cnotmatch '^S-1-[0-9]{1,10}(-[0-9]{1,10})*$') { return 'it is not a valid SID' }
    if ($BroadPrincipals.ContainsKey($upper)) {
        return ($BroadPrincipals[$upper] + ' is a broad group that includes accounts you do not control')
    }
    if ($upper.StartsWith('S-1-15-', [StringComparison]::Ordinal)) { return 'it is an app capability SID' }
    if (-not $upper.StartsWith('S-1-5-21-', [StringComparison]::Ordinal)) {
        return 'only a local account or group of this computer can be trusted, not a well-known or built-in principal'
    }
    $parts = $upper.Substring(9).Split('-')
    if ($parts.Count -ne 4) { return 'it is not the SID of an account or group' }
    $rid = [uint32] 0
    if (-not [uint32]::TryParse($parts[3], [ref] $rid)) { return 'it is not a valid SID' }
    if ($rid -lt 1000) { return 'it is a well-known account or group, not one you made' }
    if ([string]::IsNullOrEmpty($Machine)) {
        return 'this computer''s own account domain could not be read, so a local account cannot be told from a domain one'
    }
    $prefix = 'S-1-5-21-' + $parts[0] + '-' + $parts[1] + '-' + $parts[2]
    if (-not (Test-SameName $prefix $Machine)) {
        return 'it is not a local account or group of this computer (a domain account or group cannot be trusted)'
    }
    return $null
}

function Initialize-Trust {
    # Reads the list once. A bad entry stops the run before anything is touched.
    if ($null -ne $script:TrustedAccounts) { return }
    $entries = Get-TrustEntries
    $accounts = New-Object System.Collections.Generic.List[object]
    if ($entries.Count -gt 0) {
        if (Test-DomainController) {
            throw 'Cannot use the trust list: trusting extra accounts is not supported on a domain controller. Nothing was changed.'
        }
        $machine = Get-MachineDomainSid
        foreach ($entry in $entries) {
            if (($entry.Length -ge 4) -and (Test-SameName $entry.Substring(0, 4) 'S-1-')) {
                $sid = $entry.ToUpperInvariant()
            } else {
                try {
                    $sid = (New-Object Security.Principal.NTAccount($entry)).Translate([Security.Principal.SecurityIdentifier]).Value.ToUpperInvariant()
                } catch {
                    throw ('Cannot trust ''' + $entry + ''': no account has that name. Name a local account or group of this computer, or give its SID. Nothing was changed.')
                }
            }
            $why = Get-TrustRefusal $sid $machine
            if ($null -ne $why) {
                throw ('Cannot trust ''' + $entry + ''' (' + $sid + '): ' + $why + '. Nothing was changed.')
            }
            $known = $false
            foreach ($account in $accounts) { if (Test-SameText $account.Sid $sid) { $known = $true } }
            if (-not $known) { $accounts.Add([pscustomobject]@{ Sid = $sid; Name = (Get-AccountName $sid) }) }
        }
    }
    $script:TrustedAccounts = $accounts.ToArray()
    if ($script:TrustedAccounts.Count -gt 0) {
        $described = @($script:TrustedAccounts | ForEach-Object { if ($null -ne $_.Name) { $_.Name + ' (' + $_.Sid + ')' } else { $_.Sid } })
        Write-Step ('Trusting local accounts: ' + ($described -join ', '))
    }
}

function Get-TrustAdvice {
    # What to do about the account the last refusal named: how to trust it, or
    # why it cannot be trusted. Empty when the refusal named no account.
    $sid = $script:ProblemSid
    if ($null -eq $sid) { return '' }
    $why = Get-TrustRefusal $sid (Get-MachineDomainSid)
    if ($null -ne $why) {
        return (' That account cannot be trusted (' + $why + '). Remove its access to the folder instead.')
    }
    $name = Get-AccountName $sid
    $who = if ($null -ne $name) { $name } else { $sid }
    $who = $who.Replace('''', '''''')
    return (' If that account is yours, trust it. In PowerShell run [Environment]::SetEnvironmentVariable(''' + $TrustVariable + ''', ''' + $who + ''', ''User'') (separate several accounts with semicolons) and open a new terminal, or pass -TrustAccount ''' + $who + ''' to this script. The command takes --trust-account ''' + $who + '''.')
}

# ---- Trusted folders --------------------------------------------------------

function Get-Trust {
    # Principals that may own and change what the installer relies on: you,
    # SYSTEM, Administrators and TrustedInstaller. The files and folders the
    # installer creates itself must belong to you, or to the owner your token
    # gives new objects (Administrators when elevated).
    # The local accounts the person chose to trust (-TrustAccount and the
    # CLEANCODESHIT_TRUSTED_ACCOUNTS variable) count exactly like you in every
    # check of a folder on the way. A folder this installer makes must still be
    # yours.
    if ($null -ne $script:Trust) { return $script:Trust }
    Initialize-Trust
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $user = $identity.User.Value
    $owner = if ($null -ne $identity.Owner) { $identity.Owner.Value } else { $user }
    $principals = @($user, 'S-1-5-18', 'S-1-5-32-544', $TrustedInstallerSid)
    foreach ($account in $script:TrustedAccounts) { $principals += $account.Sid }
    $script:Trust = [pscustomobject]@{
        User = $user
        Principals = $principals
        Ours = @($user, $owner)
    }
    return $script:Trust
}

function Format-Principal([string] $Sid) {
    try {
        $account = (New-Object Security.Principal.SecurityIdentifier($Sid)).Translate([Security.Principal.NTAccount]).Value
        return ($account + ' (' + $Sid + ')')
    } catch {
        return $Sid
    }
}

function Get-PrivateSddl {
    $user = (Get-Trust).User
    return 'D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;' + $user + ')'
}

function Get-AclProblem($Acl, [bool] $Ours, [int] $Mask) {
    # Why an access list is not safe, as a phrase that follows the object's name,
    # or $null. The owner must be trusted, and no other account may hold an allow
    # entry with a right in $Mask. An entry that only passes down to what the
    # object holds does not apply to the object.
    $trust = Get-Trust
    $script:ProblemSid = $null
    $owner = $Acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
    $owners = if ($Ours) { $trust.Ours } else { $trust.Principals }
    if (-not (Test-InList $owners $owner)) {
        # Trusting an account would not let this installer use a folder it made
        # that belongs to someone else, so no advice for that case.
        if (-not $Ours) { $script:ProblemSid = $owner }
        return ('is owned by ' + (Format-Principal $owner))
    }
    foreach ($rule in $Acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -ne 'Allow') { continue }
        if (($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -ne 0) { continue }
        $sid = $rule.IdentityReference.Value
        if (Test-InList $trust.Principals $sid) { continue }
        if ((([int] $rule.FileSystemRights) -band $Mask) -eq 0) { continue }
        $script:ProblemSid = $sid
        return ('lets ' + (Format-Principal $sid) + ' change or replace what it holds')
    }
    return $null
}

function Get-FolderProblem([string] $Path, [int] $Attributes, [bool] $Target, [bool] $Ours) {
    # Why a folder cannot be trusted, or $null. $Target is the folder the
    # installer writes into: it also must not let another account add to it.
    $script:ProblemSid = $null
    if (($Attributes -band [int] [IO.FileAttributes]::ReparsePoint) -ne 0) {
        return 'is a link, junction or other reparse point'
    }
    if (($Attributes -band [int] [IO.FileAttributes]::Directory) -eq 0) {
        return 'is not a folder'
    }
    try {
        $acl = Get-Acl -LiteralPath $Path
    } catch {
        throw ('Reading the access list of ' + $Path + ' failed: ' + (Get-ErrorText $_))
    }
    $mask = if ($Target) { $ContentMask } else { $ReplaceMask }
    return (Get-AclProblem $acl $Ours $mask)
}

function Split-Components([string] $Full) {
    # 'C:\a\b' becomes 'C:\', 'C:\a', 'C:\a\b'.
    $root = [IO.Path]::GetPathRoot($Full)
    $list = New-Object System.Collections.Generic.List[string]
    $list.Add($root)
    $current = $root.TrimEnd('\')
    foreach ($part in $Full.Substring($root.Length).Split('\')) {
        if ($part -eq '') { continue }
        $current = $current + '\' + $part
        $list.Add($current)
    }
    return , $list.ToArray()
}

function Test-Chain([string] $Path, [string[]] $OursPaths) {
    # Checks every folder that exists on the way from the drive root down to
    # $Path, the root and the last one included, and stops with an error naming
    # the first one that cannot be trusted. Returns the folders from there down
    # that do not exist yet. No other account can then replace a folder on the
    # way, so nothing has to be held open.
    $prefixes = Split-Components $Path
    $missing = New-Object System.Collections.Generic.List[string]
    for ($i = 0; $i -lt $prefixes.Count; $i++) {
        $prefix = $prefixes[$i]
        if ($missing.Count -gt 0) { $missing.Add($prefix); continue }
        $attributes = Get-Attributes $prefix 'Checking'
        if ($null -eq $attributes) {
            if ($i -eq 0) { throw ('The drive ' + $prefix + ' does not exist.') }
            $missing.Add($prefix)
            continue
        }
        $target = ($i -eq ($prefixes.Count - 1))
        $ours = [bool] ($OursPaths -contains $prefix)
        $problem = Get-FolderProblem $prefix ([int] $attributes) $target $ours
        if ($null -ne $problem) {
            throw ('Refusing to use ' + $Path + ': ' + $prefix + ' ' + $problem + '. Nothing was changed.' + (Get-TrustAdvice))
        }
    }
    return , $missing.ToArray()
}

function New-ProtectedSecurity($Security, [bool] $Inherit) {
    # An access list for you, SYSTEM and Administrators only, not inherited.
    $Security.SetAccessRuleProtection($true, $false)
    $flags = if ($Inherit) { 'ContainerInherit,ObjectInherit' } else { 'None' }
    foreach ($sid in @((Get-Trust).User, 'S-1-5-18', 'S-1-5-32-544')) {
        $identity = New-Object Security.Principal.SecurityIdentifier($sid)
        $Security.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($identity, 'FullControl', $flags, 'None', 'Allow')))
    }
    return $Security
}

function Test-AlreadyProtected($Acl) {
    # Protected, and every entry belongs to a trusted principal.
    if (-not $Acl.AreAccessRulesProtected) { return $false }
    $trust = Get-Trust
    foreach ($rule in $Acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if (-not (Test-InList $trust.Principals $rule.IdentityReference.Value)) { return $false }
    }
    return $true
}

function Protect-Directory([string] $Path) {
    # Gives a folder the installer owns a protected access list. The folder was
    # checked first, so it belongs to this account.
    $acl = Get-Acl -LiteralPath $Path
    if (Test-AlreadyProtected $acl) { return }
    try {
        Set-Acl -LiteralPath $Path -AclObject (New-ProtectedSecurity (New-Object Security.AccessControl.DirectorySecurity) $true)
    } catch {
        throw ('Protecting ' + $Path + ' failed: ' + (Get-ErrorText $_))
    }
}

function Protect-File([string] $Path) {
    try {
        Set-Acl -LiteralPath $Path -AclObject (New-ProtectedSecurity (New-Object Security.AccessControl.FileSecurity) $false)
    } catch {
        throw ('Protecting ' + $Path + ' failed: ' + (Get-ErrorText $_))
    }
}

function New-OwnedFolder([string] $Folder) {
    # Creates a folder with a protected access list in one step. $true when this
    # run made it, $false when it was already there and is safe. A folder that
    # someone else made in the meantime is refused unless it is safe.
    if (New-PrivateDirectory $Folder (Get-PrivateSddl)) { return $true }
    $attributes = Get-Attributes $Folder 'Checking'
    $problem = if ($null -eq $attributes) { 'vanished' } else { Get-FolderProblem $Folder ([int] $attributes) $true $true }
    if ($null -ne $problem) { throw ('Refusing to use ' + $Folder + ': it ' + $problem + '. Nothing was changed.' + (Get-TrustAdvice)) }
    return $false
}

# ---- Plain files ------------------------------------------------------------

function Get-PlainFileHash([string] $Path) {
    # The SHA-256 of a plain file as lowercase hex, or $null when it is missing.
    # A link, a folder or a file that cannot be read stops with an error.
    $attributes = Get-Attributes $Path 'Checking'
    if ($null -eq $attributes) { return $null }
    if (($attributes -band ([IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Directory)) -ne 0) {
        throw ($Path + ' is not a plain file.')
    }
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        try {
            return ([BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '').ToLowerInvariant())
        } finally {
            $stream.Dispose()
        }
    } catch {
        if (Test-IsNotFound $_) { return $null }
        throw ('Reading ' + $Path + ' failed: ' + (Get-ErrorText $_))
    } finally {
        $sha.Dispose()
    }
}

function Remove-EmptyDirectory([string] $Path) {
    # Removes a folder only when it is a real folder, not a link, and empty.
    $attributes = Get-Attributes $Path 'Checking'
    if ($null -eq $attributes) { return $true }
    if (($attributes -band ([IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Directory)) -ne [IO.FileAttributes]::Directory) { return $false }
    try {
        [IO.Directory]::Delete($Path)
        return $true
    } catch {
        return $false
    }
}

function Test-OwnedByUs([string] $Path) {
    try {
        $acl = Get-Acl -LiteralPath $Path
    } catch {
        return $false
    }
    $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
    return (Test-InList (Get-Trust).Ours $owner)
}

function Write-OwnerMarker([string] $Folder, [string] $InstallId) {
    # Created with CreateNew, so nothing that is already there is opened.
    $path = Join-Path $Folder $MarkerName
    $bytes = (New-Object System.Text.UTF8Encoding $false).GetBytes($InstallId + "`n")
    try {
        $stream = [IO.File]::Open($path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try {
            $stream.Write($bytes, 0, $bytes.Length)
            $stream.Flush($true)
        } finally {
            $stream.Dispose()
        }
    } catch {
        throw ('Writing ' + $path + ' failed: ' + (Get-ErrorText $_))
    }
}

function Test-MadeByThisInstall([string] $Folder, [string] $InstallId) {
    # Evidence that the installer made a folder: it belongs to this account AND
    # holds the marker file the installer wrote, with this install's random id.
    # A folder some other account made first has neither.
    if (-not (Test-OwnedByUs $Folder)) { return $false }
    $path = Join-Path $Folder $MarkerName
    try {
        $attributes = Get-Attributes $path 'Checking'
    } catch {
        return $false
    }
    if ($null -eq $attributes) { return $false }
    if (($attributes -band ([IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Directory)) -ne 0) { return $false }
    $text = Read-FileHead $path 128
    if ($null -eq $text) { return $false }
    return (Test-SameText $text.Trim() $InstallId)
}

function Remove-OwnedDirectory([string] $Path, [string] $InstallId) {
    # 'removed', 'gone', 'changed' (a link or not a folder), 'unproven' (nothing
    # shows the installer made it), 'notempty' (it holds files that are not the
    # installer's) or 'failed' (try again later). Only a folder with the evidence
    # in Test-MadeByThisInstall is touched, and only when nothing else is in it.
    $attributes = Get-Attributes $Path 'Checking'
    if ($null -eq $attributes) { return 'gone' }
    if (($attributes -band ([IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Directory)) -ne [IO.FileAttributes]::Directory) { return 'changed' }
    if (-not (Test-MadeByThisInstall $Path $InstallId)) { return 'unproven' }
    try {
        $others = @([IO.Directory]::GetFileSystemEntries($Path) | Where-Object { -not (Test-SameText ([IO.Path]::GetFileName($_)) $MarkerName) })
    } catch {
        return 'failed'
    }
    $marker = Join-Path $Path $MarkerName
    try {
        [IO.File]::Delete($marker)
    } catch {
        return 'failed'
    }
    if ($others.Count -gt 0) { return 'notempty' }
    try {
        [IO.Directory]::Delete($Path)
        return 'removed'
    } catch {
        try { Write-OwnerMarker $Path $InstallId } catch { }
        return 'failed'
    }
}

function Remove-OwnedFile([string] $Path, $Entry) {
    # 'removed', 'gone', 'changed' (not the file that was installed) or 'in use'.
    $attributes = Get-Attributes $Path 'Checking'
    if ($null -eq $attributes) { return 'gone' }
    if (($attributes -band ([IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Directory)) -ne 0) { return 'changed' }
    try {
        $current = Get-PlainFileHash $Path
    } catch {
        # A file that cannot be read cannot be shown to be ours, so it stays.
        return 'in use'
    }
    if ($null -eq $current) { return 'gone' }
    $known = ($current -ieq $Entry.Sha) -or (($Entry.Previous -ne '') -and ($current -ieq $Entry.Previous))
    if (-not $known) { return 'changed' }
    try {
        [IO.File]::Delete($Path)
    } catch {
        return 'in use'
    }
    return 'removed'
}

# ---- Install record ---------------------------------------------------------

function New-Record([string] $Folder) {
    return @{
        Version = ''
        InstallId = (New-RandomHex 16)
        Folder = $Folder
        Files = [ordered]@{}
        Dirs = (New-Object System.Collections.ArrayList)
        PathState = 'none'
        PathKey = ''
        PathSegment = ''
        PathValueExisted = $false
    }
}

function Test-RecordEmpty($Record) {
    return (($Record.Files.Count -eq 0) -and ($Record.Dirs.Count -eq 0) -and ($Record.PathState -eq 'none'))
}

function Convert-RecordToJson($Record) {
    $files = @()
    foreach ($name in $Record.Files.Keys) {
        $entry = $Record.Files[$name]
        $files += [ordered]@{ name = [string] $name; sha256 = [string] $entry.Sha; previousSha256 = [string] $entry.Previous; state = [string] $entry.State }
    }
    $directories = @()
    foreach ($entry in $Record.Dirs) {
        $directories += [ordered]@{ path = [string] $entry.Path; state = [string] $entry.State }
    }
    $document = [ordered]@{
        schema = 3
        version = [string] $Record.Version
        installId = [string] $Record.InstallId
        installDir = [string] $Record.Folder
        files = $files
        directories = $directories
        path = [ordered]@{
            state = [string] $Record.PathState
            key = [string] $Record.PathKey
            segment = [string] $Record.PathSegment
            valueExisted = [bool] $Record.PathValueExisted
        }
    }
    return ($document | ConvertTo-Json -Depth 6)
}

function Get-Field($Object, [string] $Name) {
    if ($null -eq $Object) { return $null }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return $property.Value
}

function ConvertFrom-RecordJson([string] $Text) {
    $refused = 'The install record cannot be used. Nothing was changed.'
    try {
        $document = $Text | ConvertFrom-Json
    } catch {
        throw ('The install record is not readable. Nothing was changed.')
    }
    if ((Get-Field $document 'schema') -ne 3) { throw $refused }
    $folder = [string] (Get-Field $document 'installDir')
    if ($folder -notmatch '^[A-Za-z]:\\[^\\]') { throw $refused }
    $installId = [string] (Get-Field $document 'installId')
    if ($installId -cnotmatch '^[0-9a-f]{32}$') { throw $refused }
    $record = New-Record $folder
    $record.InstallId = $installId
    $record.Version = [string] (Get-Field $document 'version')
    $states = @('pending', 'done')
    foreach ($entry in @(Get-Field $document 'files')) {
        $name = [string] (Get-Field $entry 'name')
        $hash = [string] (Get-Field $entry 'sha256')
        $previous = [string] (Get-Field $entry 'previousSha256')
        $state = [string] (Get-Field $entry 'state')
        if ((-not (Test-InList $OwnedNames $name)) -or ($hash -notmatch '^[0-9a-fA-F]{64}$') -or (-not (Test-InList $states $state))) { throw $refused }
        if (($previous -ne '') -and ($previous -notmatch '^[0-9a-fA-F]{64}$')) { throw $refused }
        $record.Files[$name] = @{ Sha = $hash.ToLowerInvariant(); Previous = $previous.ToLowerInvariant(); State = $state }
    }
    foreach ($entry in @(Get-Field $document 'directories')) {
        $path = [string] (Get-Field $entry 'path')
        $state = [string] (Get-Field $entry 'state')
        if (($path -notmatch '^[A-Za-z]:\\[^\\]') -or -not (Test-FolderWithin $folder $path) -or (-not (Test-InList $states $state))) { throw $refused }
        [void] $record.Dirs.Add(@{ Path = $path; State = $state })
    }
    $pathPart = Get-Field $document 'path'
    $pathState = [string] (Get-Field $pathPart 'state')
    if (-not (Test-InList @('none', 'pending', 'done') $pathState)) { throw $refused }
    if ($pathState -ne 'none') {
        $segment = [string] (Get-Field $pathPart 'segment')
        $matched = Get-SegmentFolder $segment ([Microsoft.Win32.RegistryValueKind]::String)
        if (($null -eq $matched) -or (-not (Test-SameName $matched $folder))) { throw $refused }
        $record.PathState = $pathState
        $record.PathKey = [string] (Get-Field $pathPart 'key')
        $record.PathSegment = $segment
        $record.PathValueExisted = [bool] (Get-Field $pathPart 'valueExisted')
    }
    return $record
}

function Get-RecordFileProblem([string] $Path, [int] $Attributes) {
    # The record is only trusted when it is a plain file that belongs to this
    # account, has a protected access list and lets no one else write to it.
    if (($Attributes -band ([int] [IO.FileAttributes]::ReparsePoint -bor [int] [IO.FileAttributes]::Directory)) -ne 0) {
        return 'is not a plain file'
    }
    try {
        $acl = Get-Acl -LiteralPath $Path
    } catch {
        throw ('Reading the access list of ' + $Path + ' failed: ' + (Get-ErrorText $_))
    }
    if (-not $acl.AreAccessRulesProtected) { return 'has an access list that is not protected' }
    return (Get-AclProblem $acl $true $ContentMask)
}

function Read-Record([string] $StateDir) {
    # The install record, or $null when there is none. A record that is not safe
    # to trust stops the run before anything is changed.
    $path = Join-Path $StateDir $RecordName
    $attributes = Get-Attributes $path 'Checking'
    if ($null -eq $attributes) { return $null }
    $problem = Get-RecordFileProblem $path ([int] $attributes)
    if ($null -ne $problem) {
        throw ('Refusing to use the install record ' + $path + ' because it ' + $problem + '. Nothing was changed.' + (Get-TrustAdvice))
    }
    try {
        $bytes = [IO.File]::ReadAllBytes($path)
    } catch {
        throw ('Reading ' + $path + ' failed: ' + (Get-ErrorText $_))
    }
    return (ConvertFrom-RecordJson ((New-Object System.Text.UTF8Encoding $false).GetString($bytes)))
}

function Save-Record($Record, [string] $StateDir) {
    # Writes the record to a temporary file, protects it, and moves it over the
    # old one in one step. A record with nothing in it is deleted.
    $final = Join-Path $StateDir $RecordName
    if (Test-RecordEmpty $Record) {
        if ($null -ne (Get-Attributes $final 'Checking')) {
            try {
                [IO.File]::Delete($final)
            } catch {
                throw ('Removing ' + $final + ' failed: ' + (Get-ErrorText $_))
            }
        }
        return
    }
    $bytes = (New-Object System.Text.UTF8Encoding $false).GetBytes((Convert-RecordToJson $Record))
    # A sibling with a random name, created with CreateNew: whatever already
    # exists at any name, a link included, is never opened. It is protected before
    # anything is written to it, then written through and flushed, then moved over
    # the record with replace and write-through.
    $temporary = $final + '.' + (New-RandomHex 8) + '.tmp'
    $createdTemporary = $false
    try {
        try {
            [IO.File]::Open($temporary, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None).Dispose()
            $createdTemporary = $true
        } catch {
            throw ('Creating ' + $temporary + ' failed: ' + (Get-ErrorText $_))
        }
        Protect-File $temporary
        try {
            $stream = [IO.File]::Open($temporary, [IO.FileMode]::Open, [IO.FileAccess]::Write, [IO.FileShare]::None)
            try {
                $stream.Write($bytes, 0, $bytes.Length)
                $stream.Flush($true)
            } finally {
                $stream.Dispose()
            }
        } catch {
            throw ('Writing ' + $temporary + ' failed: ' + (Get-ErrorText $_))
        }
        Move-ReplaceFile $temporary $final
    } catch {
        $failure = $_
        try {
            if ($createdTemporary -and ($null -ne (Get-Attributes $temporary 'Checking'))) { [IO.File]::Delete($temporary) }
        } catch { }
        throw $failure
    }
}

# ---- User PATH --------------------------------------------------------------

function Get-UserPathState {
    # The raw value with %VARIABLES% left as written, and its registry type.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($UserEnvironmentKey, $false)
    $none = [pscustomobject]@{ Exists = $false; Raw = ''; Kind = $null }
    if ($null -eq $key) { return $none }
    try {
        $value = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $value) { return $none }
        $kind = $key.GetValueKind('Path')
        $text = if ($value -is [string]) { [string] $value } else { '' }
        return [pscustomobject]@{ Exists = $true; Raw = $text; Kind = $kind }
    } finally {
        $key.Dispose()
    }
}

function Test-UserPathEditable($State) {
    if (-not $State.Exists) { return $true }
    return (($State.Kind -eq [Microsoft.Win32.RegistryValueKind]::String) -or ($State.Kind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString))
}

function Set-UserPathValue([string] $Value, $Kind) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($UserEnvironmentKey)
    try {
        $key.SetValue('Path', $Value, $Kind)
    } finally {
        $key.Dispose()
    }
    if ($UserEnvironmentKey -eq 'Environment') {
        Send-EnvironmentChange
    }
}

function Remove-UserPathValue {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($UserEnvironmentKey, $true)
    if ($null -eq $key) { return }
    try {
        $key.DeleteValue('Path', $false)
    } finally {
        $key.Dispose()
    }
    if ($UserEnvironmentKey -eq 'Environment') {
        Send-EnvironmentChange
    }
}

function Split-PathValue([string] $Raw) {
    # The segments of a PATH value the way Windows reads it: a semicolon inside
    # double quotes does not split. Every segment keeps its raw text, empty and
    # trailing ones included, so joining them with semicolons gives back exactly
    # the value that was split.
    $segments = New-Object System.Collections.Generic.List[string]
    if ($Raw.Length -eq 0) { return , $segments.ToArray() }
    $start = 0
    $quoted = $false
    for ($i = 0; $i -lt $Raw.Length; $i++) {
        $character = $Raw[$i]
        if ($character -eq [char] '"') {
            $quoted = -not $quoted
        } elseif (($character -eq [char] ';') -and (-not $quoted)) {
            $segments.Add($Raw.Substring($start, $i - $start))
            $start = $i + 1
        }
    }
    $segments.Add($Raw.Substring($start))
    return , $segments.ToArray()
}

function Test-PathQuotesBalanced([string] $Raw) {
    # Windows toggles "in quotes" at every double quote. When the value ends
    # inside quotes, the last segment has a quote that is never closed, and a
    # segment appended after it would become part of that segment.
    $quoted = $false
    foreach ($character in $Raw.ToCharArray()) {
        if ($character -eq [char] '"') { $quoted = -not $quoted }
    }
    return (-not $quoted)
}

function Show-PathHelp([string] $Folder) {
    Write-Step 'To run the command by name, add the folder to your user PATH yourself:'
    Write-Step '    Settings > System > About > Advanced system settings > Environment Variables,'
    Write-Step ('    select Path under "User variables", choose Edit, close the quote that is missing, then choose New and enter ' + $Folder)
}

function Get-SegmentFolder([string] $Segment, $Kind) {
    # The folder a PATH segment names, or $null. Quotes are removed. %VARIABLES%
    # are expanded only in a REG_EXPAND_SZ value: in a REG_SZ value they are
    # literal text, which is never a folder here.
    $text = $Segment.Replace('"', '').Trim()
    if ($text.Length -eq 0) { return $null }
    if ($Kind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) {
        $text = [Environment]::ExpandEnvironmentVariables($text)
    }
    if ($text -notmatch '^[A-Za-z]:\\') { return $null }
    try {
        return ([IO.Path]::GetFullPath($text)).TrimEnd('\')
    } catch {
        return $null
    }
}

function Test-PathHasEntry([string] $Raw, $Kind, [string] $Folder) {
    foreach ($segment in (Split-PathValue $Raw)) {
        $named = Get-SegmentFolder $segment $Kind
        if (($null -ne $named) -and (Test-SameName $named $Folder)) { return $true }
    }
    return $false
}

function Get-ExactCount([string] $Raw, [string] $Segment) {
    $count = 0
    foreach ($candidate in (Split-PathValue $Raw)) {
        if ([string]::Equals($candidate, $Segment, [StringComparison]::Ordinal)) { $count++ }
    }
    return $count
}

function Get-PathSegmentText([string] $Folder) {
    # A folder name that holds a semicolon needs quotes to be one segment.
    if ($Folder.Contains(';')) { return ('"' + $Folder + '"') }
    return $Folder
}

function Add-PathSegment([string] $Raw, [string] $Segment) {
    # One more segment at the end. Every segment already there stays as written.
    if ($Raw.Length -eq 0) { return $Segment }
    return ($Raw + ';' + $Segment)
}

function Remove-ExactSegment([string] $Raw, [string] $Segment) {
    # The value without the one segment that is exactly $Segment. The caller has
    # checked that exactly one matches. Nothing else changes.
    $parts = New-Object System.Collections.Generic.List[string]
    $parts.AddRange([string[]] (Split-PathValue $Raw))
    for ($i = 0; $i -lt $parts.Count; $i++) {
        if ([string]::Equals($parts[$i], $Segment, [StringComparison]::Ordinal)) { $parts.RemoveAt($i); break }
    }
    return ($parts.ToArray() -join ';')
}

function Add-SessionPath([string] $Folder) {
    # The current window sees the folder too. The existing value is only
    # appended to, so empty and trailing segments stay.
    $current = if ($null -eq $env:Path) { '' } else { $env:Path }
    if (-not (Test-PathQuotesBalanced $current)) { return }
    if (Test-PathHasEntry $current ([Microsoft.Win32.RegistryValueKind]::String) $Folder) { return }
    $next = Add-PathSegment $current (Get-PathSegmentText $Folder)
    if ($next.Length -le $MaxPathLength) { $env:Path = $next }
}

# ---- Release files ----------------------------------------------------------

function Get-ReleaseFile([string] $Source, [string] $Name, [string] $Destination) {
    if (Test-Path -LiteralPath $Source -PathType Container) {
        $from = Join-Path $Source $Name
        if (-not (Test-Path -LiteralPath $from -PathType Leaf)) {
            throw ('Missing ' + $Name + ' in ' + $Source + '.')
        }
        Copy-Item -LiteralPath $from -Destination $Destination
        return
    }
    if ($Source -notmatch '^https://') {
        throw 'The source must be a folder or an https address.'
    }
    $ProgressPreference = 'SilentlyContinue'
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    } catch {
        # Newer PowerShell manages this itself.
    }
    $uri = $Source.TrimEnd('/') + '/' + $Name
    Write-Step ('Downloading ' + $Name)
    Invoke-WebRequest -UseBasicParsing -MaximumRedirection 5 -Uri $uri -OutFile $Destination
}

function Test-Checksum([string] $SumsFile, [string] $ArchiveName, [string] $ArchivePath) {
    $matches_ = @(
        Get-Content -LiteralPath $SumsFile | ForEach-Object {
            if ($_ -match '^([0-9a-fA-F]{64})\s+\*?(.+?)\s*$' -and (Test-SameText $Matches[2] $ArchiveName)) {
                $Matches[1]
            }
        }
    )
    if ($matches_.Count -ne 1) {
        throw ('SHA256SUMS does not list ' + $ArchiveName + ' exactly once. Nothing was installed.')
    }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $ArchivePath).Hash
    if ($actual -ine $matches_[0]) {
        throw ('Checksum mismatch for ' + $ArchiveName + '. Expected ' + $matches_[0].ToLowerInvariant() + ' but the download is ' + $actual.ToLowerInvariant() + '. Nothing was installed.')
    }
}

function Expand-Release([string] $Archive, [string] $Destination) {
    # Extract only the files this release is known to hold, by plain name.
    # Anything else, or a name with a path in it, stops the install.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        foreach ($entry in $zip.Entries) {
            if ($entry.FullName.EndsWith('/')) { continue }
            if (-not (Test-InList $Expected $entry.FullName)) {
                throw ('The archive holds an unexpected entry, ' + $entry.FullName + '. Nothing was installed.')
            }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $Destination $entry.FullName), $false)
        }
    } finally {
        $zip.Dispose()
    }
    if (-not (Test-Path -LiteralPath (Join-Path $Destination 'cleancodeshit.exe') -PathType Leaf)) {
        throw 'The archive has no cleancodeshit.exe. Nothing was installed.'
    }
}

# ---- Placing files ----------------------------------------------------------

function Get-Placement([string] $Name, [string] $Folder, $Record) {
    # 'create' when the name is free, 'replace' when the file there is one this
    # installer recorded and it has not changed, otherwise 'foreign'.
    $path = Join-Path $Folder $Name
    try {
        $current = Get-PlainFileHash $path
    } catch {
        return 'foreign'
    }
    if ($null -eq $current) { return 'create' }
    if ($Record.Files.Contains($Name)) {
        $entry = $Record.Files[$Name]
        if (($current -ieq $entry.Sha) -or (($entry.Previous -ne '') -and ($current -ieq $entry.Previous))) { return 'replace' }
    }
    return 'foreign'
}

function Install-File($Context, [string] $Name, [string] $From, [string] $Mode, [string] $Hash) {
    # The file is written into the record as pending first, moved into place,
    # checked, and only then marked done.
    $to = Join-Path $Context.Folder $Name
    $previous = ''
    if ($Mode -eq 'replace') {
        $current = Get-PlainFileHash $to
        if (($null -ne $current) -and ($current -ine $Hash)) { $previous = $current }
        elseif ($Context.Record.Files.Contains($Name)) { $previous = [string] $Context.Record.Files[$Name].Previous }
    }
    $entry = @{ Sha = $Hash; Previous = $previous; State = 'pending' }
    $Context.Record.Files[$Name] = $entry
    Save-Record $Context.Record $Context.StateDir
    try {
        if ($Mode -eq 'replace') {
            Move-ReplaceFile $From $to
        } else {
            Move-NewFile $From $to
        }
    } catch {
        throw ('Could not place ' + $to + '. Close any running cleancodeshit or ccsh and try again. ' + (Get-ErrorText $_))
    }
    $placed = Get-PlainFileHash $to
    if (($null -eq $placed) -or ($placed -ine $Hash)) {
        throw ('The file at ' + $to + ' is not the one that was installed.')
    }
    $entry.State = 'done'
    Save-Record $Context.Record $Context.StateDir
}

function Show-AliasHelp {
    Write-Step 'To use the short name anyway, add an alias in your PowerShell profile:'
    Write-Step '    Add-Content -Path $PROFILE -Value ''Set-Alias ccsh cleancodeshit'''
}

function Install-ShortName($Context, [string] $Copy, [string] $Hash) {
    # Only the install record establishes ownership: a ccsh.exe that is not
    # recorded is never overwritten or removed, however closely it matches.
    $short = Join-Path $Context.Folder 'ccsh.exe'
    $foreign = @(
        Get-Command ccsh -All -ErrorAction SilentlyContinue | Where-Object {
            -not ($_.CommandType -eq 'Application' -and (Test-SameName (Format-Dir $_.Source) (Format-Dir $short)))
        }
    )
    if ($foreign.Count -gt 0) {
        Write-Step 'A different command named ccsh is already on this machine, so ccsh.exe was not installed.'
        Show-AliasHelp
        return
    }
    $mode = Get-Placement 'ccsh.exe' $Context.Folder $Context.Record
    if ($mode -eq 'foreign') {
        Write-Step 'A ccsh.exe that this installer did not create is already in the install folder, so it was left alone.'
        Show-AliasHelp
        return
    }
    Install-File $Context 'ccsh.exe' $Copy $mode $Hash
    Write-Step 'Installed ccsh.exe, a copy of cleancodeshit.exe.'
}

function Remove-Staging([string] $Staging) {
    if ($Staging -and (Split-Path -Leaf $Staging).StartsWith('.ccs-staging-', [StringComparison]::Ordinal) -and (Test-Path -LiteralPath $Staging)) {
        Remove-Item -LiteralPath $Staging -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# ---- Removing what the record lists -----------------------------------------

function Invoke-RecordRemoval($Record, [string] $StateDir) {
    # Removes what the record lists, saving after every step. Anything that
    # cannot be removed now stays in the record, so a later run can finish.
    # Returns $true when nothing is left in the record.
    $folder = $Record.Folder
    foreach ($name in @($Record.Files.Keys)) {
        $result = Remove-OwnedFile (Join-Path $folder $name) $Record.Files[$name]
        switch ($result) {
            'removed' { Write-Step ('Removed ' + $name + '.'); $Record.Files.Remove($name) }
            'gone' { Write-Step ($name + ' was already gone.'); $Record.Files.Remove($name) }
            'changed' { Write-Step ('Left ' + $name + ' alone: it is not the file that was installed.'); $Record.Files.Remove($name) }
            default { Write-Step ('Left ' + $name + ' in place: it is in use or Windows refused to remove it. Close it and run the uninstaller again.') }
        }
        Save-Record $Record $StateDir
    }

    if ($Record.PathState -ne 'none') {
        if ($NoPath) {
            Write-Step 'Left your user PATH alone.'
        } elseif (-not (Test-SameName $Record.PathKey $UserEnvironmentKey)) {
            Write-Step 'The PATH entry was added under a different registry key, so it was left alone.'
        } else {
            $state = Get-UserPathState
            if ($state.Exists -and (-not (Test-UserPathEditable $state))) {
                # Cannot be read as text now. Keep the entry in the record.
                Write-Step 'Your user PATH is not a plain text value, so it was left alone. The entry stays in the install record: run the uninstaller again after fixing it.'
            } elseif ($state.Exists -and (-not (Test-PathQuotesBalanced $state.Raw))) {
                # Checked before anything is counted or removed: with a quote
                # never closed, removal would rewrite the value around it.
                # Keep the entry in the record so a later run can retry.
                Write-Step 'Your user PATH has a double quote that is never closed, so it was left exactly as it is. The entry stays in the install record: close the quote yourself, then remove the install folder from your user PATH, or run the uninstaller again.'
                Write-Step ('    Remove this folder from your user PATH: ' + $Record.Folder)
            } else {
                $count = if ($state.Exists) { Get-ExactCount $state.Raw $Record.PathSegment } else { 0 }
                if ($count -eq 1) {
                    $updated = Remove-ExactSegment $state.Raw $Record.PathSegment
                    if (($updated.Length -eq 0) -and (-not $Record.PathValueExisted)) {
                        Remove-UserPathValue
                    } else {
                        Set-UserPathValue $updated $state.Kind
                    }
                    Write-Step 'Removed the install folder from your user PATH.'
                    $Record.PathState = 'none'
                } elseif ($count -eq 0) {
                    Write-Step 'The PATH entry this installer added is no longer there, so your PATH was left alone.'
                    $Record.PathState = 'none'
                } else {
                    # More than one segment matches, so the installer cannot tell
                    # which it added. It keeps the entry in the record, so the
                    # uninstaller can finish once the duplicate is gone.
                    Write-Step ('Left your user PATH alone: the entry ' + $Record.PathSegment + ' appears ' + $count + ' times and the installer cannot tell which one it added. Remove the one you do not want yourself, then run the uninstaller again.')
                }
                Save-Record $Record $StateDir
            }
        }
    }

    if ($Record.Files.Count -eq 0) {
        $stuck = New-Object System.Collections.Generic.List[string]
        foreach ($entry in @($Record.Dirs | Sort-Object -Property @{ Expression = { $_.Path.Length } } -Descending)) {
            $path = $entry.Path
            # A folder that still holds one the installer could not remove stays
            # too, so a later run can reach both.
            $below = $false
            foreach ($other in $stuck) { if (Test-FolderWithin $other $path) { $below = $true } }
            if ($below) {
                $stuck.Add($path)
                Write-Step ('Left ' + $path + ' in place until the folder inside it can be removed.')
                continue
            }
            # Only a folder with evidence that this installer made it is removed:
            # it is owned by this account and holds the marker file with this
            # install's id. A folder someone else made first has neither.
            $result = Remove-OwnedDirectory $path $Record.InstallId
            switch ($result) {
                'removed' { Write-Step ('Removed the empty folder ' + $path + '.') }
                'gone' { }
                'notempty' { Write-Step ('Left ' + $path + ' in place: it holds other files.') }
                'failed' {
                    Write-Step ('Left ' + $path + ' in place: Windows refused to remove it. It stays in the install record, so run the uninstaller again.')
                    $stuck.Add($path)
                }
                default { Write-Step ('Left ' + $path + ' alone: nothing shows that this installer made it.') }
            }
            if ($result -ne 'failed') { $Record.Dirs.Remove($entry) }
            Save-Record $Record $StateDir
        }
    }
    return (Test-RecordEmpty $Record)
}

# ---- Run logs ---------------------------------------------------------------

function Test-LogProvenance([string] $Path, [string] $InstallId) {
    # A file is one of this install's logs only when it is a plain file with a
    # log name whose first line, written by the program, ends with this install's
    # random id from the record. A file that is merely named like a log is not.
    if ([string]::IsNullOrEmpty($InstallId)) { return $false }
    if (-not ([IO.Path]::GetFileName($Path) -cmatch $LogNamePattern)) { return $false }
    try {
        $attributes = Get-Attributes $Path 'Checking'
    } catch {
        return $false
    }
    if (($null -eq $attributes) -or (($attributes -band ([IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Directory)) -ne 0)) { return $false }
    $head = Read-FileHead $Path 512
    if ($null -eq $head) { return $false }
    $first = ($head -split "`r?`n")[0]
    if ($first -cmatch $LogHeaderPattern) { return (Test-SameText $Matches[1] $InstallId) }
    return $false
}

function Remove-OwnLogs([string] $LogsDir, [string] $InstallId) {
    # The logs folder was checked. Only the logs this install wrote are removed,
    # and everything else in it is listed and left where it is.
    $removed = 0
    $left = New-Object System.Collections.Generic.List[string]
    foreach ($entry in [IO.Directory]::GetFileSystemEntries($LogsDir)) {
        $leaf = [IO.Path]::GetFileName($entry)
        if (-not (Test-LogProvenance $entry $InstallId)) {
            $left.Add($leaf)
            continue
        }
        try {
            [IO.File]::Delete($entry)
            $removed++
        } catch {
            $left.Add($leaf)
            Write-Step ('Left ' + $leaf + ' in place: ' + (Get-ErrorText $_))
        }
    }
    Write-Step ('Removed ' + $removed + ' run log(s) this install wrote.')
    if ($left.Count -gt 0) {
        $shown = @($left | Select-Object -First 20)
        Write-Step ('Left ' + $left.Count + ' file(s) in the log folder, because nothing shows this install wrote them: ' + ($shown -join ', ') + $(if ($left.Count -gt 20) { ', and ' + ($left.Count - 20) + ' more' } else { '' }))
        Write-Step 'Delete them yourself if you no longer want them.'
    }
    [void] (Remove-EmptyDirectory $LogsDir)
}

# ---- Install and uninstall --------------------------------------------------

function Invoke-Install {
    Initialize-Trust
    if ([string]::IsNullOrWhiteSpace($Version)) { $Version = $env:CLEANCODESHIT_VERSION }
    if ([string]::IsNullOrWhiteSpace($Version) -and $StampedVersion -ne '@VERSION@') { $Version = $StampedVersion }
    if ([string]::IsNullOrWhiteSpace($Version)) {
        throw 'Say which release to install: pass -Version, for example -Version 2.0.0-alpha.1.'
    }
    $Version = $Version.TrimStart('v')
    if ($Version -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$') {
        throw ('"' + $Version + '" is not a version like 2.0.0-alpha.1.')
    }
    $architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    $arch = switch ($architecture) {
        'X64' { 'x86_64' }
        'Arm64' { 'aarch64' }
        default { throw ('Windows on ' + $architecture + ' is not supported. x64 and ARM64 are.') }
    }
    $archiveName = 'cleancodeshit-' + $Version + '-windows-' + $arch + '.zip'
    $local = Get-LocalRoot
    if ([string]::IsNullOrWhiteSpace($InstallDir)) { $InstallDir = Get-DefaultInstallDir $local }
    $folder = Format-Dir $InstallDir
    Assert-DrivePath $folder 'install folder'
    $stateDir = Join-Path $local 'cleancodeshit'
    if ([string]::IsNullOrWhiteSpace($Source)) {
        $Source = 'https://github.com/' + $Repository + '/releases/download/v' + $Version
    }

    # Everything that exists is checked before anything is changed.
    $stateMissing = Test-Chain $stateDir @($stateDir)
    $record = $null
    if ($stateMissing.Count -eq 0) { $record = Read-Record $stateDir }
    $hadRecord = ($null -ne $record)
    if ($hadRecord -and (-not (Test-SameName $record.Folder $folder))) {
        throw ('cleancodeshit is already installed in ' + $record.Folder + '. Run .\install.ps1 -Uninstall first, or install into that folder. Nothing was changed.')
    }
    if (-not $hadRecord) { $record = New-Record $folder }
    $ours = @($stateDir) + @($record.Dirs | ForEach-Object { $_.Path })
    $folderMissing = Test-Chain $folder $ours

    $staging = $null
    # For the rollback below: the state folder may be taken back only when
    # this run created it on a path whose every folder was checked (the ones
    # that existed by Test-Chain, the missing ones by New-OwnedFolder). A
    # junction claimed at a missing folder in between fails the creation, so
    # neither flag is set and nothing is deleted through it.
    $stateCreated = $false
    $stateChainValidated = $false
    try {
        foreach ($prefix in $stateMissing) {
            $madeStateFolder = New-OwnedFolder $prefix
            if ((Test-SameName $prefix $stateDir) -and $madeStateFolder) { $stateCreated = $true }
        }
        $stateChainValidated = $true
        Protect-Directory $stateDir
        $record.Version = $Version
        $context = @{ Folder = $folder; StateDir = $stateDir; Record = $record }

        # Each folder is written into the record as pending before it is made.
        # The entry exists only for a folder this run made. A folder another
        # account made first is never claimed: its entry is dropped, and so is the
        # entry of a folder this run could not create.
        foreach ($prefix in $folderMissing) {
            $entry = @{ Path = $prefix; State = 'pending' }
            [void] $record.Dirs.Add($entry)
            Save-Record $record $stateDir
            $made = $false
            try {
                $made = New-OwnedFolder $prefix
                if ($made) { Write-OwnerMarker $prefix $record.InstallId }
            } catch {
                $failure = $_
                $record.Dirs.Remove($entry)
                try { Save-Record $record $stateDir } catch { }
                # A folder this run made, without a marker in it, is taken back.
                if ($made) { [void] (Remove-EmptyDirectory $prefix) }
                throw $failure
            }
            if ($made) {
                $entry.State = 'done'
            } else {
                $record.Dirs.Remove($entry)
            }
            Save-Record $record $stateDir
        }
        foreach ($entry in @($record.Dirs)) {
            if ($null -ne (Get-Attributes $entry.Path 'Checking')) { Protect-Directory $entry.Path }
        }

        # A private staging folder inside the install folder holds the download,
        # the unpacked files and every temporary copy.
        $staging = Join-Path $folder ('.ccs-staging-' + [guid]::NewGuid().ToString('N'))
        if (-not (New-OwnedFolder $staging)) {
            throw 'Could not create a private staging folder. Nothing was installed.'
        }
        $archive = Join-Path $staging $archiveName
        $sums = Join-Path $staging 'SHA256SUMS'
        Get-ReleaseFile $Source $archiveName $archive
        Get-ReleaseFile $Source 'SHA256SUMS' $sums
        Test-Checksum $sums $archiveName $archive
        Write-Step ('Checked ' + $archiveName + ' against SHA256SUMS.')

        $unpacked = Join-Path $staging 'files'
        New-Item -ItemType Directory -Path $unpacked | Out-Null
        Expand-Release $archive $unpacked
        $program = Join-Path $unpacked 'cleancodeshit.exe'
        $reported = (& $program --version | Out-String).Trim()
        if ($reported -ne ('cleancodeshit ' + $Version)) {
            throw ('The program reports "' + $reported + '", not "cleancodeshit ' + $Version + '". Nothing was installed.')
        }
        $programHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $program).Hash.ToLowerInvariant()
        $copy = Join-Path $staging 'ccsh.exe'
        Copy-Item -LiteralPath $program -Destination $copy

        # Decide before changing anything: a cleancodeshit.exe the installer
        # does not own stops the install.
        $target = Join-Path $folder 'cleancodeshit.exe'
        $mode = Get-Placement 'cleancodeshit.exe' $folder $record
        if ($mode -eq 'foreign') {
            throw ('Refusing to overwrite ' + $target + ': it is already there and this installer did not install it. Nothing was changed. Pick an empty -InstallDir or move that file away.')
        }
        Install-File $context 'cleancodeshit.exe' $program $mode $programHash
        foreach ($name in @('LICENSE', 'README.txt')) {
            $from = Join-Path $unpacked $name
            if (-not (Test-Path -LiteralPath $from -PathType Leaf)) { continue }
            $placement = Get-Placement $name $folder $record
            if ($placement -eq 'foreign') {
                Write-Step ('Left ' + $name + ' alone: a file by that name is already in the install folder.')
                continue
            }
            $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $from).Hash.ToLowerInvariant()
            Install-File $context $name $from $placement $hash
        }
        Write-Step ('Installed ' + $target)
        Install-ShortName $context $copy $programHash

        if ($NoPath) {
            Write-Step ('Left your PATH alone. Add ' + $folder + ' to it to run the command by name.')
        } else {
            $state = Get-UserPathState
            if (-not (Test-UserPathEditable $state)) {
                Write-Step 'Your user PATH is not a plain text value, so it was left alone.'
            } elseif (-not (Test-PathQuotesBalanced $state.Raw)) {
                # Before the already-there check, so the manual guidance is
                # shown the same way whether or not the folder is on PATH.
                # Any PATH entry already in the record is kept as it is.
                Write-Step 'Your user PATH has a double quote that is never closed, so it was left exactly as it is.'
                Show-PathHelp $folder
            } elseif (Test-PathHasEntry $state.Raw $state.Kind $folder) {
                if (($record.PathState -eq 'pending') -and ((Get-ExactCount $state.Raw $record.PathSegment) -eq 1)) {
                    $record.PathState = 'done'
                    Save-Record $record $stateDir
                }
                Add-SessionPath $folder
                Write-Step 'The install folder is already on your user PATH.'
            } else {
                $kind = if ($state.Exists) { $state.Kind } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
                $segment = Get-PathSegmentText $folder
                $next = Add-PathSegment $state.Raw $segment
                if (($kind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) -and $folder.Contains('%')) {
                    Write-Step 'The install folder name has a percent sign, which cannot be written to this PATH safely, so it was left alone.'
                } elseif ($next.Length -gt $MaxPathLength) {
                    Write-Step ('Adding the install folder would make your user PATH longer than ' + $MaxPathLength + ' characters, so it was left alone. Add ' + $folder + ' to it yourself after shortening it.')
                } else {
                    $record.PathState = 'pending'
                    $record.PathKey = $UserEnvironmentKey
                    $record.PathSegment = $segment
                    $record.PathValueExisted = [bool] $state.Exists
                    Save-Record $record $stateDir
                    Set-UserPathValue $next $kind
                    $record.PathState = 'done'
                    Save-Record $record $stateDir
                    Add-SessionPath $folder
                    Write-Step 'Added the install folder to your user PATH. Open a new terminal for other windows to see it.'
                    if ($next.Length -gt 2047) {
                        Write-Step 'Your user PATH is now longer than 2047 characters. Some older programs ignore what is past that.'
                    }
                }
            }
        }
        Write-Host ''
        Write-Step ('Done. Try: cleancodeshit --list    (or ccsh --list)')
        Write-Step ('To remove it later: .\install.ps1 -Uninstall')
    } catch {
        $failure = $_
        if (-not $hadRecord) {
            # A first install that failed is taken back as far as it got. Anything
            # that cannot be taken back stays in the record for the uninstaller.
            try {
                Remove-Staging $staging
                $staging = $null
                if (Invoke-RecordRemoval $record $stateDir) {
                    if ($stateChainValidated -and $stateCreated) {
                        [void] (Remove-EmptyDirectory $stateDir)
                    } else {
                        Write-Step ('Left ' + $stateDir + ' in place: this run did not create it on a checked path, so it was not removed. Remove it yourself if it is empty and yours.')
                    }
                }
            } catch {
                Write-Step ('Taking back the partial install failed: ' + (Get-ErrorText $_))
            }
        }
        throw $failure
    } finally {
        Remove-Staging $staging
    }
}

function Invoke-Uninstall {
    Initialize-Trust
    $local = Get-LocalRoot
    $stateDir = Join-Path $local 'cleancodeshit'
    $logsDir = Join-Path $stateDir 'logs'

    # Everything that exists is checked before anything is removed, so a link or
    # a folder that others can change stops the whole uninstall.
    $stateMissing = Test-Chain $stateDir @($stateDir)
    $record = $null
    if ($stateMissing.Count -eq 0) { $record = Read-Record $stateDir }
    if ([string]::IsNullOrWhiteSpace($InstallDir)) {
        $folder = if ($null -ne $record) { $record.Folder } else { Get-DefaultInstallDir $local }
    } else {
        $folder = Format-Dir $InstallDir
    }
    Assert-DrivePath $folder 'install folder'
    if (($null -ne $record) -and (-not (Test-SameName $record.Folder $folder))) {
        throw ('cleancodeshit is installed in ' + $record.Folder + ', not in ' + $folder + '. Nothing was changed.')
    }
    if ($null -ne $record) {
        $ours = @($stateDir) + @($record.Dirs | ForEach-Object { $_.Path })
        [void] (Test-Chain $folder $ours)
    }
    $logsPresent = $false
    if ($RemoveLogs -and ($stateMissing.Count -eq 0)) {
        $logsPresent = ((Test-Chain $logsDir @($stateDir, $logsDir)).Count -eq 0)
    }

    $complete = $true
    if ($null -eq $record) {
        Write-Step ('There is no install record, so no files were removed.')
    } else {
        $complete = Invoke-RecordRemoval $record $stateDir
    }

    if ($RemoveLogs) {
        if ($logsPresent) {
            $installId = if ($null -ne $record) { $record.InstallId } else { $null }
            Remove-OwnLogs $logsDir $installId
        } else {
            Write-Step 'There were no run logs to remove.'
        }
    } else {
        Write-Step 'Left the run logs in place. Add -RemoveLogs to remove them.'
    }
    if ($stateMissing.Count -eq 0) { [void] (Remove-EmptyDirectory $stateDir) }

    Write-Host ''
    if ($complete) {
        Write-Step 'Uninstalled.'
    } else {
        Write-Step 'Some items could not be removed yet. They stay in the install record: close what uses them and run .\install.ps1 -Uninstall again.'
    }
}

if ($Uninstall) {
    Invoke-Uninstall
} else {
    Invoke-Install
}
