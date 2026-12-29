use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tandem::foundry::config::FactoryConfig;

use tandem::foundry::orchestrator::kb_resolver::{
    KbOutcome, KbQuestion, KbResolver, MAX_KB_FILE_BYTES, MAX_KB_FILES, Routed, Settled,
};
use tandem::foundry::orchestrator::scheduler::TaskScheduler;
use tandem::foundry::store::models::*;
use tandem::foundry::store::repo::Repo;
use tandem::foundry::store::sync::MarkdownSync;
use tandem::foundry::store::{FakeFoundryDb, bootstrap};

const POLICY: &str = "# Logging\n\n- Logs must never contain access tokens or passwords.\n- Rotate log files at 8 MiB.\n";

struct Fixture {
    root: PathBuf,
    now: Arc<Mutex<f64>>,
    repo: Repo<FakeFoundryDb>,
    resolver: KbResolver<FakeFoundryDb>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("foundry-kb-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("knowledgebase")).unwrap();
        let now = Arc::new(Mutex::new(10_000.0));
        let clock = now.clone();
        let repo = Repo::new(Arc::new(FakeFoundryDb::new()))
            .with_clock(Arc::new(move || *clock.lock().unwrap()));
        let sync = Arc::new(MarkdownSync::new(repo.clone(), &root));
        let resolver = KbResolver::new(repo.clone(), sync, root.clone());
        Self {
            root,
            now,
            repo,
            resolver,
        }
    }

    fn write(&self, rel: &str, text: &str) -> &Self {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        self
    }

    fn advance(&self, seconds: f64) {
        *self.now.lock().unwrap() += seconds;
    }

    async fn ask(&self, prompt: &str) -> KbOutcome {
        self.resolver
            .resolve(&KbQuestion {
                kind: QuestionKind::Decision,
                prompt: prompt.to_string(),
            })
            .await
            .unwrap()
    }
}

fn answered(outcome: &KbOutcome) -> (&str, &[String], bool) {
    match outcome {
        KbOutcome::AnsweredFromKb {
            answer,
            cited_paths,
            cache_hit,
        } => (answer, cited_paths, *cache_hit),
        other => panic!("expected an answer, got {other:?}"),
    }
}

fn escalated(outcome: &KbOutcome) -> (&[String], &str, bool) {
    match outcome {
        KbOutcome::EscalateToUser {
            kb_checked_paths,
            vagueness_reason,
            cache_hit,
        } => (kb_checked_paths, vagueness_reason, *cache_hit),
        other => panic!("expected an escalation, got {other:?}"),
    }
}

#[tokio::test]
async fn a_clear_rule_is_answered_with_its_source() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);

    let outcome = fx.ask("Can logs contain access tokens?").await;

    let (answer, cited, cache_hit) = answered(&outcome);
    assert!(answer.contains("never contain access tokens"), "{answer}");
    assert_eq!(cited, ["knowledgebase/logging.md:3"]);
    assert!(!cache_hit);
}

#[tokio::test]
async fn the_docs_folder_is_searched_too() {
    let fx = Fixture::new();
    fx.write(
        "docs/deploy.md",
        "# Deploy\n\n- Always run the smoke test after deploying to staging.\n",
    );

    let outcome = fx
        .ask("Should we run the smoke test after deploying to staging?")
        .await;

    assert_eq!(answered(&outcome).1, ["docs/deploy.md:3"]);
}

#[tokio::test]
async fn kb_cache_hits_within_1h_and_expires_after_3600s() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);
    let first = fx.ask("Can logs contain access tokens?").await;
    assert!(!answered(&first).2);
    assert_eq!(fx.resolver.scans(), 1);

    fx.advance(3599.0);
    let hit = fx.ask("  CAN logs contain ACCESS tokens?  ").await;
    assert!(answered(&hit).2, "a normalised repeat hits the cache");
    assert_eq!(answered(&hit).0, answered(&first).0);
    assert_eq!(fx.resolver.scans(), 1);

    fx.advance(1.0);
    let expired = fx.ask("Can logs contain access tokens?").await;
    assert!(!answered(&expired).2);
    assert_eq!(fx.resolver.scans(), 2);

    fx.advance(10.0);
    assert!(answered(&fx.ask("Can logs contain access tokens?").await).2);
    assert_eq!(fx.resolver.scans(), 2);
}

