# Runs as the disposable standard account. It fills that account's own caches
# with fixture files and compares an unpackaged clean with packaged ones.
param([string] $Stage)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$expected = (Get-Content (Join-Path $Stage 'account.txt')).Trim()
$userHome = [Environment]::GetFolderPath('UserProfile')
$who = [Security.Principal.WindowsIdentity]::GetCurrent().Name.Split('\')[-1]
if ($who -ne $expected -or (Split-Path $userHome -Leaf) -ne $expected) { throw "refusing: $userHome is not the disposable account $expected" }
$local = [Environment]::GetFolderPath('LocalApplicationData')
$roaming = [Environment]::GetFolderPath('ApplicationData')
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
    pip        = Join-Path $local 'pip\Cache\http-v2'
    yarn       = Join-Path $local 'Yarn\Cache\v6'
    npm        = Join-Path $local 'npm-cache\_cacache'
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
        $text -split "`r?`n" | Where-Object { $_ -match 'Freed|cleaned|skip|refus|fail|Log:|left|Error|unknown|npm' } | Select-Object -Last 8 | ForEach-Object { "      $_" }
    }
}

'--- control: the same executable without a package'
New-Fixture
Invoke-Clean (Join-Path $Stage 'control-cli.exe')
Show-State 'after control'
Show-Tree 'real run log folder' (Join-Path $local 'cleancodeshit')
Remove-Item -Recurse -Force (Join-Path $local 'cleancodeshit') -ErrorAction SilentlyContinue

foreach ($variant in 'Default', 'Unvirtualized', 'Excluded') {
    "--- packaged: $variant"
    try {
        Add-AppxPackage -Path (Join-Path $Stage "$variant.msix")
        $pkg = Get-AppxPackage -Name "CcsStoreProbe.$variant"
        "  installed: $($pkg.PackageFullName) at $($pkg.InstallLocation)"
        $alias = Join-Path $local "Microsoft\WindowsApps\ccs-probe-cli-$($variant.ToLowerInvariant()).exe"
        foreach ($pass in 1, 2) {
            "  pass $pass"
            New-Fixture
            Invoke-Clean $alias
            Show-State "outside view after pass $pass"
        }
        Show-Tree 'real run log folder' (Join-Path $local 'cleancodeshit')
        Show-Tree 'package private AppData' (Join-Path $local "Packages\$($pkg.PackageFamilyName)\LocalCache")
        Remove-Item -Recurse -Force (Join-Path $local 'cleancodeshit') -ErrorAction SilentlyContinue
    } catch { "  ERROR $_"; $_.ScriptStackTrace }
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
foreach ($variant in 'Default', 'Unvirtualized', 'Excluded') {
    try {
        $pkg = Get-AppxPackage -Name "CcsStoreProbe.$variant"
        if ($pkg) {
            Remove-AppxPackage -Package $pkg.PackageFullName
            "  $variant private AppData left: $(Test-Path (Join-Path $local "Packages\$($pkg.PackageFamilyName)"))"
        }
    } catch { "  $variant ERROR $_" }
}
exit 0
