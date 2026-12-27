//! Live event hub: every event gets a sequence number and stays in a bounded
//! replay buffer, so a client that reconnects with `since` misses nothing.

use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use tokio::sync::broadcast;

/// Events kept for replay. A client further behind than this gets `resync`.
pub const REPLAY_CAPACITY: usize = 4096;

/// Live events a subscriber may fall behind before it is cut off. Smaller than
/// the replay buffer, so a cut-off client can usually reconnect with `since`.
pub const LIVE_CAPACITY: usize = 256;

/// What a subscriber starts from.
pub enum Start {
    /// Send these stored events, then follow the live receiver.
    Replay(Vec<String>),
    /// The client's position is unknown here: it must refetch state.
    Resync,
}

pub struct EventHub {
    boot: String,
    tx: broadcast::Sender<(u64, String)>,
    state: Mutex<Buffer>,
}

struct Buffer {
    last_seq: u64,
    events: VecDeque<(u64, String)>,
    /// Text streamed so far by each session's running turn.
    in_flight: HashMap<String, InFlight>,
}

/// A running turn's text so far, and the seq of the last delta it includes.
/// A client that shows `text` continues with the deltas after `seq`.
#[derive(Clone, Debug, serde::Serialize)]
pub struct InFlight {
    pub turn: i64,
    pub text: String,
    pub seq: u64,
}

