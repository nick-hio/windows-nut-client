use crate::{
    config::{Config, Machine, Method, Secrets},
    log,
    nut::{self, Power, Sample},
};
use futures_util::{
    Stream, StreamExt,
    stream::{self, FuturesUnordered},
};
use indexmap::IndexMap;
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    process::Command,
    time::{Instant, sleep, sleep_until, timeout},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    #[default]
    Idle,
    Pending,
    Waiting,
    DryRun,
    Shutdown,
    Sent,
    SshError,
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
    running: bool,
    agent_until: Option<Instant>,
    retry_at: Option<Instant>,
}

impl Rule {
    fn clear_timers(&mut self) {
        self.since = None;
        self.pending = None;
        self.agent_until = None;
    }

    fn evaluate(&mut self, m: &Machine, state: &Sample, now: Instant) -> Decision {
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
            return decision(failure(m));
        }
        Decision {
            action: if m.dry_run { DryRun } else { Shutdown },
            remaining_seconds: Some(0.0),
        }
    }
}

fn failure(machine: &Machine) -> Action {
    if machine.method == Method::Local {
        Action::LocalError
    } else {
        Action::SshError
    }
}

fn command(name: &str, m: &Machine, system: &Path, dir: &Path) -> Command {
    if let Some(ssh) = &m.ssh {
        let mut cmd = Command::new(system.join("OpenSSH").join("ssh.exe"));
        cmd.current_dir(dir).args([
            "-F",
            "none",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=4",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "UserKnownHostsFile=keys/known_hosts",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            &format!("keys/{name}"),
            "-p",
            &ssh.port.to_string(),
            "-l",
            &ssh.user,
            "--",
            &ssh.host,
            "shutdown.exe /s /t 0",
        ]);
        cmd
    } else {
        let mut cmd = Command::new(system.join("shutdown.exe"));
        cmd.args(["/s", "/t", "0"]);
        cmd
    }
}

const AGENT_WINDOW: Duration = Duration::from_secs(6);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(7);

