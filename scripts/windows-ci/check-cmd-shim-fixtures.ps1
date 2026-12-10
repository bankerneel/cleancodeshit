[CmdletBinding()]
param(
    [Parameter()]
    [string] $WorkRoot = ''
)

# Regenerates the committed cmd-shim fixtures with the real generators at
# pinned versions and fails when the output differs from the fixtures under
# crates/ccs-core/tests/fixtures/cmd-shim/. The pnpm generator is published
# as @zkochan/cmd-shim (the package in github.com/pnpm/cmd-shim). The
# shipped npm fixture (npm-shipped-11.6.0.cmd) is not generated output: it
# is the bin/npm.cmd file npm ships, copied from the npm/cli v11.6.0 tag.
# cmd-shim 2.0.0 has no NODE_PATH shebang support, so it has no NODE_PATH
# case.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
$fixtureDir = Join-Path $repoRoot 'crates\ccs-core\tests\fixtures\cmd-shim'
$generate = Join-Path $PSScriptRoot 'cmd-shim\generate.mjs'
$nodePathValue = '%~dp0\node_modules\tool\bin\node_modules;%~dp0\node_modules'

if ($WorkRoot -eq '') {
    $WorkRoot = Join-Path $env:RUNNER_TEMP ('ccs-cmd-shim-' + [guid]::NewGuid().ToString('N'))
    if ($env:RUNNER_TEMP -eq $null -or $env:RUNNER_TEMP -eq '') {
        $WorkRoot = Join-Path ([IO.Path]::GetTempPath()) ('ccs-cmd-shim-' + [guid]::NewGuid().ToString('N'))
    }
}
New-Item -ItemType Directory -Path $WorkRoot -Force | Out-Null
$generatedDir = Join-Path $WorkRoot 'generated'
New-Item -ItemType Directory -Path $generatedDir -Force | Out-Null

$npm = 'npm.cmd'
if (-not (Get-Command $npm -ErrorAction SilentlyContinue)) {
    $npm = 'npm'
}

$cases = @(
    @{ Prefix = 'g9'; Package = 'cmd-shim@9.0.2'; Kind = 'npm'; GeneratorDir = 'g9\node_modules\cmd-shim'; NodePath = $false; File = 'cmd-shim-9.0.2.cmd' },
    @{ Prefix = 'g9'; Package = 'cmd-shim@9.0.2'; Kind = 'npm'; GeneratorDir = 'g9\node_modules\cmd-shim'; NodePath = $true; File = 'cmd-shim-9.0.2-node-path.cmd' },
    @{ Prefix = 'g4'; Package = 'cmd-shim@4.1.0'; Kind = 'npm'; GeneratorDir = 'g4\node_modules\cmd-shim'; NodePath = $false; File = 'cmd-shim-4.1.0.cmd' },
    @{ Prefix = 'g4'; Package = 'cmd-shim@4.1.0'; Kind = 'npm'; GeneratorDir = 'g4\node_modules\cmd-shim'; NodePath = $true; File = 'cmd-shim-4.1.0-node-path.cmd' },
    @{ Prefix = 'g2'; Package = 'cmd-shim@2.0.0'; Kind = 'npm'; GeneratorDir = 'g2\node_modules\cmd-shim'; NodePath = $false; File = 'cmd-shim-2.0.0.cmd' },
    @{ Prefix = 'gp'; Package = '@zkochan/cmd-shim@9.0.8'; Kind = 'pnpm'; GeneratorDir = 'gp\node_modules\@zkochan\cmd-shim'; NodePath = $false; File = 'pnpm-cmd-shim-9.0.8.cmd' },
    @{ Prefix = 'gp'; Package = '@zkochan/cmd-shim@9.0.8'; Kind = 'pnpm'; GeneratorDir = 'gp\node_modules\@zkochan\cmd-shim'; NodePath = $true; File = 'pnpm-cmd-shim-9.0.8-node-path.cmd' },
    @{ Prefix = 'gp7'; Package = '@zkochan/cmd-shim@7.0.0'; Kind = 'pnpm'; GeneratorDir = 'gp7\node_modules\@zkochan\cmd-shim'; NodePath = $false; File = 'pnpm-cmd-shim-7.0.0.cmd' },
    @{ Prefix = 'gp7'; Package = '@zkochan/cmd-shim@7.0.0'; Kind = 'pnpm'; GeneratorDir = 'gp7\node_modules\@zkochan\cmd-shim'; NodePath = $true; File = 'pnpm-cmd-shim-7.0.0-node-path.cmd' }
)

$installed = @{}
foreach ($case in $cases) {
    if (-not $installed.ContainsKey($case.Prefix)) {
        $prefix = Join-Path $WorkRoot $case.Prefix
        & $npm install --no-save --ignore-scripts --prefix $prefix $case.Package
        if ($LASTEXITCODE -ne 0) {
            throw "Installing $($case.Package) failed with exit code $LASTEXITCODE."
        }
        $installed[$case.Prefix] = $true
    }
    $generatorDir = Join-Path $WorkRoot $case.GeneratorDir
    $workCase = Join-Path $WorkRoot ('work-' + $case.File)
    $outFile = Join-Path $generatedDir $case.File
    $nodePath = '-'
    if ($case.NodePath) {
        $nodePath = $nodePathValue
    }
    & node $generate --kind $case.Kind --generator $generatorDir --node-path $nodePath --work $workCase --out $outFile
    if ($LASTEXITCODE -ne 0) {
        throw "Generating $($case.File) failed with exit code $LASTEXITCODE."
    }
}

$failed = $false
foreach ($case in $cases) {
    $committed = Join-Path $fixtureDir $case.File
    $generated = Join-Path $generatedDir $case.File
    if (-not (Test-Path -LiteralPath $committed -PathType Leaf)) {
        Write-Host "Missing committed fixture $($case.File)"
        $failed = $true
        continue
    }
    $want = [IO.File]::ReadAllBytes($committed)
    $got = [IO.File]::ReadAllBytes($generated)
    $same = $want.Length -eq $got.Length
    if ($same) {
        for ($i = 0; $i -lt $want.Length; $i++) {
            if ($want[$i] -ne $got[$i]) {
                $same = $false
                break
            }
        }
    }
    if (-not $same) {
        Write-Host "Fixture drift in $($case.File): committed $($want.Length) bytes, generated $($got.Length) bytes"
        $failed = $true
    }
}
if ($failed) {
    throw 'Regenerated cmd-shim fixtures differ from the committed fixtures.'
}
Write-Host "cmd-shim fixtures match the pinned generators ($($cases.Count) cases)."
