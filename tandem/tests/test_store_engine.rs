use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde_json::{Value, json};
use surrealdb::Surreal;
use surrealdb::engine::local::{Db, SurrealKv};
use surrealdb::opt::Config;
use surrealdb::opt::capabilities::Capabilities;
use surrealdb_types::{Action, RecordIdKey, Value as DbValue};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const KB_SCHEMA: &str = "
DEFINE TABLE OVERWRITE doc SCHEMAFULL;
DEFINE FIELD OVERWRITE title ON TABLE doc TYPE string;
DEFINE FIELD OVERWRITE body ON TABLE doc TYPE string;
DEFINE FIELD OVERWRITE batch_id ON TABLE doc TYPE option<string>;
DEFINE ANALYZER OVERWRITE kb_en TOKENIZERS class, punct FILTERS lowercase, snowball(english);
DEFINE INDEX OVERWRITE doc_title_ft ON TABLE doc FIELDS title FULLTEXT ANALYZER kb_en BM25 HIGHLIGHTS;
DEFINE INDEX OVERWRITE doc_body_ft ON TABLE doc FIELDS body FULLTEXT ANALYZER kb_en BM25 HIGHLIGHTS;
";

async fn wait_for_engine_release(state_dir: &Path) {
    let engine_lock = state_dir.join("LOCK");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let Ok(file) = std::fs::OpenOptions::new().write(true).open(&engine_lock) else {
            return;
        };
        match file.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            _ => return,
        }
    }
}

async fn open_db(path: &Path) -> Result<Surreal<Db>, surrealdb::Error> {
    let config = Config::new().capabilities(Capabilities::new().with_all_net_targets_denied());
    let db = Surreal::new::<SurrealKv>((path, config)).await?;
    db.use_ns("foundry").use_db("main").await?;
    Ok(db)
}

async fn apply_schema(db: &Surreal<Db>) {
    db.query(KB_SCHEMA)
        .await
        .and_then(|r| r.check())
        .expect("schema failed");
}

fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                total += dir_size(&path);
            } else if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

