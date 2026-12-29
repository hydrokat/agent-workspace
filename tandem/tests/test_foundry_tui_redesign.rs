use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tandem::foundry::config::FactoryConfig;
use tandem::foundry::store::Table;
use tandem::foundry::store::models::*;
use tandem::foundry::tui::app::{Progress, Snapshot};
use tandem::foundry::tui::dashboard::FoundryDashboard;
use tandem::foundry::tui::logs_panel::{LogLevel, MAX_LOG_ENTRIES};
use tandem::foundry::tui::right_column::InspectorTarget;
use tandem::foundry::tui::theme::ThemeName;
use tandem::foundry::tui::topbar::FoundryTab;

fn buffer_text(buf: &Buffer) -> String {
    (buf.area.y..buf.area.bottom())
        .map(|y| {
            (buf.area.x..buf.area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn sample_snapshot() -> Snapshot {
    let mut snap = Snapshot::default();
    snap.repos.insert(
        "core-api".into(),
        RepoRecord {
            id: "core-api".into(),
            name: "core-api".into(),
            path: "codebase-symlinks/core-api".into(),
            stack: "Rust".into(),
            branch: "main".into(),
            color: "#ffb000".into(),
            ci_status: "PASS".into(),
            is_symlink: true,
        },
    );
    snap.repos.insert(
        "web-ui".into(),
        RepoRecord {
            id: "web-ui".into(),
            name: "web-ui".into(),
            path: "codebase-symlinks/web-ui".into(),
            stack: "TypeScript".into(),
            branch: "main".into(),
            color: "#33e6ff".into(),
            ci_status: "RUN".into(),
            is_symlink: true,
        },
    );
    snap.slots.insert(
        "slot-0".into(),
        AgentSlot {
            id: "slot-0".into(),
            slot_index: 0,
            dwarf_name: "Urist".into(),
            dwarf_role: "Forgemaster".into(),
            tech_role: "coder".into(),
            role: Some(SlotRole::Coder),
            status: SlotStatus::Working,
            current_task: Some("task-1".into()),
            pid: None,
            heartbeat_at: None,
            room: "FORGE".into(),
            pos_x: 0,
            pos_y: 0,
            activity: "Coding auth v2".into(),
            mood: "focused".into(),
            last_task: None,
            prs_merged: 0,
            repo_id: Some("core-api".into()),
            cli: Some("claude".into()),
            model: None,
            tools: vec![],
            bubble: Some("build OK".into()),
            convo_log: vec![],
            idle_since: None,
            despawned_at: None,
        },
    );
    snap.progress.insert(
        (Table::Sprint, "SPRINT-12".into()),
        Progress {
            status: "ACTIVE".into(),
            percent: 50.0,
        },
    );
    snap.progress.insert(
        (Table::Spec, "SPEC-001".into()),
        Progress {
            status: "IN_PROGRESS".into(),
            percent: 60.0,
        },
    );
    snap.tasks.insert(
        "task-1".into(),
        TaskRecord {
            id: "task-1".into(),
            spec: Some("SPEC-001".into()),
            sprint: Some("SPRINT-12".into()),
            code: "t-001".into(),
            title: "JWT rotation".into(),
            file_path: None,
            content_hash: None,
            owned_paths: vec![],
            depends_on: vec![],
            verify_cmd: None,
            status: TaskStatus::Coding,
            objectives_done: 1,
            objectives_total: 2,
            progress_pct: 50.0,
            worktree_path: None,
            branch_name: None,
            retry_count: 0,
            review_rounds: 0,
            repo_id: Some("core-api".into()),
            room_id: Some("FORGE".into()),
            assignee: Some("Urist".into()),
        },
    );
    snap.questions.insert(
        "QRY-01".into(),
        QuestionRecord {
            id: "QRY-01".into(),
            sprint: Some("SPRINT-12".into()),
            task: Some("task-1".into()),
            kind: QuestionKind::Decision,
            prompt: "Keep legacy refresh endpoint?".into(),
            options: vec!["Keep".into(), "Drop".into()],
            answer: None,
            kb_checked_paths: vec![],
            kb_vagueness_reason: None,
            status: QuestionStatus::Pending,
            actor: Actor {
                kind: ActorKind::User,
                id: "user".into(),
            },
            severity: None,
            progress_pct: 0,
            resolved_at: None,
            repo_id: Some("core-api".into()),
            room_id: Some("FORGE".into()),
            priority: Some("P0".into()),
        },
    );
    snap.questions.insert(
        "QRY-02".into(),
        QuestionRecord {
            id: "QRY-02".into(),
            sprint: Some("SPRINT-12".into()),
            task: Some("task-1".into()),
            kind: QuestionKind::Decision,
            prompt: "Applying migration choice".into(),
            options: vec![],
            answer: Some("Option A".into()),
            kb_checked_paths: vec![],
            kb_vagueness_reason: None,
            status: QuestionStatus::Processing,
            actor: Actor {
                kind: ActorKind::User,
                id: "user".into(),
            },
            severity: None,
            progress_pct: 40,
            resolved_at: None,
            repo_id: Some("core-api".into()),
            room_id: Some("FORGE".into()),
            priority: Some("P1".into()),
        },
    );
    snap.prs.insert(
        "pr-1".into(),
        PullRequestRecord {
            id: "pr-1".into(),
            task: Some("task-1".into()),
            provider: VcsProvider::Github,
            pr_number: 41,
            url: "https://github.com/org/repo/pull/41".into(),
            head_branch: "feat/jwt-v2".into(),
            head_sha: "a".repeat(40),
            ci_status: "PASS".into(),
            review_status: "APPROVED".into(),
            staging_status: "PENDING".into(),
            state: PrState::Open,
            review_rounds: 0,
            open_review_issues: None,
            waiting_ci_since: None,
            title: Some("feat(auth): jwt v2".into()),
            author: Some("Urist".into()),
            repo_id: Some("core-api".into()),
            room_id: Some("FORGE".into()),
            merge_set: Some("AUTH-V2".into()),
            merge_order: Some(1),
            additions: 10,
            deletions: 2,
            diff_preview: None,
        },
    );
    snap.tui_state.focus_sprint = Some("SPRINT-12".into());
    snap.tui_state.focus_spec = Some("SPEC-001".into());
    snap.tui_state.focus_task = Some("task-1".into());
    snap
}

#[test]
fn topbar_and_six_room_floor_use_foundry_branding_not_bitfortress() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(sample_snapshot());
    let area = Rect::new(0, 0, 140, 40);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    let screen = buffer_text(&buf);

    assert!(screen.contains("FOUNDRY"), "{screen}");
    assert!(
        !screen.to_ascii_uppercase().contains("BITFORTRESS"),
        "{screen}"
    );
    for room in [
        "FORGE", "WORKSHOP", "ARCHIVES", "TAVERN", "DEPOT", "BASTION",
    ] {
        assert!(screen.contains(room), "missing room {room}:\n{screen}");
    }
    assert!(screen.contains("X-REPO SYNC CORRIDOR"), "{screen}");
    assert!(screen.contains("build OK"), "{screen}");
    assert!(screen.contains("MENU (2)"), "{screen}");
    dash.toggle_menu_modal();
    let mut modal_buf = Buffer::empty(area);
    dash.render(area, &mut modal_buf);
    let modal_screen = buffer_text(&modal_buf);
    assert!(modal_screen.contains("[2] QUERIES"), "{modal_screen}");
    assert!(modal_screen.contains("(2)"), "{modal_screen}");
}

#[test]
fn all_four_themes_render_cleanly() {
    for theme in ThemeName::ALL {
        let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
        dash.theme = theme;
        dash.load(sample_snapshot());
        let area = Rect::new(0, 0, 120, 36);
        let mut buf = Buffer::empty(area);
        dash.render(area, &mut buf);
        assert!(buffer_text(&buf).contains("FOUNDRY"));
    }
}

#[test]
fn all_secondary_views_render_without_demo_buttons() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(sample_snapshot());
    let area = Rect::new(0, 0, 140, 40);

    for (tab, expected) in [
        (FoundryTab::Queries, "QRY-01"),
        (FoundryTab::Sprints, "SPRINT-12"),
        (FoundryTab::Specs, "SPEC-001"),
        (FoundryTab::Tasks, "JWT rotation"),
        (FoundryTab::Prs, "[MERGE SET: AUTH-V2]"),
        (FoundryTab::Settings, "Auto-Merge (CONFIRM)"),
    ] {
        dash.set_tab(tab);
        let mut buf = Buffer::empty(area);
        dash.render(area, &mut buf);
        let screen = buffer_text(&buf);
        assert!(
            screen.contains(expected),
            "tab {tab:?} missing {expected}:\n{screen}"
        );
        assert!(!screen.contains("SIMULATE QUERY"), "{screen}");
    }

    dash.set_tab(FoundryTab::Queries);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    assert!(buffer_text(&buf).contains("40%"));
}

#[test]
fn logs_ring_is_bounded_filtered_and_redacts_secrets() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    for i in 0..(MAX_LOG_ENTRIES + 50) {
        dash.logs.push(
            "12:00:00",
            if i % 2 == 0 {
                LogLevel::Info
            } else {
                LogLevel::Warn
            },
            if i % 3 == 0 { "core-api" } else { "web-ui" },
            &format!("entry {i}"),
        );
    }
    assert_eq!(dash.logs.len(), MAX_LOG_ENTRIES);
    dash.logs.push(
        "12:00:01",
        LogLevel::Error,
        "core-api",
        "bad token sk-ant-api03-1234567890abcdef1234567890abcdef",
    );
    let latest = dash
        .logs
        .visible("core-api")
        .last()
        .unwrap()
        .message
        .clone();
    assert!(!latest.contains("sk-ant-api03"), "{latest}");

    dash.logs.set_filter(Some(LogLevel::Error));
    assert_eq!(dash.logs.visible("core-api").len(), 1);
    assert!(dash.logs.visible("web-ui").is_empty());
}

#[test]
fn pr_inspector_redacts_and_caps_diff_preview() {
    let mut dash = FoundryDashboard::new(FactoryConfig::default(), false);
    dash.load(sample_snapshot());
    dash.selected = InspectorTarget::Pr("pr-1".into());
    dash.pr_diff_preview = Some(
        (0..40)
            .map(|i| format!("+line {i} sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let area = Rect::new(0, 0, 140, 48);
    let mut buf = Buffer::empty(area);
    dash.render(area, &mut buf);
    let screen = buffer_text(&buf);
    assert!(!screen.contains("sk-proj-ABCDEFGHIJKLMNOP"), "{screen}");
    assert!(!screen.contains("line 39"), "{screen}");
}
