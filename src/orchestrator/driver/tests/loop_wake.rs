//! The project loop's wake (`spawn.rs`): a kick ends the sleep, a burst is one pass, and what raises it. There are
//! two kicks, each with its own floor: the fast one (a run's end, and the like) and the background one (a push),
//! floored much further out since a push can be an echo of this computer's own write (`work_signal.rs`).
use super::*;
use crate::orchestrator::driver::spawn::run_until_kicked;
use std::time::Duration;
use tokio::time::Instant;

/// Runs the loop over no projects (a pass is instant) until `want` passes, notifying the fast kick at `kicks` and the
/// background kick at `background` (offsets from the start); returns each pass's offset from the start.
async fn pass_times(
    poll: Duration,
    kicks: &[(Duration, u32)],
    background: &[(Duration, u32)],
    want: u32,
) -> Vec<Duration> {
    let mut rig = rig(1, &[]);
    let kick = rig.machine.links.work.kick_handle();
    let bg = rig.machine.links.work.background_kick_handle();
    let start = Instant::now();
    let seen = Mutex::new(Vec::new());
    let drive = |notify: Arc<tokio::sync::Notify>, at_times: &[(Duration, u32)]| {
        let at_times = at_times.to_vec();
        async move {
            for (at, times) in at_times {
                tokio::time::sleep_until(start + at).await;
                for _ in 0..times {
                    notify.notify_one();
                }
            }
            std::future::pending::<()>().await
        }
    };
    let driver = async {
        tokio::join!(drive(kick.clone(), kicks), drive(bg.clone(), background));
    };
    let looping = run_until_kicked(&mut rig.machine, poll, &kick, &bg, |n| {
        seen.lock().unwrap().push(start.elapsed());
        n >= want
    });
    tokio::select! {
        () = looping => {}
        () = driver => {}
    }
    seen.into_inner().unwrap()
}

const S: fn(u64) -> Duration = Duration::from_secs;
// Kept in step with `spawn.rs`'s private consts; a change there should update these too.
const KICK_FLOOR: Duration = Duration::from_secs(1);
const BACKGROUND_KICK_FLOOR: Duration = Duration::from_secs(12);

#[tokio::test(start_paused = true)]
async fn a_kick_ends_the_sleep_at_once_and_a_burst_is_one_pass_a_floor_on() {
    // pass 1 at the first tick; a kick at 5 s runs at once (not at 30 s); two kicks at 5.5 s make one pass, at the
    // fast floor; the next beat is a period after that pass.
    let kicks = [(S(5), 1), (Duration::from_millis(5500), 2)];
    let times = pass_times(S(30), &kicks, &[], 4).await;
    assert_eq!(times, vec![S(0), S(5), S(5) + KICK_FLOOR, S(5) + KICK_FLOOR + S(30)]);
}

#[tokio::test(start_paused = true)]
async fn without_a_kick_the_beat_is_the_period() {
    let times = pass_times(S(30), &[], &[], 3).await;
    assert_eq!(times, vec![S(0), S(30), S(60)]);
}

#[tokio::test(start_paused = true)]
async fn kicks_in_a_steady_stream_cannot_make_passes_closer_than_the_fast_floor() {
    let kicks: Vec<_> = (1..=40).map(|i| (Duration::from_millis(100 * i), 1)).collect();
    let times = pass_times(S(30), &kicks, &[], 5).await;
    assert!(times.windows(2).skip(1).all(|w| w[1] - w[0] >= KICK_FLOOR), "{times:?}");
}

#[tokio::test(start_paused = true)]
async fn a_background_wake_ends_the_sleep_at_once_and_a_burst_is_one_pass_a_floor_on() {
    // Mirrors `a_kick_ends_the_sleep_at_once_and_a_burst_is_one_pass_a_floor_on`, but on the background kick's own,
    // much wider floor: this is what turns a chain of self-induced push echoes into one pass, not one a second.
    let first = BACKGROUND_KICK_FLOOR + S(5);
    let wakes = [(first, 1), (first + Duration::from_millis(500), 2)];
    let times = pass_times(S(90), &[], &wakes, 4).await;
    assert_eq!(
        times,
        vec![
            S(0),
            first,
            first + BACKGROUND_KICK_FLOOR,
            first + BACKGROUND_KICK_FLOOR + S(90)
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn background_wakes_in_a_steady_stream_cannot_make_passes_closer_than_its_own_floor() {
    // A fast, repeated echo of the kind the store's broadcast pushes could cause (`work_signal.rs`'s doc comment):
    // bounded by the background floor, not the fast one.
    let wakes: Vec<_> = (1..=40).map(|i| (Duration::from_secs(3 * i), 1)).collect();
    let times = pass_times(S(90), &[], &wakes, 5).await;
    assert!(
        times.windows(2).skip(1).all(|w| w[1] - w[0] >= BACKGROUND_KICK_FLOOR),
        "{times:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_fast_kick_right_after_a_background_pass_only_waits_out_the_fast_floor() {
    // `last_pass` is one clock shared by both kinds, but each kick is checked against its own floor: the long
    // background floor that just elapsed doesn't leak into the short one the next fast kick waits out.
    let bg_pass_at = BACKGROUND_KICK_FLOOR + S(5);
    let wakes = [(bg_pass_at, 1)];
    let kicks = [(bg_pass_at + Duration::from_millis(100), 1)];
    let times = pass_times(S(90), &kicks, &wakes, 3).await;
    assert_eq!(times, vec![S(0), bg_pass_at, bg_pass_at + KICK_FLOOR]);
}

#[tokio::test(start_paused = true)]
async fn a_fast_kick_is_not_held_up_by_a_background_wake_waiting_out_its_floor() {
    // A push just after a pass waits out the background floor; a person's Approve meanwhile doesn't wait with it, and
    // its pass answers the push too.
    let kicks = [(S(3), 1)];
    let wakes = [(S(2), 1)];
    let times = pass_times(S(90), &kicks, &wakes, 3).await;
    assert_eq!(times, vec![S(0), S(3), S(93)]);
}

#[tokio::test(start_paused = true)]
async fn the_beat_goes_on_while_a_background_wake_waits_out_its_floor() {
    let times = pass_times(S(5), &[], &[(S(2), 1)], 3).await;
    assert_eq!(times, vec![S(0), S(5), S(10)]);
}

#[tokio::test]
async fn a_run_ending_raises_the_wake_and_an_unkicked_sender_does_not() {
    use crate::orchestrator::driver::{RunEnd, RunEndSender};
    use futures_util::FutureExt;
    let end = || RunEnd {
        token: "t".into(),
        outcome: crate::backlog::runs::RunOutcome::Merged,
        result: json!({}),
    };
    let work = crate::work_signal::WorkSignals::default();
    let kick = work.kick_handle();
    let (plain, _rx) = RunEndSender::channel();
    plain.send(end());
    assert!(kick.notified().now_or_never().is_none());
    let (kicking, mut rx) = RunEndSender::channel();
    kicking.kicking(kick.clone()).send(end());
    assert!(kick.notified().now_or_never().is_some());
    assert!(rx.try_recv().is_ok(), "the end is still sent");
}
