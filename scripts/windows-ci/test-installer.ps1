[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $InstallScript,
    # A built cleancodeshit.exe whose --version matches -Version.
    [Parameter(Mandatory)]
    [string] $Executable,
    [Parameter(Mandatory)]
    [string] $Version
)

# Exercises packaging/windows/install.ps1 against a release folder built here.
# Everything happens under a scratch directory, a scratch stand-in for
# %LOCALAPPDATA% (a fresh one per case, because the installer keeps one record)
# and a scratch registry key, so the real install folder, user PATH, record and
# logs are never touched. The script also runs on a developer machine for that
# reason. Note that the installer checks every folder from the drive root down,
# so a machine whose temp folder lets other accounts change it is refused.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$install = (Resolve-Path -LiteralPath $InstallScript).Path
$exe = (Resolve-Path -LiteralPath $Executable).Path
$architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
$arch = if ($architecture -eq 'Arm64') { 'aarch64' } else { 'x86_64' }
$archiveName = "cleancodeshit-$Version-windows-$arch.zip"
$root = Join-Path ([IO.Path]::GetTempPath()) ('ccs-installer-test-' + [guid]::NewGuid().ToString('N'))
$scratchKey = 'Software\ccs-installer-test-' + [guid]::NewGuid().ToString('N')
$savedPath = $env:Path
$savedPathExt = $env:PATHEXT
$failures = New-Object System.Collections.Generic.List[string]
$junctions = New-Object System.Collections.Generic.List[string]
$script:localRoot = $null
$script:localCount = 0
$strangers = 'S-1-5-32-545'

function Assert-That([bool] $Condition, [string] $Message) {
    if ($Condition) {
        Write-Host ("ok   " + $Message)
    } else {
        Write-Host ("FAIL " + $Message)
        $failures.Add($Message)
    }
}

function New-PrivateRoot([string] $Path) {
    # A folder whose access list is not inherited and names only the current
    # account, SYSTEM and Administrators, so what is built below it does not
    # depend on what the temp folder happens to grant.
    New-Item -ItemType Directory -Path $Path | Out-Null
    $acl = New-Object System.Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    $sids = @(
        [Security.Principal.WindowsIdentity]::GetCurrent().User,
        (New-Object Security.Principal.SecurityIdentifier 'S-1-5-18'),
        (New-Object Security.Principal.SecurityIdentifier 'S-1-5-32-544')
    )
    foreach ($sid in $sids) {
        $acl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')))
    }
    Set-Acl -LiteralPath $Path -AclObject $acl
}

function Get-AccessSecurity([string] $Path) {
    # Only the access section is read and written, so no extra privilege is
    # needed. This script runs under Windows PowerShell and PowerShell 7, which
    # expose the calls differently.
    $sections = [Security.AccessControl.AccessControlSections]::Access
    $container = Test-Path -LiteralPath $Path -PathType Container
    if ($null -ne [IO.Directory].GetMethod('GetAccessControl', [Type[]] @([string], [Security.AccessControl.AccessControlSections]))) {
        if ($container) { return [IO.Directory]::GetAccessControl($Path, $sections) }
        return [IO.File]::GetAccessControl($Path, $sections)
    }
    if ($container) { return [IO.FileSystemAclExtensions]::GetAccessControl((New-Object IO.DirectoryInfo $Path), $sections) }
    return [IO.FileSystemAclExtensions]::GetAccessControl((New-Object IO.FileInfo $Path), $sections)
}

function Set-AccessSecurity([string] $Path, $Security) {
    $container = Test-Path -LiteralPath $Path -PathType Container
    if ($null -ne [IO.Directory].GetMethod('SetAccessControl', [Type[]] @([string], [Security.AccessControl.DirectorySecurity]))) {
        if ($container) { [IO.Directory]::SetAccessControl($Path, $Security) } else { [IO.File]::SetAccessControl($Path, $Security) }
        return
    }
    if ($container) {
        [IO.FileSystemAclExtensions]::SetAccessControl((New-Object IO.DirectoryInfo $Path), $Security)
    } else {
        [IO.FileSystemAclExtensions]::SetAccessControl((New-Object IO.FileInfo $Path), $Security)
    }
}

function Grant-Access([string] $Path, [string] $Sid, [string] $Rights, [string] $Inherit = 'None', [string] $Propagation = 'None') {
    $rule = New-Object System.Security.AccessControl.FileSystemAccessRule((New-Object Security.Principal.SecurityIdentifier $Sid), $Rights, $Inherit, $Propagation, 'Allow')
    $security = Get-AccessSecurity $Path
    $security.AddAccessRule($rule)
    Set-AccessSecurity $Path $security
}

function Revoke-Access([string] $Path, [string] $Sid) {
    $security = Get-AccessSecurity $Path
    foreach ($rule in @($security.GetAccessRules($true, $false, [Security.Principal.SecurityIdentifier]) | Where-Object { $_.IdentityReference.Value -eq $Sid })) {
        [void] $security.RemoveAccessRule($rule)
    }
    Set-AccessSecurity $Path $security
}

function New-Junction([string] $Link, [string] $Target) {
    New-Item -ItemType Junction -Path $Link -Target $Target | Out-Null
    $junctions.Add($Link)
}

function Remove-Junction([string] $Link) {
    # rmdir removes the link itself and never the folder it points at.
    cmd.exe /c rmdir "$Link" | Out-Null
    [void] $junctions.Remove($Link)
}

function Use-FreshLocalRoot {
    # The installer keeps one record in the local data folder, so each case that
    # installs gets a folder of its own.
    $script:localCount++
    $script:localRoot = Join-Path $root ('local-' + $script:localCount)
    New-Item -ItemType Directory -Path $script:localRoot | Out-Null
}

function Get-StateDir { return (Join-Path $script:localRoot 'cleancodeshit') }

function Get-RecordPath { return (Join-Path (Get-StateDir) 'install-record.json') }

function Get-Record {
    $path = Get-RecordPath
    if (-not (Test-Path -LiteralPath $path)) { return $null }
    return (Get-Content -LiteralPath $path -Raw | ConvertFrom-Json)
}

function Get-RecordFiles {
    # The file names the install record lists, or $null without a record.
    $record = Get-Record
    if ($null -eq $record) { return $null }
    return @($record.files | ForEach-Object { $_.name })
}

function New-Release([string] $Folder, [string[]] $Extra = @(), [string] $ArchiveFile = $archiveName) {
    New-Item -ItemType Directory -Path $Folder -Force | Out-Null
    $stage = Join-Path $Folder 'stage'
    New-Item -ItemType Directory -Path $stage -Force | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'cleancodeshit.exe')
    Set-Content -LiteralPath (Join-Path $stage 'LICENSE') -Value 'MIT'
    Set-Content -LiteralPath (Join-Path $stage 'README.txt') -Value 'readme'
    foreach ($name in $Extra) {
        Set-Content -LiteralPath (Join-Path $stage $name) -Value 'extra'
    }
    $zip = Join-Path $Folder $ArchiveFile
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -Force
    Remove-Item -LiteralPath $stage -Recurse -Force
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
    Set-Content -LiteralPath (Join-Path $Folder 'SHA256SUMS') -Value "$hash  $ArchiveFile" -Encoding ascii
}

function Invoke-Installer([hashtable] $Arguments) {
    # Run in a child so a throw or an exit cannot end this script. The child's
    # error text arrives on stderr, which must not stop this script.
    $ErrorActionPreference = 'Continue'
    $given = @{} + $Arguments
    if (-not $given.ContainsKey('LocalDataRoot')) { $given['LocalDataRoot'] = $script:localRoot }
    $powershell = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
    $list = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $install)
    foreach ($entry in $given.GetEnumerator()) {
        $list += "-$($entry.Key)"
        if ($entry.Value -isnot [bool]) { $list += [string] $entry.Value }
    }
    $output = & $powershell @list 2>&1 | Out-String
    return [pscustomobject]@{ Code = $LASTEXITCODE; Text = $output }
}

