//! Who takes a task: an idle agent with the right role, then one that was despawned
//! for idling, then a new one while fewer than `max_workers` agents are busy.
//! Otherwise the task waits.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::json;

use super::state_machine::OrchestratorError;
use super::storage;
use super::supervisor::slot_role;
use crate::foundry::store::models::*;
use crate::foundry::store::repo::Repo;
use crate::foundry::store::{FoundryDb, FoundryDbError, Table};
use crate::mcp::foundry_agents::{allocate_unique_dwarf_name, default_room_for_role, dwarf_title};

/// The Guildmaster's slot, which is never staffed, despawned or counted.
pub const GUILDMASTER_SLOT: u32 = 0;
pub const WAITING_NOTE: &str = "waiting for a free slot";
/// Another process changing the roster at the same moment makes a write start over.
const MAX_ATTEMPTS: u32 = 50;
const RETRY_PAUSE: Duration = Duration::from_millis(5);

/// The roster as one atomic change sees it.
pub struct Roster {
    pub slots: Vec<AgentSlot>,
    pub state: FactoryState,
    pub now: f64,
}

impl Roster {
    /// Agents that count against the limit: working or waking up.
    pub fn busy(&self) -> u32 {
        self.slots.iter().filter(|slot| counts(slot)).count() as u32
    }

    pub fn is_full(&self) -> bool {
        self.busy() >= self.state.max_workers
    }

    /// A hotfix is stopping the workers and has not taken over yet. Their tasks are
    /// queued again already, and must not be started by anyone else.
    fn hotfix_is_pausing(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.status == SlotStatus::PausedHotfix)
    }

    pub fn next_index(&self) -> u32 {
        self.slots
            .iter()
            .map(|slot| slot.slot_index)
            .max()
            .map_or(1, |index| index.saturating_add(1))
    }

    /// Names in use, by agents that can be called back too.
    pub fn names(&self) -> HashSet<String> {
        self.slots
            .iter()
            .filter(|slot| {
                slot.status != SlotStatus::TerminatedQuarters || slot.despawned_at.is_some()
            })
            .map(|slot| slot.dwarf_name.to_ascii_lowercase())
            .chain(["balin copperbrow".to_string()])
            .collect()
    }

    /// The Guildmaster with its waiting note set or cleared, when that changes it.
    pub(super) fn waiting_note(&self, waiting: bool) -> Option<AgentSlot> {
        let mut slot = self
            .slots
            .iter()
            .find(|slot| slot.slot_index == GUILDMASTER_SLOT)?
            .clone();
        let noted = slot.bubble.as_deref() == Some(WAITING_NOTE);
        if noted == waiting {
            return None;
        }
        slot.bubble = waiting.then(|| WAITING_NOTE.to_string());
        Some(slot)
    }
}

fn counts(slot: &AgentSlot) -> bool {
    slot.slot_index != GUILDMASTER_SLOT
        && matches!(slot.status, SlotStatus::Working | SlotStatus::WakingUp)
}

/// Idle and free to take work.
pub fn is_idle(slot: &AgentSlot) -> bool {
    slot.slot_index != GUILDMASTER_SLOT
        && slot.status == SlotStatus::IdlePub
        && slot.current_task.is_none()
}

/// Despawned for idling, not dismissed by the user: work calls it back.
pub fn can_be_called_back(slot: &AgentSlot) -> bool {
    slot.slot_index != GUILDMASTER_SLOT
        && slot.status == SlotStatus::TerminatedQuarters
        && slot.despawned_at.is_some()
        && slot.current_task.is_none()
}

/// Gives `slot` the task and forgets its idle time and what it reported before.
pub fn assign(slot: &mut AgentSlot, task: &str, status: SlotStatus) {
    slot.status = status;
    slot.current_task = Some(task.to_string());
    slot.idle_since = None;
    slot.despawned_at = None;
    slot.bubble = None;
    slot.heartbeat_at = None;
}

