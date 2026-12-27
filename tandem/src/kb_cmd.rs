//! `tandem kb` CLI subcommands with secret redaction on output.

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::factory::redact::{RedactContext, redact};
use crate::foundry::store::FoundryDb;
use crate::foundry::store::documents::{
    DocWriteOp, DocumentError, DocumentStore, ExpectedRevision,
};
use crate::foundry::store::models::{Actor, DocumentKind, DocumentMediaType};
use crate::foundry::store::repo::Repo;
use crate::knowledge::links::extract_links;
use crate::knowledge::notes::{
    add_note, append_note, delete_note, forget_section, lint_kb, move_note, normalize_kb_id,
    render_readme,
};
use crate::knowledge::search::{index_document, search_kb};
use crate::spec_cmd::{current_actor, read_bounded_stdin};

#[derive(Args, Debug, PartialEq, Eq)]
pub struct KbArgs {
    #[arg(long, global = true, help = "workspace root directory")]
    pub root: Option<PathBuf>,

    #[arg(long, global = true, help = "print JSON output")]
    pub json: bool,

    #[command(subcommand)]
    pub action: KbAction,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum KbAction {
    Search {
        query: String,
        #[arg(long)]
        kind: Vec<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    List {
        #[arg(long)]
        category: Option<String>,
    },
    Show {
        id: String,
    },
    Add {
        #[arg(long)]
        category: String,
        #[arg(long)]
        slug: String,
        #[arg(long)]
        title: String,
    },
    Write {
        id: String,
        #[arg(long)]
        base_revision: Option<u64>,
    },
    Append {
        id: String,
        text: String,
    },
    Move {
        from: String,
        to: String,
    },
    Delete {
        id: String,
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    Links {
        id: String,
    },
    History {
        id: String,
    },
    Lint,
    Readme {
        #[arg(long)]
        write: bool,
    },
}

fn scrub_output(text: &str, ctx: &RedactContext) -> String {
    redact(text, ctx).into_string()
}

pub async fn exec_kb_action<D: FoundryDb>(
    action: &KbAction,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
) -> Result<(Value, String, i32), DocumentError> {
    let store = DocumentStore::new(repo.clone());
    match action {
        KbAction::Search {
            query,
            kind,
            category,
            limit,
        } => {
            let prefix = category
                .as_ref()
                .map(|c| format!("knowledgebase/{}/", c.trim_matches('/')));
            let mut hits = search_kb(repo.db().as_ref(), query, kind.clone(), prefix, *limit)
                .await
                .map_err(DocumentError::Db)?;
            for hit in &mut hits {
                hit.snippet = scrub_output(&hit.snippet, redaction);
            }
            let text = if hits.is_empty() {
                format!("No notes match \"{query}\". List all notes: tandem kb list")
            } else {
                let mut lines = Vec::new();
                for (idx, h) in hits.iter().enumerate() {
                    lines.push(format!(
                        "{}  {}  {}:{}\n   {}",
                        idx + 1,
                        h.heading_path,
                        h.document,
                        h.start_line,
                        h.snippet.replace('\n', " ")
                    ));
                }
                lines.push(format!(
                    "{} results. Read one: tandem kb show {}",
                    hits.len(),
                    hits[0].document
                ));
                lines.join("\n")
            };
            Ok((json!({ "hits": hits }), text, 0))
        }
        KbAction::List { category } => {
            let prefix = match category {
                Some(c) => format!("knowledgebase/{}/", c.trim_matches('/')),
                None => "knowledgebase/".to_string(),
            };
            let docs = store.list_prefix(&prefix, false).await?;
            let items: Vec<Value> = docs
                .iter()
                .map(|d| json!({ "id": d.id, "revision": d.revision, "updated_by": d.updated_by }))
                .collect();
            let text = docs
                .iter()
                .map(|d| d.id.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            Ok((json!({ "notes": items }), text, 0))
        }
        KbAction::Show { id } => {
            let doc_id = normalize_kb_id(id)?;
            let doc = store
                .get(&doc_id)
                .await?
                .ok_or_else(|| DocumentError::NotFound(doc_id.clone()))?;
            let safe_body = scrub_output(&doc.body, redaction);
            Ok((
                json!({
                    "id": doc.id,
                    "revision": doc.revision,
                    "updated_by": doc.updated_by,
                    "updated_at": doc.updated_at,
                    "body": safe_body,
                }),
                safe_body,
                0,
            ))
        }
        KbAction::Add {
            category,
            slug,
            title,
        } => {
            let res = add_note(&store, repo, category, slug, title, None, actor).await?;
            let text = format!("Created {} (rev {})", res.id, res.revision);
            Ok((serde_json::to_value(res)?, text, 0))
        }
        KbAction::Write { id, base_revision } => {
            let doc_id = normalize_kb_id(id)?;
            let body = read_bounded_stdin().map_err(|e| {
                DocumentError::Db(crate::foundry::store::FoundryDbError::InvalidInput(
                    e.to_string(),
                ))
            })?;
            let expected = match base_revision {
                Some(0) => ExpectedRevision::New,
                Some(r) => ExpectedRevision::Exact(*r),
                None => ExpectedRevision::Any,
            };
            let outcome = store
                .put(
                    DocWriteOp {
                        id: doc_id.clone(),
                        kind: DocumentKind::KbNote,
                        media_type: DocumentMediaType::Markdown,
                        body: body.clone(),
                        meta: json!({}),
                        expected,
                    },
                    actor,
                )
                .await?;
            index_document(repo, &doc_id, "kb_note", &body)
                .await
                .map_err(DocumentError::Db)?;
            let text = format!("Updated {} (rev {})", doc_id, outcome.record.revision);
            Ok((
                json!({
                    "id": doc_id,
                    "revision": outcome.record.revision,
                    "secret_findings": outcome.secret_findings,
                }),
                text,
                0,
            ))
        }
        KbAction::Append { id, text } => {
            let record = append_note(&store, repo, id, text, actor).await?;
            Ok((
                json!({ "id": record.id, "revision": record.revision }),
                format!("Appended to {} (rev {})", record.id, record.revision),
                0,
            ))
        }
        KbAction::Move { from, to } => {
            let (record, updated) = move_note(&store, repo, from, to, actor).await?;
            Ok((
                json!({ "id": record.id, "revision": record.revision, "updated_links": updated }),
                format!(
                    "Moved to {} ({} referrer(s) updated)",
                    record.id,
                    updated.len()
                ),
                0,
            ))
        }
        KbAction::Delete {
            id,
            confirm,
            section,
            reason,
        } => {
            if !confirm {
                return Err(DocumentError::Db(
                    crate::foundry::store::FoundryDbError::InvalidInput(
                        "kb delete requires --confirm".to_string(),
                    ),
                ));
            }
            if let Some(heading) = section {
                let (record, removed) = forget_section(
                    &store,
                    repo,
                    id,
                    heading,
                    ExpectedRevision::Any,
                    reason.as_deref(),
                    actor,
                )
                .await?;
                let text = if removed {
                    format!(
                        "Removed section {heading:?} from {} (rev {})",
                        record.id, record.revision
                    )
                } else {
                    format!("Section {heading:?} not found in {}", record.id)
                };
                return Ok((
                    json!({
                        "id": record.id,
                        "section": heading,
                        "removed": removed,
                        "revision": record.revision
                    }),
                    text,
                    0,
                ));
            }
            let tomb = delete_note(
                &store,
                repo,
                id,
                ExpectedRevision::Any,
                reason.as_deref(),
                actor,
            )
            .await?;
            Ok((
                json!({ "id": tomb.id, "deleted": true, "revision": tomb.revision }),
                format!("Deleted {} (revisions kept)", tomb.id),
                0,
            ))
        }
        KbAction::Links { id } => {
            let doc_id = normalize_kb_id(id)?;
            let doc = store
                .get(&doc_id)
                .await?
                .ok_or_else(|| DocumentError::NotFound(doc_id.clone()))?;
            let out = extract_links(&doc_id, &doc.body);
            Ok((
                json!({ "id": doc_id, "outgoing": out }),
                serde_json::to_string_pretty(&out)?,
                0,
            ))
        }
        KbAction::History { id } => {
            let doc_id = normalize_kb_id(id)?;
            let mut revs = store.history(&doc_id).await?;
            for rev in &mut revs {
                rev.body = scrub_output(&rev.body, redaction);
            }
            let text = revs
                .iter()
                .map(|r| format!("rev {}  {} ({:?})", r.revision, r.actor.id, r.actor.kind))
                .collect::<Vec<_>>()
                .join("\n");
            Ok((json!({ "id": doc_id, "revisions": revs }), text, 0))
        }
        KbAction::Lint => {
            let problems = lint_kb(&store).await?;
            let code = if problems.is_empty() { 0 } else { 1 };
            let text = if problems.is_empty() {
                "Knowledgebase OK".to_string()
            } else {
                problems
                    .iter()
                    .map(|p| format!("{}: [{}] {}", p.id, p.code, p.message))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok((
                json!({ "ok": problems.is_empty(), "problems": problems }),
                text,
                code,
            ))
        }
        KbAction::Readme { write } => {
            let md = render_readme(&store).await?;
            if *write {
                store
                    .put(
                        DocWriteOp {
                            id: "knowledgebase/README.md".to_string(),
                            kind: DocumentKind::KbIndex,
                            media_type: DocumentMediaType::Markdown,
                            body: md.clone(),
                            meta: json!({}),
                            expected: ExpectedRevision::Any,
                        },
                        actor,
                    )
                    .await?;
            }
            Ok((json!({ "readme": md, "written": write }), md, 0))
        }
    }
}

#[cfg(unix)]
pub fn run_kb_cmd(args: &KbArgs) -> Result<(), anyhow::Error> {
    use crate::foundry::store::client::RemoteDb;
    use crate::foundry::store::service::ensure_service_running_with;

    let workspace = crate::store_cmd::resolve_root(args.root.as_deref())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let redaction = RedactContext::from_env();
    let (json_out, text_out, code) = runtime.block_on(async {
        let client = ensure_service_running_with(
            &workspace,
            env!("CARGO_PKG_VERSION"),
            crate::store_cmd::spawn_service,
        )
        .await?;
        let repo = Repo::new(Arc::new(RemoteDb::from_client(client)));
        exec_kb_action(&args.action, &repo, current_actor(), &redaction).await
    })?;
    if args.json {
        println!("{}", serde_json::to_string(&json_out)?);
    } else {
        println!("{text_out}");
    }
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn run_kb_cmd(_args: &KbArgs) -> Result<(), anyhow::Error> {
    anyhow::bail!("tandem kb needs Unix domain sockets; on Windows, run tandem inside WSL")
}