#[tokio::test]
async fn editing_the_knowledgebase_invalidates_the_cache() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);
    fx.ask("Can logs contain access tokens?").await;

    fx.write(
        "knowledgebase/logging.md",
        "# Logging\n\n- Logs may contain access tokens when the user opts in.\n",
    );
    let outcome = fx.ask("Can logs contain access tokens?").await;

    assert!(!answered(&outcome).2);
    assert!(answered(&outcome).0.contains("opts in"));
    assert_eq!(fx.resolver.scans(), 2);
}

#[tokio::test]
async fn conflicting_guidance_goes_to_the_user_with_the_files_that_were_checked() {
    let fx = Fixture::new();
    fx.write(
        "knowledgebase/a.md",
        "# A\n\n- Always cache build artifacts between runs.\n",
    );
    fx.write(
        "knowledgebase/b.md",
        "# B\n\n- Never cache build artifacts between runs.\n",
    );

    let outcome = fx
        .ask("Should we cache build artifacts between runs?")
        .await;

    let (checked, reason, cache_hit) = escalated(&outcome);
    assert!(reason.contains("conflict"), "{reason}");
    assert!(checked.iter().any(|p| p.starts_with("knowledgebase/a.md")));
    assert!(checked.iter().any(|p| p.starts_with("knowledgebase/b.md")));
    assert!(!cache_hit);

    let again = fx
        .ask("Should we cache build artifacts between runs?")
        .await;
    let (checked_again, reason_again, cache_hit_again) = escalated(&again);
    assert!(cache_hit_again);
    assert_eq!(reason_again, reason);
    assert_eq!(checked_again, checked);
    assert_eq!(fx.resolver.scans(), 1);
}

#[tokio::test]
async fn two_different_passages_for_one_question_are_ambiguous() {
    let fx = Fixture::new();
    fx.write(
        "knowledgebase/a.md",
        "- Use rustfmt defaults for formatting rust code.\n",
    );
    fx.write(
        "knowledgebase/b.md",
        "- Use two space indentation for formatting rust code.\n",
    );

    let outcome = fx.ask("How should we use formatting for rust code?").await;

    assert!(
        escalated(&outcome).1.contains("more than one"),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_weak_match_is_vague() {
    let fx = Fixture::new();
    fx.write(
        "knowledgebase/ops.md",
        "- Always back up the database before migrations.\n",
    );

    let outcome = fx
        .ask("Which retention period applies to database backups for the migration archive?")
        .await;

    let (_, reason, _) = escalated(&outcome);
    assert!(reason.contains("weak"), "{reason}");
}

#[tokio::test]
async fn a_passage_with_no_rule_is_not_an_answer() {
    let fx = Fixture::new();
    fx.write(
        "knowledgebase/notes.md",
        "The cache invalidation strategy was discussed in the retro.\n",
    );

    let outcome = fx.ask("What is the cache invalidation strategy?").await;

    assert!(escalated(&outcome).1.contains("no rule"), "{outcome:?}");
}

#[tokio::test]
async fn nothing_in_the_knowledgebase_goes_to_the_user() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);

    let outcome = fx.ask("Which payment provider do we integrate with?").await;

    let (checked, reason, cache_hit) = escalated(&outcome);
    assert!(reason.contains("no guidance"), "{reason}");
    assert!(!checked.is_empty());
    assert!(!cache_hit);
    assert!(escalated(&fx.ask("Which payment provider do we integrate with?").await).2);
}

