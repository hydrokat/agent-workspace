//! Canonical Foundry schema. It lives in a `.rs` file because only those ship with
//! the package; `bootstrap` writes a copy to `.factory/schema.surql` for reading.

pub const SCHEMA: &str = r#"-- Canonical Foundry schema. tandem applies it on every open.

DEFINE TABLE OVERWRITE factory_state SCHEMAFULL;
DEFINE FIELD OVERWRITE status ON factory_state TYPE string ASSERT $value INSIDE ['IDLE', 'IDEA_INTAKE', 'PLANNING', 'PLAN_REVIEW', 'EXECUTING_SPRINT', 'VERIFYING', 'CLEANUP', 'HOTFIX_PREEMPT'];
DEFINE FIELD OVERWRITE current_spec ON factory_state TYPE option<string>;
DEFINE FIELD OVERWRITE current_sprint ON factory_state TYPE option<string>;
DEFINE FIELD OVERWRITE max_workers ON factory_state TYPE int;
DEFINE FIELD OVERWRITE preempt_stack ON factory_state TYPE array<object>;
DEFINE FIELD OVERWRITE preempt_stack.* ON factory_state TYPE object FLEXIBLE;
DEFINE FIELD OVERWRITE paused ON factory_state TYPE option<bool>;
DEFINE FIELD OVERWRITE legacy_imported ON factory_state TYPE option<bool>;
DEFINE FIELD OVERWRITE rebase_due ON factory_state TYPE option<array<string>>;

DEFINE TABLE OVERWRITE spec SCHEMAFULL;
DEFINE FIELD OVERWRITE file_path ON spec TYPE string;
DEFINE FIELD OVERWRITE content_hash ON spec TYPE string;
DEFINE FIELD OVERWRITE status ON spec TYPE string;
DEFINE FIELD OVERWRITE progress_pct ON spec TYPE number;
DEFINE FIELD OVERWRITE is_hotfix ON spec TYPE bool;
DEFINE FIELD OVERWRITE staging_url ON spec TYPE option<string>;
DEFINE FIELD OVERWRITE synced_at ON spec TYPE number;

DEFINE TABLE OVERWRITE sprint SCHEMAFULL;
DEFINE FIELD OVERWRITE file_path ON sprint TYPE string;
DEFINE FIELD OVERWRITE content_hash ON sprint TYPE string;
DEFINE FIELD OVERWRITE status ON sprint TYPE string;
DEFINE FIELD OVERWRITE progress_pct ON sprint TYPE number;
DEFINE FIELD OVERWRITE is_hotfix ON sprint TYPE bool;
DEFINE FIELD OVERWRITE staging_url ON sprint TYPE option<string>;
DEFINE FIELD OVERWRITE synced_at ON sprint TYPE number;

DEFINE TABLE OVERWRITE task SCHEMAFULL;
DEFINE FIELD OVERWRITE spec ON task TYPE option<string>;
DEFINE FIELD OVERWRITE sprint ON task TYPE option<string>;
DEFINE FIELD OVERWRITE code ON task TYPE string;
DEFINE FIELD OVERWRITE title ON task TYPE string;
DEFINE FIELD OVERWRITE file_path ON task TYPE option<string>;
DEFINE FIELD OVERWRITE content_hash ON task TYPE option<string>;
DEFINE FIELD OVERWRITE owned_paths ON task TYPE array<string>;
DEFINE FIELD OVERWRITE depends_on ON task TYPE array<string>;
DEFINE FIELD OVERWRITE verify_cmd ON task TYPE option<string>;
DEFINE FIELD OVERWRITE status ON task TYPE string ASSERT $value INSIDE ['QUEUED', 'CODING', 'PR_OPEN', 'IN_REVIEW', 'REMEDIATING', 'WAITING_CI', 'MERGE_READY', 'MERGED', 'BLOCKED_USER', 'FAILED'];
DEFINE FIELD OVERWRITE objectives_done ON task TYPE int;
DEFINE FIELD OVERWRITE objectives_total ON task TYPE int;
DEFINE FIELD OVERWRITE progress_pct ON task TYPE number;
DEFINE FIELD OVERWRITE worktree_path ON task TYPE option<string>;
DEFINE FIELD OVERWRITE branch_name ON task TYPE option<string>;
DEFINE FIELD OVERWRITE retry_count ON task TYPE int;
DEFINE FIELD OVERWRITE review_rounds ON task TYPE int;

