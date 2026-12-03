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

Uninstall: run with -Uninstall. It removes the files it installed, the PATH
entry, and any empty folders it leaves. Run logs stay unless -RemoveLogs is
given.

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
%LOCALAPPDATA%\Programs\cleancodeshit\bin.

.PARAMETER NoPath
Do not change the user PATH.

.PARAMETER Uninstall
Remove the installed files and the PATH entry instead of installing.

.PARAMETER RemoveLogs
With -Uninstall, also remove the run logs this program wrote.

.PARAMETER UserEnvironmentKey
The registry key under HKEY_CURRENT_USER that holds the user PATH. It exists so
tests can use a scratch key. Leave it alone.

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
    [string] $UserEnvironmentKey = 'Environment'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# A copy attached to a release has this line rewritten with its version.
$StampedVersion = '@VERSION@'
$Repository = 'bankerneel/cleancodeshit'
$Expected = @('cleancodeshit.exe', 'LICENSE', 'README.txt')

function Write-Step([string] $Text) {
    Write-Host ('  ' + $Text)
}

function Get-DefaultInstallDir {
    $local = [Environment]::GetFolderPath('LocalApplicationData')
    if ([string]::IsNullOrWhiteSpace($local)) {
        throw 'Could not find your local application data folder.'
    }
    return (Join-Path $local 'Programs\cleancodeshit\bin')
}