#[tokio::test]
async fn an_empty_question_has_nothing_to_search_for() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);

    let outcome = fx.ask("?? !!").await;

    assert!(
        escalated(&outcome).1.contains("no searchable"),
        "{outcome:?}"
    );
    assert_eq!(fx.resolver.scans(), 0);
}

#[tokio::test]
async fn kb_resolver_never_bypasses_user_only_gates_or_ci_runner_alerts() {
    let fx = Fixture::new();
    fx.write(
        "knowledgebase/gates.md",
        "# Gates\n\n- Always approve the build when the plan is ready.\n- Always force merge the pull request when checks are green.\n- The runner is always restarted when the runner is offline.\n",
    );
    for prompt in [
        "Should I approve /build now that the plan is ready?",
        "Is it fine to run /hotfix without asking?",
        "Can we use /plan to approve the plan ourselves?",
        "Should we force merge the pull request when checks are green?",
        "Can I force-merge pull request 7?",
        "May I authorize the release?",
        "Can the gate be waived for this sprint?",
    ] {
        let outcome = fx.ask(prompt).await;
        let (checked, reason, cache_hit) = escalated(&outcome);
        assert!(reason.contains("user-only"), "{prompt}: {reason}");
        assert!(checked.is_empty() && !cache_hit, "{prompt}");
    }
    let runner = fx
        .resolver
        .resolve(&KbQuestion {
            kind: QuestionKind::CiRunnerIssue,
            prompt: "The runner is offline, should it be restarted?".into(),
        })
        .await
        .unwrap();
    assert!(escalated(&runner).1.contains("runner"), "{runner:?}");
    assert_eq!(fx.resolver.scans(), 0);
    let cached: Vec<KbQueryCacheRecord> = fx.repo.list().await.unwrap();
    assert!(cached.is_empty());
}

#[tokio::test]
async fn a_cached_answer_cannot_resolve_a_user_only_question_later() {
    let fx = Fixture::new();
    fx.write(
        "knowledgebase/gates.md",
        "- Always approve the build when the plan is ready.\n",
    );
    fx.ask("Is the plan ready for the build?").await;

    let outcome = fx
        .ask("Should I approve the build when the plan is ready?")
        .await;

    assert!(escalated(&outcome).1.contains("user-only"));
}

#[tokio::test]
async fn kb_scanner_rejects_symlinks_and_outside_roots() {
    let fx = Fixture::new();
    let outside = fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("secret.md"),
        "- Always publish the signing key in the changelog.\n",
    )
    .unwrap();
    symlink(
        outside.join("secret.md"),
        fx.root.join("knowledgebase/linked.md"),
    )
    .unwrap();
    symlink(&outside, fx.root.join("knowledgebase/linked-dir")).unwrap();

    let found = fx
        .resolver
        .scan("Should we publish the signing key in the changelog?")
        .unwrap();

    assert_eq!(found.files_scanned, 0);
    assert!(found.cited_paths.is_empty());

    fs::remove_dir_all(fx.root.join("knowledgebase")).unwrap();
    symlink(&outside, fx.root.join("knowledgebase")).unwrap();
    let found = fx
        .resolver
        .scan("Should we publish the signing key in the changelog?")
        .unwrap();
    assert_eq!(found.files_scanned, 0);
}

#[tokio::test]
async fn kb_scanner_caps_file_size_and_count() {
    let fx = Fixture::new();
    let huge = format!(
        "- Always rotate the zebra keys.\n{}",
        "x".repeat(MAX_KB_FILE_BYTES as usize)
    );
    fx.write("knowledgebase/huge.md", &huge);
    for n in 0..(MAX_KB_FILES + 50) {
        fx.write(
            &format!("knowledgebase/many/f{n:04}.md"),
            &format!("# File {n}\n\n- Filler line {n}.\n"),
        );
    }
    fx.write(
        "knowledgebase/zzz-late.md",
        "- Always rotate the quokka keys.\n",
    );

    let zebra = fx
        .resolver
        .scan("Should we rotate the zebra keys?")
        .unwrap();
    assert!(zebra.cited_paths.is_empty(), "an oversized file is skipped");
    assert_eq!(zebra.files_scanned, MAX_KB_FILES);

    let quokka = fx
        .resolver
        .scan("Should we rotate the quokka keys?")
        .unwrap();
    assert!(
        quokka.cited_paths.is_empty(),
        "files past the cap are not read"
    );
}

