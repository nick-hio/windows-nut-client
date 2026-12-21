use crate::{
    config::{Config, Secrets, Shutdown},
    log,
    nut::{self, Power, Sample},
};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    process::Command,
    time::{Instant, sleep, timeout},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    #[default]
    Idle,
    Pending,
    DryRun,
    Shutdown,
    Sent,
    LocalError,
}

#[derive(Default, Clone, Serialize)]
pub struct Decision {
    pub action: Action,
    pub remaining_seconds: Option<f64>,
}

#[derive(Default)]
struct Rule {
    since: Option<Instant>,
    pending: Option<Instant>,
    sent: bool,
    retry_at: Option<Instant>,
}

impl Rule {
    fn clear_timers(&mut self) {
        self.since = None;
        self.pending = None;
    }

    fn evaluate(&mut self, m: &Shutdown, state: &Sample, now: Instant) -> Decision {
        use Action::*;
        let decision = |action| Decision {
            action,
            remaining_seconds: None,
        };
        if matches!(state.power, Power::Online | Power::Unknown) {
            self.clear_timers();
            if state.power == Power::Online {
                *self = Self::default();
            }
            return decision(Idle);
        }
        if self.sent {
            return decision(Sent);
        }
        let elapsed = now.duration_since(*self.since.get_or_insert(now)).as_secs();
        let urgent = matches!(state.power, Power::ForcedShutdown | Power::LowBattery);
        let triggered = m.on_battery_seconds.is_some_and(|s| elapsed >= s)
            || m.battery_below
                .zip(state.battery_percent)
                .is_some_and(|(n, v)| v <= f64::from(n))
            || m.runtime_below_seconds
                .zip(state.runtime_seconds)
                .is_some_and(|(n, v)| v <= n as f64);
        if !urgent && !triggered {
            self.pending = None;
            return decision(Idle);
        }
        let left = m.delay_seconds as f64
            - now
                .duration_since(*self.pending.get_or_insert(now))
                .as_secs_f64();
        if !urgent && left > 0.0 {
            return Decision {
                action: Pending,
                remaining_seconds: Some(left),
            };
        }
        if self.retry_at.is_some_and(|t| t > now) {
            return decision(LocalError);
        }
        Decision {
            action: if m.dry_run { DryRun } else { Shutdown },
            remaining_seconds: Some(0.0),
        }
    }
}

fn command(system: &Path) -> Command {
    let mut cmd = Command::new(system.join("shutdown.exe"));
    cmd.args(["/s", "/t", "0"]);
    cmd
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(7);

async fn dispatch() -> Result<(), String> {
    let root = std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?;
    let mut cmd = command(&PathBuf::from(root).join("System32"));
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = cmd.status().await.map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(status.to_string())
    }
}

#[derive(Default)]
pub struct Live {
    pub sample: Sample,
    pub error: Option<String>,
    decision: Decision,
    checked: Option<SystemTime>,
}

impl Live {
    fn fresh(&self, config: &Config) -> bool {
        self.checked
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age <= Duration::from_secs(config.poll_seconds + 8))
    }

    pub fn current(&self, config: &Config) -> Sample {
        if self.fresh(config) {
            self.sample.clone()
        } else {
            Sample::default()
        }
    }

    pub fn decision(&self, sample: &Sample) -> Decision {
        if sample.power == Power::Unknown {
            return Decision::default();
        }
        self.decision.clone()
    }
}

type Reading = Result<Sample, String>;

async fn read(config: &Config, secrets: &Secrets) -> Reading {
    let start = SystemTime::now();
    let limit = Duration::from_secs(5);
    let sample = timeout(limit, nut::read(&config.nut, secrets))
        .await
        .map_err(|_| "NUT timed out")?
        .map_err(|e| e.to_string())?;
    // A suspended host may wake with an old reply still buffered.
    if !start.elapsed().is_ok_and(|age| age <= limit) {
        return Err("NUT response expired".into());
    }
    if sample.power == Power::Unknown {
        return Err("Missing or ambiguous UPS status".into());
    }
    Ok(sample)
}

pub async fn run(config: Arc<Config>, secrets: Arc<Secrets>, dir: PathBuf, live: Arc<Mutex<Live>>) {
    let mut rule = Rule::default();
    loop {
        let reading = read(&config, &secrets).await;
        rule.apply(&config, &dir, &live, reading, dispatch).await;
        sleep(Duration::from_secs(config.poll_seconds)).await;
    }
}

