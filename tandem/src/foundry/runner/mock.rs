//! A runner that replays recorded events, for tests and offline runs.

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::mpsc;

use crate::foundry::store::FoundryDb;
use crate::foundry::store::repo::Repo;

use super::ledger::{ModelTokens, write_ledger, write_run};
use super::{
    AgentHandle, AgentRunRequest, AgentRunner, HostCommand, RunEnd, RunnerError, RunnerEvent,
};

/// What a scripted run does in the directory it runs in.
type Effect = Box<dyn FnOnce(&Path) + Send>;

struct Script {
    events: Vec<RunnerEvent>,
    /// Holds the run open after its events until it is stopped.
    hold: bool,
    /// A held run that ends on the first note it gets, as a worker told to save
    /// and stop does.
    until_told: bool,
    end: RunEnd,
    /// Runs when the run starts, as the agent's own work would.
    effect: Option<Effect>,
}

type Recorder = Arc<
    dyn Fn(AgentRunRequest, RunEnd, Vec<ModelTokens>) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

#[derive(Default)]
struct State {
    scripts: VecDeque<Script>,
    requests: Vec<AgentRunRequest>,
    stops: Vec<String>,
    messages: Vec<(String, String)>,
}

/// Replays one queued script per spawn, in order.
#[derive(Clone, Default)]
pub struct MockAgentRunner {
    state: Arc<Mutex<State>>,
    recorder: Option<Recorder>,
}

impl MockAgentRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes each run's ledger rows and `worker_run` row to `repo`, as the sidecar
    /// runner does.
    pub fn recording<D: FoundryDb>(mut self, repo: Repo<D>) -> Self {
        self.recorder = Some(Arc::new(move |req, end, rows| {
            let repo = repo.clone();
            Box::pin(async move {
                let _ = write_ledger(&repo, &req, &rows).await;
                let _ = write_run(&repo, &req, Some(&end), &rows, None).await;
            })
        }));
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn push(&self, events: Vec<RunnerEvent>) {
        self.push_ending(events, RunEnd::success(None));
    }

    pub fn push_ending(&self, events: Vec<RunnerEvent>, end: RunEnd) {
        self.state().scripts.push_back(Script {
            events,
            hold: false,
            until_told: false,
            end,
            effect: None,
        });
    }

    /// Queues a successful run that first calls `effect`, such as writing files.
    pub fn push_effect(&self, events: Vec<RunnerEvent>, effect: impl FnOnce() + Send + 'static) {
        self.push_effect_in(events, |_| effect());
    }

    /// The same, for an effect that depends on where the run happens.
    pub fn push_effect_in(
        &self,
        events: Vec<RunnerEvent>,
        effect: impl FnOnce(&Path) + Send + 'static,
    ) {
        self.state().scripts.push_back(Script {
            events,
            hold: false,
            until_told: false,
            end: RunEnd::success(None),
            effect: Some(Box::new(effect)),
        });
    }

    /// Queues a run that calls `effect`, then ends as `end`.
    pub fn push_effect_ending(&self, end: RunEnd, effect: impl FnOnce() + Send + 'static) {
        self.state().scripts.push_back(Script {
            events: Vec::new(),
            hold: false,
            until_told: false,
            end,
            effect: Some(Box::new(|_: &Path| effect())),
        });
    }

    /// Queues events that run until the run is stopped.
    pub fn push_hold(&self, events: Vec<RunnerEvent>) {
        self.state().scripts.push_back(Script {
            events,
            hold: true,
            until_told: false,
            end: RunEnd::success(None),
            effect: None,
        });
    }

    /// Queues a run that succeeds as soon as it is sent a note.
    pub fn push_until_told(&self) {
        self.state().scripts.push_back(Script {
            events: Vec::new(),
            hold: true,
            until_told: true,
            end: RunEnd::success(None),
            effect: None,
        });
    }

    /// Queues one run from NDJSON event lines.
    pub fn push_ndjson(&self, ndjson: &str) -> Result<(), serde_json::Error> {
        let events = ndjson
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<Vec<RunnerEvent>, _>>()?;
        self.push(events);
        Ok(())
    }

    pub fn requests(&self) -> Vec<AgentRunRequest> {
        self.state().requests.clone()
    }

    pub fn stops(&self) -> Vec<String> {
        self.state().stops.clone()
    }

    /// The notes sent to held runs, as (run id, text).
    pub fn messages(&self) -> Vec<(String, String)> {
        self.state().messages.clone()
    }
}

impl AgentRunner for MockAgentRunner {
    async fn spawn(
        &self,
        req: AgentRunRequest,
        tx: mpsc::Sender<RunnerEvent>,
    ) -> Result<AgentHandle, RunnerError> {
        if req.budget_tokens == Some(0) {
            return Err(RunnerError::OverBudget);
        }
        let script = {
            let mut state = self.state();
            state.requests.push(req.clone());
            state.scripts.pop_front()
        }
        .ok_or_else(|| RunnerError::NoScript(req.run_id.clone()))?;
        let (handle, mut control) = AgentHandle::channel(req.run_id.clone());
        let recorder = self.recorder.clone();
        let state = self.state.clone();
        let cwd = req.cwd.clone();
        tokio::spawn(async move {
            if let Some(effect) = script.effect {
                effect(&cwd);
            }
            let mut rows = Vec::new();
            for event in script.events {
                if let RunnerEvent::Usage {
                    input_tokens,
                    output_tokens,
                    cache_tokens,
                    cost_usd,
                } = &event
                {
                    rows.push(ModelTokens {
                        model: req.model.clone(),
                        input: *input_tokens,
                        output: *output_tokens,
                        cache_read: *cache_tokens,
                        cache_write: 0,
                        cost_usd: *cost_usd,
                        route: None,
                        cost_source: None,
                        price_checked_on: None,
                    });
                }
                if event.droppable() {
                    let _ = tx.try_send(event);
                } else {
                    let _ = tx.send(event).await;
                }
            }
            let end = if script.hold {
                let mut told = false;
                loop {
                    match control.next_command().await {
                        HostCommand::Stop => break,
                        HostCommand::Message(text) => {
                            lock(&state).messages.push((req.run_id.clone(), text));
                            if script.until_told {
                                told = true;
                                break;
                            }
                        }
                    }
                }
                if told {
                    script.end
                } else {
                    RunEnd::preempted(None)
                }
            } else {
                script.end
            };
            drop(tx);
            if let Some(record) = recorder {
                record(req, end.clone(), rows).await;
            }
            control.finish(end);
        });
        Ok(handle)
    }

    async fn checkpoint_and_stop(&self, handle: &AgentHandle) -> Result<(), RunnerError> {
        self.state().stops.push(handle.run_id().to_string());
        handle.request_stop();
        handle.wait().await;
        Ok(())
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}