fn split_id(row: &DbValue) -> Option<String> {
    let DbValue::Object(object) = row else {
        return None;
    };
    let DbValue::RecordId(record) = object.get("id")? else {
        return None;
    };
    match &record.key {
        RecordIdKey::String(s) => Some(s.clone()),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fulltext_bm25_highlights_and_reopen_persistence() {
    let dir = TempDir::new("store-engine-ft");
    let db_path = dir.0.join("state.db");

    {
        let db = open_db(&db_path).await.unwrap();
        apply_schema(&db).await;

        let docs = [
            (
                "knowledgebase/auth.md",
                "Authentication tokens",
                "Workspace tokens authenticate local host clients over Unix sockets.",
            ),
            (
                "knowledgebase/backup.md",
                "Backup and restore",
                "Automatic backups store snapshots outside the workspace repository.",
            ),
            (
                "knowledgebase/tokens-guide.md",
                "Rotating tokens safely",
                "Rotating authentication tokens revokes stale clients and keeps authentication audit records.",
            ),
        ];

        for (id, title, body) in docs {
            db.query("UPSERT type::record('doc', $id) CONTENT { title: $title, body: $body }")
                .bind(("id", id.to_string()))
                .bind(("title", title.to_string()))
                .bind(("body", body.to_string()))
                .await
                .and_then(|r| r.check())
                .unwrap();
        }

        let sql = "SELECT id, title, (search::score(1) * 2 + search::score(2)) AS score, search::highlight('<b>', '</b>', 2) AS snippet FROM doc WHERE title @1@ $q OR body @2@ $q ORDER BY score DESC";
        let mut resp = db
            .query(sql)
            .bind(("q", "authenticate".to_string()))
            .await
            .and_then(|r| r.check())
            .unwrap();
        let rows: Vec<DbValue> = resp.take(0).unwrap();
        let json_rows: Vec<Value> = rows.into_iter().map(|v| v.into_json_value()).collect();
        assert!(
            json_rows.len() >= 2,
            "expected stemming match for authenticate/authentication: {json_rows:?}"
        );
        let top_id = json_rows[0]["id"].as_str().unwrap_or_default();
        assert!(
            top_id.contains("tokens-guide.md") || top_id.contains("auth.md"),
            "unexpected top hit: {json_rows:?}"
        );
        assert!(
            json_rows
                .iter()
                .any(|r| r["snippet"].as_str().unwrap_or_default().contains("<b>")),
            "expected highlight markers: {json_rows:?}"
        );

        let mut inj = db
            .query(sql)
            .bind(("q", "' OR 1=1 --; REMOVE TABLE doc;".to_string()))
            .await
            .and_then(|r| r.check())
            .unwrap();
        let inj_rows: Vec<DbValue> = inj.take(0).unwrap();
        assert!(
            inj_rows.len() <= 3,
            "injection altered query semantics: {inj_rows:?}"
        );

        let mut count_resp = db
            .query("SELECT count() AS c FROM doc GROUP ALL")
            .await
            .and_then(|r| r.check())
            .unwrap();
        let count_val: DbValue = count_resp.take(0).unwrap();
        assert!(count_val.into_json_value().to_string().contains('3'));
        drop(db);
    }

    wait_for_engine_release(&db_path).await;

    {
        let db = open_db(&db_path).await.unwrap();
        apply_schema(&db).await;

        let mut resp = db
            .query("SELECT id, search::score(1) AS score FROM doc WHERE body @1@ $q ORDER BY score DESC")
            .bind(("q", "backups".to_string()))
            .await
            .and_then(|r| r.check())
            .unwrap();
        let rows: Vec<DbValue> = resp.take(0).unwrap();
        let json_rows: Vec<Value> = rows.into_iter().map(|v| v.into_json_value()).collect();
        assert_eq!(json_rows.len(), 1, "reopened index lost doc: {json_rows:?}");
        assert!(
            json_rows[0]["id"]
                .as_str()
                .unwrap_or_default()
                .contains("backup.md"),
            "{json_rows:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn live_select_reaches_multiple_subscribers_from_one_owner() {
    let dir = TempDir::new("store-engine-live");
    let db = open_db(&dir.0.join("state.db")).await.unwrap();
    apply_schema(&db).await;

    let mut s1 = db
        .query("LIVE SELECT * FROM doc")
        .await
        .and_then(|r| r.check())
        .unwrap()
        .stream::<DbValue>(0)
        .unwrap();
    let mut s2 = db
        .query("LIVE SELECT * FROM doc")
        .await
        .and_then(|r| r.check())
        .unwrap()
        .stream::<DbValue>(0)
        .unwrap();
    let mut s3 = db
        .query("LIVE SELECT * FROM doc")
        .await
        .and_then(|r| r.check())
        .unwrap()
        .stream::<DbValue>(0)
        .unwrap();

    db.query("UPSERT type::record('doc', 'a') CONTENT { title: 't1', body: 'b1' }")
        .await
        .and_then(|r| r.check())
        .unwrap();
    db.query("UPSERT type::record('doc', 'a') CONTENT { title: 't2', body: 'b2' }")
        .await
        .and_then(|r| r.check())
        .unwrap();
    db.query("DELETE type::record('doc', 'a')")
        .await
        .and_then(|r| r.check())
        .unwrap();

    for (idx, stream) in [&mut s1, &mut s2, &mut s3].into_iter().enumerate() {
        let mut actions = Vec::new();
        for _ in 0..3 {
            let note = tokio::time::timeout(Duration::from_secs(10), stream.next())
                .await
                .unwrap_or_else(|_| panic!("subscriber {idx} timed out"))
                .unwrap_or_else(|| panic!("subscriber {idx} closed"))
                .unwrap_or_else(|e| panic!("subscriber {idx} error: {e}"));
            assert_eq!(split_id(&note.data).as_deref(), Some("a"));
            actions.push(note.action);
        }
        assert_eq!(
            actions,
            vec![Action::Create, Action::Update, Action::Delete],
            "subscriber {idx}"
        );
    }
}

const CRASH_CHILD_ENV: &str = "TANDEM_CRASH_CHILD_DB";
const BATCH_SIZE: usize = 50;

#[tokio::test(flavor = "multi_thread")]
async fn sigkill_during_batches_leaves_all_or_nothing() {
    if let Ok(path) = std::env::var(CRASH_CHILD_ENV) {
        let db = open_db(Path::new(&path)).await.unwrap();
        apply_schema(&db).await;
        db.query("UPSERT type::record('doc', 'sentinel') CONTENT { title: 'pre', body: 'committed', batch_id: 'pre' }")
            .await
            .and_then(|r| r.check())
            .unwrap();
        println!("READY");
        let payload = "x".repeat(8192);
        for batch in 0..500usize {
            let mut sql = String::from("BEGIN TRANSACTION;\n");
            for i in 0..BATCH_SIZE {
                sql.push_str(&format!(
                    "UPSERT type::record('doc', 'b{batch}-{i}') CONTENT {{ title: 't', body: $p, batch_id: 'b{batch}' }};\n"
                ));
            }
            sql.push_str("COMMIT TRANSACTION;");
            db.query(sql)
                .bind(("p", payload.clone()))
                .await
                .and_then(|r| r.check())
                .unwrap();
            if batch == 0 {
                println!("WRITING");
            }
        }
        return;
    }

    let dir = TempDir::new("store-engine-crash");
    let db_path = dir.0.join("state.db");
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "sigkill_during_batches_leaves_all_or_nothing",
            "--nocapture",
        ])
        .env(CRASH_CHILD_ENV, &db_path)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap() > 0 {
        if line.contains("WRITING") {
            break;
        }
        line.clear();
    }
    std::thread::sleep(Duration::from_millis(80));
    let _ = child.kill();
    let _ = child.wait();

    wait_for_engine_release(&db_path).await;

    let db = open_db(&db_path)
        .await
        .expect("reopen after SIGKILL failed");
    apply_schema(&db).await;

    let mut resp = db
        .query("SELECT id, batch_id FROM doc")
        .await
        .and_then(|r| r.check())
        .unwrap();
    let rows: Vec<DbValue> = resp.take(0).unwrap();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for row in rows {
        let obj = row.into_json_value();
        let batch_id = obj["batch_id"].as_str().unwrap_or("none").to_string();
        *counts.entry(batch_id).or_default() += 1;
    }
    assert_eq!(counts.get("pre"), Some(&1), "sentinel missing: {counts:?}");
    let mut complete_batches = 0;
    for (batch_id, count) in &counts {
        if batch_id == "pre" {
            continue;
        }
        assert_eq!(
            *count, BATCH_SIZE,
            "partial batch {batch_id} survived SIGKILL: {count}/{BATCH_SIZE}"
        );
        complete_batches += 1;
    }
    assert!(
        complete_batches >= 1,
        "expected at least one committed batch: {counts:?}"
    );

    db.query("UPSERT type::record('doc', 'after') CONTENT { title: 'post', body: 'ok', batch_id: 'post' }")
        .await
        .and_then(|r| r.check())
        .unwrap();
    eprintln!("crash_recovery: complete_batches={complete_batches} sentinel=ok post_write=ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn corrupted_or_truncated_db_returns_error_instead_of_panicking() {
    let dir = TempDir::new("store-engine-corrupt");
    let db_path = dir.0.join("state.db");
    {
        let db = open_db(&db_path).await.unwrap();
        apply_schema(&db).await;
        db.query(
            "UPSERT type::record('doc', 'keep') CONTENT { title: 'keep', body: 'important data' }",
        )
        .await
        .and_then(|r| r.check())
        .unwrap();
    }
    wait_for_engine_release(&db_path).await;

    let mut data_files = Vec::new();
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    collect(&p, out);
                } else if p.file_name().and_then(|s| s.to_str()) != Some("LOCK") {
                    out.push(p);
                }
            }
        }
    }
    collect(&db_path, &mut data_files);
    assert!(!data_files.is_empty(), "no SurrealKV files found");

    for f in &data_files {
        let len = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
        if len > 0 {
            let garbage = vec![0xFFu8; len.min(4096) as usize];
            std::fs::write(f, garbage).unwrap();
        }
    }

    match open_db(&db_path).await {
        Err(err) => eprintln!("corrupt_db: returned error as expected: {err}"),
        Ok(db) => {
            let res = db.query("SELECT id FROM doc").await.and_then(|r| r.check());
            eprintln!("corrupt_db: open succeeded, query={res:?}");
            if let Ok(mut resp) = res {
                let rows: Vec<DbValue> = resp.take(0).unwrap_or_default();
                assert!(
                    !rows.is_empty(),
                    "corrupted database silently opened as empty"
                );
            }
        }
    }

    let trunc_dir = TempDir::new("store-engine-trunc");
    let trunc_path = trunc_dir.0.join("state.db");
    {
        let db = open_db(&trunc_path).await.unwrap();
        apply_schema(&db).await;
        for i in 0..50 {
            db.query("UPSERT type::record('doc', $id) CONTENT { title: 't', body: $b }")
                .bind(("id", format!("d-{i}")))
                .bind(("b", "payload ".repeat(200)))
                .await
                .and_then(|r| r.check())
                .unwrap();
        }
    }
    wait_for_engine_release(&trunc_path).await;
    let mut trunc_files = Vec::new();
    collect(&trunc_path, &mut trunc_files);
    let mut largest: Option<(u64, PathBuf)> = None;
    for f in trunc_files {
        let sz = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
        if largest.as_ref().is_none_or(|(best, _)| sz > *best) {
            largest = Some((sz, f));
        }
    }
    if let Some((sz, file)) = largest {
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(sz / 3)
            .unwrap();
        match open_db(&trunc_path).await {
            Err(err) => eprintln!("trunc_db: returned error: {err}"),
            Ok(db) => {
                let mut resp = db
                    .query("SELECT count() AS c FROM doc GROUP ALL")
                    .await
                    .and_then(|r| r.check())
                    .unwrap();
                let val: DbValue = resp.take(0).unwrap();
                eprintln!(
                    "trunc_db: recovered after truncation: {}",
                    json!(val.into_json_value())
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn benchmark_workspace_tracked_files() {
    let Some(workspace) = std::env::var_os("TANDEM_BENCH_WORKSPACE").map(PathBuf::from) else {
        eprintln!("benchmark_workspace_tracked_files: skipped (set TANDEM_BENCH_WORKSPACE)");
        return;
    };

    let output = Command::new("git")
        .current_dir(&workspace)
        .args(["ls-files", "specs/", "sprints/", "knowledgebase/"])
        .output()
        .expect("git ls-files failed");
    assert!(output.status.success());
    let paths: Vec<String> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    assert!(!paths.is_empty());

    let mut total_bytes = 0usize;
    let mut docs = Vec::with_capacity(paths.len());
    for rel in &paths {
        let full = workspace.join(rel);
        if let Ok(body) = std::fs::read_to_string(&full) {
            total_bytes += body.len();
            let title = body
                .lines()
                .find(|l| l.starts_with('#'))
                .unwrap_or(rel)
                .trim_start_matches('#')
                .trim()
                .to_string();
            docs.push((rel.clone(), title, body));
        }
    }

    let dir = TempDir::new("store-engine-bench");
    let db_path = dir.0.join("state.db");
    let db = open_db(&db_path).await.unwrap();
    apply_schema(&db).await;

    let import_start = Instant::now();
    for chunk in docs.chunks(25) {
        let mut sql = String::from("BEGIN TRANSACTION;\n");
        for i in 0..chunk.len() {
            sql.push_str(&format!(
                "UPSERT type::record('doc', $id{i}) CONTENT {{ title: $t{i}, body: $b{i} }} RETURN NONE;\n"
            ));
        }
        sql.push_str("COMMIT TRANSACTION;");
        let mut query = db.query(sql);
        for (i, (rel, title, body)) in chunk.iter().enumerate() {
            query = query
                .bind((format!("id{i}"), rel.clone()))
                .bind((format!("t{i}"), title.clone()))
                .bind((format!("b{i}"), body.clone()));
        }
        query.await.and_then(|r| r.check()).unwrap();
    }
    let import_elapsed = import_start.elapsed();
    let db_bytes = dir_size(&db_path);

    let queries = [
        "surrealkv",
        "authentication token",
        "auto merge",
        "parallel waves",
        "threat model",
        "backup restore",
        "antigravity",
        "release version",
        "sprint capacity",
        "redaction secret",
        "fulltext search",
        "worktree branch",
        "caveman mode",
        "permission mode",
        "staging gate",
        "schema upgrade",
        "hotfix bypass",
        "code cleanup",
        "symlink guard",
        "mcp server",
    ];
    let sql = "SELECT id, title, (search::score(1) * 2 + search::score(2)) AS score FROM doc WHERE title @1@ $q OR body @2@ $q ORDER BY score DESC LIMIT 10";
    let mut latencies_ms = Vec::with_capacity(queries.len());
    let mut total_hits = 0usize;
    for q in queries {
        let t = Instant::now();
        let mut resp = db
            .query(sql)
            .bind(("q", q.to_string()))
            .await
            .and_then(|r| r.check())
            .unwrap();
        let rows: Vec<DbValue> = resp.take(0).unwrap();
        latencies_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        total_hits += rows.len();
    }
    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg_ms = latencies_ms.iter().sum::<f64>() / latencies_ms.len() as f64;
    let p50_ms = latencies_ms[latencies_ms.len() / 2];
    let p95_ms = latencies_ms[(latencies_ms.len() * 95) / 100];

    eprintln!(
        "BENCH: tracked={} imported={} raw_bytes={} db_bytes={} import_ms={:.1} avg_search_ms={:.2} p50_ms={:.2} p95_ms={:.2} total_hits={}",
        paths.len(),
        docs.len(),
        total_bytes,
        db_bytes,
        import_elapsed.as_secs_f64() * 1000.0,
        avg_ms,
        p50_ms,
        p95_ms,
        total_hits
    );
}
