//! Per-model session caps (`modelConcurrency`, docs/specs/agent/07.1-model-tiers.md): only `opus` and `sonnet` can be
//! capped; `haiku`, `local` and any other model never wait. While the local model is on, every session of every engine
//! also takes the computer's one turn (docs/specs/agent/07.2-local-model.md, "One session at a time").
use std::sync::{Arc, OnceLock};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::ModelConcurrency;

/// The slots for `opus` and `sonnet`; `None` is no cap. `turn` is the one turn every session waits for while the local
/// model is on; `None` lets sessions run side by side.
#[derive(Clone, Default)]
pub struct ModelSlots {
    opus: Option<Arc<Semaphore>>,
    sonnet: Option<Arc<Semaphore>>,
    turn: Option<Arc<Semaphore>>,
}

/// Holds one slot until it's dropped, however the session's task ends (a panic included).
pub struct ModelSlot(#[allow(dead_code)] Option<OwnedSemaphorePermit>);

impl ModelSlots {
    pub fn new(caps: ModelConcurrency) -> Self {
        let slots = |cap: Option<u32>| cap.map(|n| Arc::new(Semaphore::new(n as usize)));
        Self {
            opus: slots(caps.opus),
            sonnet: slots(caps.sonnet),
            turn: None,
        }
    }

    /// These slots with one turn for the whole computer when `local` is on: every session then runs alone.
    pub fn one_at_a_time(self, local: bool) -> Self {
        Self {
            turn: local.then(|| Arc::new(Semaphore::new(1))),
            ..self
        }
    }

    /// Waits for the computer's turn, in the order sessions asked (tokio's semaphore is fair). With no turn, never waits.
    pub async fn take_turn(&self) -> ModelSlot {
        match &self.turn {
            Some(turn) => {
                if turn.available_permits() == 0 {
                    tracing::info!("A session waits its turn: the local model runs one session at a time");
                }
                // The semaphore is never closed, so this can't fail.
                ModelSlot(turn.clone().acquire_owned().await.ok())
            }
            None => ModelSlot(None),
        }
    }

    /// Whether `model` has a slot free right now, without taking it. A model with no cap of its own always has room.
    pub fn has_room(&self, model: &str) -> bool {
        self.has_room_after(model, 0)
    }

    /// Whether `model` would still have a slot free after `pending` more sessions took theirs.
    pub fn has_room_after(&self, model: &str, pending: u32) -> bool {
        let sem = match model {
            "opus" => &self.opus,
            "sonnet" => &self.sonnet,
            _ => &None,
        };
        sem.as_ref().is_none_or(|s| s.available_permits() > pending as usize)
    }

    /// Waits until `model` has room. A model with no cap of its own is never held.
    pub async fn acquire(&self, model: &str) -> ModelSlot {
        let sem = match model {
            "opus" => &self.opus,
            "sonnet" => &self.sonnet,
            _ => &None,
        };
        match sem {
            // The semaphore is never closed, so this can't fail.
            Some(sem) => ModelSlot(sem.clone().acquire_owned().await.ok()),
            None => ModelSlot(None),
        }
    }
}

static SLOTS: OnceLock<ModelSlots> = OnceLock::new();

/// Hands over the process's one set of slots, built from `cfg.machine.model_concurrency`.
pub fn set_global(slots: ModelSlots) {
    let _ = SLOTS.set(slots);
}

/// The process's slots, once handed over.
pub fn global() -> Option<&'static ModelSlots> {
    SLOTS.get()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn slots(opus: Option<u32>, sonnet: Option<u32>) -> ModelSlots {
        ModelSlots::new(ModelConcurrency { opus, sonnet })
    }

    async fn waits(s: &ModelSlots, model: &str) -> bool {
        tokio::time::timeout(Duration::from_millis(50), s.acquire(model))
            .await
            .is_err()
    }

    #[tokio::test]
    async fn a_second_opus_waits_for_the_first_guard_to_drop() {
        let s = slots(Some(1), None);
        let first = s.acquire("opus").await;
        assert!(waits(&s, "opus").await);
        drop(first);
        assert!(!waits(&s, "opus").await);
    }

    #[tokio::test]
    async fn a_full_opus_cap_holds_no_other_model() {
        let s = slots(Some(1), None);
        let _opus = s.acquire("opus").await;
        for model in ["sonnet", "haiku", "local"] {
            assert!(!waits(&s, model).await, "{model}");
        }
    }

    #[tokio::test]
    async fn has_room_follows_the_slots_without_taking_one() {
        let s = slots(Some(1), None);
        assert!(s.has_room("opus"));
        let first = s.acquire("opus").await;
        assert!(!s.has_room("opus"));
        assert!(s.has_room("sonnet") && s.has_room("haiku"));
        drop(first);
        assert!(s.has_room("opus"));
    }

    #[tokio::test]
    async fn has_room_after_counts_the_sessions_about_to_take_a_slot() {
        let s = slots(Some(2), Some(1));
        // Two free slots: one pending session leaves room, two do not.
        assert!(s.has_room_after("opus", 0));
        assert!(s.has_room_after("opus", 1));
        assert!(!s.has_room_after("opus", 2));
        // A held slot counts the same way as a pending one.
        let _held = s.acquire("opus").await;
        assert!(s.has_room_after("opus", 0));
        assert!(!s.has_room_after("opus", 1));
        // Each capped model is counted on its own slots.
        assert!(s.has_room_after("sonnet", 0));
        assert!(!s.has_room_after("sonnet", 1));
    }

    #[test]
    fn has_room_after_never_limits_an_uncapped_or_other_model() {
        let s = slots(None, Some(1));
        assert!(s.has_room_after("opus", 100));
        for model in ["haiku", "local", "something-else"] {
            assert!(s.has_room_after(model, 100), "{model}");
        }
        // A model that can't be capped ignores a cap on the others.
        assert!(slots(Some(1), Some(1)).has_room_after("haiku", 5));
    }

    #[tokio::test]
    async fn a_cap_of_zero_never_has_room() {
        let s = slots(Some(0), None);
        assert!(!s.has_room("opus"));
        assert!(waits(&s, "opus").await);
    }

    #[tokio::test]
    async fn no_cap_never_waits() {
        let s = slots(None, None);
        let _held = (
            s.acquire("opus").await,
            s.acquire("opus").await,
            s.acquire("sonnet").await,
        );
        assert!(!waits(&s, "opus").await);
    }

    async fn turn_waits(s: &ModelSlots) -> bool {
        tokio::time::timeout(Duration::from_millis(50), s.take_turn())
            .await
            .is_err()
    }

    #[tokio::test]
    async fn with_local_on_every_session_waits_for_the_one_turn() {
        let s = slots(None, None).one_at_a_time(true);
        let first = s.take_turn().await;
        assert!(turn_waits(&s).await);
        drop(first);
        assert!(!turn_waits(&s).await);
    }

    #[tokio::test]
    async fn with_local_off_turns_never_wait() {
        let s = slots(None, None).one_at_a_time(false);
        let _held = (s.take_turn().await, s.take_turn().await);
        assert!(!turn_waits(&s).await);
    }

    #[tokio::test]
    async fn turns_go_in_the_order_sessions_asked() {
        let s = slots(None, None).one_at_a_time(true);
        let first = s.take_turn().await;
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for n in 0..3 {
            let (s, order) = (s.clone(), order.clone());
            tasks.push(tokio::spawn(async move {
                let _turn = s.take_turn().await;
                order.lock().unwrap().push(n);
            }));
            // Each asks before the next.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(first);
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2]);
    }

    #[tokio::test]
    async fn the_turn_is_kept_across_clones_and_beside_the_model_caps() {
        let s = slots(Some(2), None).one_at_a_time(true);
        let _turn = s.clone().take_turn().await;
        assert!(turn_waits(&s).await);
        // The per-model caps are unchanged.
        assert!(s.has_room_after("opus", 1));
    }

    #[tokio::test]
    async fn a_panicking_task_frees_its_slot() {
        let s = slots(None, Some(1));
        let s2 = s.clone();
        let task = tokio::spawn(async move {
            let _slot = s2.acquire("sonnet").await;
            panic!("session blew up");
        });
        assert!(task.await.is_err());
        assert!(!waits(&s, "sonnet").await);
    }
}
