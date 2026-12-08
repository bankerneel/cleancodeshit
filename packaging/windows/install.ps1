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

$NativeSource = @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using Microsoft.Win32.SafeHandles;

namespace CleanCodeShit
{
    // A folder held open without delete sharing. While it is open the folder
    // and every folder above it cannot be renamed, replaced or deleted.
    public sealed class PinnedDirectory : IDisposable
    {
        private SafeFileHandle handle;
        private readonly string path;
        private readonly string identity;

        internal PinnedDirectory(SafeFileHandle handle, string path, string identity)
        {
            this.handle = handle;
            this.path = path;
            this.identity = identity;
        }

        public string Path { get { return path; } }
        public string Identity { get { return identity; } }

        public void Dispose()
        {
            if (handle != null)
            {
                handle.Dispose();
                handle = null;
            }
        }
    }

    public static class Fs
    {
        private const uint GENERIC_READ = 0x80000000;
        private const uint DELETE = 0x00010000;
        private const uint FILE_READ_ATTRIBUTES = 0x80;
        private const uint SYNCHRONIZE = 0x00100000;
        private const uint FILE_SHARE_READ = 1;
        private const uint FILE_SHARE_WRITE = 2;
        private const uint FILE_SHARE_DELETE = 4;
        private const uint OPEN_EXISTING = 3;
        private const uint FILE_FLAG_BACKUP_SEMANTICS = 0x02000000;
        private const uint FILE_FLAG_OPEN_REPARSE_POINT = 0x00200000;
        private const uint ATTRIBUTE_DIRECTORY = 0x10;
        private const uint ATTRIBUTE_REPARSE_POINT = 0x400;
        private const int ERROR_FILE_NOT_FOUND = 2;
        private const int ERROR_PATH_NOT_FOUND = 3;
        private const int ERROR_ACCESS_DENIED = 5;
        private const int ERROR_SHARING_VIOLATION = 32;
        private const int ERROR_DIR_NOT_EMPTY = 145;
        private const int ERROR_ALREADY_EXISTS = 183;
        private const int FILE_DISPOSITION_INFO = 4;
        private const uint MOVEFILE_REPLACE_EXISTING = 1;
        private const uint MOVEFILE_WRITE_THROUGH = 8;