/// Reads the roster, lets `decide` choose, and writes the slots it returns in one
/// step. When another process changed the roster in between, it starts over, so
/// two of them can never take the same place.
pub async fn change_roster<D: FoundryDb, T>(
    repo: &Repo<D>,
    mut decide: impl FnMut(&Roster) -> (T, Vec<AgentSlot>),
) -> Result<T, FoundryDbError> {
    let mut attempt = 0;
    loop {
        let written = {
            let _writes = repo.write_guard().await;
            let revision = repo
                .get::<StaffingRecord>(STAFFING_ID)
                .await?
                .map(|record| record.revision);
            let roster = Roster {
                slots: {
                    let mut slots: Vec<AgentSlot> = repo.list().await?;
                    slots.sort_by_key(|slot| slot.slot_index);
                    slots
                },
                state: repo
                    .get::<FactoryState>(FACTORY_STATE_ID)
                    .await?
                    .unwrap_or_default(),
                now: repo.now(),
            };
            let (outcome, changed) = decide(&roster);
            if changed.is_empty() {
                return Ok(outcome);
            }
            let mut writes = Vec::with_capacity(changed.len() + 1);
            for slot in changed {
                writes.push(repo.upsert_write(slot)?);
            }
            writes.push(repo.upsert_write(StaffingRecord {
                id: STAFFING_ID.to_string(),
                revision: revision.unwrap_or(0) + 1,
            })?);
            let check = (Table::Staffing, STAFFING_ID.to_string(), revision);
            repo.db()
                .apply_checked(writes, vec![check])
                .await
                .map(|()| outcome)
        };
        match written {
            Err(error) if error.is_conflict() && attempt < MAX_ATTEMPTS => {
                attempt += 1;
                tokio::time::sleep(RETRY_PAUSE * attempt.min(10)).await;
            }
            done => return done,
        }
    }
}

/// The technical role a new agent gets.
const fn tech_role(role: SlotRole) -> &'static str {
    match role {
        SlotRole::Planner => "planner",
        SlotRole::Coder => "backend developer",
        SlotRole::Reviewer => "qa engineer",
        SlotRole::Integrator => "integrator / qa",
        SlotRole::Hotfixer => "hotfixer",
    }
}

fn new_agent(roster: &Roster, role: SlotRole) -> AgentSlot {
    let index = roster.next_index();
    let tech_role = tech_role(role);
    let room = match role {
        SlotRole::Planner => "ARCHIVES",
        SlotRole::Reviewer => "BASTION",
        _ => default_room_for_role(tech_role),
    };
    AgentSlot {
        id: format!("slot-{index}"),
        slot_index: index,
        dwarf_name: allocate_unique_dwarf_name(&roster.names(), index),
        dwarf_role: dwarf_title(tech_role).to_string(),
        tech_role: tech_role.to_string(),
        role: Some(role),
        status: SlotStatus::IdlePub,
        current_task: None,
        pid: None,
        heartbeat_at: None,
        room: room.to_string(),
        pos_x: 0,
        pos_y: 0,
        activity: String::new(),
        mood: "upbeat".to_string(),
        last_task: None,
        prs_merged: 0,
        repo_id: None,
        cli: None,
        model: None,
        tools: Vec::new(),
        bubble: None,
        convo_log: vec![format!("Spawned in {room}")],
        idle_since: None,
        despawned_at: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Reused,
    CalledBack,
    Spawned,
}

/// Finds an agent with `role` for `task` and marks it working on it. `None` when
/// `max_workers` agents are busy: the task waits for one of them to finish.
pub async fn staff<D: FoundryDb>(
    repo: &Repo<D>,
    task: &str,
    role: SlotRole,
) -> Result<Option<AgentSlot>, OrchestratorError> {
    let staffed = change_roster(repo, |roster| {
        // A slot a hotfix took from its worker is free for the hotfix's own runs.
        let preempting = roster.state.status == FactoryStatus::HotfixPreempt;
        if !preempting && roster.hotfix_is_pausing() {
            return (None, Vec::new());
        }
        if roster.is_full() {
            return (None, roster.waiting_note(true).into_iter().collect());
        }
        let with_role = |slot: &&AgentSlot| slot_role(slot) == Some(role);
        let free = |slot: &&AgentSlot| {
            is_idle(slot)
                || (preempting
                    && slot.status == SlotStatus::PausedHotfix
                    && slot.current_task.is_none())
        };
        let mut agents = roster.slots.iter().filter(with_role);
        let (mut slot, source) = if let Some(slot) = agents.clone().find(free) {
            (slot.clone(), Source::Reused)
        } else if let Some(slot) = agents.find(|slot| can_be_called_back(slot)) {
            (slot.clone(), Source::CalledBack)
        } else {
            (new_agent(roster, role), Source::Spawned)
        };
        assign(&mut slot, task, SlotStatus::Working);
        let mut changed = vec![slot.clone()];
        changed.extend(roster.waiting_note(false));
        (Some((slot, source)), changed)
    })
    .await
    .map_err(storage)?;
    let Some((slot, source)) = staffed else {
        return Ok(None);
    };
    let action = match source {
        Source::Reused => None,
        Source::CalledBack => Some("foundry.agent.called_back"),
        Source::Spawned => Some("foundry.agent.spawn"),
    };
    if let Some(action) = action {
        repo.audit(
            Actor {
                kind: ActorKind::System,
                id: "staffing".to_string(),
            },
            action,
            &slot.id,
            json!({ "role": slot.tech_role, "dwarf_name": slot.dwarf_name, "task_id": task }),
        )
        .await
        .map_err(storage)?;
    }
    Ok(Some(slot))
}
