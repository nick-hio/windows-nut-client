//! In-memory dashboard history. Never used for shutdown decisions.
use crate::nut::{Power, Sample};
use serde::Serialize;
use std::collections::VecDeque;

const DAY: i64 = 86_400_000;
const LIMIT: usize = 6000;

#[derive(Clone, Copy, Serialize)]
pub struct Point {
    at: i64,
    power: Power,
    battery: Option<f64>,
    load: Option<f64>,
    gap: bool,
}

#[derive(Default)]
pub struct History {
    points: VecDeque<Point>,
    latest: Option<Point>,
}

impl History {
    pub fn record(&mut self, at: i64, sample: &Sample, poll_seconds: u64) {
        let previous = self.latest.as_ref().or(self.points.back());
        let gap = previous.is_some_and(|p| at - p.at > (poll_seconds as i64 + 8) * 1000);
        if previous.is_some_and(|p| at < p.at) {
            self.points.clear();
            self.latest = None;
        }
        let point = Point {
            at,
            power: sample.power,
            battery: sample.battery_percent,
            load: sample.load_percent,
            gap,
        };
        // Retain every transition, including missing metrics, and a reading
        // every 30 seconds in steady state. Keep the newest poll separately.
        if gap
            || self.points.back().is_none_or(|p| {
                p.power != point.power
                    || p.battery.is_some() != point.battery.is_some()
                    || p.load.is_some() != point.load.is_some()
            })
        {
            // Keep the last confirmed reading before the transition or gap.
            if let Some(last) = self.latest.take() {
                self.points.push_back(last);
            }
            self.points.push_back(point);
        } else if self.points.back().is_some_and(|p| at - p.at >= 30_000) {
            self.points.push_back(point);
            self.latest = None;
        } else {
            self.latest = Some(point);
        }
        while self.points.len() >= LIMIT || self.points.front().is_some_and(|p| at - p.at > DAY) {
            self.points.pop_front();
        }
    }

    pub fn snapshot(&self) -> Vec<Point> {
        self.points.iter().chain(&self.latest).copied().collect()
    }
}

#[test]
fn retains_transitions_and_latest_but_bounds_history() {
    let mut history = History::default();
    let mut sample = Sample {
        power: Power::Online,
        ..Default::default()
    };
    for t in 0..10 {
        history.record(t * 1000, &sample, 1);
    }
    assert_eq!(history.snapshot().len(), 2);
    sample.power = Power::OnBattery;
    history.record(10_000, &sample, 1);
    history.record(30_000, &sample, 1);
    assert_eq!(history.snapshot()[1].at, 9000);
    assert!(history.snapshot()[3].gap);
    for t in 31..10000 {
        sample.power = if t % 2 == 0 {
            Power::Online
        } else {
            Power::OnBattery
        };
        history.record(t * 1000, &sample, 1);
    }
    assert!(history.snapshot().len() <= LIMIT);
    history.record(DAY * 2, &sample, 1);
    assert_eq!(history.snapshot().len(), 1);
    history.record(0, &sample, 1);
    assert_eq!(history.snapshot()[0].at, 0);
}
