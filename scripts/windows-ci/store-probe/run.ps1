# Research probe for issue #82. Hosted, disposable runners only.
[CmdletBinding()]
param([Parameter(Mandatory)] [string] $Binaries, [Parameter(Mandatory)] [string] $Icons)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'This probe requires a disposable GitHub-hosted runner.'
}
$os = Get-CimInstance Win32_OperatingSystem
"OS: $($os.Caption) build $($os.BuildNumber) $($os.OSArchitecture)"
"EnableLUA: $((Get-ItemProperty HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System).EnableLUA)"

$stage = Join-Path $env:ProgramData ('ccs-store-probe-' + [guid]::NewGuid().ToString('N'))
$out = Join-Path $stage 'out'
New-Item -ItemType Directory -Path $out -Force | Out-Null
$sdk = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin\10.*\x64\makeappx.exe' | Sort-Object { [version] $_.Directory.Parent.Name } | Select-Object -Last 1
$signtool = Join-Path $sdk.DirectoryName 'signtool.exe'
"SDK: $($sdk.FullName)"

# A throwaway certificate, trusted only on this disposable runner.
$cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=CCS Store Probe' -KeyUsage DigitalSignature -CertStoreLocation Cert:\CurrentUser\My -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
$cer = Join-Path $stage 'probe.cer'
Export-Certificate -Cert $cert -FilePath $cer | Out-Null
Import-Certificate -FilePath $cer -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null

# A harmless helper that asks for administrator rights and only reports itself.
$csc = 'C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$helper = Join-Path $stage 'elevate-probe.exe'
Set-Content (Join-Path $stage 'e.manifest') '<?xml version="1.0"?><assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0"><trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="requireAdministrator" uiAccess="false"/></requestedPrivileges></security></trustInfo></assembly>'
Set-Content (Join-Path $stage 'e.cs') @'
using System; using System.IO; using System.Runtime.InteropServices; using System.Security.Principal; using System.Text;
class P {
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern int GetCurrentPackageFullName(ref int n, StringBuilder s);
  static void Main(string[] a) {
    int n = 512; var s = new StringBuilder(n); int r = GetCurrentPackageFullName(ref n, s);
    bool admin = new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator);
    File.WriteAllText(a[0], "admin=" + admin + " package=" + (r == 0 ? s.ToString() : "none (" + r + ")"));
  }
}
'@
& $csc /nologo "/out:$helper" "/win32manifest:$(Join-Path $stage 'e.manifest')" (Join-Path $stage 'e.cs')
if ($LASTEXITCODE -ne 0) { throw 'csc failed' }

$unvirtualized = '    <rescap:Capability Name="unvirtualizedResources" />'
$variants = @(
    @{ Name = 'Default'; Properties = ''; Capabilities = '' }
    @{ Name = 'Unvirtualized'; Properties = '    <desktop6:FileSystemWriteVirtualization>disabled</desktop6:FileSystemWriteVirtualization>'; Capabilities = $unvirtualized }
    @{ Name = 'Excluded'; Properties = '    <virtualization:FileSystemWriteVirtualization><virtualization:ExcludedDirectories><virtualization:ExcludedDirectory>$(KnownFolder:LocalAppData)\npm-cache</virtualization:ExcludedDirectory><virtualization:ExcludedDirectory>$(KnownFolder:LocalAppData)\ms-playwright</virtualization:ExcludedDirectory></virtualization:ExcludedDirectories></virtualization:FileSystemWriteVirtualization>'; Capabilities = $unvirtualized }
    @{ Name = 'Elevation'; Properties = ''; Capabilities = '    <rescap:Capability Name="allowElevation" />' }
)
foreach ($variant in $variants) {
    $root = Join-Path $stage "layout-$($variant.Name)"
    New-Item -ItemType Directory -Path (Join-Path $root 'Assets') -Force | Out-Null
    Copy-Item (Join-Path $Binaries 'cleancodeshit.exe'), (Join-Path $Binaries 'cleancodeshit-desktop.exe'), $helper $root
    Copy-Item (Join-Path $Icons '64x64.png') (Join-Path $root 'Assets\StoreLogo.png')
    Copy-Item (Join-Path $Icons '64x64.png') (Join-Path $root 'Assets\Square44x44Logo.png')
    Copy-Item (Join-Path $Icons '128x128.png') (Join-Path $root 'Assets\Square150x150Logo.png')
    $manifest = (Get-Content -Raw (Join-Path $PSScriptRoot 'AppxManifest.xml.in')).Replace('@NAME@', $variant.Name).Replace('@LOWER@', $variant.Name.ToLowerInvariant()).Replace('@PROPERTIES@', $variant.Properties).Replace('@CAPABILITIES@', $variant.Capabilities)
    [IO.File]::WriteAllText((Join-Path $root 'AppxManifest.xml'), $manifest)
    $msix = Join-Path $stage "$($variant.Name).msix"
    & $sdk.FullName pack /o /d $root /p $msix 2>&1 | Tee-Object -Variable packLog | Out-Null
    if ($LASTEXITCODE -ne 0) { $packLog | Out-String; throw "makeappx failed for $($variant.Name)" }
    & $signtool sign /q /fd SHA256 /sha1 $cert.Thumbprint $msix
    if ($LASTEXITCODE -ne 0) { throw "signtool failed for $($variant.Name)" }
}
Copy-Item (Join-Path $Binaries 'cleancodeshit.exe') (Join-Path $stage 'control-cli.exe')
Copy-Item (Join-Path $PSScriptRoot 'account.ps1') $stage

