//! Indexing, reindexing, and ranked full-text search over `kb_chunk` and `doc_link`.

use serde_json::json;

use super::chunk::{DEFAULT_MAX_CHUNK_CHARS, split_chunks};
use super::links::extract_links;
use crate::foundry::store::models::DocumentRecord;
use crate::foundry::store::repo::{Repo, sha256_hex};
use crate::foundry::store::{
    FoundryDb, FoundryDbError, MAX_QUERY_BYTES, MAX_SEARCH_LIMIT, SearchHit, SearchQuery, Table,
    Write,
};

pub fn kind_name(doc: &DocumentRecord) -> String {
    serde_json::to_value(doc.kind)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "other".to_string())
}

async fn collect_doc_index_deletes<D: FoundryDb>(
    repo: &Repo<D>,
    doc_id: &str,
) -> Result<Vec<Write>, FoundryDbError> {
    let mut writes = Vec::new();
    for (id, row) in repo.db().list(Table::KbChunk).await? {
        if row.get("document").and_then(|v| v.as_str()) == Some(doc_id) {
            writes.push(Write::Delete {
                table: Table::KbChunk,
                id,
            });
        }
    }
    for (id, row) in repo.db().list(Table::DocLink).await? {
        if row.get("from_doc").and_then(|v| v.as_str()) == Some(doc_id) {
            writes.push(Write::Delete {
                table: Table::DocLink,
                id,
            });
        }
    }
    Ok(writes)
}

pub async fn remove_document_chunks<D: FoundryDb>(
    repo: &Repo<D>,
    doc_id: &str,
) -> Result<(), FoundryDbError> {
    let writes = collect_doc_index_deletes(repo, doc_id).await?;
    if !writes.is_empty() {
        repo.db().apply(writes).await?;
    }
    Ok(())
}

pub async fn build_index_writes<D: FoundryDb>(
    repo: &Repo<D>,
    doc_id: &str,
    kind: &str,
    body: &str,
) -> Result<Vec<Write>, FoundryDbError> {
    let mut writes = collect_doc_index_deletes(repo, doc_id).await?;

    for chunk in split_chunks(doc_id, body, DEFAULT_MAX_CHUNK_CHARS) {
        writes.push(Write::Upsert {
            table: Table::KbChunk,
            id: chunk.id,
            doc: json!({
                "document": chunk.document,
                "kind": kind,
                "title": chunk.title,
                "heading_path": chunk.heading_path,
                "body": chunk.body,
                "start_line": chunk.start_line,
                "end_line": chunk.end_line,
                "text_hash": chunk.text_hash,
            }),
        });
    }

    for (idx, link) in extract_links(doc_id, body).into_iter().enumerate() {
        let id = sha256_hex(format!("{doc_id}->{}#{idx}", link.to_doc).as_bytes());
        writes.push(Write::Upsert {
            table: Table::DocLink,
            id,
            doc: json!({
                "from_doc": link.from_doc,
                "to_doc": link.to_doc,
                "link_text": link.link_text,
                "kind": link.kind,
            }),
        });
    }
    Ok(writes)
}

pub async fn index_document<D: FoundryDb>(
    repo: &Repo<D>,
    doc_id: &str,
    kind: &str,
    body: &str,
) -> Result<(), FoundryDbError> {
    let writes = build_index_writes(repo, doc_id, kind, body).await?;
    repo.db().apply(writes).await
}

pub async fn reindex_all<D: FoundryDb>(repo: &Repo<D>) -> Result<(usize, usize), FoundryDbError> {
    let mut clears = Vec::new();
    for (id, _) in repo.db().list(Table::KbChunk).await? {
        clears.push(Write::Delete {
            table: Table::KbChunk,
            id,
        });
    }
    for (id, _) in repo.db().list(Table::DocLink).await? {
        clears.push(Write::Delete {
            table: Table::DocLink,
            id,
        });
    }
    if !clears.is_empty() {
        repo.db().apply(clears).await?;
    }

    let docs = repo.list::<DocumentRecord>().await?;
    let mut doc_count = 0usize;
    let mut chunk_count = 0usize;
    for doc in docs {
        if doc.deleted {
            continue;
        }
        let kind = kind_name(&doc);
        let chunks = split_chunks(&doc.id, &doc.body, DEFAULT_MAX_CHUNK_CHARS);
        let links = extract_links(&doc.id, &doc.body);
        chunk_count += chunks.len();
        let mut writes = Vec::with_capacity(chunks.len() + links.len());
        for chunk in chunks {
            writes.push(Write::Upsert {
                table: Table::KbChunk,
                id: chunk.id,
                doc: json!({
                    "document": chunk.document,
                    "kind": kind,
                    "title": chunk.title,
                    "heading_path": chunk.heading_path,
                    "body": chunk.body,
                    "start_line": chunk.start_line,
                    "end_line": chunk.end_line,
                    "text_hash": chunk.text_hash,
                }),
            });
        }
        for (idx, link) in links.into_iter().enumerate() {
            let id = sha256_hex(format!("{}->{}#{idx}", doc.id, link.to_doc).as_bytes());
            writes.push(Write::Upsert {
                table: Table::DocLink,
                id,
                doc: json!({
                    "from_doc": link.from_doc,
                    "to_doc": link.to_doc,
                    "link_text": link.link_text,
                    "kind": link.kind,
                }),
            });
        }
        if !writes.is_empty() {
            repo.db().apply(writes).await?;
        }
        doc_count += 1;
    }
    Ok((doc_count, chunk_count))
}

pub async fn search_kb<D: FoundryDb>(
    db: &D,
    query: &str,
    kinds: Vec<String>,
    prefix: Option<String>,
    limit: usize,
) -> Result<Vec<SearchHit>, FoundryDbError> {
    let bounded: String = query.trim().chars().take(MAX_QUERY_BYTES).collect();
    db.search(&SearchQuery {
        query: bounded,
        kinds,
        prefix,
        limit: limit.clamp(1, MAX_SEARCH_LIMIT),
    })
    .await
}