async fn dispatch(name: &str, m: &Machine, dir: &Path) -> Result<(), String> {
    let root = std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?;
    let mut cmd = command(name, m, &PathBuf::from(root).join("System32"), dir);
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
    pub decisions: IndexMap<String, Decision>,
    pub seen: IndexMap<String, String>,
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

    pub fn decision(&self, name: &str, sample: &Sample) -> Decision {
        if sample.power == Power::Unknown {
            return Decision::default();
        }
        self.decisions[name].clone()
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
    let readings = stream::unfold(false, async |wait| {
        if wait {
            sleep(Duration::from_secs(config.poll_seconds)).await;
        }
        Some((read(&config, &secrets).await, true))
    });
    drive(&config, &dir, &live, readings, |name| {
        dispatch(name, &config.machines[name], &dir)
    })
    .await;
}

async fn attempt<F: Future<Output = Result<(), String>>>(
    name: &str,
    send: F,
) -> (&str, Result<(), String>) {
    (
        name,
        timeout(COMMAND_TIMEOUT, send)
            .await
            .unwrap_or_else(|_| Err("command timed out".into())),
    )
}

// Keep polling while commands run. A new reading can cancel a deferred local
// shutdown. Dropping the worker also drops all in-flight command futures.
async fn drive<'a, F: Future<Output = Result<(), String>>>(
    config: &'a Config,
    dir: &Path,
    live: &Mutex<Live>,
    readings: impl Stream<Item = Reading>,
    send: impl Fn(&'a str) -> F,
) {
    let mut rules: IndexMap<_, _> = config
        .machines
        .keys()
        .map(|name| (name.clone(), Rule::default()))
        .collect();
    let mut jobs = FuturesUnordered::new();
    enum Event<'a> {
        Reading(Reading),
        Finished(&'a str, Result<(), String>),
        LocalReady,
    }
    let mut local: Option<(&str, Instant, Instant)> = None;
    tokio::pin!(readings);
    loop {
        // Give simultaneous recovery samples and completed commands priority.
        let commands_done = jobs.is_empty();
        let event = tokio::select! {
            biased;
            Some(reading) = readings.next() => Event::Reading(reading),
            Some((name, result)) = jobs.next(), if !commands_done => Event::Finished(name, result),
            _ = async {
                let (_, agent_deadline, limit) = local.unwrap();
                sleep_until(if commands_done { agent_deadline.min(limit) } else { limit }).await;
            }, if local.is_some() => Event::LocalReady,
        };
        match event {
            Event::Reading(reading) => {
                let (sample, error) = match reading {
                    Ok(sample) => (sample, None),
                    Err(err) => (Sample::default(), Some(err)),
                };
                let mut state = live.lock().unwrap();
                if state.sample.power != sample.power || state.error != error {
                    log::record(
                        dir,
                        format_args!("UPS {:?} {}", sample.power, error.as_deref().unwrap_or("")),
                    );
                }
                let now = Instant::now();
                let gap = !state.fresh(config);
                if sample.power == Power::Online {
                    jobs.clear();
                }
                // Later triggers must never postpone an already due local shutdown indefinitely.
                let limit = local
                    .take()
                    .filter(|_| !gap)
                    .map_or(now + COMMAND_TIMEOUT, |(_, _, limit)| limit);
                let mut local_name = None;
                let mut deadline = now;
                for (name, m) in &config.machines {
                    let rule = &mut rules[name];
                    if gap {
                        rule.clear_timers();
                    }
                    let mut decision = rule.evaluate(m, &sample, now);
                    if decision.action != Action::Shutdown {
                        rule.agent_until = None;
                    } else if !rule.running {
                        match m.method {
                            Method::PowerShell => {
                                deadline = deadline
                                    .max(*rule.agent_until.get_or_insert(now + AGENT_WINDOW));
                            }
                            Method::Ssh => {
                                log::record(dir, format_args!("{name} SSH shutdown requested"));
                                jobs.push(attempt(name, send(name)));
                                rule.running = true;
                            }
                            Method::Local => {
                                local_name = Some(name.as_str());
                                decision.action = Action::Waiting;
                            }
                        }
                    }
                    if m.method == Method::PowerShell
                        && decision.action == Action::Shutdown
                        && !state
                            .decisions
                            .get(name)
                            .is_some_and(|d| d.action == Action::Shutdown)
                    {
                        log::record(dir, format_args!("{name} agent shutdown available"));
                    }
                    state.decisions.insert(name.clone(), decision);
                }
                local = local_name.map(|name| (name, deadline, limit));
                state.sample = sample;
                state.error = error;
                state.checked = Some(SystemTime::now());
            }
            Event::Finished(name, result) => {
                let rule = &mut rules[name];
                rule.running = false;
                rule.sent = result.is_ok();
                rule.retry_at = Some(Instant::now() + Duration::from_secs(30));
                let action = match result {
                    Ok(()) => {
                        log::record(dir, format_args!("{name} shutdown command succeeded"));
                        Action::Sent
                    }
                    Err(err) => {
                        log::record(dir, format_args!("{name} shutdown failed: {err}"));
                        failure(&config.machines[name])
                    }
                };
                let mut state = live.lock().unwrap();
                if state.decisions[name].action == Action::Shutdown {
                    state.decisions[name].action = action;
                }
            }
            Event::LocalReady => {
                let (name, _, _) = local.take().unwrap();
                let mut state = live.lock().unwrap();
                if state.fresh(config) {
                    log::record(dir, format_args!("{name} local shutdown requested"));
                    state.decisions[name].action = Action::Shutdown;
                    jobs.push(attempt(name, send(name)));
                    rules[name].running = true;
                }
            }
        }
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
        let m = &mut config.machines["desktop"];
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
        let m = &mut config.machines["desktop"];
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
        assert_eq!(live.decision("desktop", &sample).action, Action::Idle);
    }

    fn sequence(steps: &[(u64, Power)]) -> impl Stream<Item = Reading> {
        stream::iter(steps.iter().copied())
            .then(|(seconds, power)| async move {
                sleep(Duration::from_secs(seconds)).await;
                Ok(Sample {
                    power,
                    ..Default::default()
                })
            })
            .chain(stream::pending())
    }

    fn mixed() -> Config {
        parse(
            "nut: {host: localhost, ups: test}
poll_seconds: 1
machines:
  here: {method: local, dry_run: false}
  desktop: {method: powershell, dry_run: false}
  remote: {method: ssh, dry_run: false, ssh: {host: pc.example.com, user: monitor}}",
            &Secrets::test(),
        )
        .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn remote_delivery_precedes_local_even_with_a_hung_ssh_command() {
        let dir = tempfile::tempdir().unwrap();
        let config = mixed();
        let live = Mutex::new(Live::default());
        let start = Instant::now();
        let calls = Mutex::new(Vec::new());
        let driver = drive(
            &config,
            dir.path(),
            &live,
            sequence(&[
                (0, Power::LowBattery),
                (4, Power::LowBattery),
                (5, Power::LowBattery),
            ]),
            |name| {
                let live = &live;
                let calls = &calls;
                async move {
                    assert_eq!(
                        live.lock().unwrap().decisions["desktop"].action,
                        Action::Shutdown
                    );
                    calls.lock().unwrap().push((name, start.elapsed()));
                    if name == "remote" {
                        std::future::pending::<()>().await;
                    }
                    Ok(())
                }
            },
        );
        assert!(timeout(Duration::from_secs(12), driver).await.is_err());
        let calls = calls.into_inner().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "remote");
        assert_eq!(calls[1].0, "here");
        assert!(calls[1].1 >= COMMAND_TIMEOUT && calls[1].1 < Duration::from_secs(8));
        let state = live.lock().unwrap();
        assert_eq!(state.decisions["here"].action, Action::Sent);
        assert_eq!(state.decisions["remote"].action, Action::SshError);
    }

    #[tokio::test(start_paused = true)]
    async fn agent_window_is_bounded_and_recovery_cancels_local() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = mixed();
        config.machines.shift_remove("remote");
        let start = Instant::now();
        let live = Mutex::new(Live::default());
        let calls = Mutex::new(Vec::new());
        let events = [
            (0, Power::LowBattery),
            (2, Power::Online),
            (6, Power::ForcedShutdown),
            (4, Power::ForcedShutdown),
        ];
        let driver = drive(&config, dir.path(), &live, sequence(&events), |_| async {
            calls.lock().unwrap().push(start.elapsed().as_secs());
            Ok(())
        });
        assert!(timeout(Duration::from_secs(16), driver).await.is_err());
        assert_eq!(calls.into_inner().unwrap(), [14]);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_dispatch_retries_then_latches_until_online() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        config.machines["desktop"].dry_run = false;
        let live = Mutex::new(Live::default());
        let calls = Mutex::new(Vec::new());
        let start = Instant::now();
        use Power::*;
        let events = [
            (0, LowBattery),
            (29, LowBattery),
            (2, LowBattery),
            (2, Unknown),
            (2, LowBattery),
            (1, Online),
            (1, LowBattery),
        ];
        let driver = drive(&config, dir.path(), &live, sequence(&events), |_| async {
            let mut calls = calls.lock().unwrap();
            calls.push(start.elapsed().as_secs());
            if calls.len() == 1 {
                Err("simulated failure".into())
            } else {
                Ok(())
            }
        });
        assert!(timeout(Duration::from_secs(40), driver).await.is_err());
        assert_eq!(calls.into_inner().unwrap(), [0, 31, 37]);
    }

    #[tokio::test(start_paused = true)]
    async fn expired_sample_breaks_both_countdowns() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        let m = &mut config.machines["desktop"];
        m.on_battery_seconds = Some(1);
        m.delay_seconds = 3;
        let live = Mutex::new(Live::default());
        let events = [
            (0, Power::OnBattery),
            (2, Power::OnBattery),
            (5, Power::OnBattery),
        ];
        let driver = drive(&config, dir.path(), &live, sequence(&events), |_| async {
            panic!()
        });
        tokio::pin!(driver);
        assert!(timeout(Duration::from_secs(3), &mut driver).await.is_err());
        {
            let mut state = live.lock().unwrap();
            assert_eq!(state.decisions["desktop"].action, Action::Pending);
            state.checked = Some(SystemTime::now() - Duration::from_secs(30));
        }
        assert!(timeout(Duration::from_secs(5), &mut driver).await.is_err());
        assert_eq!(
            live.lock().unwrap().decisions["desktop"].action,
            Action::Idle
        );
    }

    #[test]
    fn shutdown_commands_without_execution() {
        let system = Path::new("System32");
        let config = parse(
            concat!(
                include_str!("../config.example.yaml"),
                "\n  backup: {method: ssh, ssh: {host: pc.example.com, user: monitor}}"
            ),
            &Secrets::test(),
        )
        .unwrap();
        let cmd = command(
            "desktop",
            &config.machines["desktop"],
            system,
            Path::new("."),
        );
        assert_eq!(cmd.as_std().get_program(), system.join("shutdown.exe"));
        assert_eq!(
            cmd.as_std().get_args().collect::<Vec<_>>(),
            ["/s", "/t", "0"]
        );
        let ssh = command("backup", &config.machines["backup"], system, Path::new("."));
        let args = ssh.as_std().get_args().collect::<Vec<_>>();
        assert!(args.iter().any(|v| *v == "StrictHostKeyChecking=yes"));
        assert_eq!(
            args[args.len() - 2..],
            ["pc.example.com", "shutdown.exe /s /t 0"]
        );
    }
}
