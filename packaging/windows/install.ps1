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

What it will and will not touch. The installer writes an install record,
install-record.json, in the install folder and a copy under
%LOCALAPPDATA%\cleancodeshit. The record lists each file the installer created
with its SHA-256, the folders it created, whether it added the PATH entry and
that entry's exact text. Only the record establishes ownership:

  - A file that is already in the install folder and is not in the record is
    never overwritten. If it is cleancodeshit.exe the install stops. LICENSE,
    README.txt and ccsh.exe are left alone and skipped.
  - Uninstall removes only recorded files whose current SHA-256 still matches
    the record. A file that is missing from the record, or that changed, is kept
    and reported. It never removes anything else.

Folders it trusts. For every folder from the drive root down to the install
folder (and the log folder for -RemoveLogs) the installer refuses a link,
junction or other reparse point. Folders from %LOCALAPPDATA% down must be owned
by you, SYSTEM or Administrators, and must not grant write access to anyone
else. It holds each folder open without delete sharing while it works, checks
the folder again immediately before each file operation, and creates the folders
it needs with a protected access list for you, SYSTEM and Administrators only.
The ZIP is checked and unpacked in a private staging folder inside the install
folder and the files are then moved into place. A program running as you is
outside this threat model: it already has your rights and can replace your files
directly. The checks defend against other accounts and against links planted
where this installer expects real folders.

PATH. It reads the user PATH without expanding %VARIABLES%, appends exactly one
segment, keeps every other segment byte for byte (empty ones included) and
writes the value back with its original type (REG_SZ or REG_EXPAND_SZ). A PATH
that did not exist is created as REG_EXPAND_SZ. Uninstall removes only the
single segment the record says it added, and only when that exact text is still
there. An equivalent entry that was already on your PATH is never added again
and never removed.

Uninstall: run with -Uninstall. It removes the recorded files, the PATH entry it
added, and any folders it created that are now empty. Run logs stay unless
-RemoveLogs is given; only files named like this program's logs, and only plain
files inside a verified log folder, are removed.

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
%LOCALAPPDATA%\Programs\cleancodeshit\bin. It must be on a local drive.

.PARAMETER NoPath
Do not change the user PATH.

.PARAMETER Uninstall
Remove the installed files and the PATH entry instead of installing.

.PARAMETER RemoveLogs
With -Uninstall, also remove the run logs this program wrote.

.PARAMETER UserEnvironmentKey
The registry key under HKEY_CURRENT_USER that holds the user PATH. It exists so
tests can use a scratch key. Leave it alone.

.PARAMETER LocalDataRoot
The folder that stands in for %LOCALAPPDATA%: it holds the record copy and the
logs. It exists so tests can use a scratch folder. Leave it alone.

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
$LogNamePattern = '^cleancodeshit-\d{8}-\d{6}\.[0-9a-z]{6}$'
# Rights that let an account change what a folder holds or who may: add file,
# add folder, delete child, delete, change permissions, take ownership, and the
# generic write and all bits.
$WriteMask = 0x2 -bor 0x4 -bor 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x40000000 -bor 0x10000000
$script:TrustedSids = $null

$script:Win32 = $null
$script:InvalidHandle = New-Object IntPtr ([long] -1)

# ---- Native calls -----------------------------------------------------------
#
# A handful of Win32 calls are defined in memory with Reflection.Emit instead of
# being compiled from C#. Compiling costs seconds on every run (more than 20
# seconds on Windows PowerShell for ARM64), and this needs no compiler at all.
# Every call takes and returns plain integers, pointers and strings.

function Initialize-Native {
    if ($null -ne $script:Win32) { return }
    $assembly = [AppDomain]::CurrentDomain.DefineDynamicAssembly(
        (New-Object Reflection.AssemblyName 'CleanCodeShitNative'),
        [Reflection.Emit.AssemblyBuilderAccess]::Run)
    $module = $assembly.DefineDynamicModule('CleanCodeShitNative')
    $type = $module.DefineType('Win32', [Reflection.TypeAttributes] 'Public, Abstract, Sealed')
    $import = [Runtime.InteropServices.DllImportAttribute]
    $constructor = $import.GetConstructor([Type[]] @([string]))
    $calls = @(
        @('kernel32.dll', 'CreateFileW', [IntPtr], @([string], [uint32], [uint32], [IntPtr], [uint32], [uint32], [IntPtr]), $true),
        @('kernel32.dll', 'GetFileInformationByHandle', [bool], @([IntPtr], [IntPtr]), $true),
        @('kernel32.dll', 'SetFileInformationByHandle', [bool], @([IntPtr], [int], [IntPtr], [uint32]), $true),
        @('kernel32.dll', 'CreateDirectoryW', [bool], @([string], [IntPtr]), $true),
        @('kernel32.dll', 'MoveFileExW', [bool], @([string], [string], [uint32]), $true),
        @('kernel32.dll', 'LocalFree', [IntPtr], @([IntPtr]), $false),
        @('advapi32.dll', 'ConvertStringSecurityDescriptorToSecurityDescriptorW', [bool], @([string], [uint32], [IntPtr].MakeByRefType(), [IntPtr]), $true),
        @('user32.dll', 'SendMessageTimeoutW', [IntPtr], @([IntPtr], [uint32], [UIntPtr], [string], [uint32], [uint32], [UIntPtr].MakeByRefType()), $false)
    )
    # A method with a DllImport attribute, not DefinePInvokeMethod: only this
    # form lets SetLastError take effect, so GetLastWin32Error is reliable.
    $fields = [Reflection.FieldInfo[]] @($import.GetField('EntryPoint'), $import.GetField('SetLastError'), $import.GetField('CharSet'))
    foreach ($call in $calls) {
        $method = $type.DefineMethod($call[1], [Reflection.MethodAttributes] 'Public, Static', $call[2], [Type[]] $call[3])
        $values = [object[]] @($call[1], [bool] $call[4], [Runtime.InteropServices.CharSet]::Unicode)
        $method.SetCustomAttribute((New-Object Reflection.Emit.CustomAttributeBuilder($constructor, [object[]] @($call[0]), $fields, $values)))
        $method.SetImplementationFlags([Reflection.MethodImplAttributes]::PreserveSig)
    }
    $script:Win32 = $type.CreateType()
}

