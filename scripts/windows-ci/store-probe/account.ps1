# Runs as the disposable standard account. It fills that account's own caches
# with fixture files and compares an unpackaged clean with packaged ones.
param([string] $Stage)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$expected = (Get-Content (Join-Path $Stage 'account.txt')).Trim()
$userHome = [Environment]::GetFolderPath('UserProfile')
$who = [Security.Principal.WindowsIdentity]::GetCurrent().Name.Split('\')[-1]
if ($who -ne $expected -or (Split-Path $userHome -Leaf) -ne $expected) { throw "refusing: $userHome is not the disposable account $expected" }
$local = Join-Path $userHome 'AppData\Local'
$roaming = Join-Path $userHome 'AppData\Roaming'
# The environment came from the runner account. Point it at this one.
$env:USERNAME = $who
$env:USERPROFILE = $userHome
$env:LOCALAPPDATA = $local
$env:APPDATA = $roaming
$env:TEMP = $env:TMP = Join-Path $local 'Temp'
New-Item -ItemType Directory -Force -Path $env:TEMP | Out-Null
"profile: $userHome"
Add-Type @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class Pkg {
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern int GetPackageFullName(IntPtr p, ref int n, StringBuilder s);
  public static string Of(IntPtr p) { int n = 512; var s = new StringBuilder(n); int r = GetPackageFullName(p, ref n, s); return r == 0 ? s.ToString() : "none (" + r + ")"; }
}
'@

$caches = [ordered]@{
    npx        = Join-Path $local 'npm-cache\_npx'
    playwright = Join-Path $local 'ms-playwright'
    bun        = Join-Path $userHome '.bun\install\cache'
}
function New-Fixture {
    foreach ($path in $caches.Values) {
        New-Item -ItemType Directory -Force -Path (Join-Path $path 'nested\deep') | Out-Null
        [IO.File]::WriteAllBytes((Join-Path $path 'a.bin'), [byte[]]::new(65536))
        [IO.File]::WriteAllBytes((Join-Path $path 'nested\deep\b.bin'), [byte[]]::new(65536))
    }
    [IO.File]::WriteAllText((Join-Path $local 'ccs-sentinel.txt'), 'outside every cache')
}
function Show-State([string] $When) {
    foreach ($entry in $caches.GetEnumerator()) {
        $files = @(Get-ChildItem -LiteralPath $entry.Value -Recurse -File -Force -ErrorAction SilentlyContinue).Count
        "  [$When] $($entry.Key): exists=$(Test-Path -LiteralPath $entry.Value) files=$files"
    }
    "  [$When] sentinel: $(Test-Path (Join-Path $local 'ccs-sentinel.txt'))"
}
function Show-Tree([string] $Label, [string] $Path) {
    "  $Label"
    if (Test-Path -LiteralPath $Path) {
        Get-ChildItem -LiteralPath $Path -Recurse -Force -ErrorAction SilentlyContinue | Select-Object -First 25 | ForEach-Object { "    $($_.FullName.Substring($Path.Length)) $(if (-not $_.PSIsContainer) { $_.Length })" }
    } else { '    (absent)' }
}
function Invoke-Clean([string] $Exe) {
    foreach ($item in $caches.Keys) {
        $ErrorActionPreference = 'Continue'
        $text = (& $Exe --select $item --yes --no-color --ascii 2>&1 | Out-String)
        $code = $LASTEXITCODE
        $ErrorActionPreference = 'Stop'
        "  $item : exit $code"
        $text -split "`r?`n" | Where-Object { $_ -match 'Freed:|cannot be cleaned by|Log:|--select' -and $_ -notmatch 'listed item' } | Select-Object -Last 3 | ForEach-Object { "      $_" }
    }
}

function Show-Scan([string] $Exe) {
    $ErrorActionPreference = 'Continue'
    $lines = & $Exe --json 2>&1 | Out-String
    $ErrorActionPreference = 'Stop'
    $lines -split "`r?`n" | Where-Object { $_ -match '"(npx|playwright|bun|cargo)"' -and $_ -match 'detail|status|finished|measured|result' } | Select-Object -Last 6 | ForEach-Object { "    scan: $_" }
}

'--- control: the same executable without a package'
New-Fixture
Show-Scan (Join-Path $Stage 'control-cli.exe')
Invoke-Clean (Join-Path $Stage 'control-cli.exe')
Show-State 'after control'
Show-Tree 'real run log folder' (Join-Path $local 'cleancodeshit')
Remove-Item -Recurse -Force (Join-Path $local 'cleancodeshit') -ErrorAction SilentlyContinue

foreach ($variant in 'Default', 'Unvirtualized', 'Excluded', 'Patched') {
    "--- packaged: $variant"
    try {
        Add-AppxPackage -Path (Join-Path $Stage "$variant.msix")
        $pkg = Get-AppxPackage -Name "CcsStoreProbe.$variant"
        "  installed: $($pkg.PackageFullName) at $($pkg.InstallLocation)"
        $alias = Join-Path $local "Microsoft\WindowsApps\ccs-probe-cli-$($variant.ToLowerInvariant()).exe"
        foreach ($pass in 1, 2) {
            "  pass $pass"
            New-Fixture
            if ($pass -eq 1) { Show-Scan $alias }
            Invoke-Clean $alias
            Show-State "outside view after pass $pass"
        }
        Show-Tree 'real run log folder' (Join-Path $local 'cleancodeshit')
        Show-Tree 'package private AppData' (Join-Path $local "Packages\$($pkg.PackageFamilyName)\LocalCache")
        Remove-Item -Recurse -Force (Join-Path $local 'cleancodeshit') -ErrorAction SilentlyContinue
    } catch { "  ERROR $_"; $_.ScriptStackTrace }
}

'--- plain Win32 file calls inside the package context, no cleaner code'
$raw = Join-Path $Stage 'raw.ps1'
foreach ($variant in 'Default', 'Unvirtualized', 'Excluded') {
    try {
        $pkg = Get-AppxPackage -Name "CcsStoreProbe.$variant"
        New-Fixture
        $result = Join-Path $Stage "out\raw-$variant.txt"
        Invoke-CommandInDesktopPackage -PackageFamilyName $pkg.PackageFamilyName -AppId Cli -Command powershell.exe -PreventBreakaway -Args "-NoProfile -ExecutionPolicy Bypass -File `"$raw`" `"$local`" `"$userHome`" `"$result`""
        for ($i = 0; $i -lt 30 -and -not (Test-Path "$result.done"); $i++) { Start-Sleep 1 }
        "  $variant, inside the package"
        if (Test-Path $result) { Get-Content $result | ForEach-Object { "    $_" } } else { '    no result' }
        Show-State "outside, $variant"
        "    [outside, $variant] file the package created is visible: $(Test-Path (Join-Path $local 'ccs-new-from-package\new.txt'))"
        Remove-Item -Recurse -Force (Join-Path $local 'ccs-new-from-package') -ErrorAction SilentlyContinue
    } catch { "  $variant ERROR $_" }
}

'--- desktop app window, demo mode only, sample data'
try {
    $pkg = Get-AppxPackage -Name 'CcsStoreProbe.Default'
    $env:CCS_DESKTOP_DEMO = '1'
    Start-Process (Join-Path $local 'Microsoft\WindowsApps\ccs-probe-app-default.exe')
    for ($i = 0; $i -lt 40; $i++) {
        Start-Sleep 1
        $app = Get-Process -Name cleancodeshit-desktop -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($app -and $app.MainWindowTitle) { break }
    }
    if ($app) {
        "  window title: '$($app.MainWindowTitle)' package: $([Pkg]::Of($app.Handle))"
        Start-Sleep 5
        $views = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Where-Object { $_.CommandLine -match 'cleancodeshit|CcsStoreProbe' })
        "  webview processes: $($views.Count); still running: $(-not $app.HasExited)"
        Show-Tree 'webview data, real' (Join-Path $local 'app.cleancodeshit.desktop')
        Stop-Process -Id $app.Id -Force
    } else { '  no process' }
} catch { "  ERROR $_" }

'--- uninstall'
foreach ($variant in 'Default', 'Unvirtualized', 'Excluded', 'Patched') {
    try {
        $pkg = Get-AppxPackage -Name "CcsStoreProbe.$variant"
        if ($pkg) {
            Remove-AppxPackage -Package $pkg.PackageFullName
            "  $variant private AppData left: $(Test-Path (Join-Path $local "Packages\$($pkg.PackageFamilyName)"))"
        }
    } catch { "  $variant ERROR $_" }
}
exit 0