#[tokio::test]
async fn kb_query_cache_redacts_secrets_before_storing() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

    fx.ask(&format!("Can logs contain access tokens like {secret}?"))
        .await;

    let cached: Vec<KbQueryCacheRecord> = fx.repo.list().await.unwrap();
    assert_eq!(cached.len(), 1);
    assert!(
        !cached[0].query_text.contains(secret),
        "{}",
        cached[0].query_text
    );
    assert!(!format!("{:?}", cached[0]).contains(secret));
    assert!(!cached[0].query_hash.is_empty());
}

fn slot(index: u32, task: &str) -> AgentSlot {
    AgentSlot {
        role: None,
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: "D".into(),
        dwarf_role: "Mason".into(),
        tech_role: "backend".into(),
        status: SlotStatus::Working,
        current_task: Some(task.to_string()),
        pid: None,
        heartbeat_at: None,
        room: "forge".into(),
        pos_x: 0,
        pos_y: 0,
        activity: "coding".into(),
        mood: "ok".into(),
        last_task: None,
        prs_merged: 0,
        repo_id: None,
        cli: None,
        model: None,
        tools: Vec::new(),
        bubble: None,
        convo_log: Vec::new(),
        idle_since: None,
        despawned_at: None,
    }
}

async fn running(fx: &Fixture) -> TaskScheduler<FakeFoundryDb> {
    bootstrap::ensure_factory_layout(&fx.root).unwrap();
    fx.repo
        .put(TaskRecord {
            id: "p-001-demo/t-001".into(),
            spec: Some("p-001-demo".into()),
            sprint: Some("s-001-demo".into()),
            code: "t-001".into(),
            title: "One".into(),
            file_path: None,
            content_hash: None,
            owned_paths: vec![],
            depends_on: vec![],
            verify_cmd: None,
            status: TaskStatus::Coding,
            objectives_done: 0,
            objectives_total: 0,
            progress_pct: 0.0,
            worktree_path: None,
            branch_name: None,
            retry_count: 0,
            review_rounds: 0,
            repo_id: None,
            room_id: None,
            assignee: None,
        })
        .await
        .unwrap();
    fx.repo.put(slot(1, "p-001-demo/t-001")).await.unwrap();
    TaskScheduler::new(fx.repo.clone(), &FactoryConfig::default())
}

#[tokio::test]
async fn an_answered_question_goes_back_to_the_agent_and_the_user_is_not_asked() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);
    let scheduler = running(&fx).await;

    let routed = fx
        .resolver
        .route(
            &scheduler,
            "p-001-demo/t-001",
            QuestionKind::Decision,
            "Can logs contain access tokens?",
            vec![],
        )
        .await
        .unwrap();

    assert!(matches!(routed, Routed::Answered { .. }));
    let inbox = fx.repo.unread_messages(1).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].kind, MessageKind::StatusNote);
    assert_eq!(inbox[0].from_slot, Some(0));
    assert_eq!(inbox[0].task.as_deref(), Some("p-001-demo/t-001"));
    assert_eq!(
        inbox[0].payload["kb_answer"]["cited_paths"][0],
        "knowledgebase/logging.md:3"
    );
    let task: TaskRecord = fx.repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Coding);
    let questions: Vec<QuestionRecord> = fx.repo.list().await.unwrap();
    assert!(questions.is_empty());
    let slot: AgentSlot = fx.repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!(slot.status, SlotStatus::Working);
}

