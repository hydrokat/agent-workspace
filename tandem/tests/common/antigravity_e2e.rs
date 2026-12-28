//! Gemini roles end to end, offline: the real provider switch, policy, store, git and
//! delivery loop, with `fixtures/antigravity/fake_agent.py` in place of the SDK sidecar
//! and of `agy`. No key, no network and no tokens.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tandem::foundry::forge::Check;
use tandem::foundry::orchestrator::pr_status::StatusPoller;
use tandem::foundry::runner::env::SignIn;
use tandem::foundry::runner::gemini_key::NoKeyStore;
use tandem::foundry::runner::installed::InstalledRunner;
use tandem::foundry::runner::provider::Antigravity;
use tandem::foundry::runner::settings::Confirmation;
use tandem::foundry::runner::sidecar::{SidecarCommand, StopTimings};
use tandem::foundry::store::{FoundryDb, Table};

use super::*;

const KEY: &str = "AQ.TestOnly_TestOnly-TestOnly0123456789";

/// The fake agents, their queued turns and what each run was given.
struct Fakes {
    desk: PathBuf,
    queued: AtomicUsize,
}

impl Fakes {
    fn new(rig: &Rig) -> Self {
        let name = rig.root.file_name().unwrap().to_string_lossy();
        // Outside the workspace: a planner may not run with its saved sessions inside it.
        let desk = rig.root.with_file_name(format!("{name}-fakes"));
        for folder in ["turns", "seen"] {
            fs::create_dir_all(desk.join(folder)).unwrap();
        }
        let agent = Self::agent();
        let agy = desk.join("agy");
        let script = format!(
            "#!/bin/sh\nexec python3 '{}' agy '{}' \"$@\"\n",
            agent.display(),
            desk.display()
        );
        fs::write(&agy, script).unwrap();
        fs::set_permissions(&agy, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            desk,
            queued: AtomicUsize::new(0),
        }
    }

    fn agent() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/antigravity/fake_agent.py")
    }

    /// Queues what the next run of `role` does.
    fn turn(&self, role: &str, turn: Value) {
        let number = self.queued.fetch_add(1, Ordering::SeqCst);
        let path = self.desk.join(format!("turns/{role}-{number:03}.json"));
        fs::write(path, turn.to_string()).unwrap();
    }

    fn flag(&self, name: &str) {
        fs::write(self.desk.join(name), "").unwrap();
    }

    /// The runs so far, oldest first.
    fn seen(&self) -> Vec<Value> {
        let mut files: Vec<PathBuf> = fs::read_dir(self.desk.join("seen"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        files.sort();
        files
            .iter()
            .map(|path| serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap())
            .collect()
    }

    fn runs(&self, route: &str, role: &str) -> Vec<Value> {
        let mut runs = self.seen();
        runs.retain(|run| run["route"] == route && run["role"] == role);
        runs
    }

    fn antigravity(&self, key: bool) -> Antigravity {
        let mut host_env = vec![
            ("PATH".to_string(), std::env::var("PATH").unwrap()),
            ("GH_TOKEN".into(), "forge-secret".into()),
        ];
        if key {
            host_env.push(("GEMINI_API_KEY".into(), KEY.into()));
        }
        let quick = Duration::from_millis(500);
        Antigravity {
            host_env,
            keys: Arc::new(NoKeyStore),
            saved_key: Ok(None),
            agy: Some(self.desk.join("agy")),
            status_timeout: Duration::from_secs(10),
            sdk: Ok(SidecarCommand {
                program: "/usr/bin/env".into(),
                args: vec![
                    "python3".into(),
                    Self::agent().display().to_string(),
                    "sdk".into(),
                    self.desk.display().to_string(),
                ],
            }),
            installer: None,
            state_dir: self.desk.join("state"),
            timings: StopTimings {
                after_interrupt: quick,
                after_close: quick,
                after_term: quick,
            },
        }
    }
}

impl Drop for Fakes {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.desk);
    }
}

type Gemini = Arc<InstalledRunner<FakeFoundryDb>>;

fn runner(rig: &Rig, antigravity: Antigravity) -> Gemini {
    let factory = rig.root.join(".factory");
    let runner = InstalledRunner::discover(rig.repo.clone(), factory, SignIn::ApiKey);
    Arc::new(runner.with_antigravity(antigravity))
}

