//! The conformance suite: every case runs against every store, through the server's
//! start path. A new store implements [`backend::Backend`] and adds one `suite!` line.

mod backend;
mod cases;
mod sqlite;
mod world;

/// One `#[tokio::test]` per case, for the store `$backend`.
macro_rules! suite {
    ($backend:ty; $($module:ident :: $case:ident),* $(,)?) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $case() {
                crate::cases::$module::$case::<$backend>().await;
            }
        )*
    };
}

/// A SQLite database file on disk.
mod sqlite_file {
    suite! {
        crate::sqlite::SqliteFile;
        replay::two_sessions_claim_one_todo_card_at_once,
        replay::a_lost_response_replays_with_no_write_since,
        replay::a_lost_response_replays_after_later_writes,
        replay::one_write_id_sent_twice_at_once_applies_once,
        replay::a_write_id_reused_for_another_card_or_body_is_refused,
        replay::a_forced_takeover_replays_its_claim,
        replay::a_web_write_replays,
        replay::a_replay_after_a_restart_returns_the_claim,
        replay::a_replayed_claim_after_a_new_secret_is_claim_lost,
        replay::review_and_note_replays_keep_their_versions,
        replay::a_revoked_tokens_replay_is_refused,
        replay::card_add_and_token_issue_replay,
        replay::a_claim_recovered_once_does_not_carry_over,
        replay::active_to_active_and_notes_keep_the_claim,
        rules::unarchiving_onto_an_archived_unfinished_target_is_refused,
        rules::unarchiving_onto_a_target_closed_by_merge_succeeds,
        rules::a_merged_cards_type_changes_after_its_target_is_archived,
        rules::a_merged_archived_card_unmerges_either_way,
        rules::a_session_reports_only_on_cards_it_claimed,
        rules::an_imported_active_card_is_already_claimed,
        rules::adding_a_finish_link_outside_finish_targets_is_refused,
        rules::the_same_link_twice_is_refused,
        rules::a_finished_card_archives_while_cards_point_at_it,
        rules::a_token_bound_twice_to_one_plan_is_refused,
        rules::an_unmerge_checks_the_cards_upstream,
        rules::merging_an_active_card_needs_force,
        rules::unmerging_returns_an_active_card_to_the_start,
        rules::review_with_the_pr_cleared_is_pr_required,
        rules::retyping_a_finish_target_is_refused,
        rules::revoked_and_out_of_scope_tokens_tell_nothing,
        races::an_owner_archive_races_a_session_report,
        races::an_owner_merge_races_a_session_report,
        races::a_revocation_races_a_session_write,
        races::two_write_ids_take_one_slug_at_once,
        races::a_schema_change_and_a_session_review_both_apply,
        races::links_both_ways_at_once_leave_no_cycle,
        content::an_edit_merges_the_plan_fields,
        content::an_incompatible_schema_put_is_refused,
        content::a_request_carrying_versions_is_refused,
        content::an_edit_without_the_changed_keys_version_is_refused,
        content::an_edit_setting_archived_at_is_refused,
        index::the_index_matches_the_fields_before_and_after_a_rebuild,
        index::a_field_indexed_later_finds_the_cards_that_hold_it,
        store::a_held_write_lock_answers_busy,
        store::a_failed_event_inbox_or_receipt_insert_rolls_the_write_back,
        store::a_write_refused_as_a_bug_commits_nothing,
    }
}
