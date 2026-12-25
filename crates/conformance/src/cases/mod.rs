//! The cases, one module for each part of the protocol. A case is `pub async fn name(t: Target)`, and is run only
//! once it is listed here; a case left out is dead code, and the build warns of it.

use std::future::Future;
use std::pin::Pin;

use crate::Case;

macro_rules! cases {
    ($($part:ident: [$($case:ident),* $(,)?]),* $(,)?) => {
        $(mod $part;)*

        pub fn all() -> Vec<Case> {
            vec![$($(Case {
                name: concat!(stringify!($part), "::", stringify!($case)),
                run: |t| -> Pin<Box<dyn Future<Output = ()>>> { Box::pin($part::$case(t)) },
            },)*)*]
        }
    };
}

cases! {
    access: [
        a_request_without_a_token_is_refused,
        a_server_says_which_protocol_it_speaks_to_anyone,
        an_unknown_token_is_refused,
        the_admin_routes_need_the_admin_token,
        me_says_who_the_token_is_for,
        another_orgs_ids_are_not_found,
        a_name_where_an_id_belongs_is_refused,
        an_org_slug_is_one_dns_label,
    ],
    messages: [
        a_message_to_an_agent_opens_a_task_on_it_in_the_direct_conversation,
        an_agent_named_twice_is_addressed_once,
        a_message_to_a_person_opens_no_task,
        an_agent_that_names_itself_opens_no_task_on_itself,
        a_message_to_several_needs_a_conversation,
        a_group_conversation_opens_a_task_for_each_agent_addressed,
        only_a_conversations_members_post_in_it,
        everyone_addressed_must_be_in_the_conversation,
        a_retried_post_is_stored_once,
        an_idempotency_key_is_the_senders_own,
        racing_posts_get_every_seq_once,
        a_retried_reply_is_given_its_first_answer,
        an_org_with_asks_paused_cannot_ask_an_agent_anything,
        a_reply_that_asks_another_agent_is_refused_while_asks_are_paused,
        asks_are_paused_on_an_org_that_exists_by_the_admin_only,
    ],
    agents: [
        an_agent_is_owned_by_its_maker_and_hosted_by_the_runner_named,
        a_bad_agent_is_not_made,
        a_handle_is_taken_once_per_org,
        a_runner_cannot_make_an_agent,
        an_agent_is_renamed_and_keeps_its_id,
        an_empty_harness_or_model_leaves_the_choice_to_the_runner_again,
        startup_gives_the_runner_the_instructions_the_directory_does_not_show,
        a_bad_change_changes_nothing_and_uses_no_seq,
        only_the_owner_changes_an_agent,
        only_a_runners_owner_puts_an_agent_on_it,
        an_agent_moves_to_another_runner_its_owner_may_use,
    ],
    conversations: [
        a_group_conversation_is_listed_with_its_title_and_members,
        a_first_direct_message_makes_the_conversation_once_and_stores_nothing_but_the_message,
        a_conversation_is_read_backwards_a_page_at_a_time,
        the_orgs_open_tasks_are_listed_without_an_owner,
        me_names_the_org,
    ],
    membership: [
        a_conversation_is_read_only_by_those_in_it,
        someone_added_reads_from_then_on,
        someone_removed_reads_up_to_their_removal_and_nothing_after,
        coming_back_gives_back_only_the_stays,
        a_removed_agent_is_asked_to_stop_and_can_still_answer,
        only_someone_in_a_group_changes_who_is_in_it,
        what_is_unread_is_kept_and_only_moves_forward,
        a_stream_opened_before_a_conversation_was_made_gets_it,
        what_fits_nowhere_is_refused,
    ],
    tasks: [
        a_task_is_started_then_closed_by_its_reply,
        a_reply_can_close_a_task_that_was_never_started,
        a_task_moves_once,
        only_the_assignee_starts_steps_or_closes_a_task,
        anyone_in_the_org_may_ask_a_task_to_stop_and_the_assignee_then_closes_it,
        a_failed_turn_closes_its_task_with_a_reply_marked_failed,
        a_runner_is_here_once_its_stream_has_opened,
        a_runner_is_gone_as_soon_as_its_stream_closes,
        the_end_of_an_older_stream_does_not_send_a_reconnected_runner_away,
        an_inbox_holds_the_assignees_tasks_that_are_not_closed_oldest_first,
        a_task_opened_from_inside_a_turn_records_its_parent,
        who_a_post_is_from,
        a_runner_posts_only_as_the_agents_it_hosts,
        an_unknown_task_is_not_found,
    ],
    stream: [
        a_stream_from_now_says_hello_with_the_orgs_seq_and_then_only_whats_new,
        a_stream_from_a_seq_replays_everything_after_it_then_goes_live,
        a_long_backlog_arrives_whole_and_in_order,
        deltas_are_pushed_live_without_a_seq_and_never_stored,
        steps_are_stored_and_streamed_on_their_task,
        an_org_streams_only_its_own_events,
        a_stream_needs_a_token,
        a_runner_coming_and_going_is_announced_on_the_stream,
    ],
    runners: [
        a_person_makes_a_runner_of_their_own,
        a_bad_runner_is_not_made,
        a_person_has_only_so_many_runners,
        a_removed_runner_is_gone_for_good,
        a_runner_is_removed_by_its_owner_or_an_admin_of_the_org,
        an_owner_gives_their_runner_another_token,
        the_admin_makes_a_runner_for_a_person,
        a_persons_runner_takes_asks_only_from_its_owner,
        a_runner_made_shared_takes_the_orgs_asks_once_it_keeps_to_api_keys,
        an_agent_asks_a_closed_runner_only_for_its_owner,
    ],
    tokens: [
        a_token_lasts_ninety_days_unless_its_maker_says_otherwise,
        a_token_says_whether_it_is_a_persons_or_a_runners,
        a_holder_moves_to_a_new_token_and_revokes_the_old_one,
        revoking_twice_keeps_the_first_time,
        a_holder_cannot_see_or_revoke_anyone_elses_token,
        a_holder_makes_tokens_only_for_themself,
        a_runner_rotates_its_own_token,
        a_token_can_revoke_itself,
        a_stream_closes_when_its_token_is_revoked,
        the_admin_lists_makes_and_revokes_anyones_token,
        a_bad_token_asked_of_the_admin_is_not_made,
        a_person_or_runner_asked_for_with_a_bad_lifetime_is_not_made,
    ],
    bridges: [
        an_admin_makes_a_bridge_and_its_token_is_shown_once,
        a_bad_bridge_is_not_made,
        a_removed_bridge_is_gone_for_good,
        a_code_links_the_account_that_sends_it_once,
        of_a_persons_codes_and_links_the_newest_wins,
        a_link_ends_when_either_side_says_so_or_the_persons_tokens_do,
        a_bridge_says_what_a_linked_person_said_to_an_agent_they_own,
        a_bridge_says_nothing_but_for_a_linked_person_to_their_own_agent,
        a_message_a_bridge_sends_twice_is_stored_once,
        a_bridge_reads_only_what_linked_people_and_their_own_agents_say_to_each_other,
        a_bridge_reads_on_from_where_it_was_a_page_at_a_time,
        a_read_that_waits_answers_as_soon_as_there_is_something,
    ],
}
