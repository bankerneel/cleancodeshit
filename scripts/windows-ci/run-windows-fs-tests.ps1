[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $TestExecutable
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'This helper requires a disposable GitHub-hosted runner.'
}

function Start-LibTest {
    param(
        [string] $Executable,
        [string[]] $Arguments,
        [pscredential] $Credential,
        [hashtable] $FixtureEnvironment = @{}
    )

    $start = [System.Diagnostics.ProcessStartInfo]::new($Executable)
    $start.WorkingDirectory = $stage
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in $Arguments) {
        $start.ArgumentList.Add($argument)
    }
    foreach ($entry in $FixtureEnvironment.GetEnumerator()) {
        $start.Environment[$entry.Key] = $entry.Value
    }
    if ($Credential) {
        $start.UserName = $Credential.UserName
        $start.Domain = '.'
        $start.Password = $Credential.Password
        $start.LoadUserProfile = $true
    }

    [System.Diagnostics.Process]::Start($start)
}

function Wait-LibTest {
    param(
        [System.Diagnostics.Process] $Process,
        [string[]] $ExpectedTest
    )

    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(300000)) {
            $process.Kill($true)
            $process.WaitForExit()
            throw 'The Windows filesystem tests timed out.'
        }
        $stdoutText = $stdout.GetAwaiter().GetResult()
        Write-Host $stdoutText
        Write-Host ($stderr.GetAwaiter().GetResult())
        if ($process.ExitCode -ne 0) {
            throw "Windows filesystem tests exited with status $($process.ExitCode)."
        }
        foreach ($test in $ExpectedTest) {
            $passed = '(?m)^test ' + [regex]::Escape($test) + ' \.\.\. ok\r?$'
            if ($stdoutText -cnotmatch $passed) {
                throw "Windows filesystem tests did not pass $test."
            }
        }
    }
    finally {
        $process.Dispose()
    }
}

function Invoke-LibTest {
    param(
        [string] $Executable,
        [string[]] $Arguments,
        [string[]] $ExpectedTest,
        [pscredential] $Credential
    )

    $process = Start-LibTest -Executable $Executable -Arguments $Arguments -Credential $Credential
    Wait-LibTest -Process $process -ExpectedTest $ExpectedTest
}

$principal = [Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'The original runner token must be elevated for the refusal fixture.'
}

