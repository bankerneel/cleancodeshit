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
# %LOCALAPPDATA% and a scratch registry key, so the real install folder, user
# PATH, record copy and logs are never touched. The script also runs on a
# developer machine for that reason.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$install = (Resolve-Path -LiteralPath $InstallScript).Path
$exe = (Resolve-Path -LiteralPath $Executable).Path
$architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
$arch = if ($architecture -eq 'Arm64') { 'aarch64' } else { 'x86_64' }
$archiveName = "cleancodeshit-$Version-windows-$arch.zip"
$root = Join-Path ([IO.Path]::GetTempPath()) ('ccs-installer-test-' + [guid]::NewGuid().ToString('N'))
$localRoot = Join-Path $root 'local'
$scratchKey = 'Software\ccs-installer-test-' + [guid]::NewGuid().ToString('N')
$savedPath = $env:Path
$savedPathExt = $env:PATHEXT
$failures = New-Object System.Collections.Generic.List[string]
$junctions = New-Object System.Collections.Generic.List[string]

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
    # account, SYSTEM and Administrators, so the checks do not depend on what the
    # temp folder happens to grant.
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

function New-Junction([string] $Link, [string] $Target) {
    New-Item -ItemType Junction -Path $Link -Target $Target | Out-Null
    $junctions.Add($Link)
}

function Remove-Junction([string] $Link) {
    # rmdir removes the link itself and never the folder it points at.
    cmd.exe /c rmdir "$Link" | Out-Null
    [void] $junctions.Remove($Link)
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
    if (-not $given.ContainsKey('LocalDataRoot')) { $given['LocalDataRoot'] = $localRoot }
    $powershell = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
    $list = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $install)
    foreach ($entry in $given.GetEnumerator()) {
        $list += "-$($entry.Key)"
        if ($entry.Value -isnot [bool]) { $list += [string] $entry.Value }
    }
    $output = & $powershell @list 2>&1 | Out-String
    return [pscustomobject]@{ Code = $LASTEXITCODE; Text = $output }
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

function Get-RecordFiles([string] $Folder) {
    # The file names the install record in a folder lists, or $null without one.
    $path = Join-Path $Folder 'install-record.json'
    if (-not (Test-Path -LiteralPath $path)) { return $null }
    $record = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
    return @($record.files | ForEach-Object { $_.name })
}

