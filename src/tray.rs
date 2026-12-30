//! Derive tray feedback from fresh monitor data without making shell calls on the poller.
use crate::{
    monitor::Action,
    nut::{Power, Sample},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Tray {
    power: Power,
    alert_power: Option<Power>,
    charge: Option<u8>,
    minutes: Option<u32>,
    pending: bool,
    paused: bool,
    countdown_start: Option<tokio::time::Instant>,
    mains_restored: bool,
    outage: bool,
    on_backup: bool,
    expired: bool,
}

impl Tray {
    pub fn previous_for(
        config: &std::sync::Arc<crate::config::Config>,
        last: Option<Self>,
    ) -> Option<Self> {
        use std::{cell::Cell, sync::Arc};
        thread_local! {
            static SOURCE: Cell<Option<Arc<crate::config::Config>>> = const { Cell::new(None) };
        }
        let old = SOURCE.replace(Some(config.clone()))?;
        last.filter(|_| Arc::ptr_eq(&old, config) || crate::history::same_source(&old, config))
    }

    pub fn from_live(live: &crate::monitor::Live, previous: Option<Self>) -> Self {
        if live.on_backup && live.checking_feeds() && live.tray_action() == Action::AwaitingMetric {
            return Self::during_poll(&live.sample, previous);
        }
        let mut tray = Self::new(&live.sample, live.tray_action(), previous);
        tray.on_backup = live.on_backup;
        // Show the missing reading immediately, but preserve alert history
        // across one failed poll unless contact-loss protection has started.
        if live.first_miss && !tray.pending {
            tray.alert_power = previous.and_then(|p| p.alert_power);
            tray.on_backup = previous.is_some_and(|p| p.on_backup);
            tray.pending = previous.is_some_and(|p| p.pending);
        }
        if tray.pending {
            // The control ID changes after a gap even if the same timer
            // resumes. The original start time survives that interruption.
            tray.countdown_start = live
                .countdown_start()
                .or_else(|| previous.and_then(|p| p.countdown_start));
        }
        tray
    }

    // Refresh the icon and tip while backups are pending. Only a complete
    // decision can change the alert history or say which feed is active.
    pub fn during_poll(sample: &Sample, previous: Option<Self>) -> Self {
        let reading = Self::new(sample, Action::Idle, previous);
        Self {
            power: reading.power,
            charge: reading.charge,
            minutes: reading.minutes,
            expired: false,
            ..previous.unwrap_or(Self {
                alert_power: None,
                outage: false,
                ..reading
            })
        }
    }

    fn new(sample: &Sample, action: Action, previous: Option<Self>) -> Self {
        use Power::*;
        let mains_restored = sample.mains_restored();
        // A missing metric pauses the same countdown. Don't notify again
        // when the value becomes available on the next poll.
        let pending = action == Action::Pending
            || (action == Action::AwaitingMetric
                && sample.power == OnBattery
                && previous.is_some_and(|p| p.pending));
        // Calibration alone is not an outage. Preserve a real outage
        // through calibration until the UPS confirms mains power.
        let outage = match sample.power {
            OnBattery | LowBattery | ForcedShutdown => true,
            Calibrating | Unknown if !mains_restored => previous.is_some_and(|p| p.outage),
            _ => false,
        };
        Self {
            power: sample.power,
            alert_power: Some(sample.power),
            mains_restored,
            outage,
            on_backup: false,
            expired: false,
            charge: sample.battery_percent.map(|n| n.round() as u8),
            minutes: sample.runtime_seconds.map(|n| (n / 60.) as u32),
            pending,
            paused: sample.power == Unknown || action == Action::AwaitingMetric,
            countdown_start: None,
        }
    }

    // Hide old readings while preserving the last confirmed transition
    // for the first real poll after a gap (including sleep).
    pub fn expire(self) -> Self {
        Self {
            expired: true,
            ..self
        }
    }

    pub fn tip(self) -> String {
        if self.expired {
            return "Windows NUT Client\nUPS readings expired".into();
        }
        let state = match self.power {
            Power::Online => "Online",
            Power::OnBattery => "On battery",
            Power::LowBattery => "Low battery",
            Power::ForcedShutdown => "Forced shutdown",
            Power::Calibrating => "Calibrating",
            Power::Unknown => "UPS unavailable",
        };
        let mut text = format!("Windows NUT Client\n{state}");
        if let Some(charge) = self.charge {
            text.push_str(&format!(" · {charge}%"));
        }
        if let Some(minutes) = self.minutes {
            text.push_str(&if minutes == 0 {
                " · <1 min".into()
            } else {
                format!(" · {minutes} min")
            });
        }
        text
    }

    pub fn alert(self, previous: Option<Self>) -> Option<&'static str> {
        use Power::*;
        if self.expired || self.alert_power != Some(self.power) {
            return None;
        }
        if self.mains_restored && previous.is_some_and(|p| p.outage) {
            return Some("Mains power restored.");
        }
        let last = previous.and_then(|p| p.alert_power);
        let protection_changed = matches!(self.power, LowBattery | ForcedShutdown)
            && previous.is_some_and(|p| p.on_backup != self.on_backup);
        if last != Some(self.power) || protection_changed {
            match self.power {
                OnBattery if self.pending => {
                    return Some(
                        "UPS is running on battery. Countdown started. Open the dashboard for details.",
                    );
                }
                OnBattery => return Some("UPS is running on battery."),
                LowBattery if self.on_backup => {
                    return Some("Main UPS battery is low. A backup UPS reported online.");
                }
                ForcedShutdown if self.on_backup => {
                    return Some("Main UPS requested shutdown. A backup UPS reported online.");
                }
                LowBattery => return Some("UPS battery is low."),
                ForcedShutdown => return Some("UPS requested forced shutdown."),
                Unknown if self.pending => {
                    return Some("UPS readings unavailable. Contact loss countdown started.");
                }
                Unknown => return Some("UPS readings unavailable. Check the connection."),
                Online | Calibrating if self.mains_restored && last == Some(Unknown) => {
                    return Some("UPS connection restored. Power is online.");
                }
                _ => {}
            }
        }
        let continued = previous
            .is_some_and(|p| p.pending && (!p.paused || p.countdown_start == self.countdown_start));
        (self.pending && !continued).then_some("Countdown started. Open the dashboard for details.")
    }

    // Top-down BGRA icon. A dim segment shows unused capacity. Gray with a
    // white cross indicates loss of telemetry, distinct from an empty battery.
    pub fn pixels(self) -> [u32; 1024] {
        let mut pixels = [0; 1024];
        let (power, charge) = if self.expired {
            (Power::Unknown, None)
        } else {
            (self.power, self.charge)
        };
        let color = match power {
            Power::Online => 0xff26cd92,
            Power::OnBattery => 0xffffbb45,
            Power::Calibrating => 0xff619eff,
            Power::LowBattery | Power::ForcedShutdown => 0xffff534c,
            Power::Unknown => 0xff8996ae,
        };
        for y in 1..31usize {
            for x in 5..27usize {
                let body = y < 28 && ((6..26).contains(&x) || (2..27).contains(&y));
                if !body && !(11..21).contains(&x) {
                    continue;
                }
                pixels[(31 - y) * 32 + x] = if (8..24).contains(&x) && (4..25).contains(&y) {
                    let marker = if power == Power::Unknown {
                        x.abs_diff(y) < 2 || (31 - x).abs_diff(y) < 2
                    } else {
                        charge.is_none() && (10..22).contains(&x) && (13..17).contains(&y)
                    };
                    if marker {
                        0xffffffff
                    } else if charge.is_some_and(|c| (y - 4) * 100 < 21 * c as usize) {
                        color
                    } else {
                        0xff243049
                    }
                } else {
                    color
                };
            }
        }
        pixels
    }
}