DEFINE TABLE OVERWRITE question SCHEMAFULL;
DEFINE FIELD OVERWRITE sprint ON question TYPE option<string>;
DEFINE FIELD OVERWRITE task ON question TYPE option<string>;
DEFINE FIELD OVERWRITE kind ON question TYPE string ASSERT $value INSIDE ['DECISION', 'REVIEW_AMBIGUITY', 'CI_RUNNER_ISSUE'];
DEFINE FIELD OVERWRITE prompt ON question TYPE string;
DEFINE FIELD OVERWRITE options ON question TYPE array<string>;
DEFINE FIELD OVERWRITE answer ON question TYPE option<string>;
DEFINE FIELD OVERWRITE kb_checked_paths ON question TYPE array<string>;
DEFINE FIELD OVERWRITE kb_vagueness_reason ON question TYPE option<string>;
DEFINE FIELD OVERWRITE severity ON question TYPE option<string> ASSERT $value = NONE OR $value INSIDE ['CRITICAL', 'DESTRUCTIVE', 'ESCALATED'];
DEFINE FIELD OVERWRITE status ON question TYPE string ASSERT $value INSIDE ['PENDING', 'ANSWERED', 'DISMISSED'];
DEFINE FIELD OVERWRITE actor ON question TYPE object FLEXIBLE;

DEFINE TABLE OVERWRITE agent_slot SCHEMAFULL;
DEFINE FIELD OVERWRITE slot_index ON agent_slot TYPE int;
DEFINE FIELD OVERWRITE dwarf_name ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE dwarf_role ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE tech_role ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE role ON agent_slot TYPE option<string> ASSERT $value = NONE OR $value INSIDE ['PLANNER', 'CODER', 'REVIEWER', 'INTEGRATOR', 'HOTFIXER'];
DEFINE FIELD OVERWRITE status ON agent_slot TYPE string ASSERT $value INSIDE ['WORKING', 'IDLE_PUB', 'BLOCKED_USER', 'PAUSED_HOTFIX', 'TERMINATED_QUARTERS', 'WAKING_UP', 'ERROR'];
DEFINE FIELD OVERWRITE current_task ON agent_slot TYPE option<string>;
DEFINE FIELD OVERWRITE pid ON agent_slot TYPE option<int>;
DEFINE FIELD OVERWRITE heartbeat_at ON agent_slot TYPE option<number>;
DEFINE FIELD OVERWRITE room ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE pos_x ON agent_slot TYPE int;
DEFINE FIELD OVERWRITE pos_y ON agent_slot TYPE int;
DEFINE FIELD OVERWRITE activity ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE mood ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE last_task ON agent_slot TYPE option<string>;
DEFINE FIELD OVERWRITE prs_merged ON agent_slot TYPE int;
DEFINE INDEX IF NOT EXISTS agent_slot_slot_index ON agent_slot FIELDS slot_index UNIQUE;

DEFINE TABLE OVERWRITE worker_run SCHEMAFULL;
DEFINE FIELD OVERWRITE task ON worker_run TYPE string;
DEFINE FIELD OVERWRITE sprint ON worker_run TYPE option<string>;
DEFINE FIELD OVERWRITE runner_type ON worker_run TYPE string ASSERT $value INSIDE ['LOCAL_WORKTREE', 'GITHUB_ACTIONS', 'GITLAB_CI'];
DEFINE FIELD OVERWRITE external_run_id ON worker_run TYPE option<string>;
DEFINE FIELD OVERWRITE status ON worker_run TYPE string;
DEFINE FIELD OVERWRITE tokens_used ON worker_run TYPE int;
DEFINE FIELD OVERWRITE cost_usd ON worker_run TYPE number;
DEFINE FIELD OVERWRITE log_path ON worker_run TYPE option<string>;
DEFINE FIELD OVERWRITE failure_kind ON worker_run TYPE option<string>;

