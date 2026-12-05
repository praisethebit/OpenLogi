//! Wake an `0x8071` effect engine on the first key press after the firmware
//! dimmed it for inactivity.
//!
//! A lighting claim takes power-mode control and turns on both user-activity
//! events, so the firmware dims and turns off the lighting by itself after its
//! idle timeouts. With power modes held, it does not wake the lighting again:
//! the host must send full power. [`RgbWakeListener`] reports when, and
//! [`wake_rgb`] sends it. The listener also reports when another program
//! gives the clusters back to the firmware, so the host can claim them again.

use std::sync::Arc;
use std::time::Duration;

use futures_lite::StreamExt as _;
use futures_lite::stream::Boxed;
use hidpp::feature::EmittingFeature as _;
use hidpp::feature::rgb_effects::{
    ActivityEventType, RgbEffectsEvent, RgbEffectsFeature, RgbPowerMode, SwControlFlags,
};
use tracing::debug;

use super::rgb::{classify, device};
use super::{WriteError, WriteScope, open_feature};
use crate::SharedChannel;

#[cfg(test)]
mod tests;

/// The `0x8071` user-activity events of one device, and whether it went idle
/// since the last wake.
pub struct RgbWakeListener {
    events: Boxed<RgbEffectsEvent>,
    idle: bool,
    /// Keeps the event subscription registered on the channel.
    _feature: Option<Arc<RgbEffectsFeature>>,
}

impl RgbWakeListener {
    /// Subscribe to the `0x8071` events of the device on `shared`. Events
    /// that arrive before this call are not seen. `available` must reject
    /// retired publications and suspended host I/O.
    pub async fn open(
        shared: &SharedChannel,
        available: impl Fn() -> bool,
    ) -> Result<Self, WriteError> {
        let feature = open_engine(shared, &scope(available)).await?;
        Ok(Self {
            events: feature.listen().boxed(),
            idle: false,
            _feature: Some(feature),
        })
    }

    /// Wait for the next wake. [`RgbWake::AfterIdle`] is the first user
    /// activity after the no-activity timeout. Later activity gives no wake
    /// until the device times out again, so a burst of key presses wakes it
    /// once. [`RgbWake::ControlTaken`] is another client's write that gave
    /// the clusters back to the firmware while the device was active. While
    /// it is idle, such a write gives no wake of its own: the wake after idle
    /// paints again anyway. A listener from [`Self::open`] keeps its
    /// subscription, and so the channel, for as long as it lives: drop it to
    /// stop listening.
    pub async fn next_wake(&mut self) -> Option<RgbWake> {
        loop {
            match self.events.next().await? {
                RgbEffectsEvent::UserActivity(ActivityEventType::NoActivityTimeoutReached) => {
                    debug!("0x8071 lighting idle");
                    self.idle = true;
                }
                RgbEffectsEvent::UserActivity(ActivityEventType::UserActivityDetected) => {
                    debug!(wake = self.idle, "0x8071 user activity");
                    if std::mem::take(&mut self.idle) {
                        return Some(RgbWake::AfterIdle);
                    }
                }
                RgbEffectsEvent::SwControlSetElsewhere(set)
                    if !set.control.contains(SwControlFlags::ALL_CLUSTERS) =>
                {
                    debug!(
                        idle = self.idle,
                        control = set.control.bits(),
                        "another client gave the 0x8071 clusters back to the firmware"
                    );
                    if !self.idle {
                        return Some(RgbWake::ControlTaken);
                    }
                }
                _ => {}
            }
        }
    }
}

/// What a wake from [`RgbWakeListener::next_wake`] asks of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RgbWake {
    /// The device went idle and the user is active again: send full power
    /// with [`wake_rgb`], then paint again.
    AfterIdle,
    /// Another client gave the clusters back to the firmware, which now shows
    /// its own effect: paint again, which claims them back.
    ControlTaken,
}

/// Send full power to the `0x8071` effect engine of the device on `shared`.
/// `available` must reject retired publications and suspended host I/O.
pub async fn wake_rgb(
    shared: &SharedChannel,
    available: impl Fn() -> bool,
) -> Result<(), WriteError> {
    let scope = scope(available);
    let feature = open_engine(shared, &scope).await?;
    scope.check()?;
    feature
        .set_power_mode(RgbPowerMode::FullRgb)
        .await
        .map_err(classify)
}

async fn open_engine(
    shared: &SharedChannel,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<Arc<RgbEffectsFeature>, WriteError> {
    scope
        .read(async {
            let mut device = device(shared.channel(), shared.device_index()).await?;
            open_feature::<RgbEffectsFeature>(&mut device).await
        })
        .await
}

fn scope<A: Fn() -> bool>(available: A) -> WriteScope<impl Fn() -> bool, A> {
    WriteScope {
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        cancelled: || false,
        available,
    }
}