#[test]
fn tray_transitions() {
    let mut sample = Sample {
        power: Power::Online,
        battery_percent: Some(50.),
        runtime_seconds: Some(615.),
        ..Default::default()
    };
    let online = Tray::new(&sample, Action::Idle, None);
    assert!(online.alert(None).is_none());
    assert!(online.tip().contains("50% · 10 min"));
    sample.power = Power::OnBattery;
    let outage = Tray::new(&sample, Action::Idle, None);
    assert!(outage.alert(Some(online)).is_some());
    for power in [Power::LowBattery, Power::ForcedShutdown] {
        let mut live = crate::monitor::Live::default();
        live.sample.power = power;
        live.on_backup = true;
        let interim = Tray::during_poll(&live.sample, Some(online));
        assert!(interim.alert(Some(online)).is_none());
        let protected = Tray::from_live(&live, Some(interim));
        assert!(
            protected
                .alert(Some(interim))
                .unwrap()
                .contains("backup UPS")
        );
        assert_eq!(Tray::during_poll(&live.sample, Some(protected)), protected);
        live.on_backup = false;
        let exposed = Tray::from_live(&live, Some(protected));
        assert!(exposed.alert(Some(protected)).is_some());
        assert!(exposed.alert(Some(exposed)).is_none());
        assert!(
            protected
                .alert(Some(exposed))
                .unwrap()
                .contains("backup UPS")
        );
    }
    let combined = Tray::new(&sample, Action::Pending, None);
    let message = combined.alert(Some(online)).unwrap();
    assert!(message.contains("battery") && message.contains("Countdown"));
    assert!(combined.alert(Some(combined)).is_none());
    let gap = Tray::new(&sample, Action::AwaitingMetric, Some(combined));
    assert!(gap.alert(Some(combined)).is_none());
    assert!(combined.alert(Some(gap)).is_none());
    assert!(combined.alert(Some(outage)).is_some());
    // CreateIcon takes rows from the top. Check the terminal and the
    // direction in which a half-full battery fills.
    let pixels = online.pixels();
    assert_ne!(pixels[32 + 12], 0);
    assert_eq!(pixels[32 + 6], 0);
    assert_ne!(pixels[30 * 32 + 6], 0);
    assert_eq!(pixels[24 * 32 + 12], pixels[32 + 12]);
    assert_ne!(pixels[8 * 32 + 12], pixels[32 + 12]);
    assert_ne!(online.pixels(), outage.pixels());
    let missing = Tray {
        charge: None,
        ..online
    };
    let empty = Tray {
        charge: Some(0),
        ..online
    };
    assert_eq!(missing.pixels()[16 * 32 + 15], 0xffffffff);
    assert_ne!(missing.pixels(), empty.pixels());
    assert_ne!(
        missing.pixels(),
        Tray::new(&Sample::default(), Action::Idle, None).pixels()
    );
    sample.battery_percent = Some(25.);
    let falling = Tray::new(&sample, Action::Idle, None);
    assert_ne!(falling.pixels(), outage.pixels());
    assert!(falling.alert(Some(outage)).is_none());
    assert!(online.alert(Some(falling)).is_some());
    sample.power = Power::Calibrating;
    sample.status = Some("OL CAL".into());
    let restored = Tray::new(&sample, Action::Idle, None);
    assert_eq!(restored.alert(Some(falling)), Some("Mains power restored."));
    assert!(online.alert(Some(restored)).is_none());
    sample.status = Some("OB CAL".into());
    let during_outage = Tray::new(&sample, Action::Idle, Some(falling));
    assert_eq!(
        restored.alert(Some(during_outage)),
        Some("Mains power restored.")
    );
    let self_test = Tray::new(&sample, Action::Idle, Some(online));
    assert!(restored.alert(Some(self_test)).is_none());
    let lost = Tray::new(&Sample::default(), Action::Idle, None);
    assert!(lost.alert(Some(falling)).is_some());
    assert!(lost.alert(Some(lost)).is_none());
    let disconnected = Tray::new(&Sample::default(), Action::Idle, Some(falling));
    assert_eq!(
        restored.alert(Some(disconnected)),
        Some("Mains power restored.")
    );
}