DEFINE TABLE OVERWRITE pull_request SCHEMAFULL;
DEFINE FIELD OVERWRITE task ON pull_request TYPE option<string>;
DEFINE FIELD OVERWRITE provider ON pull_request TYPE string ASSERT $value INSIDE ['github', 'gitlab'];
DEFINE FIELD OVERWRITE pr_number ON pull_request TYPE int;
DEFINE FIELD OVERWRITE url ON pull_request TYPE string;
DEFINE FIELD OVERWRITE head_branch ON pull_request TYPE string;
DEFINE FIELD OVERWRITE head_sha ON pull_request TYPE string;
DEFINE FIELD OVERWRITE ci_status ON pull_request TYPE string;
DEFINE FIELD OVERWRITE review_status ON pull_request TYPE string;
DEFINE FIELD OVERWRITE staging_status ON pull_request TYPE string;
DEFINE FIELD OVERWRITE state ON pull_request TYPE string ASSERT $value INSIDE ['OPEN', 'MERGED', 'CLOSED'];
DEFINE FIELD OVERWRITE review_rounds ON pull_request TYPE option<int>;
DEFINE FIELD OVERWRITE open_review_issues ON pull_request TYPE option<int>;
DEFINE FIELD OVERWRITE waiting_ci_since ON pull_request TYPE option<number>;

DEFINE TABLE OVERWRITE kb_query_cache SCHEMAFULL;
DEFINE FIELD OVERWRITE query_hash ON kb_query_cache TYPE string;
DEFINE FIELD OVERWRITE query_text ON kb_query_cache TYPE string;
DEFINE FIELD OVERWRITE kb_fingerprint ON kb_query_cache TYPE string;
DEFINE FIELD OVERWRITE resolution ON kb_query_cache TYPE string ASSERT $value INSIDE ['RESOLVED', 'VAGUE', 'NOT_FOUND'];
DEFINE FIELD OVERWRITE answer ON kb_query_cache TYPE option<string>;
DEFINE FIELD OVERWRITE cited_paths ON kb_query_cache TYPE array<string>;
DEFINE FIELD OVERWRITE created_at ON kb_query_cache TYPE number;
DEFINE FIELD OVERWRITE expires_at ON kb_query_cache TYPE number;
DEFINE INDEX IF NOT EXISTS kb_query_cache_query_hash ON kb_query_cache FIELDS query_hash UNIQUE;

DEFINE TABLE OVERWRITE agent_message SCHEMAFULL;
DEFINE FIELD OVERWRITE from_slot ON agent_message TYPE option<int>;
DEFINE FIELD OVERWRITE to_slot ON agent_message TYPE int;
DEFINE FIELD OVERWRITE sprint ON agent_message TYPE option<string>;
DEFINE FIELD OVERWRITE task ON agent_message TYPE option<string>;
DEFINE FIELD OVERWRITE kind ON agent_message TYPE string ASSERT $value INSIDE ['HANDOFF', 'SUMMON', 'REVIEW_REQUEST', 'PR_READY', 'DELIVERY', 'STATUS_NOTE'];
DEFINE FIELD OVERWRITE payload ON agent_message TYPE object FLEXIBLE;
DEFINE FIELD OVERWRITE status ON agent_message TYPE string ASSERT $value INSIDE ['UNREAD', 'ACKED'];
DEFINE FIELD OVERWRITE created_at ON agent_message TYPE number;
DEFINE INDEX IF NOT EXISTS agent_message_to_slot ON agent_message FIELDS to_slot;

DEFINE TABLE OVERWRITE audit_log SCHEMAFULL;
DEFINE FIELD OVERWRITE at ON audit_log TYPE number;
DEFINE FIELD OVERWRITE actor ON audit_log TYPE object FLEXIBLE;
DEFINE FIELD OVERWRITE action ON audit_log TYPE string;
DEFINE FIELD OVERWRITE subject ON audit_log TYPE string;
DEFINE FIELD OVERWRITE details ON audit_log TYPE object FLEXIBLE;

DEFINE TABLE OVERWRITE schema_version SCHEMAFULL;
DEFINE FIELD OVERWRITE version ON schema_version TYPE int;
DEFINE FIELD OVERWRITE migrated_at ON schema_version TYPE number;

DEFINE TABLE OVERWRITE token_ledger SCHEMAFULL;
DEFINE FIELD OVERWRITE run ON token_ledger TYPE option<string>;
DEFINE FIELD OVERWRITE task ON token_ledger TYPE option<string>;
DEFINE FIELD OVERWRITE sprint ON token_ledger TYPE option<string>;
DEFINE FIELD OVERWRITE slot ON token_ledger TYPE option<int>;
DEFINE FIELD OVERWRITE model ON token_ledger TYPE string;
DEFINE FIELD OVERWRITE input_tokens ON token_ledger TYPE int ASSERT $value >= 0;
DEFINE FIELD OVERWRITE output_tokens ON token_ledger TYPE int ASSERT $value >= 0;
DEFINE FIELD OVERWRITE cache_read_tokens ON token_ledger TYPE int ASSERT $value >= 0;
DEFINE FIELD OVERWRITE cache_write_tokens ON token_ledger TYPE int ASSERT $value >= 0;
DEFINE FIELD OVERWRITE cost_usd ON token_ledger TYPE number;
DEFINE FIELD OVERWRITE at ON token_ledger TYPE number;
DEFINE INDEX IF NOT EXISTS token_ledger_sprint ON token_ledger FIELDS sprint;
DEFINE INDEX IF NOT EXISTS token_ledger_at ON token_ledger FIELDS at;

