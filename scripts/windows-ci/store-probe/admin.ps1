# Runs as the hosted runner's elevated account.
param([string] $stage)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$out = Join-Path $stage 'out'
foreach ($variant in 'Default', 'Elevation') { Add-AppxPackage -Path (Join-Path $stage "$variant.msix") }
'===== install folder access ====='
$installed = Get-AppxPackage -Name 'CcsStoreProbe.Default'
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