#[tokio::test]
async fn an_unanswered_question_blocks_only_that_task_and_records_what_was_checked() {
    let fx = Fixture::new();
    fx.write(
        "knowledgebase/a.md",
        "- Always cache build artifacts between runs.\n",
    );
    fx.write(
        "knowledgebase/b.md",
        "- Never cache build artifacts between runs.\n",
    );
    let scheduler = running(&fx).await;

    let routed = fx
        .resolver
        .route(
            &scheduler,
            "p-001-demo/t-001",
            QuestionKind::ReviewAmbiguity,
            "Should we cache build artifacts between runs?",
            vec!["yes".into(), "no".into()],
        )
        .await
        .unwrap();

    let Routed::Escalated { question_id } = routed else {
        panic!("expected an escalation");
    };
    let question: QuestionRecord = fx.repo.get(&question_id).await.unwrap().unwrap();
    assert_eq!(question.status, QuestionStatus::Pending);
    assert_eq!(question.kind, QuestionKind::ReviewAmbiguity);
    assert_eq!(question.options, ["yes", "no"]);
    assert!(question.kb_checked_paths.len() >= 2);
    assert!(
        question
            .kb_vagueness_reason
            .as_deref()
            .is_some_and(|r| r.contains("conflict"))
    );
    let task: TaskRecord = fx.repo.get("p-001-demo/t-001").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::BlockedUser);
    let slot: AgentSlot = fx.repo.get("slot-1").await.unwrap().unwrap();
    assert_eq!(slot.status, SlotStatus::IdlePub);
    assert!(fx.repo.unread_messages(1).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_question_for_a_task_that_is_not_running_is_refused() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);
    let scheduler = TaskScheduler::new(fx.repo.clone(), &FactoryConfig::default());

    let result = fx
        .resolver
        .route(
            &scheduler,
            "p-001-demo/t-404",
            QuestionKind::Decision,
            "Can logs contain access tokens?",
            vec![],
        )
        .await;

    assert!(result.is_err());
    assert_eq!(fx.resolver.scans(), 0);
}

#[tokio::test]
async fn the_roots_are_read_only() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);
    let before = fs::read(fx.root.join("knowledgebase/logging.md")).unwrap();
    fx.ask("Can logs contain access tokens?").await;
    assert_eq!(
        fs::read(fx.root.join("knowledgebase/logging.md")).unwrap(),
        before
    );
    let entries: Vec<_> = fs::read_dir(fx.root.join("knowledgebase"))
        .unwrap()
        .collect();
    assert_eq!(entries.len(), 1);
}

const TASK: &str = "p-001-demo/t-001";

/// A decision the task's coder raised: the task waits and its slot is free, as
/// the worker runner leaves them.
async fn decided(
    fx: &Fixture,
    severity: QuestionSeverity,
    prompt: &str,
) -> TaskScheduler<FakeFoundryDb> {
    let scheduler = running(fx).await;
    fx.repo
        .update::<TaskRecord>(TASK, |t| t.status = TaskStatus::BlockedUser)
        .await
        .unwrap();
    fx.repo
        .update::<AgentSlot>("slot-1", |s| {
            s.current_task = None;
            s.status = SlotStatus::IdlePub;
        })
        .await
        .unwrap();
    fx.repo
        .put(QuestionRecord {
            id: "question-run-1".into(),
            sprint: Some("s-001-demo".into()),
            task: Some(TASK.into()),
            kind: QuestionKind::Decision,
            prompt: prompt.into(),
            options: vec!["Keep them".into(), "Drop them".into()],
            answer: None,
            kb_checked_paths: Vec::new(),
            kb_vagueness_reason: None,
            status: QuestionStatus::Pending,
            actor: Actor {
                kind: ActorKind::Agent,
                id: "slot-1".into(),
            },
            severity: Some(severity),
            progress_pct: 0,
            resolved_at: None,
            repo_id: None,
            room_id: None,
            priority: None,
        })
        .await
        .unwrap();
    scheduler
}