DEFINE TABLE OVERWRITE review_cycle SCHEMAFULL;
DEFINE FIELD OVERWRITE task ON review_cycle TYPE string;
DEFINE FIELD OVERWRITE pull_request ON review_cycle TYPE string;
DEFINE FIELD OVERWRITE head_sha ON review_cycle TYPE string;
DEFINE FIELD OVERWRITE round ON review_cycle TYPE int;
DEFINE FIELD OVERWRITE verdict ON review_cycle TYPE string ASSERT $value INSIDE ['PASS', 'CHANGES_REQUESTED', 'BLOCKED'];
DEFINE FIELD OVERWRITE blocking_issues ON review_cycle TYPE int;
DEFINE FIELD OVERWRITE summary ON review_cycle TYPE option<string>;
DEFINE FIELD OVERWRITE reviewer_slot ON review_cycle TYPE option<int>;
DEFINE FIELD OVERWRITE at ON review_cycle TYPE number;
DEFINE INDEX IF NOT EXISTS review_cycle_pull_request ON review_cycle FIELDS pull_request;

DEFINE TABLE OVERWRITE deploy_run SCHEMAFULL;
DEFINE FIELD OVERWRITE sprint ON deploy_run TYPE string;
DEFINE FIELD OVERWRITE status ON deploy_run TYPE string ASSERT $value INSIDE ['PENDING', 'DEPLOYING', 'PROBING', 'HEALTHY', 'FAILED', 'TIMED_OUT'];
DEFINE FIELD OVERWRITE workflow ON deploy_run TYPE option<string>;
DEFINE FIELD OVERWRITE external_run_id ON deploy_run TYPE option<string>;
DEFINE FIELD OVERWRITE health_url ON deploy_run TYPE option<string>;
DEFINE FIELD OVERWRITE http_status ON deploy_run TYPE option<int>;
DEFINE FIELD OVERWRITE version ON deploy_run TYPE option<string>;
DEFINE FIELD OVERWRITE error_log ON deploy_run TYPE option<string>;
DEFINE FIELD OVERWRITE started_at ON deploy_run TYPE number;
DEFINE FIELD OVERWRITE finished_at ON deploy_run TYPE option<number>;

DEFINE TABLE OVERWRITE idea SCHEMAFULL;
DEFINE FIELD OVERWRITE title ON idea TYPE string;
DEFINE FIELD OVERWRITE text ON idea TYPE string;
DEFINE FIELD OVERWRITE status ON idea TYPE string ASSERT $value INSIDE ['INBOX', 'ASSESSING', 'ASSESSED', 'CHOSEN', 'REJECTED'];
DEFINE FIELD OVERWRITE feasibility_path ON idea TYPE option<string>;
DEFINE FIELD OVERWRITE verdict ON idea TYPE option<string>;
DEFINE FIELD OVERWRITE effort ON idea TYPE option<string>;
DEFINE FIELD OVERWRITE risks ON idea TYPE array<string> DEFAULT [];
DEFINE FIELD OVERWRITE options ON idea TYPE array<string>;
DEFINE FIELD OVERWRITE chosen_option ON idea TYPE option<int>;
DEFINE FIELD OVERWRITE spec ON idea TYPE option<string>;
DEFINE FIELD OVERWRITE actor ON idea TYPE object FLEXIBLE;
DEFINE FIELD OVERWRITE created_at ON idea TYPE number;

