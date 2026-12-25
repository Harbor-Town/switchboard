// @generated automatically by Diesel CLI.

diesel::table! {
    actor (id) {
        id -> Uuid,
        organization_id -> Uuid,
        kind -> Text,
        handle -> Text,
        name -> Text,
        owner_id -> Nullable<Uuid>,
        runner_id -> Nullable<Uuid>,
        instructions -> Text,
        harness -> Nullable<Text>,
        model -> Nullable<Text>,
        email -> Nullable<Text>,
        role -> Nullable<Text>,
        removed_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    bridge (id) {
        id -> Uuid,
        organization_id -> Uuid,
        name -> Text,
        token_hash -> Bytea,
        created_by -> Uuid,
        created_at -> Timestamptz,
        removed_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    bridge_link (id) {
        id -> Uuid,
        organization_id -> Uuid,
        bridge_id -> Uuid,
        person_id -> Uuid,
        code_hash -> Bytea,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        outside -> Nullable<Text>,
        linked_at -> Nullable<Timestamptz>,
        unlinked_at -> Nullable<Timestamptz>,
        linked_seq -> Nullable<Int8>,
    }
}

diesel::table! {
    conversation (id) {
        id -> Uuid,
        organization_id -> Uuid,
        kind -> Text,
        title -> Nullable<Text>,
        dm_low_id -> Nullable<Uuid>,
        dm_high_id -> Nullable<Uuid>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    conversation_member (id) {
        id -> Uuid,
        organization_id -> Uuid,
        conversation_id -> Uuid,
        actor_id -> Uuid,
        joined_seq -> Int8,
        left_seq -> Nullable<Int8>,
        last_read_seq -> Int8,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    enrolment (id) {
        id -> Uuid,
        organization_id -> Uuid,
        owner_id -> Uuid,
        name -> Text,
        code_hash -> Bytea,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        used_at -> Nullable<Timestamptz>,
        runner_id -> Nullable<Uuid>,
        open_to_org -> Bool,
    }
}

diesel::table! {
    event (id) {
        id -> Uuid,
        organization_id -> Uuid,
        seq -> Int8,
        kind -> Text,
        conversation_id -> Nullable<Uuid>,
        actor_id -> Uuid,
        task_id -> Nullable<Uuid>,
        idempotency_key -> Nullable<Text>,
        body -> Jsonb,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    invite (id) {
        id -> Uuid,
        organization_id -> Uuid,
        email -> Text,
        role -> Text,
        invited_by -> Uuid,
        code_hash -> Bytea,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        accepted_at -> Nullable<Timestamptz>,
        accepted_by -> Nullable<Uuid>,
        revoked_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    organization (id) {
        id -> Uuid,
        slug -> Text,
        name -> Text,
        last_seq -> Int8,
        asks_paused_since -> Nullable<Timestamptz>,
        asks_paused_reason -> Nullable<Text>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    runner (id) {
        id -> Uuid,
        organization_id -> Uuid,
        name -> Text,
        owner_id -> Nullable<Uuid>,
        stream -> Nullable<Uuid>,
        last_seen_at -> Nullable<Timestamptz>,
        deleted_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
        open_to_org -> Bool,
        keys_only -> Bool,
    }
}

diesel::table! {
    spent_sign_in (id) {
        id -> Uuid,
        organization_id -> Uuid,
        proof_hash -> Bytea,
        spent_at -> Timestamptz,
        good_until -> Timestamptz,
    }
}

diesel::table! {
    task (id) {
        id -> Uuid,
        organization_id -> Uuid,
        conversation_id -> Uuid,
        waiter_id -> Uuid,
        assignee_id -> Uuid,
        parent_id -> Nullable<Uuid>,
        state -> Text,
        opened_seq -> Int8,
        closed_seq -> Nullable<Int8>,
        stop_seq -> Nullable<Int8>,
        created_at -> Timestamptz,
        closed_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    token (id) {
        id -> Uuid,
        hash -> Bytea,
        organization_id -> Uuid,
        person_id -> Nullable<Uuid>,
        runner_id -> Nullable<Uuid>,
        label -> Text,
        last_six -> Nullable<Text>,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        revoked_at -> Nullable<Timestamptz>,
    }
}

diesel::joinable!(actor -> organization (organization_id));
diesel::joinable!(bridge -> organization (organization_id));
diesel::joinable!(bridge_link -> organization (organization_id));
diesel::joinable!(conversation -> organization (organization_id));
diesel::joinable!(enrolment -> organization (organization_id));
diesel::joinable!(event -> organization (organization_id));
diesel::joinable!(invite -> organization (organization_id));
diesel::joinable!(runner -> organization (organization_id));
diesel::joinable!(spent_sign_in -> organization (organization_id));
diesel::joinable!(task -> organization (organization_id));
diesel::joinable!(token -> organization (organization_id));

diesel::allow_tables_to_appear_in_same_query!(
    actor,
    bridge,
    bridge_link,
    conversation,
    conversation_member,
    enrolment,
    event,
    invite,
    organization,
    runner,
    spent_sign_in,
    task,
    token,
);
