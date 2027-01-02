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
        subject -> Nullable<Text>,
    }
}

diesel::table! {
    agent_connection (id) {
        id -> Uuid,
        organization_id -> Uuid,
        connection_id -> Uuid,
        actor_id -> Uuid,
        enabled -> Bool,
        settings -> Jsonb,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    allowed_email (id) {
        id -> Uuid,
        organization_id -> Uuid,
        email -> Text,
        role -> Text,
        allowed_by -> Nullable<Uuid>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    audit (id) {
        id -> Uuid,
        organization_id -> Uuid,
        seq -> Int8,
        at -> Timestamptz,
        action -> Text,
        outcome -> Text,
        actor_kind -> Text,
        actor_id -> Nullable<Uuid>,
        actor_name -> Text,
        token_id -> Nullable<Uuid>,
        target_kind -> Nullable<Text>,
        target_id -> Nullable<Uuid>,
        target_name -> Text,
        ip -> Nullable<Inet>,
        client -> Text,
        request_id -> Nullable<Uuid>,
        detail -> Jsonb,
    }
}

diesel::table! {
    audit_head (id) {
        id -> Uuid,
        seq -> Int8,
    }
}

diesel::table! {
    audit_sent (id) {
        id -> Uuid,
        organization_id -> Uuid,
        sink -> Text,
        seq -> Int8,
    }
}

diesel::table! {
    connection (id) {
        id -> Uuid,
        organization_id -> Uuid,
        kind -> Text,
        name -> Text,
        title -> Text,
        url -> Nullable<Text>,
        secret -> Nullable<Text>,
        asks -> Array<Text>,
        tools -> Jsonb,
        added_by -> Nullable<Uuid>,
        created_at -> Timestamptz,
        removed_at -> Nullable<Timestamptz>,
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
        most_people -> Nullable<Int4>,
        ends_at -> Nullable<Timestamptz>,
        asks_paused_only_own -> Bool,
        asks_paused_hosted -> Array<Nullable<Uuid>>,
    }
}

diesel::table! {
    proof (id) {
        id -> Uuid,
        subject -> Text,
        at -> Timestamptz,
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
        lock -> Nullable<Text>,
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
    telemetry (id) {
        id -> Uuid,
        single -> Bool,
        sent_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    token (id) {
        id -> Uuid,
        hash -> Bytea,
        organization_id -> Uuid,
        person_id -> Nullable<Uuid>,
        runner_id -> Nullable<Uuid>,
        connection_id -> Nullable<Uuid>,
        label -> Text,
        last_six -> Nullable<Text>,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        revoked_at -> Nullable<Timestamptz>,
    }
}

diesel::joinable!(actor -> organization (organization_id));
diesel::joinable!(allowed_email -> organization (organization_id));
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
    agent_connection,
    allowed_email,
    audit,
    audit_head,
    audit_sent,
    connection,
    conversation,
    conversation_member,
    enrolment,
    event,
    invite,
    organization,
    proof,
    runner,
    spent_sign_in,
    task,
    telemetry,
    token,
);
