// Generated from migrations/00000000000001_initial/up.sql
// Equivalent to `diesel print-schema` output

diesel::table! {
    folders (id) {
        id -> Text,
        name -> Text,
        path -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    sessions (id) {
        id -> Text,
        name -> Text,
        folder_id -> Text,
        model -> Nullable<Text>,
        effort -> Nullable<Text>,
        is_worker -> Bool,
        project_id -> Nullable<Text>,
        card_id -> Nullable<Text>,
        conversation_id -> Nullable<Text>,
        created_at -> Text,
        last_activity -> Text,
        is_expert -> Bool,
        expert_kind -> Nullable<Text>,
        knowledge_summary -> Nullable<Text>,
        knowledge_area -> Nullable<Text>,
        scope_path -> Nullable<Text>,
        is_permanent -> Bool,
        repeating_task_id -> Nullable<Text>,
        system_prompt -> Nullable<Text>,
        handover_to_model -> Nullable<Text>,
        pending_handover_doc -> Nullable<Text>,
        worker_step -> Nullable<Text>,
        user_id -> Nullable<Text>,
        context_reset_ts -> Nullable<BigInt>,
        model_autoswitch -> Nullable<Bool>,
        system_prompt_name -> Nullable<Text>,
        pending_plan_review -> Bool,
        is_temp -> Bool,
        parent_session_id -> Nullable<Text>,
        pending_doc_review -> Nullable<Text>,
        handover_run_id -> Nullable<BigInt>,
        subagent_completed_at -> Nullable<Text>,
        sealed_at -> Nullable<Text>,
        sealed_reason -> Nullable<Text>,
    }
}

diesel::table! {
    repeating_tasks (id) {
        id -> Text,
        name -> Text,
        description -> Text,
        folder_id -> Text,
        prompt -> Text,
        schedule_kind -> Text,
        schedule_value -> Text,
        model -> Nullable<Text>,
        effort -> Nullable<Text>,
        enabled -> Bool,
        next_run_at -> Nullable<Text>,
        last_run_at -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
        timezone -> Nullable<Text>,
        target -> Nullable<Text>,
        assistant_id -> Nullable<Text>,
    }
}

diesel::table! {
    repeating_task_runs (id) {
        id -> Text,
        task_id -> Text,
        session_id -> Nullable<Text>,
        started_at -> Text,
        status -> Text,
        trigger -> Text,
        detail -> Nullable<Text>,
    }
}

diesel::table! {
    projects (id) {
        id -> Text,
        name -> Text,
        context -> Text,
        folder_id -> Text,
        worker_count -> Integer,
        status -> Text,
        workflow -> Text,
        model -> Nullable<Text>,
        effort -> Nullable<Text>,
        parallel_instructions -> Bool,
        auto_notify_changes -> Bool,
        worker_communication -> Bool,
        worktree_isolation -> Bool,
        created_at -> Text,
        last_accessed_at -> Text,
        pause_reason -> Nullable<Text>,
        budget_usd_cents -> Nullable<Integer>,
        budget_period -> Nullable<Text>,
        review_enabled -> Bool,
        review_model -> Nullable<Text>,
        review_effort -> Nullable<Text>,
    }
}

diesel::table! {
    cards (id) {
        id -> Text,
        project_id -> Text,
        title -> Text,
        description -> Text,
        step -> Text,
        priority -> Integer,
        workflow -> Text,
        model -> Nullable<Text>,
        effort -> Nullable<Text>,
        worker_session_id -> Nullable<Text>,
        last_worker_session_id -> Nullable<Text>,
        handoff_context -> Nullable<Text>,
        blocked -> Bool,
        block_reason -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
        completed_at -> Nullable<Text>,
        model_autoswitch -> Nullable<Bool>,
        system_prompt_name -> Nullable<Text>,
        worktree_unmerged_reason -> Nullable<Text>,
        worktree_unmerged_detail -> Nullable<Text>,
        review_summary -> Nullable<Text>,
        review_verdict -> Nullable<Text>,
        reviewed_at -> Nullable<Text>,
    }
}

diesel::table! {
    card_sessions (id) {
        id -> Text,
        card_id -> Text,
        session_id -> Text,
        step -> Text,
        role -> Text,
        model -> Nullable<Text>,
        started_at -> Text,
        ended_at -> Nullable<Text>,
        outcome -> Nullable<Text>,
        summary -> Nullable<Text>,
    }
}

diesel::table! {
    card_dependencies (card_id, depends_on_card_id) {
        card_id -> Text,
        depends_on_card_id -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    events (id) {
        id -> Text,
        session_id -> Text,
        seq -> Integer,
        ts -> BigInt,
        kind -> Text,
        data -> Text,
    }
}

diesel::table! {
    users (id) {
        id -> Text,
        username -> Text,
        email -> Nullable<Text>,
        password_hash -> Text,
        role -> Text,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    auth_sessions (id) {
        id -> Text,
        user_id -> Text,
        token_hash -> Text,
        created_at -> BigInt,
        expires_at -> BigInt,
        last_used_at -> Nullable<BigInt>,
        user_agent -> Nullable<Text>,
        remote_device_id -> Nullable<Text>,
        ip_address -> Nullable<Text>,
    }
}

diesel::table! {
    push_subscriptions (endpoint) {
        endpoint -> Text,
        p256dh -> Text,
        auth_key -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    queued_messages (id) {
        id -> BigInt,
        session_id -> Text,
        text -> Text,
        queued_at -> Text,
        model -> Nullable<Text>,
        effort -> Nullable<Text>,
        attachment_ids -> Nullable<Text>,
        user_event_appended -> Bool,
    }
}

diesel::table! {
    announcements (id) {
        id -> Text,
        kind -> Text,
        title -> Text,
        message -> Text,
        detail -> Nullable<Text>,
        created_at -> Text,
    }
}

diesel::table! {
    user_tabs (user_id, item_type, item_id) {
        user_id -> Text,
        item_type -> Text,
        item_id -> Text,
        last_active -> Text,
    }
}
diesel::table! {
    terminals (id) {
        id -> Text,
        user_id -> Text,
        plugin_id -> Text,
        host_id -> Text,
        name -> Text,
        host_label -> Text,
        tmux_session -> Text,
        persistent -> Bool,
        created_at -> Text,
        last_active_at -> Text,
        closed_at -> Nullable<Text>,
    }
}

diesel::table! {
    session_views (id) {
        id -> Text,
        user_id -> Text,
        name -> Text,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    session_view_nodes (id) {
        id -> Text,
        view_id -> Text,
        parent_node_id -> Nullable<Text>,
        position -> Integer,
        kind -> Text,
        dir -> Nullable<Text>,
        ratio -> Double,
        session_id -> Nullable<Text>,
        terminal_id -> Nullable<Text>,
    }
}

diesel::table! {
    view_widgets (view_id, id) {
        id -> Text,
        view_id -> Text,
        kind -> Text,
        x -> Integer,
        y -> Integer,
        w -> Integer,
        h -> Integer,
        session_id -> Nullable<Text>,
        terminal_id -> Nullable<Text>,
        project_id -> Nullable<Text>,
    }
}

diesel::table! {
    dashboard_widgets (view_id, id) {
        id -> Text,
        view_id -> Text,
        kind -> Text,
        x -> Integer,
        y -> Integer,
        w -> Integer,
        h -> Integer,
        session_id -> Nullable<Text>,
        terminal_id -> Nullable<Text>,
        project_id -> Nullable<Text>,
        card_id -> Nullable<Text>,
        report_ref -> Nullable<Text>,
        body -> Nullable<Text>,
        host_ref -> Nullable<Text>,
        filters -> Nullable<Text>,
    }
}
diesel::table! {
    view_widgets_converted (view_id) {
        view_id -> Text,
        converted_at -> Text,
    }
}

diesel::table! {
    todos (session_id, position) {
        session_id -> Text,
        position -> Integer,
        content -> Text,
        status -> Text,
        active_form -> Nullable<Text>,
        updated_at -> Text,
    }
}

diesel::table! {
    pm_decisions (id) {
        id -> Text,
        project_id -> Text,
        question -> Text,
        answer -> Nullable<Text>,
        status -> Text,
        asked_by_session_id -> Nullable<Text>,
        superseded_by -> Nullable<Text>,
        created_at -> Text,
        answered_at -> Nullable<Text>,
    }
}

diesel::table! {
    project_workflow_instructions (project_id, workflow_id, step) {
        project_id -> Text,
        workflow_id -> Text,
        step -> Text,
        instructions -> Text,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    plugin_settings (plugin_id, key) {
        plugin_id -> Text,
        key -> Text,
        value -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    plugin_data (plugin_id, collection, key) {
        plugin_id -> Text,
        collection -> Text,
        key -> Text,
        data -> Text,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    plugin_session_meta (session_id, plugin_id) {
        session_id -> Text,
        plugin_id -> Text,
        data -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    plugin_session_consents (plugin_id, kind, caller_session_id, target_session_id) {
        plugin_id -> Text,
        kind -> Text,
        caller_session_id -> Text,
        target_session_id -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    plugin_approvals (plugin_id) {
        plugin_id -> Text,
        hooks -> Text,
        status -> Text,
        decided_at -> Text,
    }
}

diesel::table! {
    plugin_grants (plugin_id) {
        plugin_id -> Text,
        sha256 -> Text,
        status -> Text,
        grant_json -> Text,
        decided_at -> Text,
    }
}

diesel::table! {
    plugin_audit (id) {
        id -> Integer,
        plugin_id -> Text,
        call_id -> BigInt,
        hook -> Text,
        import -> Text,
        capability -> Nullable<Text>,
        outcome -> Text,
        detail -> Text,
        at_ms -> BigInt,
        count -> Integer,
        last_at_ms -> Nullable<BigInt>,
    }
}

diesel::table! {
    plugin_repositories (url) {
        url -> Text,
        label -> Text,
        added_at -> Text,
    }
}

diesel::table! {
    usage_events (id) {
        id -> Text,
        session_id -> Text,
        event_id -> Nullable<Text>,
        turn_seq -> Nullable<Integer>,
        ts -> BigInt,
        input_tokens -> BigInt,
        output_tokens -> BigInt,
        cache_read_tokens -> BigInt,
        cache_creation_tokens -> BigInt,
        total_tokens -> BigInt,
        context_tokens -> BigInt,
        model -> Nullable<Text>,
        account_id -> Nullable<Text>,
    }
}

diesel::table! {
    claude_accounts (id) {
        id -> Text,
        name -> Text,
        kind -> Text,
        credential -> Text,
        config_dir -> Nullable<Text>,
        budget_window_hours -> Nullable<Integer>,
        budget_limit_usd -> Nullable<Double>,
        budget_limit_tokens -> Nullable<BigInt>,
        warn_threshold -> Double,
        critical_threshold -> Double,
        created_at -> BigInt,
        updated_at -> BigInt,
        refresh_token -> Nullable<Text>,
        token_expires_at -> Nullable<BigInt>,
    }
}

diesel::table! {
    grok_accounts (id) {
        id -> Text,
        name -> Text,
        kind -> Text,
        credential -> Text,
        config_dir -> Nullable<Text>,
        budget_window_hours -> Nullable<Integer>,
        budget_limit_usd -> Nullable<Double>,
        budget_limit_tokens -> Nullable<BigInt>,
        warn_threshold -> Double,
        critical_threshold -> Double,
        created_at -> BigInt,
        updated_at -> BigInt,
    }
}

diesel::table! {
    kimi_accounts (id) {
        id -> Text,
        name -> Text,
        kind -> Text,
        credential -> Text,
        config_dir -> Nullable<Text>,
        budget_window_hours -> Nullable<Integer>,
        budget_limit_usd -> Nullable<Double>,
        budget_limit_tokens -> Nullable<BigInt>,
        warn_threshold -> Double,
        critical_threshold -> Double,
        created_at -> BigInt,
        updated_at -> BigInt,
    }
}

diesel::table! {
    codex_accounts (id) {
        id -> Text,
        name -> Text,
        kind -> Text,
        credential -> Text,
        config_dir -> Nullable<Text>,
        budget_window_hours -> Nullable<Integer>,
        budget_limit_usd -> Nullable<Double>,
        budget_limit_tokens -> Nullable<BigInt>,
        warn_threshold -> Double,
        critical_threshold -> Double,
        created_at -> BigInt,
        updated_at -> BigInt,
    }
}
diesel::table! {
    env_vars (id) {
        id -> Text,
        name -> Text,
        value -> Nullable<Text>,
        ciphertext -> Nullable<Text>,
        nonce -> Nullable<Text>,
        kdf_salt -> Nullable<Text>,
        encrypted -> Bool,
        encrypted_by -> Nullable<Text>,
        folder_id -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
    }
}
diesel::table! {
    ssh_keys (id) {
        id -> Text,
        name -> Text,
        key_type -> Text,
        public_key -> Text,
        fingerprint -> Text,
        private_key_ciphertext -> Text,
        private_key_nonce -> Text,
        passphrase_ciphertext -> Nullable<Text>,
        passphrase_nonce -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
        created_by -> Nullable<Text>,
    }
}
diesel::table! {
    devices (id) {
        id -> Text,
        user_id -> Text,
        name -> Text,
        platform -> Text,
        secret_hash -> Text,
        status -> Text,
        last_seen_at -> Nullable<Text>,
        created_at -> Text,
    }
}
diesel::table! {
    remote_devices (id) {
        id -> Text,
        user_id -> Text,
        name -> Text,
        secret_ciphertext -> Binary,
        secret_nonce -> Binary,
        created_at -> Text,
        last_connected_at -> Nullable<Text>,
    }
}
diesel::table! {
    remote_device_enrollments (device_id) {
        device_id -> Text,
        state -> Text,
        link_expires_at -> Nullable<Text>,
        device_pubkey -> Nullable<Binary>,
        rendezvous_ciphertext -> Nullable<Binary>,
        rendezvous_nonce -> Nullable<Binary>,
        link_secret_ciphertext -> Nullable<Binary>,
        link_secret_nonce -> Nullable<Binary>,
        link_refuse_until -> Nullable<Text>,
        enrolled_at -> Nullable<Text>,
        enrolled_from -> Nullable<Text>,
        device_name_hint -> Nullable<Text>,
        activated_at -> Nullable<Text>,
        reuse_attempts -> Integer,
        last_reuse_at -> Nullable<Text>,
        last_reuse_from -> Nullable<Text>,
        created_at -> Text,
    }
}
diesel::joinable!(remote_device_enrollments -> remote_devices (device_id));
diesel::table! {
    device_activity (id) {
        id -> Text,
        device_id -> Text,
        session_id -> Nullable<Text>,
        capability -> Text,
        args_summary -> Text,
        status -> Text,
        created_at -> Text,
    }
}
diesel::table! {
    voice_relay_queue (id) {
        id -> Text,
        voice_session_id -> Text,
        source_session_id -> Nullable<Text>,
        kind -> Text,
        question_event_id -> Nullable<Text>,
        text -> Text,
        summary -> Text,
        created_at -> Text,
        delivered_at -> Nullable<Text>,
        source_name -> Nullable<Text>,
        run_id -> Nullable<Text>,
    }
}
diesel::table! {
    voice_session_links (target_session_id) {
        target_session_id -> Text,
        voice_session_id -> Text,
        created_at -> Text,
    }
}
diesel::table! {
    tts_lexicon (word) {
        word -> Text,
        display -> Text,
        respelling -> Nullable<Text>,
        phonemes -> Text,
        source -> Text,
        updated_at -> Text,
    }
}
diesel::table! {
    tts_lexicon_seeded (word) {
        word -> Text,
        seeded_at -> Text,
    }
}
diesel::table! {
    tts_unknown_words (word) {
        word -> Text,
        count -> BigInt,
        first_seen -> Text,
        last_seen -> Text,
    }
}
diesel::table! {
    voice_prompt_versions (id) {
        id -> Text,
        content -> Text,
        source -> Text,
        note -> Nullable<Text>,
        created_at -> Text,
        created_by -> Nullable<Text>,
    }
}
diesel::table! {
    pending_actions (id) {
        id -> Text,
        user_id -> Text,
        session_id -> Text,
        channel -> Text,
        tool -> Text,
        args_json -> Text,
        summary -> Text,
        status -> Text,
        created_at -> Text,
        expires_at -> Text,
        resolved_at -> Nullable<Text>,
        resolved_by -> Nullable<Text>,
        result_json -> Nullable<Text>,
    }
}
diesel::table! {
    voice_topics (id) {
        id -> Text,
        session_id -> Text,
        kind -> Text,
        title -> Text,
        summary -> Nullable<Text>,
        ref_id -> Nullable<Text>,
        status -> Text,
        is_current -> Bool,
        created_at -> Text,
        updated_at -> Text,
    }
}
diesel::table! {
    audio_outputs (id) {
        id -> Text,
        name -> Text,
        kind -> Text,
        address -> Text,
        sample_rate -> Integer,
        volume -> Double,
        allow_public_address -> Bool,
        created_at -> Text,
        updated_at -> Text,
        mic_enabled -> Bool,
        hub_url -> Nullable<Text>,
        hub_token -> Nullable<Text>,
        eq_bass_db -> Double,
        eq_mid_db -> Double,
        eq_treble_db -> Double,
    }
}
diesel::table! {
    assistants (id) {
        id -> Text,
        name -> Text,
        job -> Text,
        voice -> Nullable<Text>,
        color -> Nullable<Text>,
        icon -> Nullable<Text>,
        template -> Nullable<Text>,
        session_id -> Nullable<Text>,
        is_default -> Bool,
        position -> Integer,
        created_at -> Text,
        updated_at -> Text,
        origin_source_id -> Nullable<Text>,
        origin_slug -> Nullable<Text>,
        origin_version -> Nullable<Text>,
        audio_output_id -> Nullable<Text>,
        speech_rate -> Double,
        wake_phrase -> Nullable<Text>,
    }
}
diesel::table! {
    assistant_snapshots (id) {
        id -> Text,
        assistant_id -> Text,
        kind -> Text,
        base_id -> Nullable<Text>,
        source_id -> Nullable<Text>,
        slug -> Nullable<Text>,
        version -> Nullable<Text>,
        job -> Text,
        reason -> Text,
        created_at -> Text,
    }
}
diesel::table! {
    assistant_snapshot_skills (snapshot_id, name) {
        snapshot_id -> Text,
        name -> Text,
        skill_id -> Nullable<Text>,
        version -> Text,
        from_preset -> Bool,
        attached -> Bool,
    }
}
diesel::table! {
    assistant_snapshot_notes (snapshot_id, position) {
        snapshot_id -> Text,
        position -> Integer,
        category -> Nullable<Text>,
        content -> Text,
        origin -> Nullable<Text>,
    }
}
diesel::table! {
    assistant_publications (assistant_id, preset_name, version, target_source_id) {
        assistant_id -> Text,
        preset_name -> Text,
        version -> Text,
        target_source_id -> Text,
        published_at -> Text,
        unpublished_at -> Nullable<Text>,
    }
}
diesel::table! {
    assistant_memories (id) {
        id -> Text,
        voice_session_id -> Text,
        topic_id -> Nullable<Text>,
        topic_title -> Text,
        kind -> Text,
        summary -> Text,
        ref_kind -> Nullable<Text>,
        ref_id -> Nullable<Text>,
        source -> Text,
        created_at -> Text,
        expires_at -> Text,
    }
}
diesel::table! {
    agent_vars (id) {
        id -> Text,
        name -> Text,
        value -> Text,
        folder_id -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
    }
}
diesel::table! {
    system_prompts (id) {
        id -> Text,
        name -> Text,
        body -> Text,
        source_url -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    plans (id) {
        id -> Text,
        session_id -> Text,
        card_id -> Nullable<Text>,
        project_id -> Nullable<Text>,
        title -> Text,
        markdown -> Text,
        status -> Text,
        version -> Integer,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    session_memories (id) {
        id -> Text,
        session_id -> Text,
        content -> Text,
        created_at -> Text,
        updated_at -> Text,
        expires_at -> Nullable<Text>,
        origin -> Nullable<Text>,
        category -> Nullable<Text>,
    }
}

diesel::table! {
    folder_memories (id) {
        id -> Text,
        folder_id -> Text,
        category -> Text,
        title -> Text,
        content -> Text,
        source_session_id -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    teams (id) {
        id -> Text,
        name -> Text,
        state -> Text,
        role -> Nullable<Text>,
        log_len -> BigInt,
        log_head -> Text,
        request_id -> Nullable<Text>,
        invite_id -> Nullable<Text>,
        invite_secret -> Nullable<Text>,
        last_error -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    team_log (team_id, seq) {
        team_id -> Text,
        seq -> BigInt,
        record -> Text,
    }
}

diesel::table! {
    team_invites (invite_id) {
        invite_id -> Text,
        team_id -> Text,
        secret -> Text,
        expires_at -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    doc_reviews (id) {
        id -> Text,
        title -> Text,
        source_kind -> Text,
        source_ref -> Text,
        folder_id -> Nullable<Text>,
        project_id -> Nullable<Text>,
        session_id -> Nullable<Text>,
        status -> Text,
        current_version -> Integer,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    doc_review_versions (review_id, version) {
        review_id -> Text,
        version -> Integer,
        markdown -> Text,
        note -> Text,
        created_by -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    doc_review_comments (id) {
        id -> Text,
        review_id -> Text,
        version -> Integer,
        start_line -> Integer,
        end_line -> Integer,
        quote -> Nullable<Text>,
        kind -> Text,
        body -> Text,
        status -> Text,
        resolution_note -> Nullable<Text>,
        created_at -> Text,
        external_kind -> Nullable<Text>,
        external_id -> Nullable<Text>,
    }
}
diesel::table! {
    custom_workflows (id) {
        id -> Text,
        name -> Text,
        description -> Text,
        priority -> Integer,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    custom_workflow_steps (workflow_id, position) {
        workflow_id -> Text,
        position -> Integer,
        step -> Text,
        instructions -> Text,
    }
}

diesel::table! {
    doc_review_pr_links (review_id) {
        review_id -> Text,
        owner -> Text,
        repo -> Text,
        number -> Integer,
        file_path -> Text,
        last_synced_at -> Nullable<Text>,
        created_at -> Text,
    }
}

diesel::joinable!(sessions -> folders (folder_id));
diesel::joinable!(custom_workflow_steps -> custom_workflows (workflow_id));
diesel::joinable!(sessions -> projects (project_id));
diesel::joinable!(sessions -> repeating_tasks (repeating_task_id));
diesel::joinable!(projects -> folders (folder_id));
diesel::joinable!(cards -> projects (project_id));
diesel::joinable!(events -> sessions (session_id));
diesel::joinable!(auth_sessions -> users (user_id));
diesel::table! {
    mfa_methods (id) {
        id -> Text,
        user_id -> Text,
        kind -> Text,
        label -> Nullable<Text>,
        secret_ct -> Nullable<Text>,
        secret_nonce -> Nullable<Text>,
        last_timestep -> Nullable<BigInt>,
        created_at -> Text,
    }
}

diesel::table! {
    mfa_recovery_codes (id) {
        id -> Text,
        user_id -> Text,
        code_hash -> Text,
        used_at -> Nullable<Text>,
    }
}

diesel::table! {
    mfa_challenges (id) {
        id -> Text,
        user_id -> Text,
        token_hash -> Text,
        created_at -> BigInt,
        expires_at -> BigInt,
        consumed_at -> Nullable<BigInt>,
        failures -> Integer,
    }
}

diesel::table! {
    mfa_pending (id) {
        id -> Text,
        user_id -> Text,
        kind -> Text,
        secret_ct -> Text,
        secret_nonce -> Text,
        created_at -> BigInt,
        expires_at -> BigInt,
    }
}
diesel::joinable!(queued_messages -> sessions (session_id));
diesel::joinable!(todos -> sessions (session_id));
diesel::joinable!(repeating_tasks -> folders (folder_id));
diesel::joinable!(project_workflow_instructions -> projects (project_id));
diesel::joinable!(pm_decisions -> projects (project_id));
diesel::joinable!(usage_events -> sessions (session_id));
diesel::joinable!(env_vars -> folders (folder_id));
diesel::joinable!(doc_reviews -> folders (folder_id));
diesel::joinable!(doc_review_versions -> doc_reviews (review_id));
diesel::joinable!(doc_review_comments -> doc_reviews (review_id));
diesel::joinable!(session_memories -> sessions (session_id));
diesel::joinable!(folder_memories -> folders (folder_id));
diesel::joinable!(team_log -> teams (team_id));
diesel::joinable!(team_invites -> teams (team_id));
diesel::joinable!(assistant_memories -> sessions (voice_session_id));
diesel::joinable!(agent_vars -> folders (folder_id));

diesel::joinable!(user_tabs -> users (user_id));
diesel::joinable!(card_sessions -> cards (card_id));
diesel::joinable!(terminals -> users (user_id));
diesel::joinable!(mfa_methods -> users (user_id));
diesel::joinable!(mfa_recovery_codes -> users (user_id));
diesel::joinable!(mfa_challenges -> users (user_id));
diesel::joinable!(mfa_pending -> users (user_id));
diesel::joinable!(session_views -> users (user_id));
diesel::joinable!(session_view_nodes -> session_views (view_id));
diesel::joinable!(view_widgets -> session_views (view_id));
diesel::joinable!(view_widgets_converted -> session_views (view_id));
diesel::joinable!(dashboard_widgets -> session_views (view_id));
diesel::table! {
    oauth_clients (id) {
        id -> Text,
        name -> Text,
        client_id -> Text,
        secret_hash -> Text,
        folder_id -> Text,
        project_id -> Nullable<Text>,
        session_id -> Text,
        created_by -> Text,
        created_at -> Text,
        last_used_at -> Nullable<Text>,
        revoked_at -> Nullable<Text>,
    }
}

diesel::table! {
    oauth_access_tokens (token_hash) {
        token_hash -> Text,
        oauth_client_id -> Text,
        expires_at -> Text,
        created_at -> Text,
    }
}

diesel::joinable!(oauth_clients -> folders (folder_id));
diesel::joinable!(oauth_access_tokens -> oauth_clients (oauth_client_id));
diesel::table! {
    dns_credentials (id) {
        id -> Text,
        provider -> Text,
        label -> Text,
        credentials -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    tls_certificates (id) {
        id -> Text,
        source -> Text,
        domains -> Text,
        dns_credential_id -> Nullable<Text>,
        acme_email -> Nullable<Text>,
        staging -> Bool,
        status -> Text,
        last_error -> Nullable<Text>,
        not_after -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::joinable!(tls_certificates -> dns_credentials (dns_credential_id));
diesel::table! {
    chat_focus_queue (id) {
        id -> Text,
        session_id -> Text,
        source_session_id -> Nullable<Text>,
        source_name -> Text,
        text -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    skill_sources (id) {
        id -> Text,
        kind -> Text,
        name -> Text,
        url -> Text,
        branch -> Text,
        secret_ref -> Nullable<Text>,
        last_sync_at -> Nullable<Text>,
        last_error -> Nullable<Text>,
        created_at -> Text,
        team_id -> Nullable<Text>,
    }
}

diesel::table! {
    skills (id) {
        id -> Text,
        scope -> Text,
        source_id -> Nullable<Text>,
        name -> Text,
        description -> Text,
        tags -> Text,
        version -> Text,
        created_by -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
        kind -> Text,
        enabled -> Bool,
    }
}

diesel::table! {
    skill_versions (id) {
        id -> Text,
        skill_id -> Text,
        version -> Text,
        body -> Text,
        sha256 -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    skill_subscriptions (skill_id) {
        skill_id -> Text,
        pinned_version -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    skill_groups (id) {
        id -> Text,
        slug -> Text,
        name -> Text,
        description -> Text,
        scope -> Text,
        source_id -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    skill_group_members (group_id, skill_name) {
        group_id -> Text,
        skill_name -> Text,
    }
}

diesel::table! {
    session_skills (id) {
        id -> Text,
        session_id -> Text,
        skill_id -> Nullable<Text>,
        group_id -> Nullable<Text>,
        created_at -> Text,
    }
}

diesel::joinable!(skills -> skill_sources (source_id));
diesel::joinable!(skill_versions -> skills (skill_id));
diesel::joinable!(skill_subscriptions -> skills (skill_id));
diesel::joinable!(skill_group_members -> skill_groups (group_id));
diesel::allow_tables_to_appear_in_same_query!(
    folders,
    sessions,
    projects,
    cards,
    card_dependencies,
    card_sessions,
    events,
    users,
    auth_sessions,
    push_subscriptions,
    queued_messages,
    announcements,
    terminals,
    user_tabs,
    todos,
    repeating_tasks,
    project_workflow_instructions,
    pm_decisions,
    plugin_settings,
    plugin_data,
    plugin_session_meta,
    usage_events,
    claude_accounts,
    grok_accounts,
    codex_accounts,
    kimi_accounts,
    system_prompts,
    plans,
    env_vars,
    session_memories,
    folder_memories,
    teams,
    team_log,
    team_invites,
    agent_vars,
    ssh_keys,
    doc_reviews,
    doc_review_versions,
    doc_review_comments,
    custom_workflows,
    custom_workflow_steps,
    mfa_methods,
    mfa_recovery_codes,
    mfa_challenges,
    mfa_pending,
    doc_review_pr_links,
    devices,
    device_activity,
    session_views,
    voice_relay_queue,
    voice_session_links,
    tts_lexicon,
    tts_lexicon_seeded,
    tts_unknown_words,
    pending_actions,
    assistant_memories,
    audio_outputs,
    assistants,
    voice_topics,
    voice_prompt_versions,
    session_view_nodes,
    view_widgets,
    dashboard_widgets,
    view_widgets_converted,
    remote_devices,
    remote_device_enrollments,
    oauth_clients,
    oauth_access_tokens,
    dns_credentials,
    tls_certificates,
    chat_focus_queue,
    skill_sources,
    skills,
    skill_versions,
    skill_subscriptions,
    skill_groups,
    skill_group_members,
    session_skills,
);