function Test-Output([string] $Text, [string] $Needle) {
    # Whether the output holds the text. A refusal reaches the output as an error
    # message, which the host may wrap at its width, so whitespace is ignored.
    $flat = [regex]::Replace($Text, '\s', '')
    return $flat.Contains([regex]::Replace($Needle, '\s', ''))
}

function Get-MachineSid {
    # The account domain SID of this computer: any local account's SID without
    # its last part.
    $account = Get-CimInstance -ClassName Win32_UserAccount -Filter 'LocalAccount=True' | Select-Object -First 1
    return ([string] (New-Object Security.Principal.SecurityIdentifier($account.SID)).AccountDomainSid.Value)
}

function Get-ScratchPath {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($scratchKey)
    try {
        $raw = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $raw) { return [pscustomobject]@{ Exists = $false; Raw = ''; Kind = '' } }
        return [pscustomobject]@{ Exists = $true; Raw = [string] $raw; Kind = $key.GetValueKind('Path').ToString() }
    } finally {
        $key.Dispose()
    }
}

function Set-ScratchPath([string] $Value, [string] $Kind) {
    # An empty kind removes the value.
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($scratchKey)
    try {
        if ($Kind -eq '') {
            $key.DeleteValue('Path', $false)
        } else {
            $key.SetValue('Path', $Value, [Microsoft.Win32.RegistryValueKind] $Kind)
        }
    } finally {
        $key.Dispose()
    }
}