#[test]
fn expired_readings_hide_charge_without_inventing_connection_changes() {
    let mut sample = Sample {
        power: Power::Online,
        battery_percent: Some(78.),
        runtime_seconds: Some(900.),
        ..Default::default()
    };
    let online = Tray::new(&sample, Action::Idle, None);
    let expired = online.expire();
    let lost = Tray::new(&Sample::default(), Action::Idle, None);
    assert_eq!(expired.pixels(), lost.pixels());
    assert_eq!(expired.tip(), "Windows NUT Client\nUPS readings expired");
    assert_eq!(expired.expire(), expired);
    assert!(expired.alert(Some(online)).is_none());
    assert!(online.alert(Some(expired)).is_none());
    assert!(lost.alert(Some(expired)).is_some());
    sample.power = Power::OnBattery;
    let outage = Tray::new(&sample, Action::Pending, None);
    assert_eq!(
        online.alert(Some(outage.expire())),
        Some("Mains power restored.")
    );
    assert!(outage.alert(Some(outage.expire())).is_none());
}

#[test]
fn switching_ups_resets_tray_transitions() {
    use crate::config::{Secrets, parse};
    use std::sync::Arc;
    let example = || parse(include_str!("../config.example.yaml"), &Secrets::test()).unwrap();
    let outage = Tray::new(
        &Sample {
            power: Power::OnBattery,
            ..Default::default()
        },
        Action::Idle,
        None,
    );
    let first = Arc::new(example());
    Tray::previous_for(&first, None);
    let mut changed = example();
    changed.poll_seconds += 1;
    assert_eq!(
        Tray::previous_for(&Arc::new(changed), Some(outage)),
        Some(outage)
    );
    let mut other = example();
    other.nut.ups = "second".into();
    assert_eq!(Tray::previous_for(&Arc::new(other), Some(outage)), None);
}