impl Rule {
    async fn apply<F: Future<Output = Result<(), String>>>(
        &mut self,
        config: &Config,
        dir: &Path,
        live: &Mutex<Live>,
        reading: Reading,
        send: impl FnOnce() -> F,
    ) {
        let (sample, error) = match reading {
            Ok(sample) => (sample, None),
            Err(err) => (Sample::default(), Some(err)),
        };
        {
            let mut state = live.lock().unwrap();
            if !state.fresh(config) {
                self.clear_timers();
            }
            if state.sample.power != sample.power || state.error != error {
                log::record(
                    dir,
                    format_args!("UPS {:?} {}", sample.power, error.as_deref().unwrap_or("")),
                );
            }
            state.decision = self.evaluate(&config.shutdown, &sample, Instant::now());
            state.sample = sample;
            state.error = error;
            state.checked = Some(SystemTime::now());
            if state.decision.action != Action::Shutdown {
                return;
            }
        }
        log::record(dir, "Local shutdown requested");
        let result = timeout(COMMAND_TIMEOUT, send())
            .await
            .unwrap_or_else(|_| Err("command timed out".into()));
        let action = match result {
            Ok(()) => {
                self.sent = true;
                log::record(dir, "Shutdown command succeeded");
                Action::Sent
            }
            Err(err) => {
                self.retry_at = Some(Instant::now() + Duration::from_secs(30));
                log::record(dir, format_args!("Shutdown failed: {err}"));
                Action::LocalError
            }
        };
        live.lock().unwrap().decision.action = action;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    fn example() -> Config {
        parse(include_str!("../config.example.yaml"), &Secrets::test()).unwrap()
    }

    #[test]
    fn thresholds_require_continuous_samples() {
        let mut config = example();
        let m = &mut config.shutdown;
        m.on_battery_seconds = Some(10);
        m.delay_seconds = 5;
        m.dry_run = false;
        let mut rule = Rule::default();
        let start = Instant::now();
        let mut check = |seconds, power, charge, runtime| {
            rule.evaluate(
                m,
                &Sample {
                    power,
                    battery_percent: charge,
                    runtime_seconds: runtime,
                    ..Default::default()
                },
                start + Duration::from_secs(seconds),
            )
        };
        use Action::*;
        use Power::*;
        assert_eq!(check(0, OnBattery, None, None).action, Idle);
        assert_eq!(
            check(10, OnBattery, None, None).remaining_seconds,
            Some(5.0)
        );
        assert_eq!(check(11, Unknown, None, None).action, Idle);
        assert_eq!(check(15, OnBattery, None, None).action, Idle);
        assert_eq!(check(16, OnBattery, Some(25.0), None).action, Pending);
        assert_eq!(check(17, Online, None, None).action, Idle);
        assert_eq!(check(21, OnBattery, None, Some(300.0)).action, Pending);
        assert_eq!(check(26, OnBattery, None, Some(299.0)).action, Shutdown);
        assert_eq!(check(27, Unknown, None, None).action, Idle);
    }

    #[test]
    fn urgent_dry_run_retry_and_latch() {
        let mut config = example();
        let m = &mut config.shutdown;
        let now = Instant::now();
        let mut rule = Rule::default();
        for power in [Power::ForcedShutdown, Power::LowBattery] {
            let sample = Sample {
                power,
                ..Default::default()
            };
            m.dry_run = true;
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::DryRun);
            m.dry_run = false;
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::Shutdown);
            rule.retry_at = Some(now + Duration::from_secs(30));
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::LocalError);
            assert_eq!(
                rule.evaluate(m, &sample, now + Duration::from_secs(30))
                    .action,
                Action::Shutdown
            );
            rule.sent = true;
            rule.evaluate(m, &Sample::default(), now);
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::Sent);
            rule.evaluate(
                m,
                &Sample {
                    power: Power::Online,
                    ..Default::default()
                },
                now,
            );
        }
    }

    #[test]
    fn stale_telemetry_cannot_request_shutdown() {
        let live = Live {
            checked: Some(SystemTime::now() - Duration::from_secs(14)),
            sample: Sample {
                power: Power::LowBattery,
                ..Default::default()
            },
            ..Default::default()
        };
        let sample = live.current(&example());
        assert_eq!(sample.power, Power::Unknown);
        assert_eq!(live.decision(&sample).action, Action::Idle);
    }

    fn sample(power: Power) -> Reading {
        Ok(Sample {
            power,
            ..Default::default()
        })
    }

    #[tokio::test(start_paused = true)]
    async fn only_live_rules_dispatch_and_success_latches_until_online() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut calls = 0;
        use Power::*;
        for (seconds, power, dry_run, expected) in [
            (0, LowBattery, true, Action::DryRun),
            (1, LowBattery, false, Action::LocalError),
            (29, LowBattery, false, Action::LocalError),
            (1, LowBattery, false, Action::Sent),
            (1, Unknown, false, Action::Idle),
            (1, LowBattery, false, Action::Sent),
            (1, Online, false, Action::Idle),
            (1, ForcedShutdown, false, Action::Sent),
        ] {
            sleep(Duration::from_secs(seconds)).await;
            config.shutdown.dry_run = dry_run;
            rule.apply(&config, dir.path(), &live, sample(power), || async {
                calls += 1;
                if calls == 1 {
                    Err("simulated failure".into())
                } else {
                    Ok(())
                }
            })
            .await;
            assert_eq!(live.lock().unwrap().decision.action, expected);
        }
        assert_eq!(calls, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn hung_command_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        config.shutdown.dry_run = false;
        let live = Mutex::new(Live::default());
        let start = Instant::now();
        Rule::default()
            .apply(
                &config,
                dir.path(),
                &live,
                sample(Power::ForcedShutdown),
                std::future::pending,
            )
            .await;
        assert!(start.elapsed() >= COMMAND_TIMEOUT);
        assert_eq!(live.lock().unwrap().decision.action, Action::LocalError);
    }

    #[tokio::test(start_paused = true)]
    async fn expired_sample_breaks_both_countdowns() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        config.shutdown.on_battery_seconds = Some(1);
        config.shutdown.delay_seconds = 3;
        config.shutdown.dry_run = false;
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        for (seconds, expected) in [(0, Action::Idle), (2, Action::Pending), (5, Action::Idle)] {
            sleep(Duration::from_secs(seconds)).await;
            rule.apply(
                &config,
                dir.path(),
                &live,
                sample(Power::OnBattery),
                || async { panic!() },
            )
            .await;
            let mut state = live.lock().unwrap();
            assert_eq!(state.decision.action, expected);
            if expected == Action::Pending {
                state.checked = Some(SystemTime::now() - Duration::from_secs(30));
            }
        }
    }

    #[test]
    fn shutdown_command_can_only_target_this_pc() {
        let system = Path::new("System32");
        let cmd = command(system);
        assert_eq!(cmd.as_std().get_program(), system.join("shutdown.exe"));
        assert_eq!(
            cmd.as_std().get_args().collect::<Vec<_>>(),
            ["/s", "/t", "0"]
        );
    }
}
