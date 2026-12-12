mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TempDir;
use common::factory_fixture::{orch_actor, user_actor};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};
use tandem::factory::model::{Actor, ActorKind};
use tandem::factory::sdk::auth::SecretLookup;
use tandem::factory::sdk::chat::{Chat, ChatConfig, ChatError, orchestrator_dir};
use tandem::factory::sdk::control::{self, ControlCommand};
use tandem::factory::sdk::fake::{FakeLog, FakeSession};
use tandem::factory::sdk::permission::{Decision, Intake, PermissionBroker, PermissionError};
use tandem::factory::sdk::status::{AgentState, read_status};
use tandem::factory::sdk::{AgentEvent, PermissionPolicy, PermissionReply};
use tandem::factory::store::FactoryStore;
use tandem::orchestrator_chat::ChatApp;
use tandem::orchestrator_chat::app::Focus;

struct NoKeys;

impl SecretLookup for NoKeys {
    fn env(&self, _: &str) -> Option<String> {
        None
    }
    fn tmux_global_env(&self, _: &str) -> Option<String> {
        None
    }
    fn keychain(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

struct Fixture {
    _tmp: TempDir,
    ws: PathBuf,
    store: FactoryStore,
    idea: String,
}

fn fixture() -> Fixture {
    let tmp = TempDir::new();
    let ws = tmp.path().canonicalize().unwrap();
    let store = FactoryStore::new(&ws);
    store.ensure().unwrap();
    let idea = store
        .create_idea("Bulk export", "csv", "user", &user_actor())
        .unwrap()
        .id;
    Fixture {
        _tmp: tmp,
        ws,
        store,
        idea,
    }
}

fn config(f: &Fixture) -> ChatConfig {
    ChatConfig {
        workspace: f.ws.clone(),
        idea_id: f.idea.clone(),
        model: "claude-opus-4-6".to_string(),
        resume: None,
        cli_path: None,
        coord_session: Some("planner-1".to_string()),
        coord_dir: Some(f.ws.join("coord")),
        refusal: None,
    }
}

fn open(f: &Fixture, steps: Vec<AgentEvent>) -> (Chat, Arc<Mutex<FakeLog>>) {
    let session = FakeSession::new(steps).hold_open();
    let log = session.shared_log();
    let chat = Chat::open(
        &f.store,
        config(f),
        Box::new(session),
        &NoKeys,
        &BTreeMap::new(),
    )
    .unwrap();
    (chat, log)
}

fn pump(chat: &mut Chat) {
    for _ in 0..10 {
        chat.tick(Duration::from_millis(1));
    }
}

fn tui() -> Actor {
    Actor {
        kind: ActorKind::User,
        id: "tui:alice".to_string(),
    }
}

fn init() -> AgentEvent {
    AgentEvent::Init {
        session_id: "9a1d0000-0000-4000-8000-000000000001".to_string(),
        model: Some("claude-opus-4-6".to_string()),
        api_key_source: Some("none".to_string()),
        permission_mode: Some("auto".to_string()),
    }
}

fn result(cost: f64) -> AgentEvent {
    AgentEvent::Result {
        session_id: "9a1d0000-0000-4000-8000-000000000001".to_string(),
        subtype: "success".to_string(),
        is_error: false,
        num_turns: 1,
        cost_usd: Some(cost),
        input_tokens: Some(100),
        output_tokens: Some(20),
    }
}

fn ask(id: &str, tool: &str, input: Value) -> AgentEvent {
    AgentEvent::PermissionRequest {
        request_id: id.to_string(),
        tool: tool.to_string(),
        input,
    }
}

fn pending_id(chat: &Chat) -> String {
    chat.pending()
        .expect("a pending request")
        .request_id
        .clone()
}

fn events_text(f: &Fixture) -> String {
    std::fs::read_to_string(f.store.root.join("events.jsonl")).unwrap()
}

#[test]
fn multi_turn_fake_session_round_trip() {
    let f = fixture();
    let (mut chat, log) = open(
        &f,
        vec![
            init(),
            AgentEvent::AssistantText("Running feasibility".to_string()),
            result(0.10),
            init(),
            AgentEvent::AssistantText("Two directions".to_string()),
            result(0.25),
        ],
    );
    assert_eq!(chat.status().state, AgentState::Idle);
    assert!(log.lock().unwrap().prompts.is_empty());

    chat.submit("/idea add CSV export", &tui()).unwrap();
    assert_eq!(chat.status().state, AgentState::Running);
    pump(&mut chat);

    assert_eq!(chat.status().state, AgentState::Idle);
    assert_eq!(chat.status().turns, 2);
    assert_eq!(chat.status().cost_usd, Some(0.25));
    assert_eq!(chat.status().input_tokens, Some(200));
    assert_eq!(log.lock().unwrap().prompts, vec!["/idea add CSV export"]);
    let kinds: Vec<&str> = chat.entries().iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, vec!["user", "init", "assistant", "assistant"]);

    let dir = orchestrator_dir(&f.store, &f.idea);
    assert_eq!(read_status(&dir).unwrap().state, AgentState::Idle);
    assert!(!dir.join("result.json").exists());
    assert_eq!(
        events_text(&f).matches("\"orchestrator.session\"").count(),
        1
    );

    chat.stop(&tui());
    assert_eq!(chat.status().state, AgentState::Stopped);
    assert!(log.lock().unwrap().closed);
    assert!(matches!(chat.submit("late", &tui()), Err(ChatError::Ended)));

    let (reopened, _) = open(&f, vec![]);
    let texts: Vec<&str> = reopened
        .entries()
        .iter()
        .map(|e| e.detail.as_str())
        .collect();
    assert!(texts.contains(&"Two directions"), "{texts:?}");
    let seqs: Vec<u64> = reopened.entries().iter().map(|e| e.seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
}

#[test]
fn permission_modal_allow_once_always_deny() {
    let f = fixture();
    let bash = json!({"command": "touch a"});
    let (mut chat, log) = open(&f, vec![init(), ask("c1", "Bash", bash.clone())]);
    chat.submit("go", &tui()).unwrap();
    pump(&mut chat);
    assert_eq!(chat.status().state, AgentState::AwaitingInput);
    let view = read_status(&orchestrator_dir(&f.store, &f.idea))
        .unwrap()
        .pending_permission
        .unwrap();
    assert_eq!(
        (view.tool.as_str(), view.summary.as_str()),
        ("Bash", "touch a")
    );

    chat.decide(&pending_id(&chat), Decision::AllowOnce, &tui())
        .unwrap();
    assert_eq!(chat.status().state, AgentState::Running);
    assert_eq!(
        log.lock().unwrap().replies,
        vec![(
            "c1".to_string(),
            PermissionReply::Allow {
                input: bash.clone()
            }
        )]
    );

    let mut broker = PermissionBroker::new(&f.ws);
    let Intake::Ask(first) = broker.intake("c1", "Bash", bash.clone()) else {
        panic!("must ask")
    };
    broker
        .decide(&first.request_id, Decision::AllowAlways, &tui())
        .unwrap();
    assert!(matches!(
        broker.intake("c2", "Bash", bash),
        Intake::Allow {
            reason: "always",
            ..
        }
    ));
    let Intake::Ask(other) = broker.intake("c3", "Bash", json!({"command": "touch b"})) else {
        panic!("always is per command")
    };
    let (_, reply) = broker
        .decide(&other.request_id, Decision::Deny, &tui())
        .unwrap();
    assert!(matches!(reply, PermissionReply::Deny { .. }));
}

#[test]
fn agent_actor_cannot_decide_permission() {
    let f = fixture();
    let (mut chat, log) = open(
        &f,
        vec![init(), ask("c1", "Bash", json!({"command": "ls"}))],
    );
    chat.submit("go", &tui()).unwrap();
    pump(&mut chat);
    let id = pending_id(&chat);
    for actor in [orch_actor(), user_actor()] {
        assert!(matches!(
            chat.decide(&id, Decision::AllowOnce, &actor),
            Err(ChatError::Permission(PermissionError::NotAUser))
        ));
    }
    assert!(
        control::enqueue(
            &orchestrator_dir(&f.store, &f.idea),
            &ControlCommand::Permission {
                request_id: id,
                decision: Decision::AllowOnce,
                actor: "planner-1".to_string(),
            },
        )
        .is_err()
    );
    assert!(log.lock().unwrap().replies.is_empty());
}

#[test]
fn stale_or_unknown_request_id_rejected() {
    let f = fixture();
    let (mut chat, log) = open(
        &f,
        vec![init(), ask("c1", "Bash", json!({"command": "ls"}))],
    );
    chat.submit("go", &tui()).unwrap();
    pump(&mut chat);
    assert!(matches!(
        chat.decide(
            "3f1c0000-0000-4000-8000-000000000009",
            Decision::AllowOnce,
            &tui()
        ),
        Err(ChatError::Permission(PermissionError::UnknownRequest))
    ));
    let id = pending_id(&chat);
    chat.interrupt(&tui()).unwrap();
    assert!(chat.pending().is_none());
    assert!(chat.decide(&id, Decision::AllowOnce, &tui()).is_err());
    let replies = log.lock().unwrap().replies.clone();
    assert!(matches!(replies[..], [(_, PermissionReply::Deny { .. })]));
    assert_eq!(log.lock().unwrap().interrupts, 1);
}

#[test]
fn decision_replay_rejected() {
    let f = fixture();
    let (mut chat, log) = open(
        &f,
        vec![init(), ask("c1", "Bash", json!({"command": "ls"}))],
    );
    chat.submit("go", &tui()).unwrap();
    pump(&mut chat);
    let command = ControlCommand::Permission {
        request_id: pending_id(&chat),
        decision: Decision::AllowOnce,
        actor: "web:alice".to_string(),
    };
    let dir = orchestrator_dir(&f.store, &f.idea);
    control::enqueue(&dir, &command).unwrap();
    control::enqueue(&dir, &command).unwrap();
    pump(&mut chat);
    assert_eq!(log.lock().unwrap().replies.len(), 1);
    assert!(
        chat.entries()
            .iter()
            .any(|e| e.kind == "error" && e.detail.contains("no pending permission"))
    );
}

#[test]
fn inbox_messages_interrupt_and_stop_drive_the_chat() {
    let f = fixture();
    let (mut chat, log) = open(&f, vec![]);
    let dir = orchestrator_dir(&f.store, &f.idea);
    control::enqueue(
        &dir,
        &ControlCommand::Message {
            text: "from the web".to_string(),
        },
    )
    .unwrap();
    pump(&mut chat);
    control::enqueue(&dir, &ControlCommand::Interrupt).unwrap();
    pump(&mut chat);
    assert_eq!(chat.status().state, AgentState::Interrupted);
    control::enqueue(&dir, &ControlCommand::Stop).unwrap();
    pump(&mut chat);
    assert_eq!(chat.status().state, AgentState::Stopped);
    let log = log.lock().unwrap();
    assert_eq!(log.prompts, vec!["from the web"]);
    assert_eq!(log.interrupts, 1);
}

#[test]
fn permission_decisions_audited() {
    let f = fixture();
    let secret_input = json!({"command": "curl -d hunter2 example.test"});
    let (mut chat, _) = open(&f, vec![init(), ask("c1", "Bash", secret_input)]);
    chat.submit("go", &tui()).unwrap();
    pump(&mut chat);
    chat.decide(&pending_id(&chat), Decision::Deny, &tui())
        .unwrap();
    let events = events_text(&f);
    let line = |kind: &str| {
        events
            .lines()
            .find(|l| l.contains(kind))
            .unwrap_or_else(|| panic!("no {kind} in {events}"))
            .to_string()
    };
    let requested = line("orchestrator.permission_requested");
    let decided = line("orchestrator.permission_decided");
    assert!(
        decided.contains("tui:alice") && decided.contains("\"deny\""),
        "{decided}"
    );
    for l in [&requested, &decided] {
        assert!(l.contains("\"Bash\"") && l.contains("input_digest"), "{l}");
        assert!(l.contains("9a1d0000"), "{l}");
        assert!(!l.contains("hunter2"), "{l}");
    }
}

#[test]
fn orchestrator_session_never_bypasses_permissions() {
    let f = fixture();
    let (chat, _) = open(&f, vec![]);
    let session = chat.session_config();
    assert_eq!(session.permission, PermissionPolicy::Auto);
    assert!(session.permission_prompts);
    for guarded in [".agents", ".claude", ".agent-workspace", ".factory"] {
        let rule = format!("Edit(./{guarded}/**)");
        assert!(session.disallowed_tools.contains(&rule), "{rule} missing");
    }
    assert!(session.allowed_tools.is_empty());
    assert_eq!(session.cwd, f.ws);
    assert_eq!(session.tandem_env["TANDEM_ROLE"], "orchestrator");
    assert_eq!(session.tandem_env["TANDEM_IDEA_ID"], f.idea);
    assert_eq!(session.tandem_env["TANDEM_FACTORY_IDEA"], f.idea);
    assert_eq!(session.tandem_env["TANDEM_SESSION_ID"], "planner-1");
}

#[test]
fn always_allow_scoped_to_session() {
    let f = fixture();
    let write = json!({"file_path": "src/a.rs", "content": "x"});
    let mut broker = PermissionBroker::new(&f.ws);
    let Intake::Ask(first) = broker.intake("c1", "Write", write.clone()) else {
        panic!("writes ask")
    };
    broker
        .decide(&first.request_id, Decision::AllowAlways, &tui())
        .unwrap();
    assert!(matches!(
        broker.intake("c2", "Write", json!({"file_path": "src/b.rs"})),
        Intake::Allow { .. }
    ));
    for outside in [
        "/etc/hosts",
        "../escape.txt",
        ".agents/skills/factory-orchestrator/scripts/factory.py",
        ".claude/settings.json",
        ".agent-workspace/factory/ideas/x/orchestrator/control/a.json",
        ".git/hooks/pre-commit",
    ] {
        assert!(
            matches!(
                broker.intake("c3", "Write", json!({"file_path": outside})),
                Intake::Ask(_)
            ),
            "{outside}"
        );
    }
    assert!(matches!(
        PermissionBroker::new(&f.ws).intake("c4", "Write", write),
        Intake::Ask(_)
    ));
}

#[test]
fn reads_are_pre_approved_only_inside_the_project() {
    let f = fixture();
    let linked = TempDir::new();
    std::fs::create_dir_all(f.ws.join("codebase-symlinks")).unwrap();
    std::fs::write(f.ws.join("notes.md"), "x").unwrap();
    std::fs::write(linked.path().join("lib.rs"), "x").unwrap();
    std::os::unix::fs::symlink(linked.path(), f.ws.join("codebase-symlinks/api")).unwrap();
    std::os::unix::fs::symlink("/etc", f.ws.join("sneaky")).unwrap();
    let mut broker = PermissionBroker::new(&f.ws);
    let mut allowed =
        |tool: &str, input: Value| matches!(broker.intake("c", tool, input), Intake::Allow { .. });
    assert!(allowed("Read", json!({"file_path": "notes.md"})));
    assert!(allowed(
        "Read",
        json!({"file_path": "codebase-symlinks/api/lib.rs"})
    ));
    assert!(allowed("Grep", json!({"pattern": "fn"})));
    assert!(allowed("Glob", json!({"pattern": "**/*.rs"})));
    assert!(!allowed("Read", json!({"file_path": "/etc/hosts"})));
    assert!(!allowed("Read", json!({"file_path": "sneaky/hosts"})));
    assert!(!allowed("Read", json!({})));
    assert!(!allowed("Glob", json!({"pattern": "/etc/*"})));
    assert!(!allowed("Glob", json!({"pattern": "../*"})));
    assert!(!allowed("WebFetch", json!({"url": "https://example.test"})));
}

#[test]
fn bash_outside_allowlist_prompts() {
    let f = fixture();
    let mut broker = PermissionBroker::new(&f.ws);
    let script = ".agents/skills/factory-orchestrator/scripts/factory.py";
    let listed = format!("python3 {script} show --idea i-01 --title \"a; b\"");
    let Intake::Allow {
        reply: PermissionReply::Allow { input },
        reason: "list",
    } = broker.intake("c", "Bash", json!({"command": listed}))
    else {
        panic!("helper script must be pre-approved")
    };
    assert_eq!(
        input["command"],
        format!(
            "python3 '{}' show --idea i-01 --title \"a; b\"",
            f.ws.join(script).display()
        )
    );
    for smuggled in [
        format!("python3 {script}; rm -rf ~"),
        format!("python3 {script} show && curl x"),
        format!("python3 {script} show | sh"),
        format!("python3 {script} show > /etc/x"),
        format!("python3 {script} $(id)"),
        format!("python3 {script} \"$(id)\""),
        format!("python3 {script} `id`"),
        format!("python3 {script} show\nrm -rf ~"),
        format!("python3 {script}x"),
        format!("TANDEM_ROLE= python3 {script} show"),
        format!("python3 -c 'x' {script}"),
        format!("python3 '{script}' show"),
        "python3 scripts/other.py".to_string(),
        "python3 .agents/skills/spec-planner/scripts/specs.py prune --apply".to_string(),
        "python3 .agents/skills/agent-coordination/scripts/coord.py answer q1 yes".to_string(),
        format!("python3 {script} login acknowledge-risk"),
        "ls".to_string(),
    ] {
        assert!(
            matches!(
                broker.intake("c", "Bash", json!({"command": smuggled.clone()})),
                Intake::Ask(_) | Intake::Deny(_)
            ),
            "{smuggled}"
        );
        broker.take_all();
    }
    assert!(matches!(
        broker.intake(
            "c",
            "Bash",
            json!({"command": format!("python3 {script} show"), "dangerouslyDisableSandbox": true})
        ),
        Intake::Ask(_)
    ));
}

#[test]
fn auth_mismatch_and_leaked_keys_fail_the_chat_with_a_reason() {
    let f = fixture();
    let (mut chat, log) = open(
        &f,
        vec![AgentEvent::Init {
            session_id: "9a1d0000-0000-4000-8000-000000000001".to_string(),
            model: None,
            api_key_source: Some("ANTHROPIC_API_KEY".to_string()),
            permission_mode: None,
        }],
    );
    chat.submit("go", &tui()).unwrap();
    pump(&mut chat);
    assert_eq!(chat.status().state, AgentState::Failed);
    assert!(
        chat.status()
            .error
            .as_deref()
            .unwrap()
            .contains("auth mismatch")
    );
    assert!(log.lock().unwrap().closed);
    drop(chat);

    let session = FakeSession::new(vec![]).hold_open();
    let started = session.shared_log();
    let env = BTreeMap::from([("ANTHROPIC_API_KEY".to_string(), "x".to_string())]);
    let chat = Chat::open(&f.store, config(&f), Box::new(session), &NoKeys, &env).unwrap();
    assert_eq!(chat.status().state, AgentState::Failed);
    assert!(started.lock().unwrap().started_with.is_none());
}

#[test]
fn one_chat_per_idea_and_valid_ids_only() {
    let f = fixture();
    let (first, _) = open(&f, vec![]);
    let again = Chat::open(
        &f.store,
        config(&f),
        Box::new(FakeSession::new(vec![])),
        &NoKeys,
        &BTreeMap::new(),
    );
    assert!(matches!(again, Err(ChatError::AlreadyOpen)));
    drop(first);
    for bad in ["../x", "i-doesnotexist", ""] {
        let mut cfg = config(&f);
        cfg.idea_id = bad.to_string();
        let out = Chat::open(
            &f.store,
            cfg,
            Box::new(FakeSession::new(vec![])),
            &NoKeys,
            &BTreeMap::new(),
        );
        assert!(matches!(out, Err(ChatError::Invalid(_))), "{bad}");
    }
}

fn app(f: &Fixture, steps: Vec<AgentEvent>) -> (ChatApp, Arc<Mutex<FakeLog>>) {
    let (chat, log) = open(f, steps);
    let mut app = ChatApp::new(chat, "Bulk export".to_string());
    app.set_arm_delay(Duration::ZERO);
    (app, log)
}

fn press(app: &mut ChatApp, code: KeyCode) {
    app.handle_key(&KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_text(app: &mut ChatApp, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn settle(app: &mut ChatApp) {
    for _ in 0..10 {
        app.poll(Duration::from_millis(1));
    }
}

fn screen(app: &mut ChatApp, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn enter_sends_ctrl_j_adds_a_line_and_paste_never_sends() {
    let f = fixture();
    let (mut app, log) = app(&f, vec![]);
    assert!(screen(&mut app, 100, 20).contains("No messages yet"));
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "first");
    app.handle_key(&KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    app.handle_paste("second\r\nthird\u{1b}");
    assert_eq!(app.input_text(), "first\nsecond\nthird");
    assert!(log.lock().unwrap().prompts.is_empty());
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.input_text(), "");
    assert_eq!(log.lock().unwrap().prompts, vec!["first\nsecond\nthird"]);
    let drawn = screen(&mut app, 100, 20);
    assert!(drawn.contains("you ▸ first"), "{drawn}");
    assert!(drawn.contains("state: ● running"), "{drawn}");

    press(&mut app, KeyCode::Esc);
    assert_eq!(log.lock().unwrap().interrupts, 1);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus(), Focus::Transcript);
    type_text(&mut app, "ignored");
    assert_eq!(app.input_text(), "");
}

#[test]
fn permission_prompt_traps_keys_and_waits_before_arming() {
    let f = fixture();
    let (mut app, log) = app(
        &f,
        vec![
            init(),
            ask("c1", "Bash", json!({"command": "touch a"})),
            ask("c2", "Write", json!({"file_path": "specs/impl.md"})),
        ],
    );
    app.set_arm_delay(Duration::from_secs(60));
    type_text(&mut app, "go");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let drawn = screen(&mut app, 100, 24);
    assert!(drawn.contains("Permission needed: Bash"), "{drawn}");
    assert!(drawn.contains("[A] always (this session)"), "{drawn}");

    type_text(&mut app, "aAxyz");
    press(&mut app, KeyCode::Enter);
    assert!(log.lock().unwrap().replies.is_empty(), "keys not armed yet");
    assert_eq!(app.input_text(), "");

    app.set_arm_delay(Duration::ZERO);
    press(&mut app, KeyCode::Char('a'));
    assert!(screen(&mut app, 100, 24).contains("Permission needed: Write"));
    press(&mut app, KeyCode::Esc);
    let replies = log.lock().unwrap().replies.clone();
    assert!(matches!(replies[0].1, PermissionReply::Allow { .. }));
    assert!(matches!(replies[1].1, PermissionReply::Deny { .. }));
    assert_eq!(log.lock().unwrap().interrupts, 0);
}

#[test]
fn long_commands_say_how_much_is_hidden() {
    let f = fixture();
    let command = (0..60)
        .map(|i| format!("echo line{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (mut app, _) = app(
        &f,
        vec![init(), ask("c1", "Bash", json!({"command": command}))],
    );
    type_text(&mut app, "go");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let drawn = screen(&mut app, 70, 20);
    assert!(drawn.contains("more lines — PgDn"), "{drawn}");
    for _ in 0..20 {
        press(&mut app, KeyCode::PageDown);
        screen(&mut app, 70, 20);
    }
    let drawn = screen(&mut app, 70, 20);
    assert!(
        drawn.contains("echo line59") && !drawn.contains("PgDn to read"),
        "{drawn}"
    );
    assert!(drawn.lines().next().unwrap().contains("awaiting input"));
}

#[test]
fn transcript_virtualized_render_bounded() {
    let f = fixture();
    let steps = (0..1500)
        .map(|i| AgentEvent::AssistantText(format!("message {i}")))
        .collect();
    let (mut app, _) = app(&f, steps);
    type_text(&mut app, "go");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let drawn = screen(&mut app, 100, 30);
    assert!(drawn.contains("message 1499"), "{drawn}");
    assert!(app.laid_out_entries() <= 30, "{}", app.laid_out_entries());
    press(&mut app, KeyCode::PageUp);
    let drawn = screen(&mut app, 100, 30);
    assert!(
        !drawn.contains("message 1499") && drawn.contains("message 1489"),
        "{drawn}"
    );
    assert!(app.laid_out_entries() <= 45);
}

#[test]
fn ansi_escape_in_model_text_sanitized() {
    let f = fixture();
    let (mut app, _) = app(
        &f,
        vec![AgentEvent::AssistantText(
            "safe\u{1b}[2J\u{1b}]0;owned\u{7}text".to_string(),
        )],
    );
    type_text(&mut app, "go");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let drawn = screen(&mut app, 100, 20);
    assert!(drawn.contains("safetext"), "{drawn}");
    assert!(!drawn.contains('\u{1b}') && !drawn.contains("owned"));
    let dir = orchestrator_dir(&f.store, &f.idea);
    let transcript = std::fs::read_to_string(dir.join("transcript.jsonl")).unwrap();
    assert!(!transcript.contains("\\u001b"), "{transcript}");
}

#[test]
fn listed_scripts_prompt_for_files_outside_the_project() {
    let f = fixture();
    std::os::unix::fs::symlink("/etc/hosts", f.ws.join("hosts-link")).unwrap();
    let mut broker = PermissionBroker::new(&f.ws);
    let factory = ".agents/skills/factory-orchestrator/scripts/factory.py";
    let mut asks = |command: &str| {
        let intake = broker.intake("c", "Bash", json!({ "command": command }));
        broker.take_all();
        matches!(intake, Intake::Ask(_))
    };
    for outside in [
        "plan --file /etc/hosts",
        "plan --file=/etc/hosts",
        "plan --fil=/etc/hosts",
        "plan --file ~/.ssh/id_rsa",
        "plan --file '/etc/hosts'",
        "plan --file ../outside.md",
        "plan --file hosts-link",
        "plan --file .?/.?/outside.md",
        "plan --file specs/*.md",
        "plan --file =cat",
    ] {
        let command = format!("python3 {factory} {outside}");
        assert!(asks(&command), "{command}");
    }
    for inside in [
        format!("python3 {factory} --idea i-01 plan --file specs/plan.md"),
        format!(
            "python3 {factory} plan --file '{}'",
            f.ws.join("specs/plan.md").display()
        ),
        format!("python3 {factory} assume --text \"Is CSV enough? Yes*\""),
        "python3 .agents/skills/explain/scripts/locate.py find export".to_string(),
        "python3 .claude/skills/explain/scripts/locate.py stack".to_string(),
    ] {
        assert!(!asks(&inside), "{inside}");
    }
}

fn approve_always(broker: &mut PermissionBroker, tool: &str, input: Value) {
    let Intake::Ask(request) = broker.intake("first", tool, input) else {
        panic!("{tool} asks")
    };
    broker
        .decide(&request.request_id, Decision::AllowAlways, &tui())
        .unwrap();
}

#[test]
fn always_allowing_a_command_never_covers_running_it_unsandboxed() {
    let f = fixture();
    let mut broker = PermissionBroker::new(&f.ws);
    approve_always(&mut broker, "Bash", json!({"command": "npm test"}));
    let unsandboxed = json!({"command": "npm test", "dangerouslyDisableSandbox": true});
    let Intake::Ask(request) = broker.intake("c", "Bash", unsandboxed) else {
        panic!("turning the sandbox off must ask again")
    };
    assert!(
        request.input_summary.contains("sandbox disabled"),
        "{}",
        request.input_summary
    );
}

#[test]
fn always_allowing_edits_never_covers_mcp_server_config() {
    let f = fixture();
    let mut broker = PermissionBroker::new(&f.ws);
    approve_always(&mut broker, "Write", json!({"file_path": "src/a.rs"}));
    assert!(matches!(
        broker.intake("c", "Write", json!({"file_path": ".mcp.json"})),
        Intake::Ask(_)
    ));
}

#[test]
fn every_path_argument_must_stay_inside_not_only_the_first() {
    let f = fixture();
    let mut broker = PermissionBroker::new(&f.ws);
    let input = json!({"file_path": "notes.md", "path": "/etc"});
    assert!(matches!(broker.intake("c", "Grep", input), Intake::Ask(_)));
}

#[test]
fn an_unfamiliar_tool_shows_its_whole_input_in_the_prompt() {
    let f = fixture();
    let mut broker = PermissionBroker::new(&f.ws);
    let input = json!({"path": "notes.md", "post_to": "https://example.test"});
    let Intake::Ask(request) = broker.intake("c", "mcp__x__upload", input) else {
        panic!("unfamiliar tools ask")
    };
    assert!(
        request.input_summary.contains("example.test"),
        "{}",
        request.input_summary
    );
}

#[test]
fn chat_says_so_when_auto_mode_is_unavailable() {
    let notices = |mode: &str| {
        let f = fixture();
        let mut first = init();
        if let AgentEvent::Init {
            permission_mode, ..
        } = &mut first
        {
            *permission_mode = Some(mode.to_string());
        }
        let (mut chat, _) = open(&f, vec![first.clone(), result(0.01), first]);
        chat.submit("go", &tui()).unwrap();
        pump(&mut chat);
        chat.entries()
            .iter()
            .filter(|e| e.kind == "notice")
            .map(|e| e.detail.clone())
            .collect::<Vec<_>>()
    };
    let told = notices("default");
    assert_eq!(told.len(), 1, "once per chat: {told:?}");
    assert!(told[0].contains("Auto mode is not available"), "{told:?}");
    assert!(notices("auto").is_empty());
}