function New-Win32Error([int] $Code, [string] $What) {
    return (New-Object ComponentModel.Win32Exception($Code, $What))
}

# The Windows error of the last native call is read inline, in the statement right
# after the call, with [Runtime.InteropServices.Marshal]::GetLastWin32Error().
# Reading it through a function call lets PowerShell's own work overwrite it.

function Get-HandleInfo([Microsoft.Win32.SafeHandles.SafeFileHandle] $Handle, [string] $Path) {
    # The attributes and the identity (volume and file index) of an open handle.
    $buffer = [Runtime.InteropServices.Marshal]::AllocHGlobal(52)
    try {
        $read = $script:Win32::GetFileInformationByHandle($Handle.DangerousGetHandle(), $buffer)
        $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
        if (-not $read) {
            throw (New-Win32Error $code ('Could not read ' + $Path))
        }
        $attributes = [Runtime.InteropServices.Marshal]::ReadInt32($buffer, 0)
        $volume = [Runtime.InteropServices.Marshal]::ReadInt32($buffer, 28)
        $high = [Runtime.InteropServices.Marshal]::ReadInt32($buffer, 44)
        $low = [Runtime.InteropServices.Marshal]::ReadInt32($buffer, 48)
        return [pscustomobject]@{
            Attributes = $attributes
            Identity = ('{0:x8}:{1:x8}{2:x8}' -f $volume, $high, $low)
        }
    } finally {
        [Runtime.InteropServices.Marshal]::FreeHGlobal($buffer)
    }
}

function Set-DeleteOnClose([Microsoft.Win32.SafeHandles.SafeFileHandle] $Handle) {
    # Marks the open handle's file or empty folder for deletion when it closes.
    # Returns 0 on success, otherwise the Windows error code.
    $buffer = [Runtime.InteropServices.Marshal]::AllocHGlobal(1)
    try {
        [Runtime.InteropServices.Marshal]::WriteByte($buffer, 0, 1)
        $set = $script:Win32::SetFileInformationByHandle($Handle.DangerousGetHandle(), 4, $buffer, 1)
        $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
        if ($set) { return 0 }
        return $code
    } finally {
        [Runtime.InteropServices.Marshal]::FreeHGlobal($buffer)
    }
}

function Convert-ToHex([byte[]] $Bytes) {
    return ([BitConverter]::ToString($Bytes).Replace('-', '').ToLowerInvariant())
}