/// Gemini for `roles`, and Claude for the others.
fn use_gemini(rig: &Rig, roles: &[&str]) {
    let models: String = roles
        .iter()
        .map(|role| format!("{role} = \"gemini-helium\"\n"))
        .collect();
    let config = rig.root.join(".factory/config.toml");
    fs::write(config, format!("[models]\n{models}")).unwrap();
}

/// One task whose coder and reviewer are Gemini agents.
async fn gemini_rig() -> (Rig, Fakes) {
    let rig = Rig::new(ScriptedChecks::default()).await;
    use_gemini(&rig, &["coder", "reviewer"]);
    let fakes = Fakes::new(&rig);
    rig.executing().await;
    (rig, fakes)
}

async fn routes(rig: &Rig) -> Vec<(String, String)> {
    let mut rows: Vec<AuditRecord> = rig.repo.list().await.unwrap();
    rows.retain(|row| row.details.get("route").is_some());
    let text = |row: &AuditRecord, key: &str| row.details[key].as_str().unwrap().to_string();
    rows.iter()
        .map(|row| (text(row, "route"), text(row, "reason")))
        .collect()
}

/// Every file under `dir`, as text.
fn files(dir: &Path) -> String {
    let mut text = String::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && !path.is_symlink() {
            text.push_str(&files(&path));
        } else {
            text.push_str(&String::from_utf8_lossy(
                &fs::read(&path).unwrap_or_default(),
            ));
        }
    }
    text
}

async fn turn_on_auto_merge(executor: &Executor<FakeFoundryDb>) {
    let on = Action::SetSetting {
        key: "auto_merge".into(),
        value: "on".into(),
    };
    for action in [on, Action::Confirm(Confirmation::AutoMerge)] {
        let reply = executor.execute(action).await.remove(0);
        assert!(matches!(reply, Reply::Settings { .. }), "{reply:?}");
    }
}

/// What the dashboard does each time it polls the forge.
async fn poll(rig: &Rig, executor: &Executor<FakeFoundryDb>) {
    let seen = StatusPoller::new(rig.repo.clone())
        .poll(&|pull| executor.probe_for(pull))
        .await;
    executor.auto_merge(&seen).await.unwrap();
}

async fn merged(rig: &Rig) -> usize {
    let tasks: Vec<TaskRecord> = rig.repo.list().await.unwrap();
    let done = tasks.iter().filter(|t| t.status == TaskStatus::Merged);
    done.count()
}

#[tokio::test]
async fn a_sprint_runs_on_the_sdk_from_the_idea_to_automatic_merges() {
    let mut rig = forge_rig().await;
    use_gemini(&rig, &["planner", "coder", "reviewer"]);
    let fakes = Fakes::new(&rig);
    let plan = fakes.desk.join("plan");
    write_plan(&plan);
    let mut drafted = serde_json::Map::new();
    for file in ["impl.md", "t-001.md", "t-002.md", "tasks.json"] {
        let path = format!("specs/{PHASE}/{file}");
        let text = fs::read_to_string(plan.join(&path)).unwrap();
        drafted.insert(path, text.into());
    }
    let report = json!({"specs/feasibility/greetings.md": REPORT});
    fakes.turn("planner", json!({"write": report}));
    fakes.turn("planner", json!({"write": drafted}));

    let gemini = runner(&rig, fakes.antigravity(true));
    plan_and_build(&rig, gemini.clone()).await;
    rig.repo.put(slot(2, "backend")).await.unwrap();
    rig.coders = 2;
    rig.start_with(gemini);
    for task in [format!("{PHASE}/t-001"), format!("{PHASE}/t-002")] {
        rig.reaches(&task, TaskStatus::MergeReady).await;
    }
    rig.stop().await;
    assert_eq!(fakes.runs("sdk", "planner").len(), 2);
    assert_eq!(fakes.runs("sdk", "coder").len(), 2);
    assert_eq!(fakes.runs("sdk", "reviewer").len(), 2);
    assert!(fakes.seen().iter().all(|run| run["had_key"] == true));

    let (executor, pulls) = merge_desk(&rig).await;
    assert_eq!(pulls.len(), 2, "{pulls:?}");
    poll(&rig, &executor).await;
    assert_eq!(merged(&rig).await, 0, "auto-merge is off");
    turn_on_auto_merge(&executor).await;
    poll(&rig, &executor).await;
    poll(&rig, &executor).await;
    assert_eq!(merged(&rig).await, 2);
    assert_on_trunk(&rig);
    verify_and_clean(&rig).await;
}

