use crate::models::{RunEvent, RunProgressCounts};
use tokio::sync::broadcast;

#[derive(Clone)]
pub struct EventHub {
    sender: broadcast::Sender<RunEvent>,
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl EventHub {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(2048);
        Self { sender }
    }

    pub fn publish(&self, event: RunEvent) {
        let _ = self.sender.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<RunEvent> {
        self.sender.subscribe()
    }
}

pub fn make_event(
    seq: i64,
    run_id: &str,
    revision: i64,
    event_type: &str,
    entry_id: Option<&str>,
    payload: serde_json::Value,
    counts: RunProgressCounts,
) -> RunEvent {
    RunEvent {
        seq,
        run_id: run_id.to_string(),
        revision,
        at: chrono::Utc::now().to_rfc3339(),
        event_type: event_type.to_string(),
        entry_id: entry_id.map(|s| s.to_string()),
        payload,
        counts,
    }
}