        [StructLayout(LayoutKind.Sequential)]
        private struct ByHandleInfo
        {
            public uint FileAttributes;
            public System.Runtime.InteropServices.ComTypes.FILETIME CreationTime;
            public System.Runtime.InteropServices.ComTypes.FILETIME LastAccessTime;
            public System.Runtime.InteropServices.ComTypes.FILETIME LastWriteTime;
            public uint VolumeSerialNumber;
            public uint FileSizeHigh;
            public uint FileSizeLow;
            public uint NumberOfLinks;
            public uint FileIndexHigh;
            public uint FileIndexLow;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct SecurityAttributes
        {
            public int Length;
            public IntPtr SecurityDescriptor;
            public int InheritHandle;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct DispositionInfo
        {
            [MarshalAs(UnmanagedType.U1)]
            public bool DeleteFile;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern SafeFileHandle CreateFileW(string fileName, uint access, uint share,
            IntPtr securityAttributes, uint disposition, uint flags, IntPtr template);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool GetFileInformationByHandle(SafeFileHandle handle, out ByHandleInfo info);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool SetFileInformationByHandle(SafeFileHandle handle, int informationClass,
            ref DispositionInfo information, uint size);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool CreateDirectoryW(string path, ref SecurityAttributes attributes);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool MoveFileExW(string from, string to, uint flags);

        [DllImport("kernel32.dll")]
        private static extern IntPtr LocalFree(IntPtr memory);

        [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(string sddl,
            uint revision, out IntPtr descriptor, IntPtr size);

        private static string LongPath(string path)
        {
            if (path == null || path.Length < 3 || path[1] != ':' || path[2] != '\\')
            {
                throw new ArgumentException("Only absolute local drive paths are accepted.");
            }
            return @"\\?\" + path;
        }

        private static ByHandleInfo Query(SafeFileHandle handle, string path)
        {
            ByHandleInfo info;
            if (!GetFileInformationByHandle(handle, out info))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Could not read " + path);
            }
            return info;
        }

        private static string ToHex(byte[] bytes)
        {
            char[] digits = new char[bytes.Length * 2];
            const string alphabet = "0123456789abcdef";
            for (int i = 0; i < bytes.Length; i++)
            {
                digits[i * 2] = alphabet[bytes[i] >> 4];
                digits[i * 2 + 1] = alphabet[bytes[i] & 15];
            }
            return new string(digits);
        }

        // Opens a folder without following a link at its last name, refuses a
        // link or a non-folder, and holds the folder open. Null when missing.
        public static PinnedDirectory Pin(string path)
        {
            SafeFileHandle handle = CreateFileW(LongPath(path), FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, IntPtr.Zero);
            if (handle.IsInvalid)
            {
                int error = Marshal.GetLastWin32Error();
                handle.Dispose();
                if (error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND)
                {
                    return null;
                }
                throw new Win32Exception(error, "Could not open " + path);
            }
            try
            {
                ByHandleInfo info = Query(handle, path);
                if ((info.FileAttributes & ATTRIBUTE_REPARSE_POINT) != 0)
                {
                    throw new IOException(path + " is a link, junction or other reparse point.");
                }
                if ((info.FileAttributes & ATTRIBUTE_DIRECTORY) == 0)
                {
                    throw new IOException(path + " is not a folder.");
                }
                string identity = info.VolumeSerialNumber.ToString("x8") + ":"
                    + info.FileIndexHigh.ToString("x8") + info.FileIndexLow.ToString("x8");
                return new PinnedDirectory(handle, path, identity);
            }
            catch
            {
                handle.Dispose();
                throw;
            }
        }

        // The identity a fresh open of the path finds now, or null when missing.
        public static string Identity(string path)
        {
            using (PinnedDirectory pin = Pin(path))
            {
                return pin == null ? null : pin.Identity;
            }
        }

        // Creates one folder with a protected access list that is not inherited
        // from the parent. True when created, false when it already existed.
        public static bool CreatePrivateDirectory(string path, string sddl)
        {
            IntPtr descriptor;
            if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, 1, out descriptor, IntPtr.Zero))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            try
            {
                SecurityAttributes attributes = new SecurityAttributes();
                attributes.Length = Marshal.SizeOf(typeof(SecurityAttributes));
                attributes.SecurityDescriptor = descriptor;
                attributes.InheritHandle = 0;
                if (CreateDirectoryW(LongPath(path), ref attributes))
                {
                    return true;
                }
                int error = Marshal.GetLastWin32Error();
                if (error == ERROR_ALREADY_EXISTS)
                {
                    return false;
                }
                throw new Win32Exception(error, "Could not create " + path);
            }
            finally
            {
                LocalFree(descriptor);
            }
        }

        // Opens a plain file without following a link. Null when missing. A
        // link, a folder or anything else that is not a plain file is refused.
        private static SafeFileHandle OpenRegular(string path, uint access, uint share)
        {
            SafeFileHandle handle = CreateFileW(LongPath(path), access | FILE_READ_ATTRIBUTES, share,
                IntPtr.Zero, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, IntPtr.Zero);
            if (handle.IsInvalid)
            {
                int error = Marshal.GetLastWin32Error();
                handle.Dispose();
                if (error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND)
                {
                    return null;
                }
                throw new Win32Exception(error, "Could not open " + path);
            }
            try
            {
                ByHandleInfo info = Query(handle, path);
                if ((info.FileAttributes & (ATTRIBUTE_REPARSE_POINT | ATTRIBUTE_DIRECTORY)) != 0)
                {
                    throw new IOException(path + " is not a plain file.");
                }
            }
            catch
            {
                handle.Dispose();
                throw;
            }
            return handle;
        }