$name = 'ccs-ci-' + [guid]::NewGuid().ToString('N').Substring(0, 12)
$password = ConvertTo-SecureString ('Cc1!' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
$account = New-LocalUser -Name $name -Password $password
try {
    $users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
    if (-not (Get-LocalGroupMember -SID $users | Where-Object SID -eq $account.SID)) { Add-LocalGroupMember -SID $users -Member $account }
    & icacls.exe $stage /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)(F)' '*S-1-5-18:(OI)(CI)(F)' "*$($account.SID):(OI)(CI)(RX)" | Out-Null
    & icacls.exe $out /grant "*$($account.SID):(OI)(CI)(M)" | Out-Null
    Set-Content (Join-Path $stage 'account.txt') $name

    $start = [Diagnostics.ProcessStartInfo]::new('C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe')
    $start.WorkingDirectory = $stage
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($a in '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $stage 'account.ps1'), $stage) { $start.ArgumentList.Add($a) }
    $start.UserName = $name; $start.Domain = '.'; $start.Password = $password; $start.LoadUserProfile = $true
    $start.Environment.Remove('PSModulePath') | Out-Null
    $process = [Diagnostics.Process]::Start($start)
    $stdout = $process.StandardOutput.ReadToEndAsync(); $stderr = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit(900000)) { $process.Kill($true); $process.WaitForExit() ; 'TIMED OUT' }
    '===== standard account ====='
    $stdout.GetAwaiter().GetResult(); $stderr.GetAwaiter().GetResult()
    "account script exit: $($process.ExitCode)"

    '===== install folder access ====='
    $installed = Get-AppxPackage -AllUsers -Name 'CcsStoreProbe.Default'
    $path = $installed.InstallLocation
    foreach ($p in (Join-Path $path 'elevate-probe.exe'), $path, (Split-Path $path), 'C:\Program Files') {
        $acl = Get-Acl -LiteralPath $p
        "$p"
        "  owner: $($acl.Owner)"
        "  sddl: $($acl.Sddl)"
    }

    '===== elevation from inside the package, as the elevated runner ====='
    foreach ($variant in 'Default', 'Elevation') {
        try {
            Add-AppxPackage -Path (Join-Path $stage "$variant.msix")
            $pkg = Get-AppxPackage -Name "CcsStoreProbe.$variant"
            $result = Join-Path $out "elevate-$variant.txt"
            $launch = Join-Path $out "launch-$variant.ps1"
            Set-Content $launch "try { Start-Process -FilePath '$($pkg.InstallLocation)\elevate-probe.exe' -ArgumentList '$result' -Verb RunAs -Wait -ErrorAction Stop } catch { Set-Content '$result' ('FAILED ' + `$_.Exception.Message) }"
            Invoke-CommandInDesktopPackage -PackageFamilyName $pkg.PackageFamilyName -AppId Cli -Command powershell.exe -PreventBreakaway -Args "-NoProfile -ExecutionPolicy Bypass -File `"$launch`""
            for ($i = 0; $i -lt 30 -and -not (Test-Path $result); $i++) { Start-Sleep 1 }
            Start-Sleep 1
            "$variant : $(if (Test-Path $result) { Get-Content $result } else { 'no result in 30 s' })"
        } catch { "$variant : ERROR $_" }
    }
}
finally {
    Remove-LocalUser -SID $account.SID
}