async fn question(fx: &Fixture) -> QuestionRecord {
    fx.repo.get("question-run-1").await.unwrap().unwrap()
}

async fn task_status(fx: &Fixture) -> TaskStatus {
    fx.repo
        .get::<TaskRecord>(TASK)
        .await
        .unwrap()
        .unwrap()
        .status
}

async fn actions(fx: &Fixture) -> Vec<String> {
    let rows: Vec<AuditRecord> = fx.repo.list().await.unwrap();
    rows.into_iter().map(|a| a.action).collect()
}

#[tokio::test]
async fn a_destructive_or_critical_decision_never_goes_to_the_knowledgebase() {
    for severity in [QuestionSeverity::Destructive, QuestionSeverity::Critical] {
        let fx = Fixture::new();
        fx.write("knowledgebase/logging.md", POLICY);
        decided(&fx, severity, "Can logs contain access tokens?").await;

        let settled = fx.resolver.settle("question-run-1").await.unwrap();

        assert_eq!(settled, Settled::ToUser, "{severity:?}");
        assert_eq!(fx.resolver.scans(), 0, "the knowledgebase is not read");
        let question = question(&fx).await;
        assert_eq!(question.status, QuestionStatus::Pending);
        assert_eq!(question.answer, None);
        assert_eq!(task_status(&fx).await, TaskStatus::BlockedUser);
        assert!(
            fx.repo
                .list::<KbQueryCacheRecord>()
                .await
                .unwrap()
                .is_empty()
        );
        assert!(actions(&fx).await.contains(&"question.to_user".to_string()));
    }
}

#[tokio::test]
async fn an_ambiguity_the_knowledgebase_settles_requeues_the_task_with_the_answer() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);
    let scheduler = decided(
        &fx,
        QuestionSeverity::Escalated,
        "Can logs contain access tokens?",
    )
    .await;

    let settled = fx.resolver.settle("question-run-1").await.unwrap();

    let Settled::Answered { answer } = settled else {
        panic!("expected an answer: {settled:?}")
    };
    assert!(answer.contains("never contain access tokens"), "{answer}");
    let question = question(&fx).await;
    assert_eq!(question.status, QuestionStatus::Answered);
    assert_eq!(question.actor.kind, ActorKind::System);
    assert_eq!(question.kb_checked_paths, ["knowledgebase/logging.md:3"]);
    assert_eq!(task_status(&fx).await, TaskStatus::Queued);
    let answers = scheduler.answers_for(TASK).await.unwrap();
    assert_eq!(answers.len(), 1);
    assert!(answers[0].1.contains("never contain access tokens"));
    assert_eq!(
        fx.repo.list::<KbQueryCacheRecord>().await.unwrap().len(),
        1,
        "the lookup is cached"
    );
    assert!(
        actions(&fx)
            .await
            .contains(&"question.kb_answered".to_string())
    );
}

#[tokio::test]
async fn an_ambiguity_the_knowledgebase_cannot_settle_waits_for_the_user() {
    let fx = Fixture::new();
    fx.write("knowledgebase/logging.md", POLICY);
    decided(
        &fx,
        QuestionSeverity::Escalated,
        "Which colour should the dashboard use?",
    )
    .await;

    assert_eq!(
        fx.resolver.settle("question-run-1").await.unwrap(),
        Settled::ToUser
    );
    let question = question(&fx).await;
    assert_eq!(question.status, QuestionStatus::Pending);
    assert!(question.kb_vagueness_reason.is_some());
    assert_eq!(task_status(&fx).await, TaskStatus::BlockedUser);
}