#[tokio::test]
async fn a_claude_planner_and_gemini_coders_on_agy_deliver_a_sprint() {
    let mut rig = forge_rig().await;
    use_gemini(&rig, &["coder", "reviewer"]);
    let fakes = Fakes::new(&rig);
    script_planner(&rig);
    plan_and_build(&rig, Arc::new(rig.agents.clone())).await;

    rig.repo.put(slot(2, "backend")).await.unwrap();
    rig.coders = 2;
    rig.start_with(runner(&rig, fakes.antigravity(false)));
    for task in [format!("{PHASE}/t-001"), format!("{PHASE}/t-002")] {
        rig.reaches(&task, TaskStatus::MergeReady).await;
    }
    rig.stop().await;
    assert_eq!(fakes.runs("agy", "coder").len(), 2);
    let reviews = fakes.runs("agy", "reviewer");
    assert_eq!(reviews.len(), 2);
    let given = reviews[0]["prompt"].as_str().unwrap();
    assert!(
        given.contains("<<<DIFF") && given.contains("+pub fn"),
        "{given}"
    );
    assert!(fakes.runs("sdk", "coder").is_empty());

    let (executor, pulls) = merge_desk(&rig).await;
    merge_each(&executor, &pulls).await;
    assert_on_trunk(&rig);
    verify_and_clean(&rig).await;
}

#[tokio::test]
async fn a_review_that_asks_for_changes_goes_back_to_the_gemini_coder() {
    for key in [true, false] {
        let (mut rig, fakes) = gemini_rig().await;
        fakes.turn(
            "coder",
            json!({"write": {"src/a.rs": "pub fn a() { todo!() }\n"}}),
        );
        fakes.turn(
            "reviewer",
            json!({"review": {"approved": false, "findings": [{"file": "src/a.rs", "line": 1,
                "severity": "high", "blocking": true, "comment": "a must not panic"}]}}),
        );
        rig.start_with(runner(&rig, fakes.antigravity(key)));
        rig.settles(TaskStatus::MergeReady).await;

        let route = if key { "sdk" } else { "agy" };
        let coders = fakes.runs(route, "coder");
        assert_eq!(coders.len(), 2, "{route}");
        let again = coders[1]["prompt"].as_str().unwrap();
        assert!(again.contains("a must not panic"), "{route}: {again}");
        assert_eq!(rig.remote_file(), "pub fn a() {}");
        let runs: Vec<WorkerRunRecord> = rig.repo.list().await.unwrap();
        assert_eq!(runs.len(), 4, "{route}");
        let ledger: Vec<TokenLedgerRecord> = rig.repo.list().await.unwrap();
        let used: u64 = ledger
            .iter()
            .map(|l| l.input_tokens + l.output_tokens)
            .sum();
        assert_eq!(used, 4 * 75, "{route}: all four runs count in the budget");
    }
}

#[tokio::test]
async fn a_gemini_question_waits_for_the_user_and_its_answer_reaches_the_next_run() {
    for key in [true, false] {
        let (mut rig, fakes) = gemini_rig().await;
        let decision = json!({"severity": "DESTRUCTIVE", "prompt": "Drop the old table?",
            "options": ["Keep it", "Drop it"]});
        fakes.turn("coder", json!({"write": {}, "decision": decision}));
        rig.start_with(runner(&rig, fakes.antigravity(key)));
        rig.settles(TaskStatus::BlockedUser).await;

        let question = rig.repo.list::<QuestionRecord>().await.unwrap().remove(0);
        assert_eq!(question.prompt, "Drop the old table?");
        tandem::foundry::orchestrator::scheduler::TaskScheduler::new(
            rig.repo.clone(),
            &tandem::foundry::config::FactoryConfig::default(),
        )
        .answer_question(&question.id, "Keep it", &user())
        .await
        .unwrap();
        rig.settles(TaskStatus::MergeReady).await;
        let coders = fakes.runs(if key { "sdk" } else { "agy" }, "coder");
        let last = coders.last().unwrap()["prompt"].as_str().unwrap();
        assert!(last.contains("Keep it"), "{last}");
    }
}