        // The SHA-256 of a plain file as lowercase hex, or null when missing.
        public static string HashRegularFile(string path)
        {
            SafeFileHandle handle = OpenRegular(path, GENERIC_READ, FILE_SHARE_READ);
            if (handle == null)
            {
                return null;
            }
            using (FileStream stream = new FileStream(handle, FileAccess.Read, 4096, false))
            using (SHA256 sha = SHA256.Create())
            {
                return ToHex(sha.ComputeHash(stream));
            }
        }

        // The bytes of a small plain file, or null when missing.
        public static byte[] ReadRegularFile(string path)
        {
            SafeFileHandle handle = OpenRegular(path, GENERIC_READ, FILE_SHARE_READ);
            if (handle == null)
            {
                return null;
            }
            using (FileStream stream = new FileStream(handle, FileAccess.Read, 4096, false))
            using (MemoryStream copy = new MemoryStream())
            {
                if (stream.Length > 1048576)
                {
                    throw new IOException(path + " is too large to be an install record.");
                }
                stream.CopyTo(copy);
                return copy.ToArray();
            }
        }

        // Deletes a plain file through the same handle that proved what it is.
        // With a hash (null or empty means none), the file is hashed on that
        // handle first and kept when it differs. 0 deleted, 1 missing, 2 changed, 3 not a plain file, 4 in use.
        public static int DeleteRegularFile(string path, string expectedHash)
        {
            SafeFileHandle handle;
            try
            {
                handle = OpenRegular(path, GENERIC_READ | DELETE, FILE_SHARE_READ);
            }
            catch (IOException)
            {
                return 3;
            }
            catch (Win32Exception error)
            {
                if (error.NativeErrorCode == ERROR_SHARING_VIOLATION || error.NativeErrorCode == ERROR_ACCESS_DENIED)
                {
                    return 4;
                }
                throw;
            }
            if (handle == null)
            {
                return 1;
            }
            using (FileStream stream = new FileStream(handle, FileAccess.Read, 4096, false))
            {
                // PowerShell hands a $null string argument over as an empty
                // string, so both mean "no hash to check".
                if (!string.IsNullOrEmpty(expectedHash))
                {
                    string actual;
                    using (SHA256 sha = SHA256.Create())
                    {
                        actual = ToHex(sha.ComputeHash(stream));
                    }
                    if (!string.Equals(actual, expectedHash, StringComparison.OrdinalIgnoreCase))
                    {
                        return 2;
                    }
                }
                DispositionInfo disposition = new DispositionInfo();
                disposition.DeleteFile = true;
                if (!SetFileInformationByHandle(handle, FILE_DISPOSITION_INFO, ref disposition,
                    (uint)Marshal.SizeOf(typeof(DispositionInfo))))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "Could not remove " + path);
                }
                return 0;
            }
        }

        // Removes a folder only when it is a real folder, not a link, and empty.
        public static bool RemoveEmptyDirectory(string path)
        {
            SafeFileHandle handle = CreateFileW(LongPath(path), DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, IntPtr.Zero, OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, IntPtr.Zero);
            if (handle.IsInvalid)
            {
                int error = Marshal.GetLastWin32Error();
                handle.Dispose();
                if (error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND
                    || error == ERROR_SHARING_VIOLATION || error == ERROR_ACCESS_DENIED)
                {
                    return false;
                }
                throw new Win32Exception(error, "Could not open " + path);
            }
            using (handle)
            {
                ByHandleInfo info = Query(handle, path);
                if ((info.FileAttributes & ATTRIBUTE_REPARSE_POINT) != 0
                    || (info.FileAttributes & ATTRIBUTE_DIRECTORY) == 0)
                {
                    return false;
                }
                DispositionInfo disposition = new DispositionInfo();
                disposition.DeleteFile = true;
                if (!SetFileInformationByHandle(handle, FILE_DISPOSITION_INFO, ref disposition,
                    (uint)Marshal.SizeOf(typeof(DispositionInfo))))
                {
                    int error = Marshal.GetLastWin32Error();
                    if (error == ERROR_DIR_NOT_EMPTY)
                    {
                        return false;
                    }
                    throw new Win32Exception(error, "Could not remove " + path);
                }
                return true;
            }
        }