try {
    New-PrivateRoot $root
    # A path with no ccsh on it, so the short name is installed.
    $env:Path = Join-Path $env:SystemRoot 'System32'

    # 1. A clean install: checksum verified, files installed, ccsh.exe copied, one
    # record in the local data folder and nothing else left behind.
    Use-FreshLocalRoot
    $release = Join-Path $root 'release'
    New-Release $release
    $dir = Join-Path $root 'bin'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $dir; NoPath = $true }
    Assert-That ($run.Code -eq 0) "install succeeds (exit $($run.Code))"
    if ($run.Code -ne 0) { Write-Host $run.Text }
    Assert-That ($run.Text -match 'Checked .* against SHA256SUMS') 'install reports the checksum check'
    Assert-That (Test-Path (Join-Path $dir 'cleancodeshit.exe')) 'cleancodeshit.exe is installed'
    Assert-That (Test-Path (Join-Path $dir 'ccsh.exe')) 'ccsh.exe is installed beside it'
    $versionLine = (& (Join-Path $dir 'cleancodeshit.exe') --version | Out-String).Trim()
    Assert-That ($versionLine -eq "cleancodeshit $Version") "installed program prints 'cleancodeshit $Version'"
    $shortVersion = (& (Join-Path $dir 'ccsh.exe') --version | Out-String).Trim()
    Assert-That ($shortVersion -eq "cleancodeshit $Version") 'ccsh --version is the canonical line'
    $shortHelp = (& (Join-Path $dir 'ccsh.exe') --help | Out-String)
    Assert-That ($shortHelp.StartsWith("ccsh $Version")) 'ccsh --help shows the name ccsh'
    Assert-That ($run.Text -match 'Left your PATH alone') '-NoPath leaves PATH alone'
    Assert-That (-not (@(Get-ChildItem -LiteralPath $dir -Force) | Where-Object { $_.Name -like '.ccs-staging-*' })) 'no staging folder is left behind'
    Assert-That (-not (Test-Path (Join-Path $dir 'install-record.json'))) 'there is no record copy in the install folder'
    $recordFiles = Get-RecordFiles
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -contains 'cleancodeshit.exe') -and ($recordFiles -contains 'ccsh.exe')) 'the one record lists the files that were created'
    $record = Get-Record
    $exeHash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $dir 'cleancodeshit.exe')).Hash.ToLowerInvariant()
    $exeEntry = @($record.files | Where-Object { $_.name -eq 'cleancodeshit.exe' })[0]
    Assert-That (($exeEntry.sha256 -eq $exeHash) -and ($exeEntry.state -eq 'done')) 'the record holds the SHA-256 of the installed program, marked done'
    Assert-That (@(Get-ChildItem -LiteralPath (Get-StateDir) -Force | Where-Object { $_.Name -like '*.tmp' }).Count -eq 0) 'no temporary record file is left behind'
    $recordAcl = Get-Acl -LiteralPath (Get-RecordPath)
    Assert-That ($recordAcl.AreAccessRulesProtected) 'the record has a protected access list'
    $dirAcl = Get-Acl -LiteralPath $dir
    $dirSids = @($dirAcl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | ForEach-Object { $_.IdentityReference.Value } | Sort-Object -Unique)
    Assert-That ($dirAcl.AreAccessRulesProtected -and ($dirSids.Count -eq 3) -and ($dirSids -contains 'S-1-5-18') -and ($dirSids -contains 'S-1-5-32-544')) 'the folder the installer made has a protected list for you, SYSTEM and Administrators only'
    $stateAcl = Get-Acl -LiteralPath (Get-StateDir)
    Assert-That ($stateAcl.AreAccessRulesProtected) 'the record folder has a protected access list'

    # 2. A second install over the first replaces both copies and keeps owning them.
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $dir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'reinstall succeeds'
    Assert-That (-not (Test-Path (Join-Path $dir 'cleancodeshit.exe.new'))) 'no .new file is left behind'
    $recordFiles = Get-RecordFiles
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -contains 'ccsh.exe')) 'a reinstall keeps owning the files it created'
    $other = Join-Path $root 'bin-elsewhere'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $other; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'already installed')) 'an install into another folder is refused while one is recorded'
    Assert-That (-not (Test-Path -LiteralPath $other)) 'nothing was made for the refused install'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $other; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'not in')) 'an uninstall for another folder is refused'
    $run = Invoke-Installer @{ Uninstall = $true; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall without -InstallDir uses the folder in the record'
    Assert-That (-not (Test-Path -LiteralPath $dir)) 'uninstall removes the folder it created'
    Assert-That (-not (Test-Path -LiteralPath (Get-StateDir))) 'uninstall removes the record and the empty record folder'

    # 3. A tampered archive is refused and installs nothing.
    Use-FreshLocalRoot
    $tampered = Join-Path $root 'tampered'
    New-Release $tampered
    $bytes = [IO.File]::ReadAllBytes((Join-Path $tampered $archiveName))
    $bytes[$bytes.Length - 1] = $bytes[$bytes.Length - 1] -bxor 0xFF
    [IO.File]::WriteAllBytes((Join-Path $tampered $archiveName), $bytes)
    $freshDir = Join-Path $root 'bin-tampered'
    $run = Invoke-Installer @{ Version = $Version; Source = $tampered; InstallDir = $freshDir; NoPath = $true }
    Assert-That ($run.Code -ne 0) 'a tampered archive fails'
    Assert-That ($run.Text -match 'Checksum mismatch') 'the failure says the checksum does not match'
    Assert-That (-not (Test-Path (Join-Path $freshDir 'cleancodeshit.exe'))) 'nothing was installed from a tampered archive'
    Assert-That (-not (Test-Path -LiteralPath $freshDir)) 'the folder created for the failed install is taken back'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'a failed first install leaves no record'

    # 4. A sums file that does not list the archive is refused.
    $unlisted = Join-Path $root 'unlisted'
    New-Release $unlisted
    Set-Content -LiteralPath (Join-Path $unlisted 'SHA256SUMS') -Value ('0' * 64 + '  something-else.zip') -Encoding ascii
    $run = Invoke-Installer @{ Version = $Version; Source = $unlisted; InstallDir = (Join-Path $root 'bin-unlisted'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'does not list')) 'an unlisted archive is refused'

    # 5. An archive with an unexpected entry is refused.
    $extra = Join-Path $root 'extra'
    New-Release $extra @('surprise.dll')
    $extraDir = Join-Path $root 'bin-extra'
    $run = Invoke-Installer @{ Version = $Version; Source = $extra; InstallDir = $extraDir; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'unexpected entry')) 'an unexpected archive entry is refused'
    Assert-That (-not (Test-Path (Join-Path $extraDir 'cleancodeshit.exe'))) 'nothing was installed from it'

    # 6. A version that does not match the program is refused.
    $wrong = Join-Path $root 'wrong'
    $wrongVersion = '9.9.9'
    $wrongArchive = "cleancodeshit-$wrongVersion-windows-$arch.zip"
    New-Release $wrong @() $wrongArchive
    $run = Invoke-Installer @{ Version = $wrongVersion; Source = $wrong; InstallDir = (Join-Path $root 'bin-wrong'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'The program reports')) 'a version mismatch is refused'

    # 7. Bad versions, a missing version and a bad folder name are refused.
    $run = Invoke-Installer @{ Version = '..\evil'; Source = $release; InstallDir = (Join-Path $root 'bin-bad'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'is not a version')) 'a path-like version is refused'
    $run = Invoke-Installer @{ Source = $release; InstallDir = (Join-Path $root 'bin-none'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Say which release')) 'a missing version asks which release'
    $run = Invoke-Installer @{ Version = $Version; Source = 'http://example.invalid/x'; InstallDir = (Join-Path $root 'bin-http'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'folder or an https address')) 'plain http is refused'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = (Join-Path $root 'bin<bad'); NoPath = $true }
    Assert-That ($run.Code -ne 0) 'a folder name Windows cannot use is an error, not a missing folder'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'it leaves no record'

    # 8. A different ccsh already on PATH is never replaced or shadowed.
    Use-FreshLocalRoot
    $foreign = Join-Path $root 'foreign'
    New-Item -ItemType Directory -Path $foreign | Out-Null
    Set-Content -LiteralPath (Join-Path $foreign 'ccsh.cmd') -Value '@echo foreign'
    $env:Path = $foreign + ';' + (Join-Path $env:SystemRoot 'System32')
    $env:PATHEXT = '.COM;.EXE;.BAT;.CMD'
    $foreignDir = Join-Path $root 'bin-foreign'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $foreignDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install succeeds beside a foreign ccsh'
    Assert-That (Test-Path (Join-Path $foreignDir 'cleancodeshit.exe')) 'cleancodeshit.exe is still installed'
    Assert-That (-not (Test-Path (Join-Path $foreignDir 'ccsh.exe'))) 'ccsh.exe is not installed over a foreign command'
    Assert-That ($run.Text -match 'Set-Alias ccsh cleancodeshit') 'the alias instruction is printed'
    Assert-That ((Get-Content -LiteralPath (Join-Path $foreign 'ccsh.cmd')) -eq '@echo foreign') 'the foreign command is untouched'
    $env:Path = Join-Path $env:SystemRoot 'System32'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $foreignDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall beside a foreign ccsh succeeds'

    # 9. A different ccsh.exe already in the install folder is left alone.
    Use-FreshLocalRoot
    $ownDir = Join-Path $root 'bin-own'
    New-Item -ItemType Directory -Path $ownDir | Out-Null
    Set-Content -LiteralPath (Join-Path $ownDir 'ccsh.exe') -Value 'not ours'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $ownDir; NoPath = $true }
    Assert-That ((Get-Content -LiteralPath (Join-Path $ownDir 'ccsh.exe')) -eq 'not ours') 'a different ccsh.exe in the folder is not overwritten'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $ownDir; NoPath = $true }
    Assert-That (Test-Path (Join-Path $ownDir 'ccsh.exe')) 'uninstall leaves a ccsh.exe that is not a copy'
    Assert-That (-not (Test-Path (Join-Path $ownDir 'cleancodeshit.exe'))) 'uninstall removes cleancodeshit.exe'

    # 10. PATH: user PATH only, %VARIABLES% preserved, added once, removed on uninstall.
    Use-FreshLocalRoot
    Set-ScratchPath '%SystemRoot%\Scratch;C:\Existing' 'ExpandString'
    $pathDir = Join-Path $root 'bin-path'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $pathDir; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'install with PATH succeeds'
    $state = Get-ScratchPath
    $raw = $state.Raw
    Assert-That ($raw.StartsWith('%SystemRoot%\Scratch;C:\Existing;')) 'existing PATH entries are kept as written, with %VARIABLES% unexpanded'
    Assert-That ($raw.EndsWith($pathDir)) 'the install folder is appended to the user PATH'
    Assert-That ($state.Kind -eq 'ExpandString') 'the PATH value stays expandable'
    Assert-That ((Get-Record).path.state -eq 'done') 'the record says the PATH segment was added'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $pathDir; UserEnvironmentKey = $scratchKey }
    $again = (Get-ScratchPath).Raw
    Assert-That ($again -eq $raw) 'a second install adds nothing to PATH'
    Assert-That ($run.Text -match 'already on your user PATH') 'the second install says so'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $pathDir; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'uninstall succeeds'
    $after = (Get-ScratchPath).Raw
    Assert-That ($after -eq '%SystemRoot%\Scratch;C:\Existing') 'uninstall removes only its own PATH entry'
    Assert-That (-not (Test-Path (Join-Path $pathDir 'cleancodeshit.exe'))) 'uninstall removed the program'
    Assert-That (-not (Test-Path (Join-Path $pathDir 'ccsh.exe'))) 'uninstall removed the ccsh copy'
    Assert-That (-not (Test-Path $pathDir)) 'uninstall removed the empty install folder'

    # 11. Nothing here ever touched the machine PATH.
    $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    Assert-That (-not ($machine -like "*$root*")) 'the machine PATH was never changed'

    # 12. A reused install folder: files the installer did not create are never
    # overwritten and never removed, and the folder's own access list is not rewritten.
    Use-FreshLocalRoot
    $reuse = Join-Path $root 'bin-reuse'
    New-Item -ItemType Directory -Path $reuse | Out-Null
    Set-Content -LiteralPath (Join-Path $reuse 'LICENSE') -Value 'their license'
    Set-Content -LiteralPath (Join-Path $reuse 'README.txt') -Value 'their readme'
    Set-Content -LiteralPath (Join-Path $reuse 'notes.txt') -Value 'their notes'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $reuse; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install into a folder that already holds other files succeeds'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'LICENSE')) -eq 'their license') 'a LICENSE that was already there is not overwritten'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'README.txt')) -eq 'their readme') 'a README.txt that was already there is not overwritten'
    $recordFiles = Get-RecordFiles
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -notcontains 'LICENSE') -and ($recordFiles -notcontains 'README.txt')) 'the record does not claim files it did not create'
    Assert-That (-not (Get-Acl -LiteralPath $reuse).AreAccessRulesProtected) 'a folder the installer did not make keeps its own access list'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $reuse; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall from a reused folder succeeds'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'LICENSE')) -eq 'their license') 'uninstall keeps a LICENSE it did not install'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'README.txt')) -eq 'their readme') 'uninstall keeps a README.txt it did not install'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'notes.txt')) -eq 'their notes') 'uninstall keeps an unrelated file'
    Assert-That (-not (Test-Path (Join-Path $reuse 'cleancodeshit.exe'))) 'uninstall still removes the program it installed'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'uninstall removes the record it wrote'
    Assert-That (Test-Path -LiteralPath $reuse -PathType Container) 'uninstall keeps a folder it did not create'

    # 13. A cleancodeshit.exe the installer did not install stops the install.
    Use-FreshLocalRoot
    $theirExe = Join-Path $root 'bin-their-exe'
    New-Item -ItemType Directory -Path $theirExe | Out-Null
    Set-Content -LiteralPath (Join-Path $theirExe 'cleancodeshit.exe') -Value 'their program'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $theirExe; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing to overwrite')) 'an existing cleancodeshit.exe that is not ours stops the install'
    Assert-That ((Get-Content -LiteralPath (Join-Path $theirExe 'cleancodeshit.exe')) -eq 'their program') 'that file is untouched'
    Assert-That (-not (Test-Path (Join-Path $theirExe 'ccsh.exe'))) 'nothing else was installed beside it'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'no record was left'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $theirExe; NoPath = $true }
    Assert-That ((Get-Content -LiteralPath (Join-Path $theirExe 'cleancodeshit.exe')) -eq 'their program') 'uninstall without a record removes nothing'

    # 14. A foreign ccsh.exe that is byte for byte the same program is still not ours.
    Use-FreshLocalRoot
    $identical = Join-Path $root 'bin-identical'
    New-Item -ItemType Directory -Path $identical | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $identical 'ccsh.exe')
    $identicalHash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $identical 'ccsh.exe')).Hash
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $identical; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install beside an identical foreign ccsh.exe succeeds'
    Assert-That ($run.Text -match 'did not create') 'the installer says it left that ccsh.exe alone'
    $recordFiles = Get-RecordFiles
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -notcontains 'ccsh.exe')) 'the record does not claim the identical ccsh.exe'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $identical; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall beside an identical foreign ccsh.exe succeeds'
    Assert-That ((Test-Path (Join-Path $identical 'ccsh.exe')) -and ((Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $identical 'ccsh.exe')).Hash -eq $identicalHash)) 'the identical foreign ccsh.exe is kept'

    # 15. A recorded file that changed after the install is kept.
    Use-FreshLocalRoot
    $changed = Join-Path $root 'bin-changed'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $changed; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the changed-file check succeeds'
    Add-Content -LiteralPath (Join-Path $changed 'LICENSE') -Value 'my edit'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $changed; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall with a changed file succeeds'
    Assert-That (Test-Path (Join-Path $changed 'LICENSE')) 'a recorded file that changed is kept'
    Assert-That ($run.Text -match 'Left LICENSE alone') 'the uninstall reports that it kept it'
    Assert-That (-not (Test-Path (Join-Path $changed 'cleancodeshit.exe'))) 'the unchanged recorded files are removed'

    # 16. Links are refused: the install folder itself, a folder above it and the
    # log folder. Nothing is written or removed through them.
    Use-FreshLocalRoot
    $linkTarget = Join-Path $root 'link-target'
    New-Item -ItemType Directory -Path $linkTarget | Out-Null
    Set-Content -LiteralPath (Join-Path $linkTarget 'victim.txt') -Value 'victim'
    $binLink = Join-Path $root 'bin-link'
    New-Junction $binLink $linkTarget
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $binLink; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'a junction as the install folder is refused'
    Assert-That (@(Get-ChildItem -LiteralPath $linkTarget -Force).Count -eq 1) 'nothing was written through the junction'
    Remove-Junction $binLink

    $rootLinkTarget = Join-Path $root 'root-link-target'
    New-Item -ItemType Directory -Path $rootLinkTarget | Out-Null
    $rootLink = Join-Path $root 'root-link'
    New-Junction $rootLink $rootLinkTarget
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = (Join-Path $rootLink 'bin'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'a junction above the install folder is refused'
    Assert-That (@(Get-ChildItem -LiteralPath $rootLinkTarget -Force).Count -eq 0) 'nothing was created through the junction above it'
    Remove-Junction $rootLink

    $logDir = Join-Path $root 'bin-logs'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $logDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the log folder check succeeds'
    $logsDir = Join-Path (Get-StateDir) 'logs'
    $logsVictim = Join-Path $root 'logs-victim'
    New-Item -ItemType Directory -Path $logsVictim | Out-Null
    $victimLog = Join-Path $logsVictim 'cleancodeshit-20230101-000000.aaaaaa'
    Set-Content -LiteralPath $victimLog -Value 'victim log'
    New-Junction $logsDir $logsVictim
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $logDir; NoPath = $true; RemoveLogs = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) '-RemoveLogs through a junction at logs is refused'
    Assert-That (Test-Path -LiteralPath $victimLog) 'the log file behind the junction is untouched'
    Assert-That (Test-Path (Join-Path $logDir 'cleancodeshit.exe')) 'a refused uninstall changes nothing'
    Remove-Junction $logsDir

    # 17. -RemoveLogs removes only logs with provenance: a plain file in the
    # checked log folder whose first line, written by the program, carries this
    # install's id from the record. Everything else is listed and left.
    $installId = [string] (Get-Record).installId
    Assert-That ($installId -match '^[0-9a-f]{32}$') 'the record holds a random install id'
    $otherId = ('0' * 32)
    New-Item -ItemType Directory -Path $logsDir | Out-Null
    $header = "cleancodeshit $Version run at 2023-01-01 00:00:00 UTC install "
    $ownLog = Join-Path $logsDir 'cleancodeshit-20230101-000000.aaaaaa'
    $namedOnly = Join-Path $logsDir 'cleancodeshit-20230101-000002.cccccc'
    $otherInstall = Join-Path $logsDir 'cleancodeshit-20230101-000003.dddddd'
    $noId = Join-Path $logsDir 'cleancodeshit-20230101-000004.eeeeee'
    $idLater = Join-Path $logsDir 'cleancodeshit-20230101-000005.ffffff'
    Set-Content -LiteralPath $ownLog -Value ($header + $installId), 'linux x86_64'
    Set-Content -LiteralPath $namedOnly -Value 'log'
    Set-Content -LiteralPath $otherInstall -Value ($header + $otherId)
    Set-Content -LiteralPath $noId -Value "cleancodeshit $Version run at 2023-01-01 00:00:00 UTC"
    Set-Content -LiteralPath $idLater -Value 'cleancodeshit', ($header + $installId)
    Set-Content -LiteralPath (Join-Path $logsDir 'cleancodeshit-latest.log') -Value 'mine'
    New-Item -ItemType Directory -Path (Join-Path $logsDir 'cleancodeshit-20230101-000001.bbbbbb') | Out-Null
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $logDir; NoPath = $true; RemoveLogs = $true }
    Assert-That ($run.Code -eq 0) '-RemoveLogs on a real log folder succeeds'
    Assert-That (-not (Test-Path -LiteralPath $ownLog)) 'a log whose first line carries the install id is removed'
    Assert-That (Test-Path -LiteralPath $namedOnly) 'a file that is only named like a log is kept'
    Assert-That (Test-Path -LiteralPath $otherInstall) 'a log written under another install id is kept'
    Assert-That (Test-Path -LiteralPath $noId) 'a log without an install id is kept'
    Assert-That (Test-Path -LiteralPath $idLater) 'a file with the id only on a later line is kept'
    Assert-That (Test-Path (Join-Path $logsDir 'cleancodeshit-latest.log')) 'a file that does not match the log name is kept'
    Assert-That (Test-Path (Join-Path $logsDir 'cleancodeshit-20230101-000001.bbbbbb') -PathType Container) 'a folder named like a log is kept'
    Assert-That (($run.Text -match 'Removed 1 run log') -and ($run.Text -match 'cleancodeshit-20230101-000002.cccccc') -and ($run.Text -match 'nothing shows this install wrote them')) 'the files that were left are listed'
    Remove-Item -LiteralPath $logsDir -Recurse -Force

    # 18. The chain rule. A folder that lets another account change it is refused,
    # wherever it is on the way from the drive root to the install folder.
    Use-FreshLocalRoot
    $openDir = Join-Path $root 'bin-open'
    New-Item -ItemType Directory -Path $openDir | Out-Null
    Grant-Access $openDir $strangers 'Modify' 'ContainerInherit,ObjectInherit'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $openDir; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'an install folder that other accounts can write to is refused'
    Assert-That (-not (Test-Path (Join-Path $openDir 'cleancodeshit.exe'))) 'nothing was installed into it'
    Assert-That ((Test-Output $run.Text $strangers) -and (Test-Output $run.Text 'cannot be trusted') -and (Test-Output $run.Text 'Remove its access')) 'a broad group is named with its SID and the refusal says it cannot be trusted'

    $shared = Join-Path $root 'shared'
    New-Item -ItemType Directory -Path $shared | Out-Null
    Grant-Access $shared $strangers 'Modify' 'ContainerInherit,ObjectInherit'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = (Join-Path $shared 'deep\bin'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'a folder above the install folder that others can change is refused'
    Assert-That (-not (Test-Path -LiteralPath (Join-Path $shared 'deep'))) 'nothing was created below it'

    $addOnly = Join-Path $root 'add-only'
    New-Item -ItemType Directory -Path $addOnly | Out-Null
    Grant-Access $addOnly $strangers 'AppendData'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = (Join-Path $addOnly 'bin'); NoPath = $true }
    Assert-That ($run.Code -eq 0) 'a folder above that others can only add names to is allowed, like a drive root'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = (Join-Path $addOnly 'bin'); NoPath = $true }
    Assert-That (($run.Code -eq 0) -and -not (Test-Path -LiteralPath (Join-Path $addOnly 'bin'))) 'and it uninstalls from there'

    Use-FreshLocalRoot
    $passDown = Join-Path $root 'pass-down'
    New-Item -ItemType Directory -Path $passDown | Out-Null
    Grant-Access $passDown $strangers 'Modify' 'ContainerInherit,ObjectInherit' 'InheritOnly'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = (Join-Path $passDown 'bin'); NoPath = $true }
    Assert-That ($run.Code -eq 0) 'an entry that only passes down does not count against the folder it is on'
    $newDirAcl = Get-Acl -LiteralPath (Join-Path $passDown 'bin')
    $newDirSids = @($newDirAcl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | ForEach-Object { $_.IdentityReference.Value })
    Assert-That ($newDirSids -notcontains $strangers) 'the folder made below it does not inherit that entry'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = (Join-Path $passDown 'bin'); NoPath = $true }
    Assert-That ($run.Code -eq 0) 'and it uninstalls from there'

    # 19. The record. One copy, trusted only when it is ours, protected and not
    # writable by anyone else. A record that is not trusted stops everything.
    Use-FreshLocalRoot
    $recDir = Join-Path $root 'bin-record'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $recDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the record checks succeeds'
    Grant-Access (Get-RecordPath) $strangers 'Modify'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $recDir; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing to use the install record')) 'a record that another account can write is refused by uninstall'
    Assert-That (Test-Path (Join-Path $recDir 'cleancodeshit.exe')) 'nothing was removed'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $recDir; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing to use the install record')) 'and by a reinstall'
    Revoke-Access (Get-RecordPath) $strangers
    $security = Get-AccessSecurity (Get-RecordPath)
    $security.SetAccessRuleProtection($false, $true)
    Set-AccessSecurity (Get-RecordPath) $security
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $recDir; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'not protected')) 'a record whose access list is not protected is refused'
    $security = Get-AccessSecurity (Get-RecordPath)
    $security.SetAccessRuleProtection($true, $false)
    foreach ($sid in @([Security.Principal.WindowsIdentity]::GetCurrent().User.Value, 'S-1-5-18', 'S-1-5-32-544')) {
        $security.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule((New-Object Security.Principal.SecurityIdentifier $sid), 'FullControl', 'None', 'None', 'Allow')))
    }
    Set-AccessSecurity (Get-RecordPath) $security
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $recDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'the same record works again once it is protected'

    # 19b. The record is written to a fresh sibling with a random name, created
    # new. Whatever sits at the old fixed temporary name, a link included, is
    # never opened, followed or replaced.
    Use-FreshLocalRoot
    $plantDir = Join-Path $root 'bin-plant'
    $plantVictim = Join-Path $root 'plant-victim'
    New-Item -ItemType Directory -Path $plantVictim | Out-Null
    Set-Content -LiteralPath (Join-Path $plantVictim 'keep.txt') -Value 'victim'
    $plantState = Get-StateDir
    New-Item -ItemType Directory -Path $plantState | Out-Null
    $plantedLink = Join-Path $plantState 'install-record.json.tmp'
    New-Junction $plantedLink $plantVictim
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $plantDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'an install succeeds with a link planted at the old temporary record name'
    Assert-That ((@(Get-ChildItem -LiteralPath $plantVictim -Force).Count -eq 1) -and (Test-Path -LiteralPath (Join-Path $plantVictim 'keep.txt'))) 'nothing was written through the planted link'
    Assert-That (Test-Path -LiteralPath $plantedLink) 'and the link itself was left alone'
    Remove-Junction $plantedLink
    Set-Content -LiteralPath $plantedLink -Value 'planted'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $plantDir; NoPath = $true }
    Assert-That (($run.Code -eq 0) -and ((Get-Content -LiteralPath $plantedLink) -eq 'planted')) 'a file planted at the old temporary name is neither opened nor replaced'
    Assert-That (@(Get-ChildItem -LiteralPath $plantState -Force | Where-Object { $_.Name -like 'install-record.json.*.tmp' -and $_.Name -ne 'install-record.json.tmp' }).Count -eq 0) 'no random temporary record file is left behind'
    Remove-Item -LiteralPath $plantedLink -Force
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $plantDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall after that succeeds'

    # 20. An interrupted run is finished by the next one. A recorded file whose
    # state is still pending is removed, and a pending entry whose file never
    # arrived is dropped.
    Use-FreshLocalRoot
    $pendDir = Join-Path $root 'bin-pending'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $pendDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the pending-state check succeeds'
    # A crash after the record was written but before the file was moved: its
    # entry is pending and the file is not there.
    Remove-Item -LiteralPath (Join-Path $pendDir 'ccsh.exe')
    $text = [IO.File]::ReadAllText((Get-RecordPath))
    $document = $text | ConvertFrom-Json
    foreach ($entry in $document.files) { $entry.state = 'pending' }
    [IO.File]::WriteAllText((Get-RecordPath), ($document | ConvertTo-Json -Depth 6))
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $pendDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall finishes a record with pending entries'
    Assert-That (-not (Test-Path -LiteralPath $pendDir)) 'the pending files and folder are gone'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'and so is the record'

    # 20b. A folder is removed only with evidence that this installer made it: it
    # belongs to this account and holds a marker file with the record's install
    # id. A folder recorded as pending but claimed by someone else has neither.
    Use-FreshLocalRoot
    $outer = Join-Path $root 'outer'
    $evidenceDir = Join-Path $outer 'bin'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $evidenceDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install into new folders succeeds'
    $madeDirs = @((Get-Record).directories | ForEach-Object { $_.path })
    Assert-That (($madeDirs -contains $outer) -and ($madeDirs -contains $evidenceDir)) 'the record lists the folders it made'
    $evidenceId = [string] (Get-Record).installId
    $outerMarker = Join-Path $outer '.ccs-owner'
    $innerMarker = Join-Path $evidenceDir '.ccs-owner'
    Assert-That ((Test-Path -LiteralPath $outerMarker) -and (Test-Path -LiteralPath $innerMarker) -and ((Get-Content -LiteralPath $innerMarker -Raw).Trim() -ceq $evidenceId)) 'each folder it made holds a marker with the install id'
    [IO.File]::WriteAllText($outerMarker, (('1' * 32) + "`n"))
    $document = [IO.File]::ReadAllText((Get-RecordPath)) | ConvertFrom-Json
    foreach ($entry in $document.directories) { $entry.state = 'pending' }
    [IO.File]::WriteAllText((Get-RecordPath), ($document | ConvertTo-Json -Depth 6))
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $evidenceDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall finishes a record with pending folders'
    Assert-That (-not (Test-Path -LiteralPath $evidenceDir)) 'a pending folder that holds the marker is removed'
    Assert-That (Test-Path -LiteralPath $outer -PathType Container) 'a pending folder whose marker holds another id is left alone'
    Assert-That ($run.Text -match 'nothing shows that this installer made it') 'and the uninstaller says why'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'the record does not keep a folder that is not ours'
    Remove-Item -LiteralPath $outer -Recurse -Force

    # 21. Something that cannot be removed now stays in the record, and a second
    # run finishes the job.
    Use-FreshLocalRoot
    $lockDir = Join-Path $root 'bin-locked'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $lockDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the locked-file check succeeds'
    $lock = [IO.File]::Open((Join-Path $lockDir 'cleancodeshit.exe'), 'Open', 'Read', 'None')
    try {
        $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $lockDir; NoPath = $true }
    } finally {
        $lock.Dispose()
    }
    Assert-That (($run.Code -eq 0) -and ($run.Text -match 'could not be removed yet')) 'a file that cannot be removed is reported, not hidden'
    Assert-That (Test-Path (Join-Path $lockDir 'cleancodeshit.exe')) 'the file is still there'
    $recordFiles = Get-RecordFiles
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -contains 'cleancodeshit.exe') -and ($recordFiles -notcontains 'ccsh.exe')) 'the record keeps only what is left'
    Assert-That (Test-Path -LiteralPath $lockDir) 'the folder it made stays while a file of its own is in it'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $lockDir; NoPath = $true }
    Assert-That (($run.Code -eq 0) -and -not (Test-Path -LiteralPath $lockDir)) 'a second uninstall removes the file and the folder'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'and the record'

    # 21b. A folder that Windows refuses to remove stays in the record, and a
    # later run removes it. The test process holds the folder as its current
    # directory, which the installer child inherits.
    Use-FreshLocalRoot
    $busyOuter = Join-Path $root 'busy-outer'
    $busyDir = Join-Path $busyOuter 'bin'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $busyDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the busy-folder check succeeds'
    $savedDirectory = [Environment]::CurrentDirectory
    [Environment]::CurrentDirectory = $busyDir
    try {
        $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $busyDir; NoPath = $true }
    } finally {
        [Environment]::CurrentDirectory = $savedDirectory
    }
    $keptDirs = @((Get-Record).directories | ForEach-Object { $_.path })
    Assert-That (($run.Code -eq 0) -and ($run.Text -match 'could not be removed yet')) 'a folder Windows refuses to remove is reported'
    Assert-That (($keptDirs -contains $busyDir) -and ($keptDirs -contains $busyOuter)) 'it and the folder above it stay in the record'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $busyDir; NoPath = $true }
    Assert-That (($run.Code -eq 0) -and -not (Test-Path -LiteralPath $busyOuter)) 'a second uninstall removes both folders'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'and the record'

    # 22. A REG_SZ PATH stays REG_SZ, empty segments are kept, and the PATH is
    # changed by one segment only.
    Use-FreshLocalRoot
    Set-ScratchPath 'C:\Alpha;C:\Beta' 'String'
    $sz = Join-Path $root 'bin-sz'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $sz; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That (($run.Code -eq 0) -and ($state.Raw -ceq ('C:\Alpha;C:\Beta;' + $sz))) 'the folder is appended to a REG_SZ PATH'
    Assert-That ($state.Kind -eq 'String') 'a REG_SZ PATH stays REG_SZ'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $sz; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That (($state.Raw -ceq 'C:\Alpha;C:\Beta') -and ($state.Kind -eq 'String')) 'uninstall restores the REG_SZ PATH exactly'

    Use-FreshLocalRoot
    $original = 'C:\Alpha;;C:\Beta;'
    Set-ScratchPath $original 'ExpandString'
    $gaps = Join-Path $root 'bin-gaps'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $gaps; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That (($run.Code -eq 0) -and ($state.Raw -ceq ($original + ';' + $gaps))) 'empty and trailing segments survive an install'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $gaps; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That ($state.Raw -ceq $original) 'empty and trailing segments survive an uninstall'

    # 23. An equivalent entry that was already on PATH is never added to or
    # removed. That includes a quoted one and one with a trailing separator.
    Use-FreshLocalRoot
    $equivalent = Join-Path $root 'bin-equivalent'
    $original = 'C:\Alpha;' + $equivalent + '\;C:\Beta'
    Set-ScratchPath $original 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $equivalent; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ($run.Text -match 'already on your user PATH')) 'an equivalent PATH entry counts as already there'
    Assert-That ((Get-ScratchPath).Raw -ceq $original) 'install leaves PATH as it was'
    Assert-That ((Get-Record).path.state -eq 'none') 'the record says nothing was added'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $equivalent; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'uninstall with a pre-existing PATH entry succeeds'
    Assert-That ((Get-ScratchPath).Raw -ceq $original) 'a PATH entry that was already there is kept on uninstall'

    Use-FreshLocalRoot
    $quoted = Join-Path $root 'bin-quoted'
    $original = 'C:\Alpha;"' + $quoted + '";C:\Beta'
    Set-ScratchPath $original 'String'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $quoted; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ((Get-ScratchPath).Raw -ceq $original)) 'a quoted entry is the install folder, so nothing is added'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $quoted; UserEnvironmentKey = $scratchKey }
    Assert-That ((Get-ScratchPath).Raw -ceq $original) 'and it is kept on uninstall'

    # 24. A literal %VARIABLE% in a REG_SZ value is just text, but the same text in
    # a REG_EXPAND_SZ value is expanded.
    Use-FreshLocalRoot
    $tools = Join-Path $root 'tools'
    $env:CCS_TEST_TOOLS = $tools
    $literalDir = Join-Path $tools 'bin'
    Set-ScratchPath '%CCS_TEST_TOOLS%\bin' 'String'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $literalDir; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ((Get-ScratchPath).Raw -ceq ('%CCS_TEST_TOOLS%\bin;' + $literalDir))) 'a literal %VAR% in a REG_SZ value is not taken for the install folder'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $literalDir; UserEnvironmentKey = $scratchKey }
    Assert-That ((Get-ScratchPath).Raw -ceq '%CCS_TEST_TOOLS%\bin') 'and uninstall removes only the segment it added'
    Use-FreshLocalRoot
    Set-ScratchPath '%CCS_TEST_TOOLS%\bin' 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $literalDir; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ($run.Text -match 'already on your user PATH') -and ((Get-ScratchPath).Raw -ceq '%CCS_TEST_TOOLS%\bin')) 'a %VAR% in a REG_EXPAND_SZ value is expanded and found'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $literalDir; UserEnvironmentKey = $scratchKey }
    Remove-Item Env:\CCS_TEST_TOOLS

    # 25. Only the one recorded segment is removed, and only when exactly one
    # segment matches it exactly.
    Use-FreshLocalRoot
    $single = Join-Path $root 'bin-single'
    Set-ScratchPath 'C:\Alpha' 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $single; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ((Get-ScratchPath).Raw -ceq ('C:\Alpha;' + $single))) 'the folder is appended once'
    # The account adds its own, equivalent-looking entries and another folder.
    Set-ScratchPath ($single + '\;C:\Alpha;' + $single + ';C:\Later;' + $single.ToUpperInvariant()) 'ExpandString'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $single; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'uninstall with later PATH edits succeeds'
    Assert-That ((Get-ScratchPath).Raw -ceq ($single + '\;C:\Alpha;C:\Later;' + $single.ToUpperInvariant())) 'uninstall removes only the segment it recorded'

    Use-FreshLocalRoot
    $twice = Join-Path $root 'bin-twice'
    Set-ScratchPath 'C:\Alpha' 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $twice; UserEnvironmentKey = $scratchKey }
    $duplicated = 'C:\Alpha;' + $twice + ';C:\Gamma;' + $twice
    Set-ScratchPath $duplicated 'ExpandString'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $twice; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'uninstall with a duplicated entry succeeds'
    Assert-That ((Get-ScratchPath).Raw -ceq $duplicated) 'with two exact matches PATH is left alone'
    Assert-That ($run.Text -match 'appears 2 times') 'and it says which entry to remove'
    Assert-That (-not (Test-Path -LiteralPath $twice)) 'the files are removed all the same'
    Assert-That (($null -ne (Get-Record)) -and ((Get-Record).path.state -eq 'done')) 'the record keeps tracking the PATH entry while it is ambiguous'
    Set-ScratchPath ('C:\Alpha;' + $twice + ';C:\Gamma') 'ExpandString'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $twice; UserEnvironmentKey = $scratchKey }
    Assert-That ((Get-ScratchPath).Raw -ceq 'C:\Alpha;C:\Gamma') 'a second uninstall removes the entry once only one matches'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'and then the record goes'

    # 26. A PATH that did not exist is created, then removed again.
    Use-FreshLocalRoot
    Set-ScratchPath '' ''
    $fresh = Join-Path $root 'bin-fresh-path'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $fresh; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That (($run.Code -eq 0) -and $state.Exists -and ($state.Raw -ceq $fresh) -and ($state.Kind -eq 'ExpandString')) 'a PATH that did not exist is created as REG_EXPAND_SZ'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $fresh; UserEnvironmentKey = $scratchKey }
    Assert-That (-not (Get-ScratchPath).Exists) 'uninstall removes a PATH value that it created'

    # 27. The length limits.
    Use-FreshLocalRoot
    $longDir = Join-Path $root 'bin-long'
    $long = 'C:\' + ('x' * 32760)
    Set-ScratchPath $long 'String'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $longDir; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ((Get-ScratchPath).Raw -ceq $long)) 'a PATH that would pass 32767 characters is not extended'
    Assert-That ($run.Text -match '32767') 'and it says why'
    Assert-That ((Get-Record).path.state -eq 'none') 'the record says nothing was added'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $longDir; UserEnvironmentKey = $scratchKey }
    Assert-That ((Get-ScratchPath).Raw -ceq $long) 'and uninstall leaves it alone'
    Use-FreshLocalRoot
    $warnDir = Join-Path $root 'bin-warn'
    $medium = 'C:\' + ('y' * 2040)
    Set-ScratchPath $medium 'String'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $warnDir; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ((Get-ScratchPath).Raw -ceq ($medium + ';' + $warnDir))) 'a PATH past 2047 characters is still extended'
    Assert-That ($run.Text -match '2047') 'with a warning for older programs'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $warnDir; UserEnvironmentKey = $scratchKey }
    Assert-That ((Get-ScratchPath).Raw -ceq $medium) 'uninstall restores it'

    # 28. A PATH whose last segment has a quote that is never closed is not
    # edited: appending would change that segment.
    Use-FreshLocalRoot
    $unclosed = 'C:\Alpha;"C:\Unclosed'
    Set-ScratchPath $unclosed 'ExpandString'
    $quoteDir = Join-Path $root 'bin-quote'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $quoteDir; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'install succeeds beside a PATH with an unclosed quote'
    Assert-That ([string]::Equals((Get-ScratchPath).Raw, $unclosed, [StringComparison]::Ordinal)) 'the PATH is left exactly as it was'
    Assert-That (($run.Text -match 'never closed') -and ($run.Text.Contains($quoteDir))) 'and the output says how to add the folder by hand'
    Assert-That ((Get-Record).path.state -eq 'none') 'the record says nothing was added'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $quoteDir; UserEnvironmentKey = $scratchKey }
    Assert-That ([string]::Equals((Get-ScratchPath).Raw, $unclosed, [StringComparison]::Ordinal)) 'and uninstall leaves it alone'

    # 29. PATH segments are compared ordinally. A segment that differs from the
    # install folder only by a soft hyphen is a different segment.
    Use-FreshLocalRoot
    $soft = [string] [char] 0xAD
    $hyphenDir = Join-Path $root 'bin-hyphen'
    $lookalike = 'C:\Alpha;' + $hyphenDir + $soft
    Set-ScratchPath $lookalike 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $hyphenDir; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and [string]::Equals((Get-ScratchPath).Raw, ($lookalike + ';' + $hyphenDir), [StringComparison]::Ordinal)) 'a PATH entry that differs by a soft hyphen is not taken for the install folder'
    Set-ScratchPath $lookalike 'ExpandString'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $hyphenDir; UserEnvironmentKey = $scratchKey }
    Assert-That ([string]::Equals((Get-ScratchPath).Raw, $lookalike, [StringComparison]::Ordinal)) 'uninstall does not remove a segment that differs only by a soft hyphen'

    # 30. The opt-in trust list. Strict by default: a local account that can
    # change a folder on the way is refused, and the refusal names it and says
    # how to trust it. -TrustAccount or CLEANCODESHIT_TRUSTED_ACCOUNTS makes the
    # installer accept it. Broad groups, domain accounts and capability SIDs can
    # never be trusted.
    $machineSid = Get-MachineSid
    Assert-That ($machineSid -match '^S-1-5-21-\d+-\d+-\d+$') 'the computer has an account domain SID'
    $sandboxSid = $machineSid + '-91234'
    $otherSid = $machineSid + '-91235'
    Use-FreshLocalRoot
    $trustParent = Join-Path $root 'trust-parent'
    New-Item -ItemType Directory -Path $trustParent | Out-Null
    Grant-Access $trustParent $sandboxSid 'Modify' 'ContainerInherit,ObjectInherit'
    $trustDir = Join-Path $trustParent 'bin'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $trustDir; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing') -and (Test-Output $run.Text $sandboxSid)) 'a local account that can change a folder on the way is refused by default, named with its SID'
    Assert-That ((Test-Output $run.Text "[Environment]::SetEnvironmentVariable('CLEANCODESHIT_TRUSTED_ACCOUNTS', '$sandboxSid', 'User')") -and (Test-Output $run.Text "-TrustAccount '$sandboxSid'") -and (Test-Output $run.Text "--trust-account '$sandboxSid'")) 'the refusal says exactly how to trust it'
    Assert-That (-not (Test-Path -LiteralPath $trustDir)) 'nothing was made for the refused install'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $trustDir; NoPath = $true; TrustAccount = $otherSid }
    Assert-That (($run.Code -ne 0) -and (Test-Output $run.Text $sandboxSid) -and ($run.Text -match 'Trusting local accounts')) 'trusting some other account does not excuse it'
    Assert-That (-not (Test-Path -LiteralPath $trustDir)) 'and nothing was made then either'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $trustDir; NoPath = $true; TrustAccount = $sandboxSid }
    Assert-That ($run.Code -eq 0) 'a trusted local account is accepted'
    if ($run.Code -ne 0) { Write-Host $run.Text }
    Assert-That (Test-Output $run.Text ('Trusting local accounts: ' + $sandboxSid)) 'and the installer says it is trusting it'
    Assert-That (Test-Path -LiteralPath (Join-Path $trustDir 'cleancodeshit.exe')) 'the program is installed'
    $trustedAcl = Get-Acl -LiteralPath $trustDir
    $trustedSids = @($trustedAcl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | ForEach-Object { $_.IdentityReference.Value })
    Assert-That ($trustedAcl.AreAccessRulesProtected -and ($trustedSids -notcontains $sandboxSid)) 'the folder it made is still private to you, SYSTEM and Administrators'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $trustDir; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'uninstall without the trust is refused'
    Assert-That (Test-Path -LiteralPath (Join-Path $trustDir 'cleancodeshit.exe')) 'and nothing was removed'
    $env:CLEANCODESHIT_TRUSTED_ACCOUNTS = ' ; ' + $sandboxSid + ';' + $sandboxSid.ToLowerInvariant()
    try {
        $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $trustDir; NoPath = $true }
    } finally {
        Remove-Item Env:\CLEANCODESHIT_TRUSTED_ACCOUNTS
    }
    Assert-That (($run.Code -eq 0) -and -not (Test-Path -LiteralPath $trustDir)) 'the environment variable trusts it too, and uninstall then works'
    Assert-That ([regex]::Matches($run.Text, 'Trusting local accounts').Count -eq 1) 'the trust line is printed once however many entries repeat'

    # Entries that can never be trusted stop the run before anything is made.
    $noTrust = Join-Path $root 'bin-no-trust'
    foreach ($case in @(
            @('S-1-5-32-545', 'Users'), @('S-1-1-0', 'Everyone'), @('S-1-5-11', 'Authenticated Users'),
            @('S-1-5-4', 'Interactive'), @('S-1-5-32-546', 'Guests'), @('S-1-5-7', 'Anonymous'),
            @('S-1-15-3-1024-1065365936-1281604716', 'capability'), @('S-1-5-21-1-2-3-91234', 'not a local account'),
            @(($machineSid + '-500'), 'well-known'), @('S-1-5-18', 'only a local account'))) {
        $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $noTrust; NoPath = $true; TrustAccount = $case[0] }
        Assert-That (($run.Code -ne 0) -and (Test-Output $run.Text 'Cannot trust') -and (Test-Output $run.Text $case[1]) -and -not (Test-Path -LiteralPath $noTrust)) ("$($case[0]) cannot be trusted ($($case[1]))")
    }
    $env:CLEANCODESHIT_TRUSTED_ACCOUNTS = 'S-1-1-0'
    try {
        $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $noTrust; NoPath = $true }
    } finally {
        Remove-Item Env:\CLEANCODESHIT_TRUSTED_ACCOUNTS
    }
    Assert-That (($run.Code -ne 0) -and (Test-Output $run.Text 'Cannot trust') -and -not (Test-Path -LiteralPath $noTrust)) 'a bad entry in the environment variable stops the run too'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $noTrust; NoPath = $true; TrustAccount = 'no-such-account-91234' }
    Assert-That (($run.Code -ne 0) -and (Test-Output $run.Text 'no account has that name') -and -not (Test-Path -LiteralPath $noTrust)) 'a name that no account has is refused'

    # 31. A record temporary file the installer did not create is never
    # deleted. The copy of the installer below has one fixed temporary name,
    # so the exact name the record write will meet is known in advance.
    Use-FreshLocalRoot
    $tempCopy = Join-Path $root 'install-tempname.ps1'
    $installerText = [IO.File]::ReadAllText($install)
    Assert-That ($installerText.Contains('(New-RandomHex 8)')) 'a copy with a fixed record temporary name can be made'
    [IO.File]::WriteAllText($tempCopy, $installerText.Replace('(New-RandomHex 8)', "'0123456789abcdef'"))
    $plantedTemp = Join-Path (Get-StateDir) 'install-record.json.0123456789abcdef.tmp'
    New-Item -ItemType Directory -Path (Get-StateDir) | Out-Null
    Set-Content -LiteralPath $plantedTemp -Value 'planted'
    $savedInstall = $install
    try {
        $install = $tempCopy
        $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = (Join-Path $root 'bin-tempname'); NoPath = $true }
    } finally {
        $install = $savedInstall
    }
    Assert-That (($run.Code -ne 0) -and (Test-Output $run.Text '0123456789abcdef')) 'creating a record temporary file that already exists fails'
    Assert-That ((Test-Path -LiteralPath $plantedTemp) -and ((Get-Content -LiteralPath $plantedTemp) -eq 'planted')) 'the pre-existing temporary entry survives'

    # 32. A junction claimed at a missing state folder ancestor between the
    # chain check and the folder creation: the rollback must not delete the
    # empty state leaf through it. That race cannot be timed from outside, so
    # the copy below claims the first missing folder right after the check,
    # before the creation loop runs.
    Use-FreshLocalRoot
    $raceParent = Join-Path $root 'local-state-race'
    $raceLocal = Join-Path $raceParent 'missing-parent'
    $raceVictim = Join-Path $root 'state-race-victim'
    $raceVictimLeaf = Join-Path (Join-Path $raceVictim 'missing-parent') 'cleancodeshit'
    New-Item -ItemType Directory -Path $raceVictimLeaf -Force | Out-Null
    $raceCopy = Join-Path $root 'install-state-race.ps1'
    $anchor = '$stateMissing = Test-Chain $stateDir @($stateDir)'
    $injection = "    if (`$stateMissing.Count -gt 0) { New-Item -ItemType Junction -Path `$stateMissing[0] -Target '" + $raceVictim + "' | Out-Null }"
    Assert-That ($installerText.Contains($anchor)) 'a copy that claims the missing state ancestor can be made'
    [IO.File]::WriteAllText($raceCopy, $installerText.Replace($anchor, $anchor + "`n" + $injection))
    $savedInstall = $install
    try {
        $install = $raceCopy
        $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = (Join-Path $root 'bin-state-race'); NoPath = $true; LocalDataRoot = $raceLocal }
    } finally {
        $install = $savedInstall
    }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'a junction claimed at the missing state ancestor is refused'
    Assert-That (Test-Output $run.Text 'did not create it on a checked path') 'the rollback says why the state folder was left'
    Assert-That (Test-Path -LiteralPath $raceVictimLeaf -PathType Container) 'nothing was deleted through the claimed ancestor'
    Assert-That (-not (Test-Path -LiteralPath (Join-Path $root 'bin-state-race'))) 'nothing was installed'
    Remove-Junction $raceParent
    Assert-That (Test-Path -LiteralPath $raceVictimLeaf -PathType Container) 'and the folder behind the junction is still there once it is removed'

    # 33. An unbalanced quote stops any PATH update on uninstall, even when
    # the tracked segment sits before the segment with the open quote: PATH
    # stays byte-identical and the record keeps tracking the entry, so a
    # later uninstall (after the quote is closed) can still finish.
    Use-FreshLocalRoot
    $trackedDir = Join-Path $root 'bin-tracked-quote'
    Set-ScratchPath 'C:\Alpha' 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $trackedDir; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ((Get-ScratchPath).Raw -ceq ('C:\Alpha;' + $trackedDir))) 'install for the unbalanced uninstall check adds the folder'
    $unbalanced = 'C:\Alpha;' + $trackedDir + ';"C:\Unclosed'
    Set-ScratchPath $unbalanced 'ExpandString'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $trackedDir; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'uninstall beside an unbalanced PATH succeeds'
    Assert-That ([string]::Equals((Get-ScratchPath).Raw, $unbalanced, [StringComparison]::Ordinal)) 'uninstall leaves an unbalanced PATH byte-identical'
    Assert-That (($run.Text -match 'never closed') -and (Test-Output $run.Text $trackedDir)) 'and the output says which folder to remove by hand'
    Assert-That (($null -ne (Get-Record)) -and ((Get-Record).path.state -eq 'done')) 'the record keeps tracking the PATH entry'
    Assert-That (-not (Test-Path -LiteralPath (Join-Path $trackedDir 'cleancodeshit.exe'))) 'the files are removed all the same'
    Set-ScratchPath ('C:\Alpha;' + $trackedDir + ';"C:\Closed"') 'ExpandString'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $trackedDir; UserEnvironmentKey = $scratchKey }
    Assert-That ((Get-ScratchPath).Raw -ceq 'C:\Alpha;"C:\Closed"') 'once the quote is closed a later uninstall removes the entry'
    Assert-That (-not (Test-Path -LiteralPath (Get-RecordPath))) 'and then the record goes'

    # 34. On install the quote check comes before the already-there check, so
    # an unbalanced PATH shows the manual guidance (and writes nothing) even
    # when the install folder is already an equivalent segment on it.
    Use-FreshLocalRoot
    $presentDir = Join-Path $root 'bin-present-quote'
    $presentUnbalanced = 'C:\Alpha;' + $presentDir + ';"C:\Unclosed'
    Set-ScratchPath $presentUnbalanced 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $presentDir; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and [string]::Equals((Get-ScratchPath).Raw, $presentUnbalanced, [StringComparison]::Ordinal)) 'install leaves an unbalanced PATH alone even when its folder is on it'
    Assert-That (($run.Text -match 'never closed') -and ($run.Text -notmatch 'already on your user PATH') -and (Test-Output $run.Text $presentDir)) 'and it shows the manual guidance instead of the already-there message'
    Assert-That ((Get-Record).path.state -eq 'none') 'the record says nothing was added'
}
finally {
    $env:Path = $savedPath
    $env:PATHEXT = $savedPathExt
    Remove-Item Env:\CCS_TEST_TOOLS -ErrorAction SilentlyContinue
    foreach ($link in @($junctions)) { cmd.exe /c rmdir "$link" | Out-Null }
    [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree($scratchKey, $false)
    if ((Split-Path -Leaf $root) -like 'ccs-installer-test-*') {
        Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($failures.Count -gt 0) {
    throw "$($failures.Count) installer check(s) failed."
}
Write-Host 'All installer checks passed.'