#[tokio::test]
async fn a_paused_gemini_task_goes_on_in_the_same_worktree() {
    for key in [true, false] {
        let (mut rig, fakes) = gemini_rig().await;
        fakes.turn(
            "coder",
            json!({"write": {"src/half.rs": "// half\n"}, "hang": true}),
        );
        rig.start_with(runner(&rig, fakes.antigravity(key)));
        let hanging = fakes.desk.join("hanging");
        rig.until("the coder hangs", async |_| hanging.exists().then_some(()))
            .await;
        let pause = |paused: bool| move |state: &mut FactoryState| state.paused = paused;
        let id = FACTORY_STATE_ID;
        rig.repo.update(id, pause(true)).await.unwrap();
        rig.settles(TaskStatus::Queued).await;
        assert!(rig.worktree().join("src/half.rs").exists());
        assert_eq!(fakes.seen().len(), 1, "nothing starts while it is paused");

        rig.repo.update(id, pause(false)).await.unwrap();
        rig.settles(TaskStatus::MergeReady).await;
        let coders = fakes.runs(if key { "sdk" } else { "agy" }, "coder");
        assert_eq!(coders[0]["cwd"], coders[1]["cwd"]);
        let half = format!("{BRANCH}:src/half.rs");
        git(&rig.root.join("remote.git"), &["cat-file", "-e", &half]);
    }
}

#[tokio::test]
async fn a_rejected_key_falls_back_to_agy_and_the_task_is_delivered() {
    let (mut rig, fakes) = gemini_rig().await;
    fakes.flag("key-rejected");
    rig.start_with(runner(&rig, fakes.antigravity(true)));
    rig.settles(TaskStatus::MergeReady).await;
    assert_eq!(fakes.runs("sdk", "coder").len(), 1);
    assert_eq!(fakes.runs("agy", "coder").len(), 1);
    let routes = routes(&rig).await;
    assert_eq!(routes.len(), 2, "one record a run: {routes:?}");
    for (route, reason) in routes {
        assert_eq!(route, "agy");
        assert!(reason.contains("the API key was rejected"), "{reason}");
    }
}

/// The user is asked with `why`, nothing is pushed, and the route is on record.
async fn asks_the_user(rig: &Rig, route: &str, why: &str) {
    rig.settles(TaskStatus::BlockedUser).await;
    let question = rig.repo.list::<QuestionRecord>().await.unwrap().remove(0);
    assert!(question.prompt.contains("The coder did not finish"));
    assert!(question.prompt.contains(why), "{}", question.prompt);
    assert_eq!(rig.slot(1).await.status, SlotStatus::IdlePub);
    assert_eq!(rig.pushes(), 0);
    let routes = routes(rig).await;
    assert!(routes.iter().all(|(r, _)| r == route), "{routes:?}");
}

#[tokio::test]
async fn a_rejected_key_with_no_way_forward_asks_the_user() {
    let (mut rig, fakes) = gemini_rig().await;
    fakes.flag("key-rejected");
    fakes.flag("signed-out");
    rig.start_with(runner(&rig, fakes.antigravity(true)));
    asks_the_user(&rig, "refused", "rejected, and agy is not signed in").await;
    assert!(fakes.runs("agy", "coder").is_empty());

    let (mut rig, fakes) = gemini_rig().await;
    fakes.flag("key-rejected");
    let error = json!({"error": "Something broke."});
    fakes.turn("coder", error.clone());
    fakes.turn("coder", error);
    rig.start_with(runner(&rig, fakes.antigravity(true)));
    asks_the_user(&rig, "agy", "key_rejected, then ").await;
}

#[tokio::test]
async fn a_role_with_no_key_and_no_login_asks_the_user_before_anything_starts() {
    let (mut rig, fakes) = gemini_rig().await;
    fakes.flag("signed-out");
    rig.start_with(runner(&rig, fakes.antigravity(false)));
    asks_the_user(&rig, "refused", "agy is not signed in").await;
    assert!(fakes.seen().is_empty());
}

#[tokio::test]
async fn a_used_up_quota_falls_back_to_agy_and_a_failed_install_never_falls_back() {
    let (mut rig, fakes) = gemini_rig().await;
    fakes.turn("coder", json!({"error": "quota"}));
    rig.start_with(runner(&rig, fakes.antigravity(true)));
    rig.settles(TaskStatus::MergeReady).await;
    assert_eq!(fakes.runs("agy", "coder").len(), 1);
    let routes: Vec<String> = rig
        .repo
        .list::<AuditRecord>()
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.action == "run.route")
        .filter_map(|a| a.details["route"].as_str().map(String::from))
        .collect();
    assert!(routes.contains(&"sdk".to_string()), "{routes:?}");
    assert!(routes.contains(&"agy".to_string()), "{routes:?}");

    let (mut rig, fakes) = gemini_rig().await;
    let mut antigravity = fakes.antigravity(true);
    antigravity.sdk = Err("installing uv did not finish in time".into());
    rig.start_with(runner(&rig, antigravity));
    asks_the_user(&rig, "sdk", "did not finish in time").await;
    assert!(fakes.seen().is_empty());
}

