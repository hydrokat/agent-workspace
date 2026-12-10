use crate::factory::FactoryError;
use crate::factory::events::{Event, append, redact_event};
use crate::factory::machine::EventData;
use crate::factory::model::Actor;
use crate::factory::redact::RedactContext;
use crate::factory::run::get_run;
use crate::factory::store::{FactoryStore, current_time};

/// Appends an `agent.*` audit event for an SDK agent to the factory event log.
pub fn record_agent_event(
    store: &FactoryStore,
    run_id: &str,
    actor: &Actor,
    data: &EventData,
) -> Result<(), FactoryError> {
    store.ensure()?;
    let idea = get_run(store, run_id)
        .ok()
        .flatten()
        .map(|r| r.idea)
        .unwrap_or_default();
    let ev = Event::from_data(
        current_time(),
        actor.clone(),
        idea,
        Some(run_id.to_string()),
        data,
    )?;
    append(
        &store.events_path(),
        &store.lock_path(),
        &[redact_event(ev, &RedactContext::from_env())],
    )?;
    Ok(())
}