DEFINE TABLE OVERWRITE document SCHEMAFULL;
DEFINE FIELD OVERWRITE kind ON document TYPE string ASSERT $value INSIDE ['spec_impl', 'spec_task', 'spec_index', 'sprint', 'sprint_doc', 'kb_note', 'kb_index', 'other'];
DEFINE FIELD OVERWRITE body ON document TYPE string ASSERT string::len($value) <= 2097152;
DEFINE FIELD OVERWRITE media_type ON document TYPE string ASSERT $value INSIDE ['text/markdown', 'text/html', 'text/plain', 'application/json'];
DEFINE FIELD OVERWRITE content_hash ON document TYPE string ASSERT string::len($value) == 64;
DEFINE FIELD OVERWRITE revision ON document TYPE int ASSERT $value >= 1;
DEFINE FIELD OVERWRITE deleted ON document TYPE option<bool>;
DEFINE FIELD OVERWRITE meta ON document TYPE object FLEXIBLE;
DEFINE FIELD OVERWRITE updated_by ON document TYPE object FLEXIBLE;
DEFINE FIELD OVERWRITE updated_at ON document TYPE number;
DEFINE INDEX IF NOT EXISTS document_kind ON document FIELDS kind;

DEFINE TABLE OVERWRITE document_revision SCHEMAFULL;
DEFINE FIELD OVERWRITE document ON document_revision TYPE string;
DEFINE FIELD OVERWRITE revision ON document_revision TYPE int ASSERT $value >= 1;
DEFINE FIELD OVERWRITE body ON document_revision TYPE string ASSERT string::len($value) <= 2097152;
DEFINE FIELD OVERWRITE content_hash ON document_revision TYPE string ASSERT string::len($value) == 64;
DEFINE FIELD OVERWRITE deleted ON document_revision TYPE option<bool>;
DEFINE FIELD OVERWRITE actor ON document_revision TYPE object FLEXIBLE;
DEFINE FIELD OVERWRITE at ON document_revision TYPE number;
DEFINE INDEX IF NOT EXISTS document_revision_document ON document_revision FIELDS document;
DEFINE INDEX IF NOT EXISTS document_revision_doc_rev ON document_revision FIELDS document, revision UNIQUE;

DEFINE TABLE OVERWRITE workspace_meta SCHEMAFULL;
DEFINE FIELD OVERWRITE authority ON workspace_meta TYPE string ASSERT $value INSIDE ['files', 'store'];
DEFINE FIELD OVERWRITE workspace_id ON workspace_meta TYPE string;
DEFINE FIELD OVERWRITE migrated_at ON workspace_meta TYPE option<number>;
DEFINE FIELD OVERWRITE migration ON workspace_meta TYPE option<object> FLEXIBLE;

DEFINE ANALYZER OVERWRITE kb_en TOKENIZERS class, punct FILTERS lowercase, snowball(english);

DEFINE TABLE OVERWRITE kb_chunk SCHEMAFULL;
DEFINE FIELD OVERWRITE document ON kb_chunk TYPE string;
DEFINE FIELD OVERWRITE kind ON kb_chunk TYPE string;
DEFINE FIELD OVERWRITE title ON kb_chunk TYPE string;
DEFINE FIELD OVERWRITE heading_path ON kb_chunk TYPE string;
DEFINE FIELD OVERWRITE body ON kb_chunk TYPE string;
DEFINE FIELD OVERWRITE start_line ON kb_chunk TYPE int;
DEFINE FIELD OVERWRITE end_line ON kb_chunk TYPE int;
DEFINE FIELD OVERWRITE text_hash ON kb_chunk TYPE string;
DEFINE INDEX IF NOT EXISTS kb_chunk_document ON kb_chunk FIELDS document;
DEFINE INDEX IF NOT EXISTS kb_chunk_title_ft ON kb_chunk FIELDS title FULLTEXT ANALYZER kb_en BM25 HIGHLIGHTS;
DEFINE INDEX IF NOT EXISTS kb_chunk_heading_ft ON kb_chunk FIELDS heading_path FULLTEXT ANALYZER kb_en BM25 HIGHLIGHTS;
DEFINE INDEX IF NOT EXISTS kb_chunk_body_ft ON kb_chunk FIELDS body FULLTEXT ANALYZER kb_en BM25 HIGHLIGHTS;

DEFINE TABLE OVERWRITE doc_link SCHEMAFULL;
DEFINE FIELD OVERWRITE from_doc ON doc_link TYPE string;
DEFINE FIELD OVERWRITE to_doc ON doc_link TYPE string;
DEFINE FIELD OVERWRITE link_text ON doc_link TYPE string;
DEFINE FIELD OVERWRITE kind ON doc_link TYPE string ASSERT $value INSIDE ['markdown', 'wikilink'];
DEFINE INDEX IF NOT EXISTS doc_link_from ON doc_link FIELDS from_doc;
DEFINE INDEX IF NOT EXISTS doc_link_to ON doc_link FIELDS to_doc;
"#;
