//! Canonical Foundry schema. It lives in a `.rs` file because only those ship with
//! the package; `bootstrap` writes a copy to `.factory/schema.surql` for reading.

pub const SCHEMA: &str = r#"-- Canonical Foundry schema. tandem applies it on every open.

DEFINE TABLE OVERWRITE factory_state SCHEMAFULL;
DEFINE FIELD OVERWRITE status ON factory_state TYPE string;
DEFINE FIELD OVERWRITE current_spec ON factory_state TYPE option<string>;
DEFINE FIELD OVERWRITE current_sprint ON factory_state TYPE option<string>;
DEFINE FIELD OVERWRITE max_workers ON factory_state TYPE int;
DEFINE FIELD OVERWRITE preempt_stack ON factory_state TYPE array<object>;
DEFINE FIELD OVERWRITE preempt_stack.* ON factory_state TYPE object FLEXIBLE;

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
DEFINE FIELD OVERWRITE status ON task TYPE string;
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
DEFINE FIELD OVERWRITE status ON question TYPE string ASSERT $value INSIDE ['PENDING', 'ANSWERED'];
DEFINE FIELD OVERWRITE actor ON question TYPE object FLEXIBLE;

DEFINE TABLE OVERWRITE agent_slot SCHEMAFULL;
DEFINE FIELD OVERWRITE slot_index ON agent_slot TYPE int;
DEFINE FIELD OVERWRITE dwarf_name ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE dwarf_role ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE tech_role ON agent_slot TYPE string;
DEFINE FIELD OVERWRITE status ON agent_slot TYPE string ASSERT $value INSIDE ['WORKING', 'IDLE_PUB', 'BLOCKED_USER', 'PAUSED_HOTFIX', 'TERMINATED_QUARTERS', 'WAKING_UP'];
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
"#;
