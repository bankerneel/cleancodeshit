[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $ExecutablePath,
    [switch] $ForbidCiAutoConfirm
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$bytes = [System.IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $ExecutablePath).Path)
if ($bytes.Length -lt 64 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
    throw "Not a valid PE DOS header: $ExecutablePath"
}

$eLfanew = [BitConverter]::ToInt32($bytes, 0x3C)
if ($eLfanew -le 0 -or $eLfanew + 24 -ge $bytes.Length) {
    throw "Invalid e_lfanew offset in PE header: $ExecutablePath"
}
if ([BitConverter]::ToUInt32($bytes, $eLfanew) -ne 0x00004550) {
    throw "Missing PE signature in $ExecutablePath"
}

$numSections = [BitConverter]::ToUInt16($bytes, $eLfanew + 6)
$optHeaderSize = [BitConverter]::ToUInt16($bytes, $eLfanew + 20)
$optStart = $eLfanew + 24
$magic = [BitConverter]::ToUInt16($bytes, $optStart)
if ($magic -eq 0x20B) {
    $dataDirStart = $optStart + 112
    $loadFlagsOffsetInConfig = 78
} elseif ($magic -eq 0x10B) {
    $dataDirStart = $optStart + 96
    $loadFlagsOffsetInConfig = 54
} else {
    throw "Unsupported PE optional header magic: 0x$($magic.ToString('X'))"
}

$sectionsStart = $optStart + $optHeaderSize
$sections = @()
for ($i = 0; $i -lt $numSections; $i++) {
    $off = $sectionsStart + ($i * 40)
    $vSize = [BitConverter]::ToUInt32($bytes, $off + 8)
    $vAddr = [BitConverter]::ToUInt32($bytes, $off + 12)
    $rawSize = [BitConverter]::ToUInt32($bytes, $off + 16)
    $rawPtr = [BitConverter]::ToUInt32($bytes, $off + 20)
    $sections += [pscustomobject]@{
        VirtualAddress = $vAddr
        Span           = [Math]::Max($vSize, $rawSize)
        RawPtr         = $rawPtr
        RawSize        = $rawSize
    }
}

function Convert-RvaToOffset {
    param([uint32] $Rva)
    foreach ($sec in $sections) {
        if ($Rva -ge $sec.VirtualAddress -and $Rva -lt ($sec.VirtualAddress + $sec.Span)) {
            $delta = $Rva - $sec.VirtualAddress
            if ($delta -lt $sec.RawSize) {
                return [int]($sec.RawPtr + $delta)
            }
        }
    }
    throw "RVA 0x$($Rva.ToString('X')) is outside mapped file sections."
}

function Read-AsciiZ {
    param([int] $Offset)
    $end = $Offset
    while ($end -lt $bytes.Length -and $bytes[$end] -ne 0) {
        $end++
    }
    [System.Text.Encoding]::ASCII.GetString($bytes, $Offset, $end - $Offset)
}

# 1. Verify IMAGE_LOAD_CONFIG_DIRECTORY.DependentLoadFlags includes 0x0800 (LOAD_LIBRARY_SEARCH_SYSTEM32).
$loadCfgRva = [BitConverter]::ToUInt32($bytes, $dataDirStart + (10 * 8))
$loadCfgSize = [BitConverter]::ToUInt32($bytes, $dataDirStart + (10 * 8) + 4)
if ($loadCfgRva -eq 0 -or $loadCfgSize -lt ($loadFlagsOffsetInConfig + 2)) {
    throw "Missing or truncated IMAGE_LOAD_CONFIG_DIRECTORY in $ExecutablePath"
}
$loadCfgOffset = Convert-RvaToOffset -Rva $loadCfgRva
$structSize = [BitConverter]::ToUInt32($bytes, $loadCfgOffset)
if ($structSize -lt ($loadFlagsOffsetInConfig + 2)) {
    throw "Load config Size ($structSize) is too small to carry DependentLoadFlags"
}
$dependentLoadFlags = [BitConverter]::ToUInt16($bytes, $loadCfgOffset + $loadFlagsOffsetInConfig)
Write-Host ("DependentLoadFlags: 0x{0:X4}" -f $dependentLoadFlags)
if (($dependentLoadFlags -band 0x0800) -ne 0x0800) {
    throw ("Expected LOAD_LIBRARY_SEARCH_SYSTEM32 (0x0800) in DependentLoadFlags, got 0x{0:X4}" -f $dependentLoadFlags)
}

# 2. Dump and allowlist-check PE Import Directory DLLs (verify System32-only + static CRT).
$importRva = [BitConverter]::ToUInt32($bytes, $dataDirStart + 8)
$importSize = [BitConverter]::ToUInt32($bytes, $dataDirStart + 12)
if ($importRva -eq 0 -or $importSize -eq 0) {
    throw "Missing PE import directory in $ExecutablePath"
}

$allowedExactDlls = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
foreach ($dll in @(
    'kernel32.dll',
    'advapi32.dll',
    'shell32.dll',
    'ole32.dll',
    'combase.dll',
    'bcrypt.dll',
    'bcryptprimitives.dll',
    'user32.dll',
    'userenv.dll',
    'ntdll.dll',
    'sechost.dll',
    'rpcrt4.dll',
    'synchronization.dll'
)) {
    [void]$allowedExactDlls.Add($dll)
}

if ([BitConverter]::ToUInt32($bytes, $dataDirStart + (13 * 8)) -ne 0) {
    throw "Unexpected delay-loaded imports in elevated helper: $ExecutablePath"
}

$imports = [System.Collections.Generic.List[string]]::new()
$descOffset = Convert-RvaToOffset -Rva $importRva
while ($true) {
    $origFirstThunk = [BitConverter]::ToUInt32($bytes, $descOffset)
    $timeStamp = [BitConverter]::ToUInt32($bytes, $descOffset + 4)
    $forwarder = [BitConverter]::ToUInt32($bytes, $descOffset + 8)
    $nameRva = [BitConverter]::ToUInt32($bytes, $descOffset + 12)
    $firstThunk = [BitConverter]::ToUInt32($bytes, $descOffset + 16)
    if ($origFirstThunk -eq 0 -and $timeStamp -eq 0 -and $forwarder -eq 0 -and $nameRva -eq 0 -and $firstThunk -eq 0) {
        break
    }
    $nameOffset = Convert-RvaToOffset -Rva $nameRva
    $dllName = Read-AsciiZ -Offset $nameOffset
    $imports.Add($dllName)
    $descOffset += 20
}

Write-Host "PE imports ($($imports.Count)):"
foreach ($dll in $imports) {
    Write-Host "  - $dll"
    $lower = $dll.ToLowerInvariant()
    if ($lower -match '^(vcruntime|msvcp|concrt|ucrtbase)' -or $lower.StartsWith('api-ms-win-crt-')) {
        throw "Dynamic CRT DLL imported ($dll); helper must link CRT statically (+crt-static)"
    }
    if (-not ($allowedExactDlls.Contains($lower) -or $lower -match '^api-ms-win-(core|security)-.+\.dll$')) {
        throw "Unexpected non-System32 DLL import in elevated helper: $dll"
    }
}

# 3. Ensure release builds never embed the CI auto-confirm test symbol/marker.
if ($ForbidCiAutoConfirm) {
    $ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
    if ($ascii.Contains('CCS_CI_AUTOCONFIRM_ACTIVE_MARKER')) {
        throw "Release helper binary unexpectedly contains CI auto-confirm marker"
    }
}

Write-Host "PE verification passed for $ExecutablePath"
