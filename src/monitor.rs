use crate::{
    config::{Config, Machine, Method, Secrets},
    nut::{self, Power, Sample},
};
use futures_util::future::join_all;
use indexmap::IndexMap;
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    process::Command,
    time::{sleep, timeout},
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
    retry_at: Option<Instant>,
}

impl Rule {
    fn evaluate(&mut self, m: &Machine, state: &Sample, now: Instant) -> Decision {
        use Action::*;
        let decision = |action| Decision {
            action,
            remaining_seconds: None,
        };
        if matches!(state.power, Power::Online | Power::Unknown) {
            self.since = None;
            self.pending = None;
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

async fn dispatch(name: &str, m: &Machine, dir: &Path) -> bool {
    let Some(root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let mut cmd = command(name, m, &PathBuf::from(root).join("System32"), dir);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(timeout(Duration::from_secs(7),cmd.status()).await, Ok(Ok(status)) if status.success())
}

#[derive(Default)]
pub struct Live {
    pub sample: Sample,
    pub decisions: IndexMap<String, Decision>,
    pub seen: IndexMap<String, String>,
    checked: Option<SystemTime>,
}

impl Live {
    pub fn current(&self, config: &Config) -> Sample {
        // Windows can suspend the monotonic clock while the computer sleeps.
        match self.checked.and_then(|t| t.elapsed().ok()) {
            Some(age) if age <= Duration::from_secs(config.poll_seconds + 8) => self.sample.clone(),
            _ => Sample::default(),
        }
    }

    pub fn decision(&self, name: &str, sample: &Sample) -> Decision {
        if sample.power == Power::Unknown {
            return Decision::default();
        }
        self.decisions[name].clone()
    }
}

pub async fn run(config: Arc<Config>, secrets: Arc<Secrets>, dir: PathBuf, live: Arc<Mutex<Live>>) {
    let mut rules: IndexMap<_, _> = config
        .machines
        .keys()
        .map(|name| (name, Rule::default()))
        .collect();
    loop {
        let sample = timeout(Duration::from_secs(5), nut::read(&config.nut, &secrets))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let now = Instant::now();
        let mut jobs = Vec::new();
        {
            let mut state = live.lock().unwrap();
            for (name, m) in &config.machines {
                let decision = rules[name].evaluate(m, &sample, now);
                if decision.action == Action::Shutdown && m.method != Method::PowerShell {
                    let dir = &dir;
                    jobs.push(async move { (name, dispatch(name, m, dir).await) });
                }
                state.decisions.insert(name.clone(), decision);
            }
            state.sample = sample;
            state.checked = Some(SystemTime::now());
        }
        for (name, success) in join_all(jobs).await {
            let rule = &mut rules[name];
            rule.sent = success;
            rule.retry_at = Some(Instant::now() + Duration::from_secs(30));
            live.lock().unwrap().decisions[name].action = if success {
                Action::Sent
            } else {
                failure(&config.machines[name])
            };
        }
        sleep(Duration::from_secs(config.poll_seconds)).await;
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
