[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $TestExecutable,
    [string] $ElevateExecutable = '',
    # The built CLI end-to-end test executable and the CLI it drives.
    [Parameter(Mandatory)]
    [string] $CliTestExecutable,
    [Parameter(Mandatory)]
    [string] $CliExecutable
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
    if ($FixtureEnvironment.Count -gt 0) {
        foreach ($entry in $FixtureEnvironment.GetEnumerator()) {
            $start.Environment[$entry.Key] = $entry.Value
        }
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
        [pscredential] $Credential,
        [hashtable] $FixtureEnvironment = @{}
    )

    $process = Start-LibTest -Executable $Executable -Arguments $Arguments -Credential $Credential -FixtureEnvironment $FixtureEnvironment
    Wait-LibTest -Process $process -ExpectedTest $ExpectedTest
}

$principal = [Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'The original runner token must be elevated for the refusal fixture.'
}

$elevatedTest = 'windows_fs::tests_policy::refuses_elevated_process'
$standardTests = @(
    'windows_fs::tests_policy::allows_standard_process'
    'windows_fs::tests_policy::the_process_token_check_runs_once_and_not_for_every_entry'
    'windows_fs::tests_policy::fixture_rejects_dangerous_component_names'
    'windows_fs::tests_policy::fixture_traverses_deep_unicode_names_beyond_max_path'
    'windows_fs::tests_policy::every_disk_image_extension_is_refused_in_any_case_and_lookalikes_are_not'
    'windows_fs::tests_policy::enumeration_never_lists_any_disk_image'
    'windows_fs::tests_policy::enumeration_counts_every_entry_it_skips_and_never_the_dot_records'
    'windows_fs::tests_handles::junction_escape_is_skipped_and_refused'
    'windows_fs::tests_handles::file_symlink_is_skipped_and_refused'
    'windows_fs::tests_handles::offline_file_is_skipped_before_open'
    'windows_fs::tests_handles::another_volume_identity_is_refused'
    'windows_fs::tests_handles::held_directory_cannot_be_renamed'
    'windows_fs::tests_handles::stale_identity_refuses_swapped_file'
    'windows_fs::entries::tests::refuses_filename_truncated_at_reported_length'
    'windows_fs::entries::tests::refuses_offset_outside_reported_length_or_overlapping_current_record'
    'windows_fs::helper::tests::helper_accepts_only_selected_default_catalog_actions'
    'windows_fs::helper::tests::helper_refuses_every_disk_image_extension_the_handle_layer_refuses'
    'windows_fs::helper::tests::canonical_targets_digest_is_stable_and_sensitive_to_every_field'
    'windows_fs::helper::tests::consent_enforces_confirmation_expiry_future_skew_and_exact_list'
    'windows_fs::helper::tests::nonce_store_refuses_replays_enforces_quota_and_purges_expired_entries'
    'windows_fs::helper::tests::helper_binary_trust_requires_per_machine_ancestors_and_refuses_user_writable_trees'
    'windows_fs::helper::tests::elevated_helper_semaphore_grants_synchronize_only_to_client_sid'
    'windows_fs::helper::tests::elevated_deletion_refuses_user_deletable_entry_as_not_elevated_work'
    'windows_fs::helper::tests::a_clean_without_denials_offers_nothing_and_asks_for_nothing'
    'windows_fs::helper::tests::the_list_holds_the_asked_items_and_consent_is_for_that_list_only'
    'windows_fs::helper::tests::an_item_that_changed_or_lies_outside_its_cache_is_not_offered'
    'windows_fs::helper::tests::a_name_cannot_hide_or_reorder_what_the_list_shows'
    'windows_fs::helper::tests::a_list_that_nobody_answers_is_no_answer_and_not_an_expired_scan'
    'windows_fs::helper::tests::only_a_changed_entry_or_consent_asks_for_a_new_scan'
    'windows_fs::helper::tests::every_item_of_the_helper_removes_files_and_needs_no_closed_application'
    'windows_fs::helper::transport::tests::a_helper_that_answers_and_exits_at_once_is_still_heard'
    'windows_fs::helper::transport::tests::a_helper_that_exits_without_an_answer_never_reads_as_cancelled'
    'windows_fs::tests_removal::an_error_after_the_disposition_never_reads_as_an_entry_that_stayed'
    'windows_fs::helper::tests::mixed_batch_with_delete_pending_refuses_only_pending_entry'
    'windows_fs::helper::tests::expiry_during_deletion_reports_consent_refusal_distinct_from_cancellation'
    'windows_fs::helper::tests::dialog_fails_closed_when_controls_or_timer_fail_and_blocks_idok'
    'windows_fs::helper::transport::tests::terminal_outcome_must_match_helper_exit_status'
    'windows_fs::helper::tests::helper_preflight_and_disposition_require_stored_names'
    'windows_fs::helper::tests::unprivileged_process_cannot_start_elevated_helper'
    'windows_fs::helper::tests::dialog_summary_formats_requester_verified_bytes_and_all_paths'
    'windows_fs::helper::tests::production_helper_trust_requires_program_files_and_cross_account_fails_closed'
    'windows_fs::helper::tests::deadline_expiry_during_confirmation_refuses_before_deletion'
    'windows_fs::helper::tests::execute_with_confirmer_skips_dialog_when_only_not_elevated_work_remains'
    'windows_fs::helper::transport::tests::dialog_confirming_cancel_returns_consent_cancelled_and_accept_proceeds_beyond_handshake'
    'windows_fs::helper::transport::tests::timeout_after_request_delivery_is_indeterminate'
    'windows_fs::helper::transport::tests::pipe_disconnect_mid_run_marks_unreported_entries_unknown'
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
    'windows_fs::tests_clean::acl_denied_entries_are_reported_as_needing_admin_and_never_counted_as_freed'
    'windows_fs::tests_clean::a_directory_that_cannot_be_listed_reports_an_unknown_held_size_not_zero'
    'windows_fs::tests_clean::hard_link_to_an_outside_file_removes_only_the_link_name'
    'windows_fs::tests_clean::read_only_and_system_entries_are_refused_and_left_unchanged'
    'windows_fs::tests_clean::junctions_inside_the_target_are_never_followed_or_deleted'
    'windows_fs::tests_clean::symlinks_inside_the_target_are_never_followed_or_deleted'
    'windows_fs::tests_clean::a_directory_replaced_after_enumeration_is_refused_and_the_replacement_is_untouched'
    'windows_fs::tests_clean::a_directory_held_open_elsewhere_is_emptied_but_never_disposed'
    'windows_fs::tests_clean::cancellation_inside_a_nested_directory_reports_the_exact_partial_result'
    'windows_fs::tests_clean::a_second_run_on_the_same_home_is_refused_while_the_first_holds_it'
    'windows_fs::tests_clean::a_hard_link_to_a_git_file_never_deletes_its_content_and_a_git_directory_stays'
    'windows_fs::tests_clean::a_file_that_vanishes_mid_clean_does_not_abort_its_directory'
    'windows_fs::tests_clean::skipped_entries_are_counted_in_the_scan_detail_and_the_left_in_place_tally'
    'windows_fs::tests_clean::editor_open_at_scan_is_unavailable_and_binds_nothing'
    'windows_fs::tests_clean::editor_started_between_scan_and_clean_skips_and_deletes_nothing'
    'windows_fs::tests_clean::editor_closed_clean_removes_only_the_editor_roots'
    'windows_fs::tests_clean::failed_process_check_at_scan_is_unavailable_and_binds_nothing'
    'windows_fs::tests_clean::failed_process_check_before_clean_skips_and_deletes_nothing'
    'windows_fs::tests_clean::child_sizes_rank_real_folders_and_never_follow_a_junction'
    'windows_fs::tests_removal::file_removal_sizes_the_disposed_handle_and_confirms_the_name_is_gone'
    'windows_fs::tests_removal::removing_a_hard_link_frees_nothing_and_keeps_the_other_name'
    'windows_fs::tests_removal::a_replaced_file_is_refused_by_identity_and_never_deleted'
    'windows_fs::tests_removal::a_replaced_directory_is_refused_by_identity_and_never_opened_for_removal'
    'windows_fs::tests_removal::a_kind_mismatch_is_refused_in_both_directions'
    'windows_fs::tests_removal::read_only_and_system_entries_are_refused_for_files_and_directories'
    'windows_fs::tests_removal::an_entry_that_turns_protected_after_enumeration_is_refused'
    'windows_fs::tests_removal::cancellation_is_asked_immediately_before_a_file_disposition'
    'windows_fs::tests_removal::a_removable_directory_is_removed_through_the_handle_that_listed_it'
    'windows_fs::tests_removal::a_nonempty_removable_directory_is_refused_and_keeps_its_contents'
    'windows_fs::tests_removal::a_directory_that_refuses_delete_access_can_still_be_listed_but_is_never_disposed'
    'windows_fs::tests_removal::enumeration_asks_for_cancellation_for_every_record_including_skipped_ones'
    'windows_fs::tests_removal::an_entry_deleted_or_renamed_after_its_record_was_read_is_skipped_not_an_error'
    'windows_fs::tests_removal::the_per_home_cleanup_lock_is_exclusive_and_released_on_drop'
    'windows_fs::tests_removal::a_cancel_token_travels_with_a_directory_and_stops_its_own_iterator'
)
$processElevatedTest = 'process::tests::refuses_elevated_process'
$processStandardTests = @(
    'process::tests::captures_bounded_output_and_inherits_only_allowlisted_env'
    'process::tests::env_clear_prevents_inheriting_unlisted_parent_env'
    'process::tests::timeout_kills_entire_process_tree'
    'process::tests::cancellation_kills_entire_process_tree'
    'process::tests::windows_batch_scripts_reject_unsafe_cmd_characters'
    'process::tests::a_program_open_for_writing_by_another_program_is_refused'
    'process::tests::a_launch_of_a_non_exe_program_is_refused'
    'process::tests::pins_are_held_until_after_exit_on_the_cancel_path'
    'process::tests::relative_executable_is_refused'
    'process::tests::child_runs_in_an_empty_private_directory_that_is_removed_afterwards'
    'process::tests::private_directories_are_unique_and_empty'
    'process::tests::a_stdout_reader_that_cannot_start_kills_and_reaps_the_tool_tree'
    'process::tests::a_stderr_reader_that_cannot_start_kills_and_reaps_the_tool_tree'
    'process::tests::windows_resume::a_suspended_tool_is_resumed_through_its_primary_thread_handle'
    'process::tests::windows_resume::resume_refuses_any_suspend_count_other_than_one'
    'process::tests::the_private_base_is_made_closed_and_reused'
    'process::tests::the_private_base_has_a_protected_acl_for_the_user_system_and_administrators'
    'process::tests::a_windows_base_that_other_accounts_can_write_to_is_refused'
    'process::tests::a_windows_base_that_inherits_its_access_list_is_refused'
    'process::tests::a_chain_that_other_accounts_can_modify_is_refused_before_anything_is_created'
    'process::tests::a_junction_in_the_chain_is_refused_before_anything_is_created'
    'process::tests::an_inherit_only_ace_on_an_ancestor_does_not_make_the_created_intermediates_writable'
    'process::tests::the_folders_above_a_run_directory_cannot_be_renamed_while_it_exists'
    'process::tests::wrapper_that_spawns_a_grandchild_and_exits_leaves_nothing_running'
    'process::tests::drain_stops_at_its_deadline_and_keeps_what_it_read'
    'process::tests::drain_returns_as_soon_as_the_pipe_reaches_end_of_file'
)
$trustStandardTests = @(
    'process::trust::tests::windows_policy::private_temp_folder_and_file_are_trusted'
    'process::trust::tests::windows_policy::folder_that_everyone_can_write_to_is_refused'
    'process::trust::tests::windows_policy::program_that_users_can_change_is_refused_in_a_private_folder'
    'process::trust::tests::windows_policy::read_and_execute_for_everyone_is_allowed'
    'process::trust::tests::windows_policy::delete_child_and_change_permission_rights_are_refused'
    'process::trust::tests::windows_policy::add_file_and_append_on_a_grandparent_do_not_refuse_a_program'
    'process::trust::tests::windows_policy::add_file_on_the_folder_holding_the_program_is_refused'
    'process::trust::tests::windows_policy::a_program_on_a_substituted_drive_is_refused'
    'process::trust::tests::windows_policy::a_substituted_alias_to_a_volume_root_is_refused'
    'process::trust::tests::windows_policy::the_pinned_handle_verdict_describes_the_pinned_file_not_the_path'
    'process::trust::tests::windows_trusted_accounts::delete_child_on_a_grandparent_refuses_the_program_until_the_account_is_trusted'
    'process::trust::tests::windows_junctions::a_junction_is_refused_before_it_is_resolved'
    'process::trust::tests::windows_trusted_accounts::a_listed_local_sid_is_treated_like_the_user_and_an_unlisted_one_is_refused'
    'process::trust::tests::windows_trusted_accounts::a_foreign_entry_is_still_refused_when_a_different_account_is_trusted'
    'process::trust::tests::windows_trusted_accounts::broad_and_well_known_principals_cannot_be_trusted'
    'process::trust::tests::windows_trusted_accounts::a_trusted_account_may_also_own_the_file_like_the_user'
    'process::trust::tests::windows_trusted_accounts::a_domain_controller_refuses_a_nonempty_trust_list_and_strict_mode_is_unaffected'
)
$toolStandardTests = @(
    'tool::tests::resolves_tool_from_path_ignoring_relative_and_cache_entries'
    'tool::tests::windows_cmd_shim_resolves_and_rejects_unsafe_cache_paths'
    'tool::tests::outside_home_override_is_unavailable'
    'tool::tests::uv_lock_timeout_triggers_single_force_retry_and_respects_older_uv_and_nonzero_exit'
    'tool::tests::freed_bytes_use_the_pre_run_baseline_and_are_never_negative'
    'tool::tests::baseline_is_measured_after_the_pre_run_check_and_before_the_tool_starts'
    'tool::tests::needs_elevation_requires_filesystem_evidence_never_stderr_alone'
    'tool::tests::tool_failures_report_structured_diagnostics_only'
    'tool::tests::tool_timeout_reports_a_fixed_category'
    'tool::tests::candidate_in_an_untrusted_folder_is_refused_with_a_reason'
    'tool::tests::child_path_keeps_only_absolute_existing_trusted_entries_in_original_order'
    'tool::tests::the_first_candidate_decides_and_a_failing_one_is_refused_not_skipped'
    'tool::tests::a_shim_that_names_its_sibling_node_uses_the_sibling_and_checks_it'
    'tool::tests::a_shim_whose_sibling_is_missing_gets_the_first_node_on_the_search_path'
    'tool::tests::pnpm_under_a_corepack_folder_is_blocked_and_never_launched'
    'tool::tests::pnpm_script_that_references_corepack_is_blocked_and_never_launched'
    'tool::tests::an_ordinary_pnpm_is_not_mistaken_for_a_corepack_shim'
    'tool::tests::each_uv_attempt_gets_its_own_baseline_and_the_figures_add_up'
    'tool::tests::a_failed_tool_reports_how_many_entries_remain_without_claiming_elevation'
    'tool::tests::child_runs_in_an_empty_private_directory_not_in_the_home_itself'
    'tool::tests::npm_discovery_and_cleanup_use_a_private_logs_dir_and_leave_real_logs_alone'
    'tool::tests::a_running_tool_binary_cannot_be_replaced_while_it_runs'
    'tool::tests::uv_force_retry_rechecks_the_sealed_cache_after_the_lock_wait'
    'tool::tests::planted_node_exe_in_the_home_is_not_executed_by_an_npm_shim'
    'tool::tests::npm_shim_is_refused_when_node_only_resolves_through_an_untrusted_folder'
    'tool::tests::force_flag_parser_matches_bash_rules'
    'tool::tests::a_uv_retry_cancelled_after_launch_reports_the_remaining_count_as_unknown'
    'tool::tests::shim_parser_accepts_the_stock_npm_and_pnpm_forms'
    'tool::tests::shim_parser_refuses_a_second_unconditional_launch_a_reordering_and_an_extra_line'
    'tool::tests::shim_parser_requires_the_same_target_and_node_path_in_every_branch'
    'tool::tests::shim_parser_accepts_the_committed_upstream_fixtures_and_rejects_single_line_edits'
    'tool::tests::a_shim_whose_script_target_is_untrusted_is_refused_and_names_the_file'
    'tool::tests::a_batch_wrapper_as_first_node_is_refused_as_not_native'
    'tool::tests::a_node_com_match_is_refused'
    'tool::tests::a_shim_in_a_folder_with_cmd_metacharacters_is_refused'
    'tool::tests::shim_parser_refuses_non_ascii_text'
    'tool::tests::the_shipped_npm_template_is_matched_exactly'
    'tool::tests::the_shipped_npm_template_script_line_is_pinned'
    'tool::tests::npm_shipped_template_cleans_with_a_fake_node'
    'tool::tests::shim_parser_refuses_absolute_or_escaping_script_remainders'
    'tool::tests::a_shim_with_a_drive_rooted_remainder_is_refused_in_a_trusted_bin_dir'
    'tool::tests::a_node_path_shim_runs_node_directly_and_the_child_gets_no_node_path'
    'tool::tests::the_child_environment_never_carries_node_path'
    'tool::tests::a_batch_wrapper_for_any_other_tool_is_refused_with_a_reason'
    'tool::tests::a_scoop_shim_beside_a_tool_or_node_is_refused'
    'tool::tests::a_shim_using_an_undefined_dp0_is_refused'
    'tool::tests::shim_parser_refuses_every_other_form_with_a_reason'
    'tool::tests::shim_parser_does_not_trust_text_that_only_mentions_the_sibling'
    'tool::tests::a_shim_of_an_unknown_form_is_refused_with_a_reason'
    'tool::tests::the_child_gets_the_effective_pathext_not_the_raw_value'
    'tool::tests::the_resolver_and_the_child_share_one_pathext'
    'tool::tests::e2e_all_platform_tool_items_scan_blockers_and_clean_with_exact_args'
    'tool::tests::e2e_missing_cache_missing_tool_and_changed_binary_blockers'
    'tool::tests::e2e_uv_lock_timeout_and_tree_kill_on_timeout_and_cancel'
    'tool::tests::e2e_windows_unsafe_batch_arg_and_access_denied_map_correctly'
    'tool::tests::e2e_env_overrides_and_npm_config_discovery'
    'tool::tests::docker::an_unchanged_endpoint_is_cleaned_with_the_exact_commands'
    'tool::tests::docker::a_changed_endpoint_is_refused_before_anything_is_removed'
    'tool::tests::docker::a_changed_docker_host_is_refused'
    'tool::tests::docker::a_missing_docker_command_and_a_daemon_that_is_down_leave_nothing_to_select'
    'tool::tests::docker::remote_endpoints_and_other_engines_are_never_used'
    'tool::tests::docker::the_endpoint_follows_the_same_variables_as_the_bash_cleaner'
    'tool::tests::docker::pinned_commands_see_none_of_the_users_docker_settings'
    'tool::tests::docker::failed_and_stopped_prunes_say_what_is_known'
    'tool::tests::docker::a_stop_while_the_daemon_is_checked_says_that_nothing_ran'
    'tool::tests::docker::a_figure_after_the_prune_comes_only_from_the_same_daemon'
    'tool::tests::docker::an_unreadable_or_late_answer_stops_before_the_prune'
    'tool::tests::docker::a_relative_docker_config_is_refused_without_starting_docker'
    'tool::tests::docker::a_replaced_docker_command_is_refused'
    'tool::tests::docker::containers_images_and_volumes_are_never_touched'
)
# The CLI end-to-end cases. The first runs as the runner's elevated token and
# proves the CLI refuses it. The others run as the disposable standard account,
# against that account's own profile, which this script deletes afterwards.
$cliElevatedTest = 'windows_e2e::cli_refuses_an_elevated_terminal'
$cliTests = @(
    'windows_e2e::list_dry_run_and_json_change_nothing_in_the_account_profile'
    'windows_e2e::select_yes_cleans_a_fixture_item_and_logs_ids_and_bytes_only'
    'windows_e2e::denied_entries_are_reported_as_needing_admin_and_left_in_place'
    'windows_e2e::bad_input_and_missing_terminals_exit_2_before_anything_is_cleaned'
)
$listWindowTest = 'windows_fs::helper::dialog::tests::hosted_list_window_shows_every_entry_and_obeys_its_buttons'
$helperServer = 'windows_fs::helper::tests::hosted_server'
$helperClient = 'windows_fs::helper::tests::hosted_client'
$source = (Resolve-Path -LiteralPath $TestExecutable).Path
$elevateSource = if ([string]::IsNullOrWhiteSpace($ElevateExecutable)) { $null } else { (Resolve-Path -LiteralPath $ElevateExecutable).Path }
$stage = Join-Path "$env:SystemDrive\" ('ccs-windows-fs-' + [guid]::NewGuid().ToString('N'))
$executable = Join-Path $stage 'ccs-core-tests.exe'
$fakeExe = Join-Path $stage 'fake_tool.exe'
$elevateStaged = Join-Path $stage 'ccs-elevate.exe'
$cliTestStaged = Join-Path $stage 'ccs-cli-tests.exe'
$cliStaged = Join-Path $stage 'cleancodeshit.exe'
# The CLI tests refuse to clean unless this file names the account whose
# profile they would clean.
$cliMarker = Join-Path $stage 'ccs-disposable-account.txt'
$accountSid = Join-Path $stage 'account.sid'
$links = Join-Path $stage 'ccs-ci-links'
$target = Join-Path $links 'target.txt'
$link = Join-Path $links 'link.txt'
# A fake home with symbolic links inside a cleanup target. An administrator
# creates the links, because a standard account cannot, and the standard
# account then cleans the cache that holds them.
$cleanLinks = Join-Path $stage 'ccs-ci-clean-links'
$cleanHome = Join-Path $cleanLinks 'fake-home'
$cleanCache = Join-Path $cleanHome '.bun\install\cache'
$cleanOutside = Join-Path $cleanLinks 'outside'
$cleanFileLink = Join-Path $cleanCache 'file-link.txt'
$cleanDirLink = Join-Path $cleanCache 'dir-link'
$name = 'ccs-ci-' + [guid]::NewGuid().ToString('N').Substring(0, 12)
$password = ConvertTo-SecureString ('Cc1!' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
$account = $null

try {
    New-Item -ItemType Directory -Path $stage | Out-Null
    Invoke-LibTest -Executable $source -Arguments @('--ignored', '--exact', $elevatedTest) -ExpectedTest $elevatedTest
    Invoke-LibTest -Executable $source -Arguments @('--ignored', '--exact', $processElevatedTest) -ExpectedTest $processElevatedTest -FixtureEnvironment @{ CCS_TEST_FAKE_BINARY_OUT = $fakeExe }
    Invoke-LibTest -Executable $source -Arguments @('--ignored', '--exact', $listWindowTest) -ExpectedTest $listWindowTest

    Copy-Item -LiteralPath (Resolve-Path -LiteralPath $CliTestExecutable).Path -Destination $cliTestStaged
    Copy-Item -LiteralPath (Resolve-Path -LiteralPath $CliExecutable).Path -Destination $cliStaged
    Invoke-LibTest -Executable $cliTestStaged -Arguments @('--ignored', '--exact', $cliElevatedTest) -ExpectedTest $cliElevatedTest

    $account = New-LocalUser -Name $name -Password $password
    $users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
    if (-not (Get-LocalGroupMember -SID $users | Where-Object SID -eq $account.SID)) {
        Add-LocalGroupMember -SID $users -Member $account
    }
    $credential = [pscredential]::new($name, $password)
    Copy-Item -LiteralPath $source -Destination $executable
    if ($elevateSource) {
        Copy-Item -LiteralPath $elevateSource -Destination $elevateStaged
    }

    # Stamp an exact protected DACL (Administrators/SYSTEM FullControl + disposable
    # account ReadAndExecute) before creating fixture children so no stray CREATOR OWNER
    # or inherited C:\ ACE remains on either the stage directory or staged binaries.
    $adminSid = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
    $systemSid = [Security.Principal.SecurityIdentifier]::new('S-1-5-18')
    $inheritAll = [System.Security.AccessControl.InheritanceFlags]::ContainerInherit -bor
        [System.Security.AccessControl.InheritanceFlags]::ObjectInherit
    $noProp = [System.Security.AccessControl.PropagationFlags]::None
    $allowType = [System.Security.AccessControl.AccessControlType]::Allow

    $stageAcl = [System.Security.AccessControl.DirectorySecurity]::new()
    $stageAcl.SetAccessRuleProtection($true, $false)
    foreach ($pair in @(
        @($adminSid, [System.Security.AccessControl.FileSystemRights]::FullControl),
        @($systemSid, [System.Security.AccessControl.FileSystemRights]::FullControl),
        @($account.SID, [System.Security.AccessControl.FileSystemRights]::ReadAndExecute)
    )) {
        $stageAcl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new(
            $pair[0], $pair[1], $inheritAll, $noProp, $allowType
        ))
    }
    Set-Acl -LiteralPath $stage -AclObject $stageAcl

    $fileAcl = [System.Security.AccessControl.FileSecurity]::new()
    $fileAcl.SetAccessRuleProtection($true, $false)
    foreach ($pair in @(
        @($adminSid, [System.Security.AccessControl.FileSystemRights]::FullControl),
        @($systemSid, [System.Security.AccessControl.FileSystemRights]::FullControl),
        @($account.SID, [System.Security.AccessControl.FileSystemRights]::ReadAndExecute)
    )) {
        $fileAcl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new(
            $pair[0], $pair[1], $allowType
        ))
    }
    Set-Acl -LiteralPath $executable -AclObject $fileAcl
    if ($elevateSource) {
        Set-Acl -LiteralPath $elevateStaged -AclObject $fileAcl
    }
    # fake_tool.exe was materialized by the elevated process test above,
    # before stamping, so it inherited the stage root DACL (which can carry
    # an Authenticated Users append ACE from C:\). Stamp it like the other
    # staged binaries before the standard-user process tests trust it.
    $fakeExeStamped = $false
    if ([System.IO.File]::Exists($fakeExe)) {
        Set-Acl -LiteralPath $fakeExe -AclObject $fileAcl
        $fakeExeStamped = $true
    }

    # Owner assignment must be a standalone checked icacls invocation.
    & icacls.exe $stage /setowner '*S-1-5-32-544'
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not set owner on the disposable test staging directory.'
    }
    & icacls.exe $executable /setowner '*S-1-5-32-544'
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not set owner on staged ccs-core-tests.exe.'
    }
    if ($elevateSource) {
        & icacls.exe $elevateStaged /setowner '*S-1-5-32-544'
        if ($LASTEXITCODE -ne 0) {
            throw 'Could not set owner on staged ccs-elevate.exe.'
        }
    }
    if ($fakeExeStamped) {
        & icacls.exe $fakeExe /setowner '*S-1-5-32-544'
        if ($LASTEXITCODE -ne 0) {
            throw 'Could not set owner on staged fake_tool.exe.'
        }
    }

    $denyWriteMask = [int64](
        0x40000000L -bor
        0x10000000L -bor
        [int64][System.Security.AccessControl.FileSystemRights]::Write -bor
        [int64][System.Security.AccessControl.FileSystemRights]::Delete -bor
        [int64][System.Security.AccessControl.FileSystemRights]::DeleteSubdirectoriesAndFiles -bor
        [int64][System.Security.AccessControl.FileSystemRights]::ChangePermissions -bor
        [int64][System.Security.AccessControl.FileSystemRights]::TakeOwnership
    )
    foreach ($aclTarget in @($stage, $executable) + $(if ($elevateSource) { @($elevateStaged) } else { @() }) + $(if ($fakeExeStamped) { @($fakeExe) } else { @() })) {
        $acl = Get-Acl -LiteralPath $aclTarget
        $ownerSid = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
        if ($ownerSid -ne 'S-1-5-32-544') {
            throw "Expected Administrators (S-1-5-32-544) owner on $aclTarget, got $ownerSid."
        }
        if (-not $acl.AreAccessRulesProtected) {
            throw "Expected protected DACL on $aclTarget."
        }
        $badRule = $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | Where-Object {
            $sidVal = $_.IdentityReference.Value
            $sidVal -notin @('S-1-5-32-544', 'S-1-5-18', $account.SID.Value) -or (
                $sidVal -eq $account.SID.Value -and
                $_.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow -and
                (([int64]$_.FileSystemRights -band $denyWriteMask) -ne 0)
            )
        } | Select-Object -First 1
        if ($badRule) {
            $badSid = $badRule.IdentityReference.Value
            $badMask = '0x{0:X}' -f ([int64]$badRule.FileSystemRights -band 0xFFFFFFFFL)
            throw "Unexpected ACE on ${aclTarget}: sid=$badSid type=$($badRule.AccessControlType) rights=$badMask inherited=$($badRule.IsInherited)"
        }
    }

    Set-Content -LiteralPath $accountSid -Value $account.SID.Value -Encoding ascii
    Set-Content -LiteralPath $cliMarker -Value $name -Encoding ascii
    New-Item -ItemType Directory -Path $links | Out-Null
    Set-Content -LiteralPath $target -Value 'symlink target'
    New-Item -ItemType SymbolicLink -Path $link -Target $target | Out-Null

    New-Item -ItemType Directory -Path $cleanCache -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $cleanOutside 'dir') -Force | Out-Null
    [System.IO.File]::WriteAllBytes((Join-Path $cleanCache 'plain.bin'), [byte[]]::new(8192))
    [System.IO.File]::WriteAllText((Join-Path $cleanOutside 'sentinel.txt'), 'outside-the-approved-home')
    [System.IO.File]::WriteAllText((Join-Path $cleanOutside 'dir\inner.txt'), 'outside-dir')
    New-Item -ItemType SymbolicLink -Path $cleanFileLink -Target (Join-Path $cleanOutside 'sentinel.txt') | Out-Null
    New-Item -ItemType SymbolicLink -Path $cleanDirLink -Target (Join-Path $cleanOutside 'dir') | Out-Null

    # The account may modify the fake home, so a cleanup that wrongly followed
    # or removed a link would have the permission to do it.
    & icacls.exe $cleanHome /grant "*$($account.SID):(OI)(CI)(M)"
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not grant the disposable account the cleanup fixture.'
    }

    Invoke-LibTest -Executable $executable -Arguments @('windows_fs::', '--include-ignored', '--skip', $elevatedTest, '--skip', 'windows_fs::helper::tests::hosted_', '--skip', $listWindowTest) -ExpectedTest $standardTests -Credential $credential

    # End-to-end: the built CLI cleans fixture items in the account's own
    # profile, and its list and dry run change nothing.
    Invoke-LibTest -Executable $cliTestStaged -Arguments @('windows_e2e::', '--include-ignored', '--skip', $cliElevatedTest) -ExpectedTest $cliTests -Credential $credential

    # Exercise the real pipe authentication and NTFS deletion with a different
    # standard-user SID. The hosted session cannot display the UAC consent UI.
    $profile = Get-CimInstance Win32_UserProfile -Filter "SID='$($account.SID)'"
    if (-not $profile -or $profile.Special -or -not [System.IO.Directory]::Exists($profile.LocalPath)) {
        throw 'The disposable standard-user profile was not loaded.'
    }
    $userTemp = Join-Path $profile.LocalPath 'AppData\Local\Temp'
    $userLocalAppData = Join-Path $profile.LocalPath 'AppData\Local'
    $userRoamingAppData = Join-Path $profile.LocalPath 'AppData\Roaming'
    New-Item -ItemType Directory -Path $userTemp -Force | Out-Null
    $stdToolEnv = @{
        CCS_TEST_FAKE_BINARY = $fakeExe
        TEMP = $userTemp
        TMP = $userTemp
        USERPROFILE = $profile.LocalPath
        LOCALAPPDATA = $userLocalAppData
        APPDATA = $userRoamingAppData
    }
    Invoke-LibTest -Executable $executable -Arguments @('process::tests::', '--skip', $processElevatedTest) -ExpectedTest $processStandardTests -Credential $credential -FixtureEnvironment $stdToolEnv
    Invoke-LibTest -Executable $executable -Arguments @('process::trust::tests::') -ExpectedTest $trustStandardTests -Credential $credential -FixtureEnvironment $stdToolEnv
    Invoke-LibTest -Executable $executable -Arguments @('tool::tests::') -ExpectedTest $toolStandardTests -Credential $credential -FixtureEnvironment $stdToolEnv
    $cache = Join-Path $profile.LocalPath '.bun/install/cache'
    $userDir = Join-Path $cache 'user-dir'
    $blocked = Join-Path $cache 'blocked.txt'
    $mixedBlocked = Join-Path $cache 'mixed-blocked.txt'
    $ordinary = Join-Path $userDir 'ordinary.txt'
    $reparseBlocked = Join-Path $cache 'reparse-swap.txt'
    $reparseTarget = Join-Path $profile.LocalPath 'ccs-helper-reparse-target.txt'
    $e2eBlocked = Join-Path $cache 'e2e-blocked.txt'
    $e2eCleanable = Join-Path $userDir 'cleanable.txt'
    $sentinel = Join-Path $profile.LocalPath 'ccs-helper-outside.txt'
    New-Item -ItemType Directory -Path $cache -Force | Out-Null
    & icacls.exe $cache /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)(F)' '*S-1-5-18:(OI)(CI)(F)' "*$($account.SID):(OI)(CI)(RX)"
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not restrict the disposable Bun cache fixture.'
    }
    New-Item -ItemType Directory -Path $userDir -Force | Out-Null
    & icacls.exe $userDir /grant "*$($account.SID):(OI)(CI)(F)"
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not grant user-dir permissions.'
    }
    [System.IO.File]::WriteAllText($blocked, 'elevated fixture')
    [System.IO.File]::WriteAllText($mixedBlocked, 'mixed batch fixture')
    [System.IO.File]::WriteAllText($ordinary, 'ordinary fixture')
    [System.IO.File]::WriteAllText($reparseBlocked, 'before swap')
    [System.IO.File]::WriteAllText($reparseTarget, 'reparse target intact')
    [System.IO.File]::WriteAllText($e2eBlocked, 'e2e elevated bytes')
    [System.IO.File]::WriteAllText($e2eCleanable, 'standard clean removes this')
    [System.IO.File]::WriteAllText($sentinel, 'outside cache')

    $sidBytes = [byte[]]::new($account.SID.BinaryLength)
    $account.SID.GetBinaryForm($sidBytes, 0)
    $sidHex = [Convert]::ToHexString($sidBytes).ToLowerInvariant()

    # Prepare manifest for reparse swap test while file is regular, then replace with symlink.
    $prepReparseEnv = @{
        CCS_WINDOWS_HELPER_PIPE = '\\.\pipe\ccs-elevated-' + [guid]::NewGuid().ToString('N') + '-' + $sidHex + '.json'
        CCS_WINDOWS_HELPER_OPERATION = 'prepare-reparse'
    }
    $prepReparse = Start-LibTest -Executable $executable -Arguments @('--ignored', '--exact', $helperClient) -Credential $credential -FixtureEnvironment $prepReparseEnv
    Wait-LibTest -Process $prepReparse -ExpectedTest $helperClient
    [System.IO.File]::Delete($reparseBlocked)
    New-Item -ItemType SymbolicLink -Path $reparseBlocked -Target $reparseTarget | Out-Null

    foreach ($operation in @('forged-sid', 'forged-profile', 'unapproved-item', 'changed-manifest', 'cross-account-refused', 'not-elevated-work', 'reparse-point', 'mixed-delete-pending', 'delete')) {
        $pipeName = '\\.\pipe\ccs-elevated-' + [guid]::NewGuid().ToString('N') + '-' + $sidHex + '.json'
        $serverEnv = @{
            CCS_WINDOWS_HELPER_PIPE = $pipeName
            CCS_WINDOWS_HELPER_OPERATION = $operation
        }
        $clientOp = if ($operation -eq 'reparse-point') { 'send-reparse' } else { $operation }
        $clientEnv = @{
            CCS_WINDOWS_HELPER_PIPE = $pipeName
            CCS_WINDOWS_HELPER_OPERATION = $clientOp
        }
        $server = Start-LibTest -Executable $executable -Arguments @('--ignored', '--exact', $helperServer) -FixtureEnvironment $serverEnv
        try {
            $clientEnv.CCS_WINDOWS_HELPER_PROCESS_ID = $server.Id.ToString()
            $client = Start-LibTest -Executable $executable -Arguments @('--ignored', '--exact', $helperClient) -Credential $credential -FixtureEnvironment $clientEnv
            Wait-LibTest -Process $client -ExpectedTest $helperClient
        } catch {
            Wait-LibTest -Process $server -ExpectedTest $helperServer
            throw
        }
        Wait-LibTest -Process $server -ExpectedTest $helperServer
        if ($operation -eq 'mixed-delete-pending' -and [System.IO.File]::Exists($mixedBlocked)) {
            throw 'mixed-blocked.txt should have been removed during mixed-delete-pending.'
        }
        $blockedExpected = $operation -ne 'delete'
        if ([System.IO.File]::Exists($blocked) -ne $blockedExpected) {
            throw "Unexpected cache state after $operation."
        }
        if (-not [System.IO.File]::Exists($ordinary)) {
            throw "User-deletable ordinary file disappeared during $operation."
        }
        if ([System.IO.File]::ReadAllText($reparseTarget) -ne 'reparse target intact') {
            throw "Reparse point target was touched during $operation."
        }
        if ([System.IO.File]::ReadAllText($sentinel) -ne 'outside cache') {
            throw "Outside sentinel changed after $operation."
        }
    }

    if ($elevateSource) {
        # End-to-end sealed scan -> clean -> Consent -> elevated ccs-elevate.exe -> replay refusal.
        $prepE2eEnv = @{
            CCS_WINDOWS_HELPER_PIPE = '\\.\pipe\ccs-elevated-' + [guid]::NewGuid().ToString('N') + '-' + $sidHex + '.json'
            CCS_WINDOWS_HELPER_OPERATION = 'prepare-e2e'
        }
        $prepE2e = Start-LibTest -Executable $executable -Arguments @('--ignored', '--exact', $helperClient) -Credential $credential -FixtureEnvironment $prepE2eEnv
        Wait-LibTest -Process $prepE2e -ExpectedTest $helperClient
        if ([System.IO.File]::Exists($e2eCleanable)) {
            throw 'Standard clean should have removed cleanable.txt before elevated retry.'
        }
        if (-not [System.IO.File]::Exists($e2eBlocked)) {
            throw 'e2e-blocked.txt must remain for elevated retry.'
        }
        $digest = [System.IO.File]::ReadAllText((Join-Path $profile.LocalPath 'ccs-e2e/manifest.sha256')).Trim()

        $e2ePipe = '\\.\pipe\ccs-elevated-' + [guid]::NewGuid().ToString('N') + '-' + $sidHex + '.json'
        $elevateProc = Start-Process -FilePath $elevateStaged -ArgumentList @('elevated-delete', '--manifest', $e2ePipe, '--sha256', $digest) -PassThru -WindowStyle Hidden
        try {
            $e2eClientEnv = @{
                CCS_WINDOWS_HELPER_PIPE = $e2ePipe
                CCS_WINDOWS_HELPER_OPERATION = 'send-e2e'
                CCS_WINDOWS_HELPER_PROCESS_ID = $elevateProc.Id.ToString()
            }
            $e2eClient = Start-LibTest -Executable $executable -Arguments @('--ignored', '--exact', $helperClient) -Credential $credential -FixtureEnvironment $e2eClientEnv
            Wait-LibTest -Process $e2eClient -ExpectedTest $helperClient
        } finally {
            if (-not $elevateProc.WaitForExit(30000)) {
                $elevateProc.Kill()
                throw 'ccs-elevate.exe timed out during e2e removal.'
            }
            $exitCode = $elevateProc.ExitCode
            $elevateProc.Dispose()
            if ($exitCode -ne 0) {
                throw "ccs-elevate.exe e2e removal exited with status $exitCode."
            }
        }
        if ([System.IO.File]::Exists($e2eBlocked)) {
            throw 'e2e-blocked.txt should have been removed by ccs-elevate.exe.'
        }
        if ([System.IO.File]::ReadAllText($sentinel) -ne 'outside cache') {
            throw 'Outside sentinel changed after e2e elevation.'
        }

        # Replay of the exact same consent manifest must be refused by ccs-elevate.exe.
        $replayPipe = '\\.\pipe\ccs-elevated-' + [guid]::NewGuid().ToString('N') + '-' + $sidHex + '.json'
        $replayProc = Start-Process -FilePath $elevateStaged -ArgumentList @('elevated-delete', '--manifest', $replayPipe, '--sha256', $digest) -PassThru -WindowStyle Hidden
        try {
            $replayClientEnv = @{
                CCS_WINDOWS_HELPER_PIPE = $replayPipe
                CCS_WINDOWS_HELPER_OPERATION = 'send-replay'
                CCS_WINDOWS_HELPER_PROCESS_ID = $replayProc.Id.ToString()
            }
            $replayClient = Start-LibTest -Executable $executable -Arguments @('--ignored', '--exact', $helperClient) -Credential $credential -FixtureEnvironment $replayClientEnv
            Wait-LibTest -Process $replayClient -ExpectedTest $helperClient
        } finally {
            if (-not $replayProc.WaitForExit(30000)) {
                $replayProc.Kill()
                throw 'ccs-elevate.exe timed out during replay test.'
            }
            $replayExit = $replayProc.ExitCode
            $replayProc.Dispose()
            if ($replayExit -eq 0) {
                throw 'ccs-elevate.exe replay attempt unexpectedly exited with 0.'
            }
        }
    }
}
finally {
    try {
        if ($account) {
            $sidBytes = [byte[]]::new($account.SID.BinaryLength)
            $account.SID.GetBinaryForm($sidBytes, 0)
            $sidHex = [Convert]::ToHexString($sidBytes).ToLowerInvariant()
            $nonceDir = Join-Path $env:ProgramData "cleancodeshit\nonces\sid-$sidHex"
            if ([System.IO.Directory]::Exists($nonceDir)) {
                Remove-Item -LiteralPath $nonceDir -Recurse -Force
            }
            $profileObj = Get-CimInstance Win32_UserProfile -Filter "SID='$($account.SID)'"
            if ($profileObj) {
                $sym = Join-Path $profileObj.LocalPath '.bun\install\cache\reparse-swap.txt'
                if (Test-Path -LiteralPath $sym) {
                    [System.IO.File]::Delete($sym)
                }
                Remove-CimInstance -InputObject $profileObj
            }
        }
    }
    finally {
        if ($account) {
            Remove-LocalUser -SID $account.SID
        }
        if ([System.IO.Directory]::Exists($cleanLinks)) {
            # Remove each link itself first, so nothing is ever followed.
            if (Test-Path -LiteralPath $cleanFileLink) {
                [System.IO.File]::Delete($cleanFileLink)
            }
            if (Test-Path -LiteralPath $cleanDirLink) {
                [System.IO.Directory]::Delete($cleanDirLink)
            }
            Remove-Item -LiteralPath $cleanLinks -Recurse -Force
        }
        if ([System.IO.Directory]::Exists($links)) {
            [System.IO.File]::Delete($link)
            [System.IO.File]::Delete($target)
            [System.IO.Directory]::Delete($links)
        }
        if ([System.IO.Directory]::Exists($stage)) {
            if ([System.IO.File]::Exists($fakeExe)) {
                [System.IO.File]::Delete($fakeExe)
            }
            [System.IO.File]::Delete($accountSid)
            [System.IO.File]::Delete($cliMarker)
            [System.IO.File]::Delete($cliStaged)
            [System.IO.File]::Delete($cliTestStaged)
            [System.IO.File]::Delete($executable)
            if ([System.IO.File]::Exists($elevateStaged)) {
                [System.IO.File]::Delete($elevateStaged)
            }
            [System.IO.Directory]::Delete($stage)
        }
        $password.Dispose()
    }
}
