use std::time::Duration;

use futures_lite::stream;
use tokio::sync::mpsc;

use super::*;
use crate::DeviceRoute;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
use crate::replay::ReplayChannelHandle;

const IDLE: RgbEffectsEvent =
    RgbEffectsEvent::UserActivity(ActivityEventType::NoActivityTimeoutReached);
const ACTIVE: RgbEffectsEvent =
    RgbEffectsEvent::UserActivity(ActivityEventType::UserActivityDetected);
/// The receiver slot of the keyboard.
const SLOT: u8 = 3;
/// The index of `0x8071` in the keyboard's feature table.
const RGB: u8 = 8;

/// A keyboard with `0x8071` and no other feature, and the sender of its
/// unsolicited reports.
async fn keyboard() -> (
    SharedChannel,
    ReplayChannelHandle,
    mpsc::UnboundedSender<Vec<u8>>,
) {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(|request| {
        let mut reply = vec![0; 20];
        reply[..4].copy_from_slice(&request[..4]);
        reply[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 1) => reply[4] = 4,
            (0, 0) if request[4..6] == [0x80, 0x71] => reply[4] = RGB,
            (0, 0) => {}
            (RGB, 8) => reply[4..7].copy_from_slice(&request[4..7]),
            _ => return None,
        }
        Some(reply)
    });
    let events = raw.incoming_sender();
    let channel = scripted_channel(raw).await;
    let route = DeviceRoute::Unifying {
        receiver_uid: "rgb-wake".into(),
        slot: SLOT,
    };
    (SharedChannel::new(channel, route), handle, events)
}

/// A listener that sees `events`, then stops.
fn listener(events: Vec<RgbEffectsEvent>) -> RgbWakeListener {
    RgbWakeListener {
        events: stream::iter(events).boxed(),
        idle: false,
        _feature: None,
    }
}

/// Send full power on each wake `listener` reports, as the agent does, and
/// count the full-power writes.
async fn wake_writes(mut listener: RgbWakeListener) -> usize {
    let (shared, handle, _) = keyboard().await;
    while listener.next_wake().await.is_some() {
        wake_rgb(&shared, || true).await.unwrap();
    }
    handle
        .written_reports()
        .iter()
        .filter(|r| r[2] == RGB && r[3] >> 4 == 8 && r[4..6] == [1, 1])
        .count()
}

#[tokio::test]
async fn a_burst_of_activity_after_idle_wakes_once() {
    let mut events = vec![IDLE];
    events.extend([ACTIVE; 8]);
    assert_eq!(wake_writes(listener(events)).await, 1);
}

#[tokio::test]
async fn activity_without_idle_gives_no_wake() {
    assert_eq!(wake_writes(listener(vec![ACTIVE])).await, 0);
}

/// The device's echo of a `manageSwControl` request of another client, with
/// software id `0xf` as the Logitech LampArray service sends: `set` is `1`
/// for a write, `0` for a read.
fn foreign_sw_control(set: u8, control: u8) -> Vec<u8> {
    let mut report = vec![0; 20];
    report[..7].copy_from_slice(&[0x11, SLOT, RGB, 0x5f, set, control, 0x06]);
    report
}

fn activity(active: u8) -> Vec<u8> {
    let mut report = vec![0; 20];
    report[..5].copy_from_slice(&[0x11, SLOT, RGB, 0x10, active]);
    report
}

#[tokio::test]
async fn another_client_taking_the_clusters_back_asks_for_a_paint() {
    let (shared, _handle, reports) = keyboard().await;
    let mut listener = RgbWakeListener::open(&shared, || true).await.unwrap();
    // A read and a claim change nothing; a release while active does.
    for report in [
        foreign_sw_control(0, 0x02),
        foreign_sw_control(1, 0x03),
        foreign_sw_control(1, 0x02),
    ] {
        reports.send(report).unwrap();
    }
    let wake = tokio::time::timeout(Duration::from_secs(5), listener.next_wake())
        .await
        .expect("a release while active gives a wake");
    assert_eq!(wake, Some(RgbWake::ControlTaken));
}

#[tokio::test]
async fn a_release_while_idle_waits_for_the_wake_after_idle() {
    let (shared, _handle, reports) = keyboard().await;
    let mut listener = RgbWakeListener::open(&shared, || true).await.unwrap();
    // Painting while idle would light a keyboard nobody uses.
    for report in [activity(0), foreign_sw_control(1, 0x02), activity(1)] {
        reports.send(report).unwrap();
    }
    let wake = tokio::time::timeout(Duration::from_secs(5), listener.next_wake())
        .await
        .expect("the key press after idle gives a wake");
    assert_eq!(wake, Some(RgbWake::AfterIdle));
}

#[tokio::test]
async fn the_listener_hears_the_activity_events_of_the_device() {
    let (shared, _handle, reports) = keyboard().await;
    let mut listener = RgbWakeListener::open(&shared, || true).await.unwrap();
    for activity in [0, 1] {
        let mut report = vec![0; 20];
        report[..5].copy_from_slice(&[0x11, SLOT, RGB, 0x10, activity]);
        reports.send(report).unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), listener.next_wake())
        .await
        .expect("an idle and an active event give a wake")
        .unwrap();
}