$elevatedTest = 'windows_fs::tests_policy::refuses_elevated_process'
$standardTests = @(
    'windows_fs::tests_policy::allows_standard_process'
    'windows_fs::tests_policy::fixture_rejects_dangerous_component_names'
    'windows_fs::tests_policy::fixture_traverses_deep_unicode_names_beyond_max_path'
    'windows_fs::tests_handles::junction_escape_is_skipped_and_refused'
    'windows_fs::tests_handles::file_symlink_is_skipped_and_refused'
    'windows_fs::tests_handles::offline_file_is_skipped_before_open'
    'windows_fs::tests_handles::another_volume_identity_is_refused'
    'windows_fs::tests_handles::held_directory_cannot_be_renamed'
    'windows_fs::tests_handles::stale_identity_refuses_swapped_file'
    'windows_fs::entries::tests::refuses_filename_truncated_at_reported_length'
    'windows_fs::entries::tests::refuses_offset_outside_reported_length_or_overlapping_current_record'
    'windows_fs::helper::tests::helper_accepts_only_selected_default_catalog_actions'
    'windows_fs::helper::tests::helper_preflight_and_disposition_require_stored_names'
    'windows_fs::helper::tests::unprivileged_process_cannot_start_elevated_helper'
    'windows_fs::helper::transport::tests::timeout_after_request_delivery_is_indeterminate'
    # Live deletion runs only here, as the disposable standard account, against
    # fake homes inside that account's temporary directory.
    'windows_fs::tests_clean::direct_clean_removes_only_verified_roots_and_preserves_protected_entries'
    'windows_fs::tests_clean::refusals_happen_before_any_mutation'
    'windows_fs::tests_clean::presets_never_include_danger_or_stale_items'
    'windows_fs::tests_clean::swapped_root_or_parent_is_skipped_and_never_followed'
    'windows_fs::tests_clean::cancellation_inside_an_item_keeps_partial_progress_and_stops_later_items'
    'windows_fs::tests_clean::cancellation_between_items_and_before_start_touch_nothing_more'
    'windows_fs::tests_clean::incomplete_scan_cannot_authorize_deletion'
    'windows_fs::tests_clean::evidence_from_another_home_is_refused'
    'windows_fs::tests_clean::ordinary_scan_works_without_evidence_and_production_live_clean_is_disabled'
    'windows_fs::tests_clean::child_directory_disposition_holds_lifetime_handle_without_drop_reopen'
    'windows_fs::tests_clean::acl_denial_in_preflight_enumeration_and_disposition_reports_verified_held_bytes'
    'windows_fs::tests_clean::cancellation_inside_enumeration_and_immediately_before_disposition'
    'windows_fs::tests_clean::per_profile_lock_blocks_contention_releases_on_drop_and_recovers_abandoned'
    'windows_fs::tests_clean::outside_hard_link_target_survives_and_allocated_bytes_match_scan'
    'windows_fs::tests_clean::protected_policy_enforces_git_at_mutation_and_refuses_special_entries'
)
$helperServer = 'windows_fs::helper::tests::hosted_server'
$helperClient = 'windows_fs::helper::tests::hosted_client'
$source = (Resolve-Path -LiteralPath $TestExecutable).Path
$stage = Join-Path $env:ProgramData ('ccs-windows-fs-' + [guid]::NewGuid().ToString('N'))
$executable = Join-Path $stage 'ccs-core-tests.exe'
$accountSid = Join-Path $stage 'account.sid'
$links = Join-Path $stage 'ccs-ci-links'
$target = Join-Path $links 'target.txt'
$link = Join-Path $links 'link.txt'
$name = 'ccs-ci-' + [guid]::NewGuid().ToString('N').Substring(0, 12)
$password = ConvertTo-SecureString ('Cc1!' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
$account = $null

try {
    New-Item -ItemType Directory -Path $stage | Out-Null
    Invoke-LibTest -Executable $source -Arguments @('--ignored', '--exact', $elevatedTest) -ExpectedTest $elevatedTest

    $account = New-LocalUser -Name $name -Password $password
    $users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
    if (-not (Get-LocalGroupMember -SID $users | Where-Object SID -eq $account.SID)) {
        Add-LocalGroupMember -SID $users -Member $account
    }
    $credential = [pscredential]::new($name, $password)
    Copy-Item -LiteralPath $source -Destination $executable
    Set-Content -LiteralPath $accountSid -Value $account.SID.Value -Encoding ascii
    New-Item -ItemType Directory -Path $links | Out-Null
    Set-Content -LiteralPath $target -Value 'symlink target'
    New-Item -ItemType SymbolicLink -Path $link -Target $target | Out-Null

    # The test account can read the staged harness and link fixture. Its own
    # loaded profile provides writable temporary directories for all mutations.
    & icacls.exe $stage /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)(F)' '*S-1-5-18:(OI)(CI)(F)' "*$($account.SID):(OI)(CI)(RX)"
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not set the ACL on the disposable test staging directory.'
    }

    Invoke-LibTest -Executable $executable -Arguments @('windows_fs::', '--include-ignored', '--skip', $elevatedTest, '--skip', 'windows_fs::helper::tests::hosted_') -ExpectedTest $standardTests -Credential $credential

    # Exercise the real pipe authentication and NTFS deletion with a different
    # standard-user SID. The hosted session cannot display the UAC consent UI.
    $profile = Get-CimInstance Win32_UserProfile -Filter "SID='$($account.SID)'"
    if (-not $profile -or $profile.Special -or -not [System.IO.Directory]::Exists($profile.LocalPath)) {
        throw 'The disposable standard-user profile was not loaded.'
    }
    $cache = Join-Path $profile.LocalPath '.bun/install/cache'
    $blocked = Join-Path $cache 'blocked.txt'
    $sentinel = Join-Path $profile.LocalPath 'ccs-helper-outside.txt'
    New-Item -ItemType Directory -Path $cache -Force | Out-Null
    & icacls.exe $cache /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)(F)' '*S-1-5-18:(OI)(CI)(F)' "*$($account.SID):(OI)(CI)(RX)"
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not restrict the disposable Bun cache fixture.'
    }
    [System.IO.File]::WriteAllText($blocked, 'elevated fixture')
    [System.IO.File]::WriteAllText($sentinel, 'outside cache')

    $sidBytes = [byte[]]::new($account.SID.BinaryLength)
    $account.SID.GetBinaryForm($sidBytes, 0)
    $sidHex = [Convert]::ToHexString($sidBytes).ToLowerInvariant()
    foreach ($operation in @('forged-sid', 'forged-profile', 'unapproved-item', 'changed-manifest', 'delete')) {
        $fixtureEnv = @{
            CCS_WINDOWS_HELPER_PIPE = '\\.\pipe\ccs-elevated-' + [guid]::NewGuid().ToString('N') + '-' + $sidHex + '.json'
            CCS_WINDOWS_HELPER_OPERATION = $operation
        }
        $server = Start-LibTest -Executable $executable -Arguments @('--ignored', '--exact', $helperServer) -FixtureEnvironment $fixtureEnv
        try {
            $fixtureEnv.CCS_WINDOWS_HELPER_PROCESS_ID = $server.Id.ToString()
            $client = Start-LibTest -Executable $executable -Arguments @('--ignored', '--exact', $helperClient) -Credential $credential -FixtureEnvironment $fixtureEnv
            Wait-LibTest -Process $client -ExpectedTest $helperClient
        } catch {
            Wait-LibTest -Process $server -ExpectedTest $helperServer
            throw
        }
        Wait-LibTest -Process $server -ExpectedTest $helperServer
        if ([System.IO.File]::Exists($blocked) -ne ($operation -ne 'delete')) {
            throw "Unexpected cache state after $operation."
        }
        if ([System.IO.File]::ReadAllText($sentinel) -ne 'outside cache') {
            throw "Outside sentinel changed after $operation."
        }
    }
}
finally {
    try {
        if ($account) {
            Get-CimInstance Win32_UserProfile -Filter "SID='$($account.SID)'" | Remove-CimInstance
        }
    }
    finally {
        if ($account) {
            Remove-LocalUser -SID $account.SID
        }
        if ([System.IO.Directory]::Exists($links)) {
            [System.IO.File]::Delete($link)
            [System.IO.File]::Delete($target)
            [System.IO.Directory]::Delete($links)
        }
        if ([System.IO.Directory]::Exists($stage)) {
            [System.IO.File]::Delete($accountSid)
            [System.IO.File]::Delete($executable)
            [System.IO.Directory]::Delete($stage)
        }
        $password.Dispose()
    }
}