impl Buffer {
    /// Stamp `event` with the next `seq`, store it and broadcast it on `tx`.
    fn publish(&mut self, tx: &broadcast::Sender<(u64, String)>, mut event: Value) -> u64 {
        self.last_seq += 1;
        let seq = self.last_seq;
        if let Value::Object(map) = &mut event {
            map.insert("seq".into(), seq.into());
        }
        let text = event.to_string();
        if self.events.len() == REPLAY_CAPACITY {
            self.events.pop_front();
        }
        self.events.push_back((seq, text.clone()));
        // Sent under the lock so subscribe() never sees an event twice or not at all.
        let _ = tx.send((seq, text));
        seq
    }
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl EventHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(LIVE_CAPACITY);
        Self {
            boot: uuid::Uuid::new_v4().to_string(),
            tx,
            state: Mutex::new(Buffer {
                last_seq: 0,
                events: VecDeque::with_capacity(REPLAY_CAPACITY),
                in_flight: HashMap::new(),
            }),
        }
    }

    /// Identifies this daemon run; sequence numbers restart with it.
    pub fn boot_id(&self) -> &str {
        &self.boot
    }

    pub fn last_seq(&self) -> u64 {
        self.state.lock().unwrap().last_seq
    }

    /// Stamp `event` with the next `seq`, store it and broadcast it.
    pub fn publish(&self, event: Value) -> u64 {
        self.state.lock().unwrap().publish(&self.tx, event)
    }

    /// Publish a `chat_delta` for `session_id`'s running `turn` and add it to
    /// the turn's snapshot, in one step so the two always agree.
    pub fn publish_delta(&self, session_id: &str, turn: i64, text: &str) -> u64 {
        let mut st = self.state.lock().unwrap();
        let seq = st.publish(
            &self.tx,
            serde_json::json!({"type": "chat_delta", "session_id": session_id, "turn": turn, "text": text}),
        );
        let snap = st
            .in_flight
            .entry(session_id.to_string())
            .or_insert_with(|| InFlight {
                turn,
                text: String::new(),
                seq,
            });
        if snap.turn != turn {
            snap.turn = turn;
            snap.text.clear();
        }
        snap.text.push_str(text);
        snap.seq = seq;
        seq
    }

    /// Drop `session_id`'s running-turn snapshot and publish `event`, the one
    /// that ends the turn, in one step: a client sees the snapshot or the event.
    pub fn finish_turn(&self, session_id: &str, event: Option<Value>) -> Option<u64> {
        let mut st = self.state.lock().unwrap();
        st.in_flight.remove(session_id);
        event.map(|e| st.publish(&self.tx, e))
    }

    /// The running turn of `session_id`, if it has streamed any text.
    pub fn in_flight(&self, session_id: &str) -> Option<InFlight> {
        self.state
            .lock()
            .unwrap()
            .in_flight
            .get(session_id)
            .cloned()
    }

    /// Publish that session `session_id` is now in `status`.
    pub fn session_status(&self, session_id: &str, status: crate::store::SessionStatus) -> u64 {
        self.publish(
            serde_json::json!({"type": "session_status", "session_id": session_id, "status": status}),
        )
    }

    /// Subscribe from `since` (the last seq the client saw in run `boot`).
    /// Returns the last seq at subscription time, where to start, and the live receiver.
    pub fn subscribe(
        &self,
        since: Option<u64>,
        boot: Option<&str>,
    ) -> (u64, Start, broadcast::Receiver<(u64, String)>) {
        let st = self.state.lock().unwrap();
        let rx = self.tx.subscribe();
        let start = match (since, boot) {
            (Some(since), Some(b)) if b == self.boot => {
                let oldest = st
                    .events
                    .front()
                    .map(|(s, _)| *s)
                    .unwrap_or(st.last_seq + 1);
                if since > st.last_seq || since + 1 < oldest {
                    Start::Resync
                } else {
                    Start::Replay(
                        st.events
                            .iter()
                            .filter(|(s, _)| *s > since)
                            .map(|(_, t)| t.clone())
                            .collect(),
                    )
                }
            }
            (Some(_), _) => Start::Resync,
            (None, _) => Start::Replay(Vec::new()),
        };
        (st.last_seq, start, rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn replayed(start: Start) -> Vec<u64> {
        match start {
            Start::Replay(events) => events
                .iter()
                .map(|t| {
                    serde_json::from_str::<Value>(t).unwrap()["seq"]
                        .as_u64()
                        .unwrap()
                })
                .collect(),
            Start::Resync => panic!("expected replay"),
        }
    }

    #[test]
    fn publish_stamps_increasing_seq_and_replays_after_since() {
        let hub = EventHub::new();
        assert_eq!(hub.publish(json!({"type": "a"})), 1);
        assert_eq!(hub.publish(json!({"type": "b"})), 2);
        assert_eq!(hub.publish(json!({"type": "c"})), 3);
        let (last, start, _rx) = hub.subscribe(Some(1), Some(hub.boot_id()));
        assert_eq!(last, 3);
        assert_eq!(replayed(start), vec![2, 3]);
    }

    #[test]
    fn a_position_the_hub_cannot_vouch_for_means_resync() {
        let hub = EventHub::new();
        hub.publish(json!({"type": "a"}));
        let boot = hub.boot_id().to_string();
        assert!(matches!(
            hub.subscribe(Some(1), Some("old-boot")).1,
            Start::Resync
        ));
        assert!(matches!(hub.subscribe(Some(1), None).1, Start::Resync));
        assert!(matches!(
            hub.subscribe(Some(9), Some(&boot)).1,
            Start::Resync
        ));
        for _ in 0..REPLAY_CAPACITY {
            hub.publish(json!({"type": "a"}));
        }
        assert!(matches!(
            hub.subscribe(Some(0), Some(&boot)).1,
            Start::Resync
        ));
        assert_eq!(
            replayed(hub.subscribe(Some(1), Some(&boot)).1).len(),
            REPLAY_CAPACITY
        );
    }

    #[test]
    fn a_running_turn_can_be_resumed_from_its_snapshot_until_it_ends() {
        let hub = EventHub::new();
        assert!(hub.in_flight("s1").is_none());
        hub.publish_delta("s1", 3, "Hel");
        hub.publish(json!({"type": "other"}));
        let seq = hub.publish_delta("s1", 3, "lo");
        hub.publish_delta("s2", 1, "x");
        let snap = hub.in_flight("s1").expect("turn in flight");
        assert_eq!((snap.turn, snap.text.as_str(), snap.seq), (3, "Hello", seq));

        hub.finish_turn("s1", Some(json!({"type": "chat_message"})));
        assert!(hub.in_flight("s1").is_none());
        assert_eq!(hub.in_flight("s2").unwrap().text, "x");
    }

    #[test]
    fn a_new_subscriber_without_since_starts_live() {
        let hub = EventHub::new();
        hub.publish(json!({"type": "a"}));
        assert!(replayed(hub.subscribe(None, None).1).is_empty());
    }
}