function Format-Dir([string] $Path) {
    # A full path with no trailing separator, for comparing folders.
    return ([IO.Path]::GetFullPath([Environment]::ExpandEnvironmentVariables($Path))).TrimEnd('\')
}

function Get-Sha256([string] $Path) {
    return (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash
}

function Copy-Atomic([string] $From, [string] $To) {
    # Write next to the target, then rename over it, so a failure never leaves
    # a half-written program. A running program cannot be replaced.
    $temporary = $To + '.new'
    Copy-Item -LiteralPath $From -Destination $temporary -Force
    try {
        Move-Item -LiteralPath $temporary -Destination $To -Force
    } catch {
        Remove-Item -LiteralPath $temporary -Force -ErrorAction SilentlyContinue
        throw ('Could not replace ' + $To + '. Close any running cleancodeshit or ccsh and try again.')
    }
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

function Get-UserPath {
    # The raw value, with %VARIABLES% left as written.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($UserEnvironmentKey, $false)
    if ($null -eq $key) { return '' }
    try {
        $value = $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $value) { return '' }
        return [string] $value
    } finally {
        $key.Dispose()
    }
}

function Set-UserPath([string] $Value) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($UserEnvironmentKey)
    try {
        $key.SetValue('Path', $Value, [Microsoft.Win32.RegistryValueKind]::ExpandString)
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

function Add-UserPath([string] $Folder) {
    $raw = Get-UserPath
    $entries = @($raw -split ';' | Where-Object { $_ -ne '' })
    foreach ($entry in $entries) {
        if (Test-SameEntry $entry $Folder) {
            return $false
        }
    }
    Set-UserPath ((@($entries) + $Folder) -join ';')
    return $true
}

function Remove-UserPath([string] $Folder) {
    $raw = Get-UserPath
    $entries = @($raw -split ';' | Where-Object { $_ -ne '' })
    $kept = @($entries | Where-Object { -not (Test-SameEntry $_ $Folder) })
    if ($kept.Count -eq $entries.Count) {
        return $false
    }
    Set-UserPath ($kept -join ';')
    return $true
}

function Add-SessionPath([string] $Folder) {
    foreach ($entry in ($env:Path -split ';')) {
        if (Test-SameEntry $entry $Folder) { return }
    }
    $env:Path = $env:Path.TrimEnd(';') + ';' + $Folder
}

function Remove-EmptyDirectory([string] $Path) {
    if ((Test-Path -LiteralPath $Path -PathType Container) -and
        -not (Get-ChildItem -LiteralPath $Path -Force | Select-Object -First 1)) {
        Remove-Item -LiteralPath $Path -Force
        return $true
    }
    return $false
}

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
    $actual = Get-Sha256 $ArchivePath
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

function Show-AliasHelp {
    Write-Step 'To use the short name anyway, add an alias in your PowerShell profile:'
    Write-Step '    Add-Content -Path $PROFILE -Value ''Set-Alias ccsh cleancodeshit'''
}

function Install-ShortName([string] $Folder, [string] $Staged, [string] $PreviousHash) {
    $short = Join-Path $Folder 'ccsh.exe'
    $foreign = @(
        Get-Command ccsh -All -ErrorAction SilentlyContinue | Where-Object {
            -not ($_.CommandType -eq 'Application' -and ((Format-Dir $_.Source) -ieq (Format-Dir $short)))
        }
    )
    if ($foreign.Count -gt 0) {
        Write-Step 'A different command named ccsh is already on this machine, so ccsh.exe was not installed.'
        Show-AliasHelp
        return
    }
    if (Test-Path -LiteralPath $short -PathType Leaf) {
        $existing = Get-Sha256 $short
        if (($existing -ine (Get-Sha256 $Staged)) -and ($existing -ine $PreviousHash)) {
            Write-Step 'A different ccsh.exe is already in the install folder, so it was left alone.'
            Show-AliasHelp
            return
        }
    }
    Copy-Atomic $Staged $short
    Write-Step 'Installed ccsh.exe, a copy of cleancodeshit.exe.'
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
    if ([string]::IsNullOrWhiteSpace($InstallDir)) { $InstallDir = Get-DefaultInstallDir }
    $folder = Format-Dir $InstallDir
    if ([string]::IsNullOrWhiteSpace($Source)) {
        $Source = 'https://github.com/' + $Repository + '/releases/download/v' + $Version
    }

    $work = Join-Path ([IO.Path]::GetTempPath()) ('cleancodeshit-install-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $archive = Join-Path $work $archiveName
        $sums = Join-Path $work 'SHA256SUMS'
        Get-ReleaseFile $Source $archiveName $archive
        Get-ReleaseFile $Source 'SHA256SUMS' $sums
        Test-Checksum $sums $archiveName $archive
        Write-Step ('Checked ' + $archiveName + ' against SHA256SUMS.')

        $staged = Join-Path $work 'files'
        New-Item -ItemType Directory -Path $staged | Out-Null
        Expand-Release $archive $staged
        $program = Join-Path $staged 'cleancodeshit.exe'
        $reported = (& $program --version | Out-String).Trim()
        if ($reported -ne ('cleancodeshit ' + $Version)) {
            throw ('The program reports "' + $reported + '", not "cleancodeshit ' + $Version + '". Nothing was installed.')
        }

        New-Item -ItemType Directory -Path $folder -Force | Out-Null
        $target = Join-Path $folder 'cleancodeshit.exe'
        $previousHash = ''
        if (Test-Path -LiteralPath $target -PathType Leaf) { $previousHash = Get-Sha256 $target }
        Copy-Atomic $program $target
        foreach ($name in @('LICENSE', 'README.txt')) {
            $from = Join-Path $staged $name
            if (Test-Path -LiteralPath $from -PathType Leaf) {
                Copy-Item -LiteralPath $from -Destination (Join-Path $folder $name) -Force
            }
        }
        Write-Step ('Installed ' + $target)
        Install-ShortName $folder $program $previousHash

        if ($NoPath) {
            Write-Step ('Left your PATH alone. Add ' + $folder + ' to it to run the command by name.')
        } elseif (Add-UserPath $folder) {
            Add-SessionPath $folder
            Write-Step 'Added the install folder to your user PATH. Open a new terminal for other windows to see it.'
        } else {
            Add-SessionPath $folder
            Write-Step 'The install folder is already on your user PATH.'
        }
        Write-Host ''
        Write-Step ('Done. Try: cleancodeshit --list    (or ccsh --list)')
        Write-Step ('To remove it later: .\install.ps1 -Uninstall')
    } finally {
        if ((Split-Path -Leaf $work) -like 'cleancodeshit-install-*') {
            Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

function Invoke-Uninstall {
    if ([string]::IsNullOrWhiteSpace($InstallDir)) { $InstallDir = Get-DefaultInstallDir }
    $folder = Format-Dir $InstallDir
    $program = Join-Path $folder 'cleancodeshit.exe'
    $short = Join-Path $folder 'ccsh.exe'

    $programHash = ''
    if (Test-Path -LiteralPath $program -PathType Leaf) { $programHash = Get-Sha256 $program }
    if (Test-Path -LiteralPath $short -PathType Leaf) {
        if ($programHash -ne '' -and (Get-Sha256 $short) -ieq $programHash) {
            Remove-Item -LiteralPath $short -Force
            Write-Step 'Removed ccsh.exe.'
        } else {
            Write-Step 'Left ccsh.exe alone: it is not a copy of the installed cleancodeshit.exe.'
        }
    }
    if ($programHash -ne '') {
        Remove-Item -LiteralPath $program -Force
        Write-Step 'Removed cleancodeshit.exe.'
    } else {
        Write-Step ('No cleancodeshit.exe in ' + $folder + '.')
    }
    foreach ($name in @('LICENSE', 'README.txt', 'cleancodeshit.exe.new', 'ccsh.exe.new')) {
        Remove-Item -LiteralPath (Join-Path $folder $name) -Force -ErrorAction SilentlyContinue
    }
    if (Remove-EmptyDirectory $folder) {
        $parent = Split-Path -Parent $folder
        if ((Split-Path -Leaf $folder) -ieq 'bin' -and (Split-Path -Leaf $parent) -ieq 'cleancodeshit') {
            [void](Remove-EmptyDirectory $parent)
        }
        Write-Step 'Removed the empty install folder.'
    } elseif (Test-Path -LiteralPath $folder -PathType Container) {
        Write-Step ('Left ' + $folder + ' in place: it holds other files.')
    }
    if (-not $NoPath) {
        if (Remove-UserPath $folder) {
            Write-Step 'Removed the install folder from your user PATH.'
        }
    }
    if ($RemoveLogs) {
        $local = [Environment]::GetFolderPath('LocalApplicationData')
        $logs = Join-Path $local 'cleancodeshit\logs'
        if (Test-Path -LiteralPath $logs -PathType Container) {
            foreach ($file in Get-ChildItem -LiteralPath $logs -File -Force) {
                if ($file.Name -match '^cleancodeshit-\d{8}-\d{6}\.[0-9a-z]{6}$') {
                    Remove-Item -LiteralPath $file.FullName -Force
                }
            }
            [void](Remove-EmptyDirectory $logs)
            [void](Remove-EmptyDirectory (Join-Path $local 'cleancodeshit'))
            Write-Step 'Removed the run logs.'
        }
    } else {
        Write-Step 'Left the run logs in place. Add -RemoveLogs to remove them.'
    }
    Write-Host ''
    Write-Step 'Uninstalled.'
}

if ($Uninstall) {
    Invoke-Uninstall
} else {
    Invoke-Install
}