try {
    New-PrivateRoot $root
    New-Item -ItemType Directory -Path $localRoot | Out-Null
    # A path with no ccsh on it, so the short name is installed.
    $env:Path = Join-Path $env:SystemRoot 'System32'

    # 1. A clean install: checksum verified, files installed, ccsh.exe copied.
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
    $recordFiles = Get-RecordFiles $dir
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -contains 'cleancodeshit.exe') -and ($recordFiles -contains 'ccsh.exe')) 'the install record lists the files that were created'
    $stateCopies = @(Get-ChildItem -LiteralPath (Join-Path $localRoot 'cleancodeshit') -Filter 'install-record-*.json' -Force)
    Assert-That ($stateCopies.Count -eq 1) 'a copy of the record is kept under the local data folder'
    Assert-That ($stateCopies.Count -eq 1 -and ((Get-Content -LiteralPath $stateCopies[0].FullName -Raw) -ceq (Get-Content -LiteralPath (Join-Path $dir 'install-record.json') -Raw))) 'the two record copies are identical'
    $recordText = Get-Content -LiteralPath (Join-Path $dir 'install-record.json') -Raw
    $exeHash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $dir 'cleancodeshit.exe')).Hash.ToLowerInvariant()
    Assert-That ($recordText.Contains($exeHash)) 'the record holds the SHA-256 of the installed program'

    # 2. A second install over the first replaces both copies.
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $dir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'reinstall succeeds'
    Assert-That (-not (Test-Path (Join-Path $dir 'cleancodeshit.exe.new'))) 'no .new file is left behind'
    $recordFiles = Get-RecordFiles $dir
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -contains 'ccsh.exe')) 'a reinstall keeps owning the files it created'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $dir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall after a reinstall succeeds'
    Assert-That (-not (Test-Path -LiteralPath $dir)) 'uninstall removes the folder it created'
    Assert-That (-not (Test-Path (Join-Path $localRoot 'cleancodeshit\install-record-*.json'))) 'uninstall removes the record copy'

    # 3. A tampered archive is refused and installs nothing.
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

    # 7. Bad versions and a missing version are refused.
    $run = Invoke-Installer @{ Version = '..\evil'; Source = $release; InstallDir = (Join-Path $root 'bin-bad'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'is not a version')) 'a path-like version is refused'
    $run = Invoke-Installer @{ Source = $release; InstallDir = (Join-Path $root 'bin-none'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Say which release')) 'a missing version asks which release'
    $run = Invoke-Installer @{ Version = $Version; Source = 'http://example.invalid/x'; InstallDir = (Join-Path $root 'bin-http'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'folder or an https address')) 'plain http is refused'

    # 8. A different ccsh already on PATH is never replaced or shadowed.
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
    $ownDir = Join-Path $root 'bin-own'
    New-Item -ItemType Directory -Path $ownDir | Out-Null
    Set-Content -LiteralPath (Join-Path $ownDir 'ccsh.exe') -Value 'not ours'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $ownDir; NoPath = $true }
    Assert-That ((Get-Content -LiteralPath (Join-Path $ownDir 'ccsh.exe')) -eq 'not ours') 'a different ccsh.exe in the folder is not overwritten'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $ownDir; NoPath = $true }
    Assert-That (Test-Path (Join-Path $ownDir 'ccsh.exe')) 'uninstall leaves a ccsh.exe that is not a copy'
    Assert-That (-not (Test-Path (Join-Path $ownDir 'cleancodeshit.exe'))) 'uninstall removes cleancodeshit.exe'

    # 10. PATH: user PATH only, %VARIABLES% preserved, added once, removed on uninstall.
    Set-ScratchPath '%SystemRoot%\Scratch;C:\Existing' 'ExpandString'
    $pathDir = Join-Path $root 'bin-path'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $pathDir; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'install with PATH succeeds'
    $state = Get-ScratchPath
    $raw = $state.Raw
    Assert-That ($raw.StartsWith('%SystemRoot%\Scratch;C:\Existing;')) 'existing PATH entries are kept as written, with %VARIABLES% unexpanded'
    Assert-That ($raw.EndsWith($pathDir)) 'the install folder is appended to the user PATH'
    Assert-That ($state.Kind -eq 'ExpandString') 'the PATH value stays expandable'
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
    # overwritten and never removed.
    $reuse = Join-Path $root 'bin-reuse'
    New-Item -ItemType Directory -Path $reuse | Out-Null
    Set-Content -LiteralPath (Join-Path $reuse 'LICENSE') -Value 'their license'
    Set-Content -LiteralPath (Join-Path $reuse 'README.txt') -Value 'their readme'
    Set-Content -LiteralPath (Join-Path $reuse 'notes.txt') -Value 'their notes'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $reuse; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install into a folder that already holds other files succeeds'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'LICENSE')) -eq 'their license') 'a LICENSE that was already there is not overwritten'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'README.txt')) -eq 'their readme') 'a README.txt that was already there is not overwritten'
    $recordFiles = Get-RecordFiles $reuse
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -notcontains 'LICENSE') -and ($recordFiles -notcontains 'README.txt')) 'the record does not claim files it did not create'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $reuse; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall from a reused folder succeeds'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'LICENSE')) -eq 'their license') 'uninstall keeps a LICENSE it did not install'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'README.txt')) -eq 'their readme') 'uninstall keeps a README.txt it did not install'
    Assert-That ((Get-Content -LiteralPath (Join-Path $reuse 'notes.txt')) -eq 'their notes') 'uninstall keeps an unrelated file'
    Assert-That (-not (Test-Path (Join-Path $reuse 'cleancodeshit.exe'))) 'uninstall still removes the program it installed'
    Assert-That (-not (Test-Path (Join-Path $reuse 'install-record.json'))) 'uninstall removes the record it wrote'
    Assert-That (Test-Path -LiteralPath $reuse -PathType Container) 'uninstall keeps a folder it did not create'

    # 13. A cleancodeshit.exe the installer did not install stops the install.
    $theirExe = Join-Path $root 'bin-their-exe'
    New-Item -ItemType Directory -Path $theirExe | Out-Null
    Set-Content -LiteralPath (Join-Path $theirExe 'cleancodeshit.exe') -Value 'their program'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $theirExe; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing to overwrite')) 'an existing cleancodeshit.exe that is not ours stops the install'
    Assert-That ((Get-Content -LiteralPath (Join-Path $theirExe 'cleancodeshit.exe')) -eq 'their program') 'that file is untouched'
    Assert-That (-not (Test-Path (Join-Path $theirExe 'ccsh.exe'))) 'nothing else was installed beside it'
    Assert-That (-not (Test-Path (Join-Path $theirExe 'install-record.json'))) 'no record was written'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $theirExe; NoPath = $true }
    Assert-That ((Get-Content -LiteralPath (Join-Path $theirExe 'cleancodeshit.exe')) -eq 'their program') 'uninstall without a record removes nothing'

    # 14. A foreign ccsh.exe that is byte for byte the same program is still not ours.
    $identical = Join-Path $root 'bin-identical'
    New-Item -ItemType Directory -Path $identical | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $identical 'ccsh.exe')
    $identicalHash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $identical 'ccsh.exe')).Hash
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $identical; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install beside an identical foreign ccsh.exe succeeds'
    Assert-That ($run.Text -match 'did not create') 'the installer says it left that ccsh.exe alone'
    $recordFiles = Get-RecordFiles $identical
    Assert-That (($null -ne $recordFiles) -and ($recordFiles -notcontains 'ccsh.exe')) 'the record does not claim the identical ccsh.exe'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $identical; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall beside an identical foreign ccsh.exe succeeds'
    Assert-That ((Test-Path (Join-Path $identical 'ccsh.exe')) -and ((Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $identical 'ccsh.exe')).Hash -eq $identicalHash)) 'the identical foreign ccsh.exe is kept'

    # 15. A recorded file that changed after the install is kept.
    $changed = Join-Path $root 'bin-changed'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $changed; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the changed-file check succeeds'
    Add-Content -LiteralPath (Join-Path $changed 'LICENSE') -Value 'my edit'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $changed; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall with a changed file succeeds'
    Assert-That (Test-Path (Join-Path $changed 'LICENSE')) 'a recorded file that changed is kept'
    Assert-That ($run.Text -match 'Left LICENSE alone') 'the uninstall reports that it kept it'
    Assert-That (-not (Test-Path (Join-Path $changed 'cleancodeshit.exe'))) 'the unchanged recorded files are removed'

    # 16. Links are refused: the install folder itself, a folder above it and
    # the log folder.
    $linkTarget = Join-Path $root 'link-target'
    New-Item -ItemType Directory -Path $linkTarget | Out-Null
    Set-Content -LiteralPath (Join-Path $linkTarget 'victim.txt') -Value 'victim'
    $binLink = Join-Path $root 'bin-link'
    New-Junction $binLink $linkTarget
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $binLink; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'a junction as the install folder is refused'
    Assert-That (@(Get-ChildItem -LiteralPath $linkTarget -Force).Count -eq 1) 'nothing was written through the junction'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $binLink; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'uninstall through a junction is refused'
    Assert-That ((Get-Content -LiteralPath (Join-Path $linkTarget 'victim.txt')) -eq 'victim') 'the junction target is untouched'
    Remove-Junction $binLink

    $rootLinkTarget = Join-Path $root 'root-link-target'
    New-Item -ItemType Directory -Path $rootLinkTarget | Out-Null
    $rootLink = Join-Path $root 'root-link'
    New-Junction $rootLink $rootLinkTarget
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = (Join-Path $rootLink 'bin'); NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'a junction above the install folder is refused'
    Assert-That (@(Get-ChildItem -LiteralPath $rootLinkTarget -Force).Count -eq 0) 'nothing was created through the junction above it'
    Remove-Junction $rootLink

    $logsDir = Join-Path $localRoot 'cleancodeshit\logs'
    $logsVictim = Join-Path $root 'logs-victim'
    New-Item -ItemType Directory -Path $logsVictim | Out-Null
    $victimLog = Join-Path $logsVictim 'cleancodeshit-20230101-000000.aaaaaa'
    Set-Content -LiteralPath $victimLog -Value 'victim log'
    $logDir = Join-Path $root 'bin-logs'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $logDir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the log folder check succeeds'
    New-Junction $logsDir $logsVictim
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $logDir; NoPath = $true; RemoveLogs = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) '-RemoveLogs through a junction at logs is refused'
    Assert-That (Test-Path -LiteralPath $victimLog) 'the log file behind the junction is untouched'
    Assert-That (Test-Path (Join-Path $logDir 'cleancodeshit.exe')) 'a refused uninstall changes nothing'
    Remove-Junction $logsDir

    # 17. -RemoveLogs removes only files named like this program's logs.
    New-Item -ItemType Directory -Path $logsDir | Out-Null
    Set-Content -LiteralPath (Join-Path $logsDir 'cleancodeshit-20230101-000000.aaaaaa') -Value 'log'
    Set-Content -LiteralPath (Join-Path $logsDir 'cleancodeshit-latest.log') -Value 'mine'
    New-Item -ItemType Directory -Path (Join-Path $logsDir 'cleancodeshit-20230101-000001.bbbbbb') | Out-Null
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $logDir; NoPath = $true; RemoveLogs = $true }
    Assert-That ($run.Code -eq 0) '-RemoveLogs on a real log folder succeeds'
    Assert-That (-not (Test-Path (Join-Path $logsDir 'cleancodeshit-20230101-000000.aaaaaa'))) 'a log file is removed'
    Assert-That (Test-Path (Join-Path $logsDir 'cleancodeshit-latest.log')) 'a file that does not match the log name is kept'
    Assert-That (Test-Path (Join-Path $logsDir 'cleancodeshit-20230101-000001.bbbbbb') -PathType Container) 'a folder named like a log is kept'
    Remove-Item -LiteralPath $logsDir -Recurse -Force

    # 18. A folder that lets another account change it is refused.
    $openDir = Join-Path $root 'bin-open'
    New-Item -ItemType Directory -Path $openDir | Out-Null
    $acl = Get-Acl -LiteralPath $openDir
    $users = New-Object Security.Principal.SecurityIdentifier 'S-1-5-32-545'
    $acl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($users, 'Modify', 'ContainerInherit,ObjectInherit', 'None', 'Allow')))
    Set-Acl -LiteralPath $openDir -AclObject $acl
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $openDir; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'Refusing')) 'an install folder that other accounts can write to is refused'
    Assert-That (-not (Test-Path (Join-Path $openDir 'cleancodeshit.exe'))) 'nothing was installed into it'

    # 19. The two copies of the record must agree.
    $split = Join-Path $root 'bin-split'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $split; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'install for the record check succeeds'
    $copy = @(Get-ChildItem -LiteralPath (Join-Path $localRoot "cleancodeshit") -Filter "install-record-*.json" -Force | Sort-Object LastWriteTime -Descending)[0]
    $originalBytes = [IO.File]::ReadAllBytes($copy.FullName)
    [IO.File]::WriteAllText($copy.FullName, ([Text.Encoding]::UTF8.GetString($originalBytes) -replace '"version"', '"edited"'))
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $split; NoPath = $true }
    Assert-That (($run.Code -ne 0) -and ($run.Text -match 'disagree')) 'copies of the record that disagree stop the uninstall'
    Assert-That (Test-Path (Join-Path $split 'cleancodeshit.exe')) 'nothing was removed'
    [IO.File]::WriteAllBytes($copy.FullName, $originalBytes)
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $split; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'uninstall works again once the copies agree'

    # 20. A PATH of type REG_SZ stays REG_SZ.
    Set-ScratchPath 'C:\Alpha;C:\Beta' 'String'
    $sz = Join-Path $root 'bin-sz'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $sz; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That (($run.Code -eq 0) -and ($state.Raw -ceq ('C:\Alpha;C:\Beta;' + $sz))) 'the folder is appended to a REG_SZ PATH'
    Assert-That ($state.Kind -eq 'String') 'a REG_SZ PATH stays REG_SZ'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $sz; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That (($state.Raw -ceq 'C:\Alpha;C:\Beta') -and ($state.Kind -eq 'String')) 'uninstall restores the REG_SZ PATH exactly'

    # 21. Empty segments are kept byte for byte.
    $original = 'C:\Alpha;;C:\Beta;'
    Set-ScratchPath $original 'ExpandString'
    $gaps = Join-Path $root 'bin-gaps'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $gaps; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That (($run.Code -eq 0) -and ($state.Raw -ceq ($original + ';' + $gaps))) 'empty segments survive an install'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $gaps; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That ($state.Raw -ceq $original) 'empty segments survive an uninstall'

    # 22. An equivalent entry that was already on PATH is never added to or removed.
    $equivalent = Join-Path $root 'bin-equivalent'
    $original = 'C:\Alpha;' + $equivalent + '\;C:\Beta'
    Set-ScratchPath $original 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $equivalent; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ($run.Text -match 'already on your user PATH')) 'an equivalent PATH entry counts as already there'
    Assert-That ((Get-ScratchPath).Raw -ceq $original) 'install leaves PATH as it was'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $equivalent; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'uninstall with a pre-existing PATH entry succeeds'
    Assert-That ((Get-ScratchPath).Raw -ceq $original) 'a PATH entry that was already there is kept on uninstall'

    # 23. Only the one recorded segment is removed.
    $single = Join-Path $root 'bin-single'
    Set-ScratchPath 'C:\Alpha' 'ExpandString'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $single; UserEnvironmentKey = $scratchKey }
    Assert-That (($run.Code -eq 0) -and ((Get-ScratchPath).Raw -ceq ('C:\Alpha;' + $single))) 'the folder is appended once'
    # The account adds its own, equivalent-looking entries and another folder.
    Set-ScratchPath ($single + '\;C:\Alpha;' + $single + ';C:\Later;' + $single.ToUpperInvariant()) 'ExpandString'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $single; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'uninstall with later PATH edits succeeds'
    Assert-That ((Get-ScratchPath).Raw -ceq ($single + '\;C:\Alpha;C:\Later;' + $single.ToUpperInvariant())) 'uninstall removes only the segment it recorded'

    # 24. A PATH that did not exist is created, then removed again.
    Set-ScratchPath '' ''
    $fresh = Join-Path $root 'bin-fresh-path'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $fresh; UserEnvironmentKey = $scratchKey }
    $state = Get-ScratchPath
    Assert-That (($run.Code -eq 0) -and $state.Exists -and ($state.Raw -ceq $fresh) -and ($state.Kind -eq 'ExpandString')) 'a PATH that did not exist is created as REG_EXPAND_SZ'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $fresh; UserEnvironmentKey = $scratchKey }
    Assert-That (-not (Get-ScratchPath).Exists) 'uninstall removes a PATH value that it created'
}
finally {
    $env:Path = $savedPath
    $env:PATHEXT = $savedPathExt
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