function Open-PinnedDirectory([string] $Path) {
    # Opens a folder without following a link at its last name, refuses a link
    # or a non-folder, and holds the folder open without delete sharing. While
    # it is open the folder and every folder above it cannot be renamed,
    # replaced or deleted. Returns $null when the folder is missing.
    # FILE_READ_ATTRIBUTES | SYNCHRONIZE, share read and write,
    # BACKUP_SEMANTICS | OPEN_REPARSE_POINT.
    $raw = $script:Win32::CreateFileW('\\?\' + $Path, [uint32] 0x100080, [uint32] 3, [IntPtr]::Zero, [uint32] 3, [uint32] 0x02200000, [IntPtr]::Zero)
    $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if ($raw -eq $script:InvalidHandle) {
        if (($code -eq 2) -or ($code -eq 3)) { return $null }
        throw (New-Win32Error $code ('Could not open ' + $Path))
    }
    $handle = New-Object Microsoft.Win32.SafeHandles.SafeFileHandle($raw, $true)
    try {
        $info = Get-HandleInfo $handle $Path
        if (($info.Attributes -band 0x400) -ne 0) {
            throw (New-Object IO.IOException ($Path + ' is a link, junction or other reparse point.'))
        }
        if (($info.Attributes -band 0x10) -eq 0) {
            throw (New-Object IO.IOException ($Path + ' is not a folder.'))
        }
    } catch {
        $handle.Dispose()
        throw
    }
    $pin = [pscustomobject]@{ Path = $Path; Identity = $info.Identity; Handle = $handle }
    Add-Member -InputObject $pin -MemberType ScriptMethod -Name Dispose -Value { $this.Handle.Dispose() }
    return $pin
}

function Get-DirectoryIdentity([string] $Path) {
    # The identity a fresh open of the folder finds now, or $null when missing.
    $pin = Open-PinnedDirectory $Path
    if ($null -eq $pin) { return $null }
    try {
        return $pin.Identity
    } finally {
        $pin.Dispose()
    }
}

function New-PrivateDirectory([string] $Path, [string] $Sddl) {
    # Creates one folder with a protected access list that is not inherited from
    # its parent. $true when created, $false when it already existed.
    $descriptor = [IntPtr]::Zero
    $converted = $script:Win32::ConvertStringSecurityDescriptorToSecurityDescriptorW($Sddl, [uint32] 1, [ref] $descriptor, [IntPtr]::Zero)
    $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if (-not $converted) {
        throw (New-Win32Error $code 'Could not build the access list.')
    }
    $size = 3 * [IntPtr]::Size
    $attributes = [Runtime.InteropServices.Marshal]::AllocHGlobal($size)
    try {
        # SECURITY_ATTRIBUTES: length, descriptor pointer, inherit flag.
        [Runtime.InteropServices.Marshal]::WriteInt32($attributes, 0, $size)
        [Runtime.InteropServices.Marshal]::WriteIntPtr($attributes, [IntPtr]::Size, $descriptor)
        [Runtime.InteropServices.Marshal]::WriteInt32($attributes, 2 * [IntPtr]::Size, 0)
        $created = $script:Win32::CreateDirectoryW('\\?\' + $Path, $attributes)
        $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
        if ($created) { return $true }
        if ($code -eq 183) { return $false }
        throw (New-Win32Error $code ('Could not create ' + $Path))
    } finally {
        [Runtime.InteropServices.Marshal]::FreeHGlobal($attributes)
        [void] $script:Win32::LocalFree($descriptor)
    }
}

function Open-PlainFile([string] $Path, [uint32] $Access, [uint32] $Share) {
    # Opens a plain file without following a link. Status is 'open', 'missing',
    # 'denied' (with the Windows error code) or 'notplain' for a link or folder.
    # Flags: OPEN_EXISTING with OPEN_REPARSE_POINT, plus FILE_READ_ATTRIBUTES.
    $raw = $script:Win32::CreateFileW('\\?\' + $Path, [uint32] ($Access -bor 0x80), $Share, [IntPtr]::Zero, [uint32] 3, [uint32] 0x00200000, [IntPtr]::Zero)
    $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if ($raw -eq $script:InvalidHandle) {
        $status = if (($code -eq 2) -or ($code -eq 3)) { 'missing' } else { 'denied' }
        return [pscustomobject]@{ Status = $status; Handle = $null; Code = $code }
    }
    $handle = New-Object Microsoft.Win32.SafeHandles.SafeFileHandle($raw, $true)
    try {
        $info = Get-HandleInfo $handle $Path
    } catch {
        $handle.Dispose()
        throw
    }
    if (($info.Attributes -band 0x410) -ne 0) {
        $handle.Dispose()
        return [pscustomobject]@{ Status = 'notplain'; Handle = $null; Code = 0 }
    }
    return [pscustomobject]@{ Status = 'open'; Handle = $handle; Code = 0 }
}

function Get-PlainFileHash([string] $Path) {
    # The SHA-256 of a plain file as lowercase hex, or $null when it is missing.
    # A link, a folder or a file that cannot be opened stops with an error.
    $opened = Open-PlainFile $Path ([uint32] 2147483648) ([uint32] 1)
    if ($opened.Status -eq 'missing') { return $null }
    if ($opened.Status -eq 'notplain') { throw (New-Object IO.IOException ($Path + ' is not a plain file.')) }
    if ($opened.Status -eq 'denied') { throw (New-Win32Error $opened.Code ('Could not open ' + $Path)) }
    $stream = New-Object IO.FileStream($opened.Handle, [IO.FileAccess]::Read, 4096, $false)
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        return (Convert-ToHex $sha.ComputeHash($stream))
    } finally {
        $sha.Dispose()
        $stream.Dispose()
    }
}

function Read-PlainFile([string] $Path) {
    # The bytes of a small plain file, or $null when it is missing.
    $opened = Open-PlainFile $Path ([uint32] 2147483648) ([uint32] 1)
    if ($opened.Status -eq 'missing') { return $null }
    if ($opened.Status -eq 'notplain') { throw (New-Object IO.IOException ($Path + ' is not a plain file.')) }
    if ($opened.Status -eq 'denied') { throw (New-Win32Error $opened.Code ('Could not open ' + $Path)) }
    $stream = New-Object IO.FileStream($opened.Handle, [IO.FileAccess]::Read, 4096, $false)
    try {
        if ($stream.Length -gt 1048576) { throw (New-Object IO.IOException ($Path + ' is too large to be an install record.')) }
        $copy = New-Object IO.MemoryStream
        $stream.CopyTo($copy)
        return , $copy.ToArray()
    } finally {
        $stream.Dispose()
    }
}

function Remove-PlainFile([string] $Path, [string] $ExpectedHash) {
    # Deletes a plain file through the same handle that proved what it is. With a
    # hash (null or empty means none) the file is hashed on that handle first and
    # kept when it differs. 0 deleted, 1 missing, 2 changed, 3 not a plain file,
    # 4 in use. Access: GENERIC_READ | DELETE, share read.
    $opened = Open-PlainFile $Path ([uint32] 2147549184) ([uint32] 1)
    if ($opened.Status -eq 'missing') { return 1 }
    if ($opened.Status -eq 'notplain') { return 3 }
    if ($opened.Status -eq 'denied') {
        if (($opened.Code -eq 32) -or ($opened.Code -eq 5)) { return 4 }
        throw (New-Win32Error $opened.Code ('Could not remove ' + $Path))
    }
    $stream = New-Object IO.FileStream($opened.Handle, [IO.FileAccess]::Read, 4096, $false)
    try {
        if ($ExpectedHash) {
            $sha = [Security.Cryptography.SHA256]::Create()
            try {
                $actual = Convert-ToHex $sha.ComputeHash($stream)
            } finally {
                $sha.Dispose()
            }
            if ($actual -ine $ExpectedHash) { return 2 }
        }
        $code = Set-DeleteOnClose $opened.Handle
        if ($code -ne 0) { throw (New-Win32Error $code ('Could not remove ' + $Path)) }
        return 0
    } finally {
        # Closing the last handle is what deletes the file.
        $stream.Dispose()
    }
}

function Remove-PlainDirectory([string] $Path) {
    # Removes a folder only when it is a real folder, not a link, and empty.
    # DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE, share all,
    # BACKUP_SEMANTICS | OPEN_REPARSE_POINT.
    $raw = $script:Win32::CreateFileW('\\?\' + $Path, [uint32] 0x110080, [uint32] 7, [IntPtr]::Zero, [uint32] 3, [uint32] 0x02200000, [IntPtr]::Zero)
    $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if ($raw -eq $script:InvalidHandle) {
        if (@(2, 3, 5, 32) -contains $code) { return $false }
        throw (New-Win32Error $code ('Could not open ' + $Path))
    }
    $handle = New-Object Microsoft.Win32.SafeHandles.SafeFileHandle($raw, $true)
    try {
        $info = Get-HandleInfo $handle $Path
        if ((($info.Attributes -band 0x400) -ne 0) -or (($info.Attributes -band 0x10) -eq 0)) { return $false }
        $code = Set-DeleteOnClose $handle
        if ($code -eq 145) { return $false }
        if ($code -ne 0) { throw (New-Win32Error $code ('Could not remove ' + $Path)) }
        return $true
    } finally {
        $handle.Dispose()
    }
}

function Move-NewFile([string] $From, [string] $To) {
    # Moves a file to a name that must not exist yet.
    [IO.File]::Move($From, $To)
}

function Move-ReplaceFile([string] $From, [string] $To) {
    # Moves a file over an existing one: MOVEFILE_REPLACE_EXISTING | WRITE_THROUGH.
    $moved = $script:Win32::MoveFileExW($From, $To, [uint32] 9)
    $code = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if (-not $moved) {
        throw (New-Win32Error $code ('Could not replace ' + $To))
    }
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


function Write-Step([string] $Text) {
    Write-Host ('  ' + $Text)
}

function Get-ErrorText($ErrorRecord) {
    $inner = $ErrorRecord.Exception
    while ($null -ne $inner.InnerException) { $inner = $inner.InnerException }
    return $inner.Message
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

# ---- Trusted folders --------------------------------------------------------

function Get-TrustedSids {
    # Accounts that may own a folder we use or hold write access to it: you,
    # your token's default owner (Administrators when elevated), SYSTEM,
    # Administrators, CREATOR OWNER and TrustedInstaller.
    if ($null -ne $script:TrustedSids) { return $script:TrustedSids }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $owners = @($identity.User.Value, 'S-1-5-18', 'S-1-5-32-544')
    if ($null -ne $identity.Owner) { $owners += $identity.Owner.Value }
    $writers = @($owners) + @('S-1-3-0', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
    $script:TrustedSids = [pscustomobject]@{ Owners = $owners; Writers = $writers }
    return $script:TrustedSids
}

function Get-PrivateSddl {
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    return 'D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;' + $user + ')'
}

function Assert-TrustedDirectory([string] $Path, [bool] $CheckAccess) {
    $trusted = Get-TrustedSids
    $acl = Get-Acl -LiteralPath $Path
    $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
    if ($trusted.Owners -notcontains $owner) {
        throw ('Refusing to use ' + $Path + ': another account owns it.')
    }
    if (-not $CheckAccess) { return }
    foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -ne 'Allow') { continue }
        if (([int] $rule.FileSystemRights -band $WriteMask) -eq 0) { continue }
        if ($trusted.Writers -contains $rule.IdentityReference.Value) { continue }
        throw ('Refusing to use ' + $Path + ': it lets another account change what it holds.')
    }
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

function Open-Chain([string] $Path, [string] $Anchor, [bool] $Create) {
    # Open every folder from the drive root down to $Path without following a
    # link, hold each one open, and check the ones from $Anchor down are ours.
    # Folders that are missing are created with a private access list when
    # $Create is true. Returns $null when a folder is missing and $Create is
    # false. Any link, foreign owner or open access list stops with an error.
    Initialize-Native
    $prefixes = Split-Components $Path
    $anchorIndex = -1
    for ($i = 0; $i -lt $prefixes.Count; $i++) {
        if ($Anchor -and ($prefixes[$i] -ieq $Anchor)) { $anchorIndex = $i }
    }
    $pins = New-Object System.Collections.Generic.List[object]
    $created = New-Object System.Collections.Generic.List[string]
    $complete = $false
    try {
        for ($i = 0; $i -lt $prefixes.Count; $i++) {
            $prefix = $prefixes[$i]
            $isLeaf = ($i -eq ($prefixes.Count - 1))
            try {
                $pin = Open-PinnedDirectory $prefix
            } catch {
                throw ('Refusing to use ' + $Path + ': ' + (Get-ErrorText $_))
            }
            $fresh = $false
            if ($null -eq $pin) {
                if (-not $Create) { return $null }
                if ($i -eq 0) { throw ('The drive ' + $prefix + ' does not exist.') }
                try {
                    $made = New-PrivateDirectory $prefix (Get-PrivateSddl)
                    $pin = Open-PinnedDirectory $prefix
                } catch {
                    throw ('Refusing to use ' + $Path + ': ' + (Get-ErrorText $_))
                }
                if ($null -eq $pin) { throw ('Refusing to use ' + $Path + ': ' + $prefix + ' vanished.') }
                if ($made) { $created.Add($prefix); $fresh = $true }
            }
            $pins.Add($pin)
            if ($fresh) { continue }
            $below = ($anchorIndex -ge 0) -and ($i -ge $anchorIndex)
            if ($below -or $isLeaf) {
                $access = $isLeaf -or ($anchorIndex -ge 0 -and $i -gt $anchorIndex)
                Assert-TrustedDirectory $prefix $access
            }
        }
        $complete = $true
        return [pscustomobject]@{ Path = $Path; Paths = $prefixes; Pins = $pins; Created = $created }
    } finally {
        if (-not $complete) {
            foreach ($held in $pins) { $held.Dispose() }
        }
    }
}

function Assert-Chain($Chain) {
    # Look at every folder again, right before a file operation. A fresh open of
    # each path must find the folder that was pinned and no link.
    for ($i = 0; $i -lt $Chain.Pins.Count; $i++) {
        $now = $null
        try {
            $now = Get-DirectoryIdentity $Chain.Paths[$i]
        } catch {
            throw ('Refusing to continue: ' + $Chain.Paths[$i] + ' changed while the installer was running. ' + (Get-ErrorText $_))
        }
        if ($now -ne $Chain.Pins[$i].Identity) {
            throw ('Refusing to continue: ' + $Chain.Paths[$i] + ' changed while the installer was running.')
        }
    }
}

function Close-Chain($Chain) {
    if ($null -eq $Chain) { return }
    foreach ($pin in $Chain.Pins) { $pin.Dispose() }
    $Chain.Pins.Clear()
}

# ---- Install record ---------------------------------------------------------

function New-Record([string] $Folder) {
    return @{
        Version = ''
        Folder = $Folder
        Files = [ordered]@{}
        Created = (New-Object System.Collections.Generic.List[string])
        PathAdded = $false
        PathKey = ''
        PathSegment = ''
        PathValueExisted = $false
    }
}

function Get-StateRecordName([string] $Folder) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($Folder.ToLowerInvariant())
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $hash = $sha.ComputeHash($bytes)
    } finally {
        $sha.Dispose()
    }
    return ('install-record-' + (($hash[0..7] | ForEach-Object { $_.ToString('x2') }) -join '') + '.json')
}

function Convert-RecordToJson($Record) {
    $files = @()
    foreach ($name in $Record.Files.Keys) {
        $files += [ordered]@{ name = [string] $name; sha256 = [string] $Record.Files[$name] }
    }
    $document = [ordered]@{
        schema = 1
        version = [string] $Record.Version
        installDir = [string] $Record.Folder
        files = $files
        createdDirectories = @($Record.Created.ToArray())
        path = [ordered]@{
            added = [bool] $Record.PathAdded
            key = [string] $Record.PathKey
            segment = [string] $Record.PathSegment
            valueExisted = [bool] $Record.PathValueExisted
        }
        shortName = [ordered]@{ createdByInstaller = [bool] $Record.Files.Contains('ccsh.exe') }
    }
    return ($document | ConvertTo-Json -Depth 6)
}

function Get-Field($Object, [string] $Name) {
    if ($null -eq $Object) { return $null }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return $property.Value
}

function Test-FolderWithin([string] $Folder, [string] $Directory) {
    # $Directory is $Folder itself or one of its parents.
    return (($Folder -ieq $Directory) -or $Folder.StartsWith($Directory.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase))
}

function ConvertFrom-RecordJson([string] $Text, [string] $Folder) {
    try {
        $document = $Text | ConvertFrom-Json
    } catch {
        throw 'The install record is not readable. Nothing was changed. Remove install-record.json yourself only if you are sure.'
    }
    if ((Get-Field $document 'schema') -ne 1) { throw 'The install record is from an unknown version. Nothing was changed.' }
    $recorded = [string] (Get-Field $document 'installDir')
    if ($recorded -ine $Folder) { throw 'The install record is for a different folder. Nothing was changed.' }
    $record = New-Record $Folder
    $record.Version = [string] (Get-Field $document 'version')
    foreach ($entry in @(Get-Field $document 'files')) {
        $name = [string] (Get-Field $entry 'name')
        $hash = [string] (Get-Field $entry 'sha256')
        if (($OwnedNames -cnotcontains $name) -or ($hash -notmatch '^[0-9a-fA-F]{64}$')) {
            throw 'The install record lists something this installer never installs. Nothing was changed.'
        }
        $record.Files[$name] = $hash.ToLowerInvariant()
    }
    foreach ($directory in @(Get-Field $document 'createdDirectories')) {
        $text = [string] $directory
        if (($text -notmatch '^[A-Za-z]:\\[^\\]') -or -not (Test-FolderWithin $Folder $text)) {
            throw 'The install record lists a folder this installer never creates. Nothing was changed.'
        }
        $record.Created.Add($text)
    }
    $path = Get-Field $document 'path'
    if ([bool] (Get-Field $path 'added')) {
        $segment = [string] (Get-Field $path 'segment')
        if (-not (Test-SameEntry $segment $Folder)) {
            throw 'The install record names a PATH entry for a different folder. Nothing was changed.'
        }
        $record.PathAdded = $true
        $record.PathKey = [string] (Get-Field $path 'key')
        $record.PathSegment = $segment
        $record.PathValueExisted = [bool] (Get-Field $path 'valueExisted')
    }
    return $record
}

function Read-RecordText([string] $Path) {
    $bytes = Read-PlainFile $Path
    if ($null -eq $bytes) { return $null }
    return (New-Object System.Text.UTF8Encoding $false).GetString($bytes)
}

function Read-Record([string] $Folder, [string] $StateDir, $Chain, $StateChain) {
    # The record from the install folder and its copy in the state folder. When
    # both exist they must be identical. Returns $null when neither exists.
    $inFolder = $null
    $inState = $null
    if ($null -ne $Chain) { $inFolder = Read-RecordText (Join-Path $Folder $RecordName) }
    if ($null -ne $StateChain) { $inState = Read-RecordText (Join-Path $StateDir (Get-StateRecordName $Folder)) }
    if (($null -ne $inFolder) -and ($null -ne $inState) -and ($inFolder -cne $inState)) {
        throw 'The two copies of the install record disagree. Nothing was changed.'
    }
    $text = if ($null -ne $inFolder) { $inFolder } else { $inState }
    if ($null -eq $text) { return $null }
    return (ConvertFrom-RecordJson $text $Folder)
}

function Save-Record($Record, [string] $Folder, [string] $StateDir, $Chain, $StateChain) {
    $bytes = (New-Object System.Text.UTF8Encoding $false).GetBytes((Convert-RecordToJson $Record))
    $targets = @(
        @{ Dir = $Folder; Name = $RecordName; Chain = $Chain },
        @{ Dir = $StateDir; Name = (Get-StateRecordName $Folder); Chain = $StateChain }
    )
    foreach ($target in $targets) {
        $final = Join-Path $target.Dir $target.Name
        $temporary = Join-Path $target.Dir ('.record-' + [guid]::NewGuid().ToString('N') + '.tmp')
        Assert-Chain $target.Chain
        try {
            [IO.File]::WriteAllBytes($temporary, $bytes)
            if ($null -ne (Get-PlainFileHash $final)) {
                Move-ReplaceFile $temporary $final
            } else {
                Move-NewFile $temporary $final
            }
        } finally {
            Remove-Item -LiteralPath $temporary -Force -ErrorAction SilentlyContinue
        }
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

function Test-SameEntry([string] $Entry, [string] $Folder) {
    if ([string]::IsNullOrWhiteSpace($Entry)) { return $false }
    try {
        return ((Format-Dir $Entry) -ieq $Folder)
    } catch {
        return $false
    }
}

function Test-PathHasEntry([string] $Raw, [string] $Folder) {
    if ($Raw.Length -eq 0) { return $false }
    foreach ($entry in $Raw.Split(';')) {
        if (Test-SameEntry $entry $Folder) { return $true }
    }
    return $false
}

function Add-PathSegment([string] $Raw, [string] $Segment) {
    # One more segment at the end. Every segment already there stays as written,
    # empty ones included, so the value splits on ';' exactly as it did.
    if ($Raw.Length -eq 0) { return $Segment }
    return ($Raw + ';' + $Segment)
}

function Remove-PathSegment([string] $Raw, [string] $Segment) {
    # The value without the first segment that is exactly $Segment, or $null
    # when no segment is. Nothing else changes.
    $parts = New-Object System.Collections.Generic.List[string]
    if ($Raw.Length -gt 0) { $parts.AddRange([string[]] $Raw.Split(';')) }
    $index = -1
    for ($i = 0; $i -lt $parts.Count; $i++) {
        if ($parts[$i] -ceq $Segment) { $index = $i; break }
    }
    if ($index -lt 0) { return $null }
    $parts.RemoveAt($index)
    return ($parts.ToArray() -join ';')
}

function Add-UserPath([string] $Folder, $Record) {
    # Returns 'added', 'present' or 'skipped'.
    $state = Get-UserPathState
    if (-not (Test-UserPathEditable $state)) {
        Write-Step 'Your user PATH is not a plain text value, so it was left alone.'
        return 'skipped'
    }
    if (Test-PathHasEntry $state.Raw $Folder) { return 'present' }
    $kind = if ($state.Exists) { $state.Kind } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
    if ($Folder.Contains(';') -or (($kind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) -and $Folder.Contains('%'))) {
        Write-Step 'The install folder name cannot be written to your user PATH safely, so it was left alone.'
        return 'skipped'
    }
    Set-UserPathValue (Add-PathSegment $state.Raw $Folder) $kind
    $Record.PathAdded = $true
    $Record.PathKey = $UserEnvironmentKey
    $Record.PathSegment = $Folder
    $Record.PathValueExisted = [bool] $state.Exists
    return 'added'
}

function Remove-UserPath($Record) {
    # Removes only the one segment the record says was added. Returns $true when
    # it was found and removed.
    $state = Get-UserPathState
    if ((-not $state.Exists) -or (-not (Test-UserPathEditable $state))) { return $false }
    $updated = Remove-PathSegment $state.Raw $Record.PathSegment
    if ($null -eq $updated) { return $false }
    if (($updated.Length -eq 0) -and (-not $Record.PathValueExisted)) {
        Remove-UserPathValue
    } else {
        Set-UserPathValue $updated $state.Kind
    }
    return $true
}

function Add-SessionPath([string] $Folder) {
    foreach ($entry in ($env:Path -split ';')) {
        if (Test-SameEntry $entry $Folder) { return }
    }
    $env:Path = $env:Path.TrimEnd(';') + ';' + $Folder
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
            if ($_ -match '^([0-9a-fA-F]{64})\s+\*?(.+?)\s*$' -and $Matches[2] -ceq $ArchiveName) {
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
            if ($Expected -cnotcontains $entry.FullName) {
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
    if ($Record.Files.Contains($Name) -and ($Record.Files[$Name] -ieq $current)) { return 'replace' }
    return 'foreign'
}

function Install-File($Chain, [string] $From, [string] $To, [string] $Mode, [string] $Hash) {
    Assert-Chain $Chain
    try {
        if ($Mode -eq 'replace') {
            Move-ReplaceFile $From $To
        } else {
            Move-NewFile $From $To
        }
    } catch {
        throw ('Could not replace ' + $To + '. Close any running cleancodeshit or ccsh and try again. ' + (Get-ErrorText $_))
    }
    $placed = Get-PlainFileHash $To
    if (($null -eq $placed) -or ($placed -ine $Hash)) {
        throw ('The file at ' + $To + ' is not the one that was installed. Nothing more was changed.')
    }
}

function Show-AliasHelp {
    Write-Step 'To use the short name anyway, add an alias in your PowerShell profile:'
    Write-Step '    Add-Content -Path $PROFILE -Value ''Set-Alias ccsh cleancodeshit'''
}

function Install-ShortName($Chain, [string] $Folder, [string] $Copy, [string] $Hash, $Record) {
    # Returns $true when ccsh.exe was created or replaced here. Only the install
    # record establishes ownership: a ccsh.exe that is not recorded is never
    # overwritten or removed, however closely it matches.
    $short = Join-Path $Folder 'ccsh.exe'
    $foreign = @(
        Get-Command ccsh -All -ErrorAction SilentlyContinue | Where-Object {
            -not ($_.CommandType -eq 'Application' -and ((Format-Dir $_.Source) -ieq (Format-Dir $short)))
        }
    )
    if ($foreign.Count -gt 0) {
        Write-Step 'A different command named ccsh is already on this machine, so ccsh.exe was not installed.'
        Show-AliasHelp
        return $false
    }
    $mode = Get-Placement 'ccsh.exe' $Folder $Record
    if ($mode -eq 'foreign') {
        Write-Step 'A ccsh.exe that this installer did not create is already in the install folder, so it was left alone.'
        Show-AliasHelp
        return $false
    }
    Install-File $Chain $Copy $short $mode $Hash
    $Record.Files['ccsh.exe'] = $Hash.ToLowerInvariant()
    Write-Step 'Installed ccsh.exe, a copy of cleancodeshit.exe.'
    return $true
}

function Remove-Staging([string] $Staging) {
    if ($Staging -and ((Split-Path -Leaf $Staging) -like '.ccs-staging-*') -and (Test-Path -LiteralPath $Staging)) {
        Remove-Item -LiteralPath $Staging -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Remove-EmptyFolders([string[]] $Folders) {
    # Deepest first. Only a real, empty folder is removed.
    foreach ($folder in ($Folders | Sort-Object -Property Length -Descending)) {
        try {
            if (Remove-PlainDirectory $folder) {
                Write-Step ('Removed the empty folder ' + $folder + '.')
            } elseif (Test-Path -LiteralPath $folder -PathType Container) {
                Write-Step ('Left ' + $folder + ' in place: it holds other files.')
            }
        } catch {
            Write-Step ('Left ' + $folder + ' in place: ' + (Get-ErrorText $_))
        }
    }
}

function Invoke-Install {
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
    Initialize-Native
    $local = Get-LocalRoot
    if ([string]::IsNullOrWhiteSpace($InstallDir)) { $InstallDir = Get-DefaultInstallDir $local }
    $folder = Format-Dir $InstallDir
    Assert-DrivePath $folder 'install folder'
    $stateDir = Join-Path $local 'cleancodeshit'
    if ([string]::IsNullOrWhiteSpace($Source)) {
        $Source = 'https://github.com/' + $Repository + '/releases/download/v' + $Version
    }

    $stateChain = $null
    $chain = $null
    $staging = $null
    $failed = $true
    try {
        $stateChain = Open-Chain $stateDir $local $true
        $chain = Open-Chain $folder $local $true
        $record = Read-Record $folder $stateDir $chain $stateChain
        if ($null -eq $record) { $record = New-Record $folder }
        foreach ($directory in $chain.Created) {
            if ($record.Created -notcontains $directory) { $record.Created.Add($directory) }
        }
        $record.Version = $Version

        # A private staging folder inside the verified install folder holds the
        # download, the unpacked files and every temporary copy.
        $staging = Join-Path $folder ('.ccs-staging-' + [guid]::NewGuid().ToString('N'))
        Assert-Chain $chain
        if (-not (New-PrivateDirectory $staging (Get-PrivateSddl))) {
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
        Install-File $chain $program $target $mode $programHash
        $record.Files['cleancodeshit.exe'] = $programHash
        Save-Record $record $folder $stateDir $chain $stateChain
        foreach ($name in @('LICENSE', 'README.txt')) {
            $from = Join-Path $unpacked $name
            if (-not (Test-Path -LiteralPath $from -PathType Leaf)) { continue }
            $placement = Get-Placement $name $folder $record
            if ($placement -eq 'foreign') {
                Write-Step ('Left ' + $name + ' alone: a file by that name is already in the install folder.')
                continue
            }
            $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $from).Hash.ToLowerInvariant()
            Install-File $chain $from (Join-Path $folder $name) $placement $hash
            $record.Files[$name] = $hash
            Save-Record $record $folder $stateDir $chain $stateChain
        }
        Write-Step ('Installed ' + $target)
        if (Install-ShortName $chain $folder $copy $programHash $record) {
            Save-Record $record $folder $stateDir $chain $stateChain
        }

        if ($NoPath) {
            Write-Step ('Left your PATH alone. Add ' + $folder + ' to it to run the command by name.')
        } else {
            $outcome = Add-UserPath $folder $record
            if ($outcome -eq 'added') {
                Save-Record $record $folder $stateDir $chain $stateChain
                Add-SessionPath $folder
                Write-Step 'Added the install folder to your user PATH. Open a new terminal for other windows to see it.'
            } elseif ($outcome -eq 'present') {
                Add-SessionPath $folder
                Write-Step 'The install folder is already on your user PATH.'
            }
        }
        Save-Record $record $folder $stateDir $chain $stateChain
        $failed = $false
        Write-Host ''
        Write-Step ('Done. Try: cleancodeshit --list    (or ccsh --list)')
        Write-Step ('To remove it later: .\install.ps1 -Uninstall')
    } finally {
        Remove-Staging $staging
        $madeHere = @()
        if ($null -ne $chain) { $madeHere += @($chain.Created) }
        if ($null -ne $stateChain) { $madeHere += @($stateChain.Created) }
        Close-Chain $chain
        Close-Chain $stateChain
        if ($failed -and ($madeHere.Count -gt 0)) {
            # Take back the folders this run created, if they are still empty.
            Remove-EmptyFolders $madeHere
        }
    }
}

function Invoke-Uninstall {
    Initialize-Native
    $local = Get-LocalRoot
    if ([string]::IsNullOrWhiteSpace($InstallDir)) { $InstallDir = Get-DefaultInstallDir $local }
    $folder = Format-Dir $InstallDir
    Assert-DrivePath $folder 'install folder'
    $stateDir = Join-Path $local 'cleancodeshit'
    $logsDir = Join-Path $stateDir 'logs'

    $chain = $null
    $stateChain = $null
    $logsChain = $null
    $record = $null
    try {
        # Every folder is checked before anything is removed, so a link or a
        # foreign folder stops the whole uninstall with nothing changed.
        $chain = Open-Chain $folder $local $false
        $stateChain = Open-Chain $stateDir $local $false
        if (($RemoveLogs) -and ($null -ne $stateChain)) { $logsChain = Open-Chain $logsDir $local $false }
        $record = Read-Record $folder $stateDir $chain $stateChain

        if ($null -eq $record) {
            if ($null -eq $chain) {
                Write-Step ('No install record and no folder at ' + $folder + '. Nothing was removed.')
            } else {
                Write-Step ('No install record for ' + $folder + ', so no files were removed.')
            }
        } else {
            if ($null -ne $chain) {
                foreach ($name in @($record.Files.Keys)) {
                    Assert-Chain $chain
                    $code = Remove-PlainFile (Join-Path $folder $name) ([string] $record.Files[$name])
                    switch ($code) {
                        0 { Write-Step ('Removed ' + $name + '.') }
                        1 { Write-Step ($name + ' was already gone.') }
                        2 { Write-Step ('Left ' + $name + ' alone: it is not the file that was installed.') }
                        3 { Write-Step ('Left ' + $name + ' alone: it is not a plain file.') }
                        default { Write-Step ('Left ' + $name + ' in place: it is in use or Windows refused to remove it.') }
                    }
                }
                Assert-Chain $chain
                [void](Remove-PlainFile (Join-Path $folder $RecordName) $null)
            }
            if ($null -ne $stateChain) {
                Assert-Chain $stateChain
                [void](Remove-PlainFile (Join-Path $stateDir (Get-StateRecordName $folder)) $null)
            }
            if ($NoPath) {
                if ($record.PathAdded) { Write-Step 'Left your user PATH alone.' }
            } elseif ($record.PathAdded) {
                if ($record.PathKey -ne $UserEnvironmentKey) {
                    Write-Step 'The PATH entry was added under a different registry key, so it was left alone.'
                } elseif (Remove-UserPath $record) {
                    Write-Step 'Removed the install folder from your user PATH.'
                } else {
                    Write-Step 'The PATH entry this installer added is no longer there, so your PATH was left alone.'
                }
            }
        }

        if ($RemoveLogs) {
            if ($null -ne $logsChain) {
                foreach ($entry in [IO.Directory]::GetFileSystemEntries($logsDir)) {
                    $leaf = [IO.Path]::GetFileName($entry)
                    if ($leaf -cmatch $LogNamePattern) {
                        Assert-Chain $logsChain
                        [void](Remove-PlainFile $entry $null)
                    }
                }
                Write-Step 'Removed the run logs.'
            } else {
                Write-Step 'There were no run logs to remove.'
            }
        } else {
            Write-Step 'Left the run logs in place. Add -RemoveLogs to remove them.'
        }
    } finally {
        Close-Chain $chain
        Close-Chain $stateChain
        Close-Chain $logsChain
    }

    $empty = New-Object System.Collections.Generic.List[string]
    if ($null -ne $record) {
        foreach ($directory in $record.Created) { $empty.Add($directory) }
    }
    if ($RemoveLogs) { $empty.Add($logsDir) }
    $empty.Add($stateDir)
    Remove-EmptyFolders $empty.ToArray()
    Write-Host ''
    Write-Step 'Uninstalled.'
}

if ($Uninstall) {
    Invoke-Uninstall
} else {
    Invoke-Install
}