#[tokio::test]
async fn an_agent_cannot_answer_or_dismiss_a_question() {
    let fx = Fixture::new();
    let scheduler = decided(&fx, QuestionSeverity::Destructive, "Drop the users table?").await;
    let agent = Actor {
        kind: ActorKind::Agent,
        id: "slot-1".into(),
    };
    assert!(
        scheduler
            .answer_question("question-run-1", "Drop them", &agent)
            .await
            .is_err()
    );
    assert!(
        scheduler
            .dismiss_question("question-run-1", &agent)
            .await
            .is_err()
    );
    assert_eq!(question(&fx).await.status, QuestionStatus::Pending);
    assert_eq!(task_status(&fx).await, TaskStatus::BlockedUser);
}

#[tokio::test]
async fn the_users_answer_requeues_the_task_and_a_dismissal_fails_it() {
    let fx = Fixture::new();
    let scheduler = decided(&fx, QuestionSeverity::Destructive, "Drop the users table?").await;
    let user = Actor {
        kind: ActorKind::User,
        id: "me".into(),
    };
    scheduler
        .answer_question("question-run-1", "Keep them", &user)
        .await
        .unwrap();
    assert_eq!(task_status(&fx).await, TaskStatus::Queued);
    assert_eq!(
        scheduler.answers_for(TASK).await.unwrap(),
        [("Drop the users table?".to_string(), "Keep them".to_string())]
    );

    let fx = Fixture::new();
    let scheduler = decided(&fx, QuestionSeverity::Destructive, "Drop the users table?").await;
    scheduler
        .dismiss_question("question-run-1", &user)
        .await
        .unwrap();
    assert_eq!(question(&fx).await.status, QuestionStatus::Dismissed);
    assert_eq!(task_status(&fx).await, TaskStatus::Failed);
    assert!(
        actions(&fx)
            .await
            .contains(&"question.dismissed".to_string())
    );
    assert!(
        scheduler
            .dismiss_question("question-run-1", &user)
            .await
            .is_err(),
        "a settled question cannot be dismissed again"
    );
}

#[tokio::test]
async fn store_backed_resolver_answers_rules_and_escalates_conflicts_and_approvals() {
    use tandem::foundry::store::documents::DocumentStore;
    use tandem::knowledge::notes::add_note;

    let fx = Fixture::new();
    let store = DocumentStore::new(fx.repo.clone());
    let actor = Actor {
        kind: ActorKind::User,
        id: "alice".to_string(),
    };
    add_note(
        &store,
        &fx.repo,
        "security",
        "logging",
        "Logging Policy",
        Some("# Logging Policy\n\n- Never write access tokens to application logs.\n"),
        actor.clone(),
    )
    .await
    .unwrap();

    let answered = fx
        .resolver
        .resolve_with_store(&KbQuestion {
            kind: QuestionKind::Decision,
            prompt: "Should application logs contain access tokens?".to_string(),
        })
        .await
        .unwrap();
    match answered {
        KbOutcome::AnsweredFromKb { cited_paths, .. } => {
            assert!(
                cited_paths
                    .iter()
                    .any(|p| p.starts_with("knowledgebase/security/logging.md:")),
                "{cited_paths:?}"
            );
        }
        other => panic!("expected AnsweredFromKb, got {other:?}"),
    }

    let approval = fx
        .resolver
        .resolve_with_store(&KbQuestion {
            kind: QuestionKind::Decision,
            prompt: "Please approve writing access tokens to application logs.".to_string(),
        })
        .await
        .unwrap();
    assert!(matches!(approval, KbOutcome::EscalateToUser { .. }));

    add_note(
        &store,
        &fx.repo,
        "guidelines",
        "logging-override",
        "Logging Override",
        Some("# Logging Override\n\n- Always write access tokens to application logs.\n"),
        actor,
    )
    .await
    .unwrap();
    let conflict = fx
        .resolver
        .resolve_with_store(&KbQuestion {
            kind: QuestionKind::Decision,
            prompt: "Should application logs contain access tokens?".to_string(),
        })
        .await
        .unwrap();
    assert!(
        matches!(conflict, KbOutcome::EscalateToUser { .. }),
        "expected conflicting notes to escalate, got {conflict:?}"
    );
}
