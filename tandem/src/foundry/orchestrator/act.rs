//! `tandem foundry act`: the few fixed operations a worker uses to report progress and
//! talk to other agents, sent to the Foundry socket as one JSON line each.

#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
#[cfg(unix)]
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

pub const SOCKET_VAR: &str = "TANDEM_RUN_SOCKET";
pub const TOKEN_VAR: &str = "TANDEM_RUN_TOKEN";
#[cfg(unix)]
const REPLY_LIMIT: u64 = 1024 * 1024;
#[cfg(unix)]
const IO_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Args, Debug, PartialEq, Eq)]
pub struct FoundryArgs {
    #[command(subcommand)]
    pub action: Option<FoundryAction>,
    #[arg(
        long,
        help = "no animation: dwarves move at once and torches hold still"
    )]
    pub reduced_motion: bool,
    #[arg(
        long,
        help = "run the Foundry Ratatui dashboard directly (used in tmux split)"
    )]
    pub dashboard: bool,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum FoundryAction {
    #[command(about = "run one worker action against the Foundry store")]
    Act(ActArgs),
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActOp {
    Tick,
    Status,
    Query,
    Inbox,
    Ack,
    Msg,
    Summon,
    KbLookup,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ActArgs {
    #[arg(value_enum)]
    pub op: ActOp,
    #[arg(long)]
    pub spec: Option<String>,
    #[arg(long)]
    pub task: Option<String>,
    #[arg(long, help = "objectives, testing, security or code_quality")]
    pub section: Option<String>,
    #[arg(long, help = "zero-based checkbox position within the section")]
    pub index: Option<usize>,
    #[arg(long, help = "in_progress, blocked or done")]
    pub status: Option<String>,
    #[arg(long, help = "slot to send to")]
    pub to: Option<u32>,
    #[arg(
        long,
        help = "handoff, summon, review_request, pr_ready, delivery or status_note"
    )]
    pub kind: Option<String>,
    #[arg(long, help = "JSON payload")]
    pub payload: Option<String>,
    #[arg(long)]
    pub sprint: Option<String>,
    #[arg(long, help = "message id to acknowledge")]
    pub id: Option<String>,
    #[arg(long, help = "knowledgebase question")]
    pub query: Option<String>,
    #[arg(long, help = "accepted for scripts; output is always JSON")]
    pub json: bool,
}

fn need<'a, T>(value: &'a Option<T>, flag: &str) -> Result<&'a T, String> {
    value
        .as_ref()
        .ok_or_else(|| format!("--{flag} is required"))
}

fn one_of(value: &str, allowed: &[&str], flag: &str) -> Result<String, String> {
    let normal = value.trim().to_ascii_lowercase().replace('-', "_");
    if allowed.contains(&normal.as_str()) {
        Ok(normal)
    } else {
        Err(format!("--{flag} must be one of {}", allowed.join(", ")))
    }
}

const KINDS: [&str; 6] = [
    "handoff",
    "summon",
    "review_request",
    "pr_ready",
    "delivery",
    "status_note",
];

fn message(args: &ActArgs, kind: &str, payload: Value) -> Result<Value, String> {
    Ok(json!({
        "op": "send_message",
        "to_slot": need(&args.to, "to")?,
        "kind": kind.to_ascii_uppercase(),
        "payload": payload,
        "sprint": args.sprint,
        "task": args.task,
    }))
}

/// The socket request for `args`, or what is wrong with them.
pub fn build_request(args: &ActArgs) -> Result<Value, String> {
    match args.op {
        ActOp::Query => Ok(json!({ "op": "query_state" })),
        ActOp::Inbox => Ok(json!({ "op": "list_messages" })),
        ActOp::Ack => Ok(json!({ "op": "ack_message", "id": need(&args.id, "id")? })),
        ActOp::KbLookup => Ok(json!({ "op": "kb_lookup", "query": need(&args.query, "query")? })),
        ActOp::Tick => Ok(json!({
            "op": "tick_checkbox",
            "spec": need(&args.spec, "spec")?,
            "task": need(&args.task, "task")?,
            "section": one_of(
                need(&args.section, "section")?,
                &["objectives", "testing", "security", "code_quality"],
                "section",
            )?,
            "index": need(&args.index, "index")?,
        })),
        ActOp::Status => Ok(json!({
            "op": "set_status",
            "spec": need(&args.spec, "spec")?,
            "task": need(&args.task, "task")?,
            "status": one_of(
                need(&args.status, "status")?,
                &["in_progress", "blocked", "done"],
                "status",
            )?
            .to_ascii_uppercase(),
        })),
        ActOp::Msg => {
            let kind = one_of(need(&args.kind, "kind")?, &KINDS, "kind")?;
            let payload = match &args.payload {
                Some(raw) => serde_json::from_str(raw)
                    .map_err(|e| format!("--payload is not valid JSON: {e}"))?,
                None => json!({}),
            };
            message(args, &kind, payload)
        }
        ActOp::Summon => message(args, "summon", json!({})),
    }
}

/// Sends one request and returns the `result` of an `ok` reply.
#[cfg(unix)]
pub fn send(socket: &Path, token: &str, request: &Value) -> Result<Value, String> {
    let mut stream =
        UnixStream::connect(socket).map_err(|e| format!("cannot reach the Foundry socket: {e}"))?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let line = json!({ "token": token, "request": request });
    writeln!(stream, "{line}").map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(std::io::Read::take(&stream, REPLY_LIMIT))
        .read_line(&mut reply)
        .map_err(|e| e.to_string())?;
    let reply: Value = serde_json::from_str(reply.trim())
        .map_err(|e| format!("the Foundry store sent an unreadable reply: {e}"))?;
    if reply["ok"] == json!(true) {
        Ok(reply["result"].clone())
    } else {
        Err(reply["error"]
            .as_str()
            .unwrap_or("request refused")
            .to_string())
    }
}

/// Runs `args` using the socket and token the runner put in the environment.
/// Prints one line of JSON; returns the process exit code.
pub fn run(args: &ActArgs, env: impl Fn(&str) -> Option<String>) -> i32 {
    let report = |value: Value| println!("{value}");
    let request = match build_request(args) {
        Ok(request) => request,
        Err(error) => {
            report(json!({ "ok": false, "error": error }));
            return 2;
        }
    };
    let (Some(socket), Some(token)) = (env(SOCKET_VAR), env(TOKEN_VAR)) else {
        report(json!({ "ok": false, "error": "no Foundry access in this environment" }));
        return 2;
    };
    match send(Path::new(&socket), &token, &request) {
        Ok(result) => {
            report(json!({ "ok": true, "result": result }));
            0
        }
        Err(error) => {
            report(json!({ "ok": false, "error": error }));
            1
        }
    }
}

#[cfg(not(unix))]
pub fn send(_socket: &Path, _token: &str, _request: &Value) -> Result<Value, String> {
    Err("the Foundry socket needs a Unix system".to_string())
}
