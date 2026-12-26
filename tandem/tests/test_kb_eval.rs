use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use tandem::foundry::store::FakeFoundryDb;
use tandem::foundry::store::documents::{DocWriteOp, DocumentStore, ExpectedRevision};
use tandem::foundry::store::models::{Actor, ActorKind, DocumentKind, DocumentMediaType};
use tandem::foundry::store::repo::Repo;
use tandem::knowledge::search::{reindex_all, search_kb};

const CORPUS_JSON: &str = include_str!("fixtures/kb-eval/corpus.json");
const QUESTIONS_JSON: &str = include_str!("fixtures/kb-eval/questions.json");

#[derive(Deserialize)]
struct EvalDoc {
    id: String,
    body: String,
}

#[derive(Deserialize)]
struct EvalQuestion {
    split: String,
    query: String,
    expected: Option<String>,
}

fn baseline_scan(corpus: &[EvalDoc], query: &str) -> Vec<String> {
    let q = query.to_ascii_lowercase();
    let mut scored: Vec<(usize, String)> = corpus
        .iter()
        .map(|doc| {
            let body = doc.body.to_ascii_lowercase();
            let count = q
                .split_whitespace()
                .filter(|w| w.len() >= 4 && body.contains(w))
                .count();
            (count, doc.id.clone())
        })
        .filter(|(c, _)| *c > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, id)| id).collect()
}

#[test]
fn eval_fixtures_contain_no_secrets_emails_or_personal_paths() {
    for text in [CORPUS_JSON, QUESTIONS_JSON] {
        assert!(!text.contains("sk-ant-"), "secret token leaked in fixture");
        assert!(!text.contains("/Users/"), "personal mac path in fixture");
        assert!(!text.contains("/home/"), "personal linux path in fixture");
        assert!(!text.contains("@gmail."), "email leaked in fixture");
        assert!(!text.contains("@company."), "email leaked in fixture");
    }
}

#[tokio::test]
async fn kb_search_beats_or_matches_baseline_on_tune_and_holdout_splits() {
    let corpus: Vec<EvalDoc> = serde_json::from_str(CORPUS_JSON).unwrap();
    let questions: Vec<EvalQuestion> = serde_json::from_str(QUESTIONS_JSON).unwrap();
    assert!(questions.len() >= 40, "expected >= 40 eval questions");

    let db = Arc::new(FakeFoundryDb::new());
    let repo = Repo::new(db.clone());
    let store = DocumentStore::new(repo.clone());
    let actor = Actor {
        kind: ActorKind::User,
        id: "eval".to_string(),
    };
    for doc in &corpus {
        store
            .put(
                DocWriteOp {
                    id: doc.id.clone(),
                    kind: DocumentKind::KbNote,
                    media_type: DocumentMediaType::Markdown,
                    body: doc.body.clone(),
                    meta: json!({}),
                    expected: ExpectedRevision::New,
                },
                actor.clone(),
            )
            .await
            .unwrap();
    }
    reindex_all(&repo).await.unwrap();

    for split in ["tune", "holdout"] {
        let qs: Vec<&EvalQuestion> = questions.iter().filter(|q| q.split == split).collect();
        let (mut base_top1, mut base_top5, mut search_top1, mut search_top5) = (0, 0, 0, 0);
        for q in &qs {
            let expected = q.expected.as_deref().unwrap();
            let base = baseline_scan(&corpus, &q.query);
            if base.first().map(String::as_str) == Some(expected) {
                base_top1 += 1;
            }
            if base.iter().take(5).any(|id| id == expected) {
                base_top5 += 1;
            }

            let hits = search_kb(db.as_ref(), &q.query, vec![], None, 10)
                .await
                .unwrap();
            let mut dedup = Vec::new();
            for h in hits {
                if !dedup.contains(&h.document) {
                    dedup.push(h.document);
                }
            }
            if dedup.first().map(String::as_str) == Some(expected) {
                search_top1 += 1;
            }
            if dedup.iter().take(5).any(|id| id == expected) {
                search_top5 += 1;
            }
        }
        eprintln!(
            "kb_eval[{split}]: n={} baseline top1={base_top1} top5={base_top5} | search top1={search_top1} top5={search_top5}",
            qs.len()
        );
        assert!(
            search_top1 >= base_top1 && search_top5 >= base_top5,
            "search regressed on {split}"
        );
        assert!(
            search_top5 * 10 >= qs.len() * 8,
            "search top-5 below 80% on {split}: {search_top5}/{}",
            qs.len()
        );
    }

    for q in questions.iter().filter(|q| q.split == "unanswerable") {
        let hits = search_kb(db.as_ref(), &q.query, vec![], None, 5)
            .await
            .unwrap();
        assert!(
            hits.is_empty(),
            "unexpected hit for unanswerable query {:?}: {hits:?}",
            q.query
        );
    }
}
