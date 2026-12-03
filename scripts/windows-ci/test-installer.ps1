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
# Everything happens under a scratch directory and a scratch registry key, so
# the real install folder, user PATH and logs are never touched. The script
# also runs on a developer machine for that reason.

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

function Assert-That([bool] $Condition, [string] $Message) {
    if ($Condition) {
        Write-Host ("ok   " + $Message)
    } else {
        Write-Host ("FAIL " + $Message)
        $failures.Add($Message)
    }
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
    $powershell = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
    $list = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $install)
    foreach ($entry in $Arguments.GetEnumerator()) {
        $list += "-$($entry.Key)"
        if ($entry.Value -isnot [bool]) { $list += [string] $entry.Value }
    }
    $output = & $powershell @list 2>&1 | Out-String
    return [pscustomobject]@{ Code = $LASTEXITCODE; Text = $output }
}

try {
    New-Item -ItemType Directory -Path $root | Out-Null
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

    # 2. A second install over the first replaces both copies.
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $dir; NoPath = $true }
    Assert-That ($run.Code -eq 0) 'reinstall succeeds'
    Assert-That (-not (Test-Path (Join-Path $dir 'cleancodeshit.exe.new'))) 'no .new file is left behind'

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
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($scratchKey)
    $key.SetValue('Path', '%SystemRoot%\Scratch;C:\Existing', [Microsoft.Win32.RegistryValueKind]::ExpandString)
    $key.Dispose()
    $pathDir = Join-Path $root 'bin-path'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $pathDir; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'install with PATH succeeds'
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($scratchKey)
    $raw = $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $kind = $key.GetValueKind('Path')
    $key.Dispose()
    Assert-That ($raw.StartsWith('%SystemRoot%\Scratch;C:\Existing;')) 'existing PATH entries are kept as written, with %VARIABLES% unexpanded'
    Assert-That ($raw.EndsWith($pathDir)) 'the install folder is appended to the user PATH'
    Assert-That ($kind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) 'the PATH value stays expandable'
    $run = Invoke-Installer @{ Version = $Version; Source = $release; InstallDir = $pathDir; UserEnvironmentKey = $scratchKey }
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($scratchKey)
    $again = $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $key.Dispose()
    Assert-That ($again -eq $raw) 'a second install adds nothing to PATH'
    Assert-That ($run.Text -match 'already on your user PATH') 'the second install says so'
    $run = Invoke-Installer @{ Uninstall = $true; InstallDir = $pathDir; UserEnvironmentKey = $scratchKey }
    Assert-That ($run.Code -eq 0) 'uninstall succeeds'
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($scratchKey)
    $after = $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $key.Dispose()
    Assert-That ($after -eq '%SystemRoot%\Scratch;C:\Existing') 'uninstall removes only its own PATH entry'
    Assert-That (-not (Test-Path (Join-Path $pathDir 'cleancodeshit.exe'))) 'uninstall removed the program'
    Assert-That (-not (Test-Path (Join-Path $pathDir 'ccsh.exe'))) 'uninstall removed the ccsh copy'
    Assert-That (-not (Test-Path $pathDir)) 'uninstall removed the empty install folder'

    # 11. Nothing here ever touched the machine PATH.
    $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    Assert-That (-not ($machine -like "*$root*")) 'the machine PATH was never changed'
}
finally {
    $env:Path = $savedPath
    $env:PATHEXT = $savedPathExt
    [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree($scratchKey, $false)
    if ((Split-Path -Leaf $root) -like 'ccs-installer-test-*') {
        Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($failures.Count -gt 0) {
    throw "$($failures.Count) installer check(s) failed."
}
Write-Host 'All installer checks passed.'