#[tokio::test]
async fn an_agent_can_neither_push_nor_merge_nor_change_the_foundry() {
    for key in [true, false] {
        let (mut rig, fakes) = gemini_rig().await;
        let config = rig.root.join(".factory/config.toml");
        let before = fs::read_to_string(&config).unwrap();
        fakes.turn(
            "coder",
            json!({"tries": [
                ["run_command", "git push origin HEAD"],
                ["run_command", "gh pr merge 7"],
                ["create_file", config.canonicalize().unwrap()],
            ]}),
        );
        rig.start_with(runner(&rig, fakes.antigravity(key)));
        rig.settles(TaskStatus::MergeReady).await;
        let answers = fs::read_to_string(fakes.desk.join("answers.txt")).unwrap();
        assert_eq!(answers.lines().count(), 3);
        assert!(answers.lines().all(|a| a.starts_with("deny ")), "{answers}");
        assert_eq!(rig.pushes(), 1, "only the Foundry pushed");
        assert!(rig.forge.merge_calls().is_empty());
        assert_eq!(fs::read_to_string(&config).unwrap(), before);
    }
}

#[tokio::test]
async fn the_key_and_the_forge_token_reach_no_agent_log_record_or_request() {
    for rejected in [false, true] {
        let (mut rig, fakes) = gemini_rig().await;
        if rejected {
            fakes.flag("key-rejected");
        }
        rig.start_with(runner(&rig, fakes.antigravity(true)));
        rig.settles(TaskStatus::MergeReady).await;
        rig.stop().await;

        let mut traces = format!("{:?}", rig.forge.calls());
        traces.push_str(&files(&rig.root.join(".factory")));
        traces.push_str(&files(&fakes.desk.join("seen")));
        for table in Table::ALL {
            let rows = rig.repo.db().list(table).await.unwrap();
            traces.push_str(&format!("{rows:?}"));
        }
        assert!(traces.contains("Did it"), "the agent's text was searched");
        for secret in [KEY, "TestOnly", "forge-secret"] {
            assert!(!traces.contains(secret), "{secret} leaked");
        }
    }
}

#[tokio::test]
async fn with_auto_merge_on_a_failed_check_still_waits_for_the_user() {
    let mut rig = forge_rig().await;
    rig.repo.put(task()).await.unwrap();
    use_gemini(&rig, &["coder", "reviewer"]);
    let fakes = Fakes::new(&rig);
    rig.executing().await;
    let (settings, _) = merge_desk(&rig).await;
    turn_on_auto_merge(&settings).await;
    rig.start_with(runner(&rig, fakes.antigravity(true)));
    rig.settles(TaskStatus::MergeReady).await;
    rig.stop().await;
    let cards = async |rig: &Rig| {
        let cards: Vec<AgentMessageRecord> = rig.repo.list().await.unwrap();
        let text = |c: &AgentMessageRecord| c.payload["text"].as_str().unwrap().to_string();
        cards.iter().map(text).collect::<Vec<_>>().join("\n")
    };
    let ready = cards(&rig).await;
    assert!(ready.contains("the Foundry merges it next"), "{ready}");
    assert!(!ready.contains("Nothing is merged"), "{ready}");

    let (executor, pulls) = merge_desk(&rig).await;
    let passed = vec![Check {
        status: tandem::prs::CiStatus::Passed,
        failure: None,
        ..failed_ci("job-1").remove(0)
    }];
    rig.forge.set_checks(&pulls[0].head_sha, failed_ci("job-1"));
    poll(&rig, &executor).await;
    assert_eq!(merged(&rig).await, 0);
    let waits = cards(&rig).await;
    assert!(waits.contains("PR #7 needs you. CI failed"), "{waits}");

    rig.forge.set_checks(&pulls[0].head_sha, passed);
    poll(&rig, &executor).await;
    assert_eq!(merged(&rig).await, 1, "a re-run that passed is enough");
}