        // Moves a file to a name that must not exist yet.
        public static void MoveNew(string from, string to)
        {
            File.Move(from, to);
        }

        // Moves a file over an existing one.
        public static void MoveReplace(string from, string to)
        {
            if (!MoveFileExW(from, to, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Could not replace " + to);
            }
        }
    }
}
'@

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

function Initialize-Native {
    if ('CleanCodeShit.Fs' -as [type]) { return }
    Add-Type -TypeDefinition $NativeSource -Language CSharp
}

function Send-EnvironmentChange {
    # Tell running programs the environment changed, so a new terminal sees it.
    try {
        if (-not ('CleanCodeShit.Native' -as [type])) {
            Add-Type -Namespace CleanCodeShit -Name Native -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", SetLastError = true, CharSet = System.Runtime.InteropServices.CharSet.Auto)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr hWnd, uint Msg, System.UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out System.UIntPtr lpdwResult);
'@
        }
        $result = [UIntPtr]::Zero
        [void][CleanCodeShit.Native]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$result)
    } catch {
        # Best effort. A new sign-in always picks the change up.
    }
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
                $pin = [CleanCodeShit.Fs]::Pin($prefix)
            } catch {
                throw ('Refusing to use ' + $Path + ': ' + (Get-ErrorText $_))
            }
            $fresh = $false
            if ($null -eq $pin) {
                if (-not $Create) { return $null }
                if ($i -eq 0) { throw ('The drive ' + $prefix + ' does not exist.') }
                try {
                    $made = [CleanCodeShit.Fs]::CreatePrivateDirectory($prefix, (Get-PrivateSddl))
                    $pin = [CleanCodeShit.Fs]::Pin($prefix)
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
            $now = [CleanCodeShit.Fs]::Identity($Chain.Paths[$i])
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
    $bytes = [CleanCodeShit.Fs]::ReadRegularFile($Path)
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
            if ($null -ne [CleanCodeShit.Fs]::HashRegularFile($final)) {
                [CleanCodeShit.Fs]::MoveReplace($temporary, $final)
            } else {
                [CleanCodeShit.Fs]::MoveNew($temporary, $final)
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
        $current = [CleanCodeShit.Fs]::HashRegularFile($path)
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
            [CleanCodeShit.Fs]::MoveReplace($From, $To)
        } else {
            [CleanCodeShit.Fs]::MoveNew($From, $To)
        }
    } catch {
        throw ('Could not replace ' + $To + '. Close any running cleancodeshit or ccsh and try again. ' + (Get-ErrorText $_))
    }
    $placed = [CleanCodeShit.Fs]::HashRegularFile($To)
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
            if ([CleanCodeShit.Fs]::RemoveEmptyDirectory($folder)) {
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
        if (-not [CleanCodeShit.Fs]::CreatePrivateDirectory($staging, (Get-PrivateSddl))) {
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
                    $code = [CleanCodeShit.Fs]::DeleteRegularFile((Join-Path $folder $name), [string] $record.Files[$name])
                    switch ($code) {
                        0 { Write-Step ('Removed ' + $name + '.') }
                        1 { Write-Step ($name + ' was already gone.') }
                        2 { Write-Step ('Left ' + $name + ' alone: it is not the file that was installed.') }
                        3 { Write-Step ('Left ' + $name + ' alone: it is not a plain file.') }
                        default { Write-Step ('Left ' + $name + ' in place: it is in use or Windows refused to remove it.') }
                    }
                }
                Assert-Chain $chain
                [void][CleanCodeShit.Fs]::DeleteRegularFile((Join-Path $folder $RecordName), $null)
            }
            if ($null -ne $stateChain) {
                Assert-Chain $stateChain
                [void][CleanCodeShit.Fs]::DeleteRegularFile((Join-Path $stateDir (Get-StateRecordName $folder)), $null)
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
                        [void][CleanCodeShit.Fs]::DeleteRegularFile($entry, $null)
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
