$ErrorActionPreference = 'Stop'
$root = Join-Path $env:RUNNER_TEMP 'fake-sizes'
New-Item -ItemType Directory $root | Out-Null
$sizes = 0, 1, 532, 1023, 1024, 1340, 23506, 102400, 1023999, 1024000, 1048575, 2400016, 500000000, 1048576000, 2400000000
foreach ($s in $sizes) { fsutil file createnew (Join-Path $root "f$s.bin") $s | Out-Null }
$ns = (New-Object -ComObject Shell.Application).Namespace($root)
foreach ($s in $sizes) {
  $i = $ns.ParseName("f$s.bin")
  "EXPLORER $s column='$($ns.GetDetailsOf($i, 1))' tip='$(($ns.GetDetailsOf($i, -1)) -replace "`r?`n", ' / ')'"
}
$sub = New-Item -ItemType Directory (Join-Path $root 'sub')
fsutil file createnew (Join-Path $sub 'a.bin') 1650000000 | Out-Null
fsutil file createnew (Join-Path $sub 'b.bin') 750000000 | Out-Null
$i = $ns.ParseName('sub')
"EXPLORER folder 2400000000 tip='$(($ns.GetDetailsOf($i, -1)) -replace "`r?`n", ' / ')'"
