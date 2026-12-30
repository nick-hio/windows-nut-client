use super::*;
use crate::config::parse;

fn example() -> Config {
    parse(include_str!("../../config.example.yaml"), &Secrets::test()).unwrap()
}

#[test]
fn live_service_requires_a_fresh_reading_and_configured_registration() {
    let mut config = example();
    let mut live = Live::default();
    assert!(live.service_ready(&config));
    config.shutdown.dry_run = false;
    assert!(!live.retry_update_poll(&config));
    assert!(!live.service_ready(&config));
    live.checked = Some(SystemTime::now());
    live.observed = Some(Instant::now());
    assert!(!live.service_ready(&config));
    assert!(live.retry_update_poll(&config));
    live.sample = sample(Power::Online).unwrap();
    assert!(!live.retry_update_poll(&config));
    assert!(live.service_ready(&config));
    config.nut.secondary = true;
    assert!(!live.service_ready(&config));
    assert!(crate::updates::check_restart_power(&live, &config).is_err());
    live.registration = crate::secondary::REGISTERED.into();
    assert!(live.service_ready(&config));
    assert!(crate::updates::check_restart_power(&live, &config).is_ok());
    live.checked = Some(SystemTime::now() - Duration::from_secs(120));
    assert!(!live.service_ready(&config));
}

// Single-step the same evaluation, dispatch guard and completion paths
// used by drive. Only the supplied mock can execute.
impl Rule {
    fn observe(
        &mut self,
        config: &Config,
        dir: &Path,
        live: &Mutex<Live>,
        reading: Reading,
        acquired: SystemTime,
        in_flight: Option<Urgency>,
    ) -> Option<Request> {
        self.observe_poll(
            config,
            dir,
            live,
            Poll {
                on_backup: false,
                reading,
                acquired,
                observed: Instant::now(),
            },
            in_flight,
        )
    }

    fn evaluate(&mut self, rules: &Shutdown, state: &Sample, now: Instant) -> Decision {
        self.evaluate_sample(rules, state, now, None)
    }

    async fn apply<F: Future<Output = CommandResult>>(
        &mut self,
        config: &Config,
        dir: &Path,
        live: &Mutex<Live>,
        reading: Reading,
        acquired: SystemTime,
        send: impl FnOnce() -> F,
    ) {
        if let Some(request) = self.observe(config, dir, live, reading, acquired, None) {
            let (level, result) = attempt(config, dir, live, request, |_| send())
                .await
                .unwrap();
            self.finish(config, dir, live, level, result);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn one_failed_poll_preserves_both_ordinary_timers_at_all_poll_intervals() {
    let dir = tempfile::tempdir().unwrap();
    for (poll, timeout) in [(5, 5), (10, 0), (60, 0)] {
        for use_delay in [true, false] {
            let mut config = example();
            config.poll_seconds = poll;
            config.shutdown.dry_run = false;
            let gap = poll * 2 + timeout;
            config.shutdown.on_battery_seconds = Some(if use_delay { 0 } else { gap });
            config.shutdown.delay_seconds = if use_delay { gap } else { 0 };
            let live = Mutex::new(Live::default());
            let mut rule = Rule::default();
            for (elapsed, reading, expected) in [
                (0, sample(Power::OnBattery), false),
                (poll + timeout, Err("missing".into()), false),
                (poll, sample(Power::OnBattery), true),
            ] {
                // Tokio time drives the rules. Age the wall-clock check
                // separately to model the real interval between attempts.
                let duration = Duration::from_secs(elapsed);
                if elapsed != 0 {
                    sleep(duration).await;
                    live.lock().unwrap().checked = Some(SystemTime::now() - duration);
                }
                let launch =
                    rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None);
                assert_eq!(launch.is_some(), expected, "poll={poll}, delay={use_delay}");
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn higher_urgency_bypasses_failure_backoff_once_per_level() {
    use Power::*;
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    let dir = tempfile::tempdir().unwrap();
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut calls = 0;
    for (power, expected) in [
        (OnBattery, 1),
        (OnBattery, 1),
        (LowBattery, 2),
        (LowBattery, 2),
        (OnBattery, 2),
        (ForcedShutdown, 3),
        (ForcedShutdown, 3),
    ] {
        sleep(Duration::from_secs(1)).await;
        rule.apply(
            &config,
            dir.path(),
            &live,
            sample(power),
            SystemTime::now(),
            || async {
                calls += 1;
                Err("failed".into())
            },
        )
        .await;
        assert_eq!(calls, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn in_flight_escalation_respects_recovery_calibration_and_force() {
    use Power::*;
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    for (after, force, fail, expected) in [
        (Unknown, false, false, 2),
        (Unknown, true, true, 2),
        (Unknown, true, false, 1),
        (Online, false, false, 1),
        (Calibrating, false, false, 1),
        (OnBattery, false, false, 1),
    ] {
        let mut config = example();
        config.poll_seconds = 1;
        config.shutdown.dry_run = false;
        config.shutdown.force = force;
        config.shutdown.on_battery_seconds = Some(0);
        config.shutdown.delay_seconds = 0;
        let live = Mutex::new(Live::default());
        let calls = Cell::new(0);
        let mut samples = [OnBattery, ForcedShutdown, after].into_iter();
        let poll = || std::future::ready(sample(samples.next().unwrap_or(after)));
        let send = || async {
            calls.set(calls.get() + 1);
            sleep(Duration::from_millis(2500)).await;
            if fail { Err("failed".into()) } else { Ok(()) }
        };
        let worker = drive(&config, dir.path(), &live, poll, |_| send());
        assert!(timeout(Duration::from_secs(6), worker).await.is_err());
        assert_eq!(
            calls.get(),
            expected,
            "after={after:?}, force={force}, fail={fail}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn retries_after_command_and_nut_timeouts_without_pausing_polls() {
    use std::cell::Cell;
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.contact_loss_seconds = Some(15);
    let live = Mutex::new(Live::default());
    let dir = tempfile::tempdir().unwrap();
    let polls = Cell::new(0);
    let calls = Cell::new(0);
    let poll = || async {
        polls.set(polls.get() + 1);
        if polls.get() == 1 {
            return sample(Power::OnBattery);
        }
        sleep(Duration::from_secs(5)).await;
        Err("NUT timed out".into())
    };
    let send = || async {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            std::future::pending::<()>().await;
        }
        Ok(())
    };
    // Samples at 0,10,20,... Shutdown at 20 times out at 27. First
    // eligible fresh failed poll after the 30s retry delay is at 60.
    let worker = drive(&config, dir.path(), &live, poll, |_| send());
    tokio::pin!(worker);
    assert!(timeout(Duration::from_secs(58), &mut worker).await.is_err());
    assert_eq!(polls.get(), 7);
    assert_eq!(calls.get(), 1);
    assert_eq!(live.lock().unwrap().decision.action, Action::LocalError);
    assert!(timeout(Duration::from_secs(5), &mut worker).await.is_err());
    assert_eq!(calls.get(), 2);
    assert_eq!(live.lock().unwrap().decision.action, Action::Sent);
}

#[tokio::test(start_paused = true)]
async fn brief_misses_do_not_starve_a_countdown_but_expired_data_cannot_finish_it() {
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 20;
    let dir = tempfile::tempdir().unwrap();
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let battery = || {
        Ok(Sample {
            power: Power::OnBattery,
            battery_percent: Some(5.),
            ..Default::default()
        })
    };
    for second in (0..=20).step_by(5) {
        if second > 0 {
            sleep(Duration::from_secs(5)).await;
        }
        let reading = if second % 10 == 5 {
            Err("stale".into())
        } else {
            battery()
        };
        let launch = rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None);
        assert_eq!(launch.is_some(), second == 20);
    }
    for _ in 0..12 {
        sleep(Duration::from_secs(5)).await;
        assert!(
            rule.observe(
                &config,
                dir.path(),
                &live,
                Err("stale".into()),
                SystemTime::now(),
                None
            )
            .is_none()
        );
    }
    sleep(Duration::from_secs(5)).await;
    assert!(
        rule.observe(
            &config,
            dir.path(),
            &live,
            battery(),
            SystemTime::now(),
            None
        )
        .is_none()
    );
    assert_eq!(live.lock().unwrap().decision.action, Action::Pending);
}

#[tokio::test(start_paused = true)]
async fn repeating_timeouts_require_confirmation_without_starving_countdowns() {
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    for (good, missed, loss, expected) in [
        (1, 1, None, 60),
        (1, 2, None, 75),
        (1, 2, Some(30), 75),
        (3, 2, Some(30), 70),
    ] {
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.contact_loss_seconds = loss;
        let live = Mutex::new(Live::default());
        let count = Cell::new(0);
        let start = Instant::now();
        let poll = || async {
            let valid = count.get() % (good + missed) < good;
            count.set(count.get() + 1);
            if valid {
                Ok(Sample {
                    power: Power::OnBattery,
                    battery_percent: Some(5.),
                    ..Default::default()
                })
            } else {
                sleep(Duration::from_secs(5)).await;
                Err("timeout".into())
            }
        };
        let sent = Cell::new(None);
        let send = || async {
            assert_eq!(live.lock().unwrap().sample.power, Power::OnBattery);
            assert!(sent.replace(Some(start.elapsed().as_secs())).is_none());
            Ok(())
        };
        let worker = drive(&config, dir.path(), &live, poll, |_| send());
        assert!(timeout(Duration::from_secs(100), worker).await.is_err());
        assert_eq!(sent.get(), Some(expected));
    }
}

#[tokio::test(start_paused = true)]
async fn first_urgent_failure_starts_the_ordinary_timer_and_keeps_error_visible() {
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 31;
    config.poll_seconds = 4;
    let live = Mutex::new(Live::default());
    let dir = tempfile::tempdir().unwrap();
    let mut rule = Rule::default();
    let mut calls = 0;
    for t in (0..=32).step_by(4) {
        let power = if t == 0 {
            Power::LowBattery
        } else {
            Power::OnBattery
        };
        let reading = Sample {
            power,
            battery_percent: Some(10.),
            ..Default::default()
        };
        rule.apply(
            &config,
            dir.path(),
            &live,
            Ok(reading),
            SystemTime::now(),
            || async {
                calls += 1;
                if calls == 1 {
                    Err("blocked".into())
                } else {
                    Ok(())
                }
            },
        )
        .await;
        assert_eq!(calls, if t == 32 { 2 } else { 1 });
        assert_eq!(live.lock().unwrap().shutdown_error.is_some(), t < 32);
        sleep(Duration::from_secs(4)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn accepted_requests_repeat_only_while_still_eligible() {
    use Power::*;
    let dir = tempfile::tempdir().unwrap();
    for (power, loss, expected) in [
        (LowBattery, None, 2),
        (OnBattery, None, 1),
        (Unknown, None, 1),
        (Unknown, Some(30), 2),
        (Online, Some(30), 1),
    ] {
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.force = true;
        config.shutdown.contact_loss_seconds = loss;
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut calls = 0;
        for t in (0..=125).step_by(5) {
            let reading = sample(if t == 0 { LowBattery } else { power });
            rule.apply(
                &config,
                dir.path(),
                &live,
                reading,
                SystemTime::now(),
                || async {
                    calls += 1;
                    Ok(())
                },
            )
            .await;
            assert_eq!(calls, if t < 120 { 1 } else { expected });
            sleep(Duration::from_secs(5)).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn urgent_failure_keeps_active_normal_delay() {
    let mut config = example();
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let dir = tempfile::tempdir().unwrap();
    let mut rule = Rule::default();
    let mut calls = 0;
    for seconds in (0..=85).step_by(5) {
        if seconds > 0 {
            sleep(Duration::from_secs(5)).await;
        }
        let power = if seconds == 55 {
            Power::LowBattery
        } else {
            Power::OnBattery
        };
        let mut reading = sample(power).unwrap();
        reading.battery_percent = Some(10.);
        rule.apply(
            &config,
            dir.path(),
            &live,
            Ok(reading),
            SystemTime::now(),
            || async {
                calls += 1;
                if calls == 1 {
                    Err("blocked".into())
                } else {
                    Ok(())
                }
            },
        )
        .await;
    }
    assert_eq!(calls, 2);
    assert_eq!(live.lock().unwrap().decision.action, Action::Sent);
}

#[tokio::test]
async fn only_unforced_escalation_can_repeat_an_accepted_request_immediately() {
    use Power::*;
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 0;
    config.shutdown.on_battery_seconds = Some(0);
    let dir = tempfile::tempdir().unwrap();
    for force in [false, true] {
        config.shutdown.force = force;
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut calls = 0;
        for power in [
            OnBattery,
            OnBattery,
            LowBattery,
            OnBattery,
            LowBattery,
            ForcedShutdown,
            ForcedShutdown,
        ] {
            rule.apply(
                &config,
                dir.path(),
                &live,
                sample(power),
                SystemTime::now(),
                || async {
                    calls += 1;
                    Ok(())
                },
            )
            .await;
        }
        assert_eq!(calls, if force { 1 } else { 3 });
    }
}

#[test]
fn normal_thresholds_need_fresh_confirmation_after_a_missed_poll() {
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
    assert_eq!(check(11, Unknown, None, None).action, AwaitingMetric);
    assert_eq!(check(15, OnBattery, None, None).action, Shutdown);
    assert_eq!(check(15, Online, None, None).action, Idle);
    assert_eq!(check(16, OnBattery, Some(25.0), None).action, Pending);
    assert_eq!(check(17, Online, None, None).action, Idle);
    assert_eq!(check(21, OnBattery, None, Some(300.0)).action, Pending);
    assert_eq!(check(26, OnBattery, None, Some(299.0)).action, Shutdown);
    assert_eq!(check(27, Unknown, None, None).action, AwaitingMetric);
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
        rule.retry = Some((Urgency::from(power), now + Duration::from_secs(30)));
        assert_eq!(rule.evaluate(m, &sample, now).action, Action::LocalError);
        assert_eq!(
            rule.evaluate(m, &sample, now + Duration::from_secs(30))
                .action,
            Action::Shutdown
        );
        rule.shutdown_sent = Some((Urgency::from(power), now + Duration::from_secs(120)));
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
        observed: Some(Instant::now()),
        checked: Some(SystemTime::now() - Duration::from_secs(14)),
        sample: Sample {
            power: Power::LowBattery,
            ..Default::default()
        },
        ..Default::default()
    };
    let sample = live.current(&example());
    assert_eq!(sample.power, Power::Unknown);
    assert_eq!(live.decision(&example()).action, Action::Idle);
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
        rule.apply(
            &config,
            dir.path(),
            &live,
            sample(power),
            SystemTime::now(),
            || async {
                calls += 1;
                if calls == 1 {
                    Err("simulated failure".into())
                } else {
                    Ok(())
                }
            },
        )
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
            SystemTime::now(),
            std::future::pending,
        )
        .await;
    assert!(start.elapsed() >= COMMAND_TIMEOUT);
    assert_eq!(live.lock().unwrap().decision.action, Action::LocalError);
}

#[tokio::test(start_paused = true)]
async fn long_polling_gap_breaks_both_countdowns() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.on_battery_seconds = Some(1);
    config.shutdown.delay_seconds = 3;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    for (seconds, expected) in [(0, Action::Idle), (2, Action::Pending), (61, Action::Idle)] {
        sleep(Duration::from_secs(seconds)).await;
        rule.apply(
            &config,
            dir.path(),
            &live,
            sample(Power::OnBattery),
            SystemTime::now(),
            || async { panic!() },
        )
        .await;
        assert_eq!(live.lock().unwrap().decision.action, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn loss_uses_monotonic_poll_continuity_independent_of_sample_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.contact_loss_seconds = Some(30);
    config.shutdown.dry_run = false;
    for gap in [14, 61] {
        let mut rule = Rule::default();
        let live = Mutex::new(Live::default());
        let mut count = 0;
        for (seconds, reading) in [
            (0, sample(Power::OnBattery)),
            (gap, Err("timed out".into())),
            (10, Err("timed out".into())),
            (6, Err("timed out".into())),
        ] {
            sleep(Duration::from_secs(seconds)).await;
            // Prior wall time can look stale or be in the future.
            let wall = SystemTime::now();
            live.lock().unwrap().checked = Some(if seconds == 10 {
                wall + Duration::from_secs(60)
            } else {
                wall - Duration::from_secs(14)
            });
            assert_eq!(live.lock().unwrap().current(&config).power, Power::Unknown);
            rule.apply(&config, dir.path(), &live, reading, wall, || async {
                count += 1;
                Ok(())
            })
            .await;
            assert_eq!(count, usize::from(seconds == 6 && gap == 14));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn dashboard_countdown_expires_without_dispatching_on_cached_data() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 8;
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 8;
    config.shutdown.on_battery_seconds = Some(0);
    let live = Mutex::new(Live::default());
    let request = Rule::default().observe(
        &config,
        dir.path(),
        &live,
        sample(Power::OnBattery),
        SystemTime::now(),
        None,
    );
    assert!(request.is_none());
    for (elapsed, expected) in [(0, 8.0), (7500, 0.5), (1000, 0.0)] {
        sleep(Duration::from_millis(elapsed)).await;
        let decision = live.lock().unwrap().decision(&config);
        assert_eq!(decision.action, Action::Pending);
        assert_eq!(decision.remaining_seconds, Some(expected));
    }
}

#[test]
fn loss_requires_a_confirmed_outage_and_explicit_policy() {
    use Action::*;
    use Power::*;
    let mut config = example();
    let m = &mut config.shutdown;
    let start = Instant::now();
    for (initial, limit, dry, expected) in [
        (OnBattery, None, false, Idle),
        (Online, Some(15), false, Idle),
        (Calibrating, Some(15), false, Idle),
        (Unknown, Some(15), false, Idle),
        (OnBattery, Some(15), false, Shutdown),
        (LowBattery, Some(15), true, DryRun),
        (ForcedShutdown, Some(15), true, DryRun),
    ] {
        let mut rule = Rule::default();
        m.contact_loss_seconds = limit;
        m.dry_run = dry;
        rule.evaluate(m, &sample(initial).unwrap(), start);
        for t in [5, 10, 15] {
            let result = rule.evaluate(m, &Sample::default(), start + Duration::from_secs(t));
            let action = if expected == Idle || t == 15 {
                expected
            } else {
                Pending
            };
            assert_eq!(result.action, action, "{initial:?} at {t}");
        }
        rule.evaluate(m, &sample(Online).unwrap(), start + Duration::from_secs(20));
        assert_eq!(
            rule.evaluate(m, &Sample::default(), start + Duration::from_secs(40))
                .action,
            Idle
        );
    }
}

#[tokio::test]
async fn pause_before_dispatch_discards_decision() {
    let mut config = example();
    config.shutdown.dry_run = false;
    let mut rule = Rule::default();
    let sample = sample(Power::LowBattery).unwrap();
    let decision = rule.evaluate(&config.shutdown, &sample, Instant::now());
    assert_eq!(decision.action, Action::Shutdown);
    let live = Mutex::new(Live {
        sample,
        decision,
        observed: Some(Instant::now()),
        checked: Some(SystemTime::now() - Duration::from_secs(30)),
        ..Default::default()
    });
    let result = attempt(
        &config,
        Path::new("."),
        &live,
        Request {
            level: Urgency::LowBattery,
            checked_backups: false,
            acquired: SystemTime::now(),
            observed: Instant::now(),
        },
        |_| async { panic!("expired shutdown") },
    )
    .await;
    assert!(result.is_none());
    assert_eq!(live.lock().unwrap().decision(&config).action, Action::Idle);
}

#[tokio::test(start_paused = true)]
async fn cleared_threshold_restarts_normal_delay() {
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 5;
    let mut rule = Rule::default();
    let live = Mutex::new(Live::default());
    let dir = tempfile::tempdir().unwrap();
    let mut calls = 0;
    for (elapsed, battery, action) in [
        (0, 20., Action::Pending),
        (4, 40., Action::Idle),
        (1, 20., Action::Pending),
        (5, 20., Action::Sent),
    ] {
        sleep(Duration::from_secs(elapsed)).await;
        let mut reading = sample(Power::OnBattery).unwrap();
        reading.battery_percent = Some(battery);
        rule.apply(
            &config,
            dir.path(),
            &live,
            Ok(reading),
            SystemTime::now(),
            || async {
                calls += 1;
                Ok(())
            },
        )
        .await;
        assert_eq!(live.lock().unwrap().decision.action, action);
    }
    assert_eq!(calls, 1);
}

#[tokio::test(start_paused = true)]
async fn intermittent_metrics_require_fresh_confirmation_and_respect_recovery() {
    use Action::*;
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 2;
    config.shutdown.contact_loss_seconds = Some(3);
    for runtime in [false, true] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        for (second, value, expected) in [
            (0, None, Idle),
            (1, Some(20.), Pending),
            (2, None, AwaitingMetric),
            (3, Some(80.), Idle),
            (4, Some(20.), Pending),
            (5, None, AwaitingMetric),
            (6, None, AwaitingMetric),
            (7, None, AwaitingMetric),
            (8, Some(20.), Sent),
        ] {
            sleep(Duration::from_secs(1)).await;
            let mut reading = sample(Power::OnBattery).unwrap();
            if runtime {
                reading.runtime_seconds = value.map(|v| v * 10.);
                reading.battery_percent = Some(80.);
            } else {
                reading.battery_percent = value;
                reading.runtime_seconds = Some(800.);
            }
            rule.apply(
                &config,
                dir.path(),
                &live,
                Ok(reading),
                SystemTime::now(),
                || async {
                    assert_eq!(second, 8);
                    Ok(())
                },
            )
            .await;
            assert_eq!(live.lock().unwrap().decision.action, expected);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn missing_metrics_cannot_preserve_an_expired_or_unrelated_trigger() {
    use Action::*;
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.delay_seconds = 5;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    for (gap, charge, runtime, expected) in [
        (0, Some(10.), None, Pending),
        (30, None, None, AwaitingMetric),
        (30, None, None, AwaitingMetric),
        (1, Some(10.), None, Pending),
        (2, None, None, AwaitingMetric),
        (4, None, Some(10.), Pending),
        (2, None, Some(800.), AwaitingMetric),
        (1, Some(80.), None, Idle),
    ] {
        sleep(Duration::from_secs(gap)).await;
        let reading = Sample {
            power: Power::OnBattery,
            battery_percent: charge,
            runtime_seconds: runtime,
            ..Default::default()
        };
        let request = rule.observe(
            &config,
            dir.path(),
            &live,
            Ok(reading),
            SystemTime::now(),
            None,
        );
        assert!(request.is_none());
        assert_eq!(live.lock().unwrap().decision.action, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn one_slow_poll_cannot_trigger_contact_loss() {
    use Power::*;
    let dir = tempfile::tempdir().unwrap();
    for (interval, limit) in [(1, 2), (1, 6), (5, 10)] {
        let mut config = example();
        config.poll_seconds = interval;
        config.shutdown.contact_loss_seconds = Some(limit);
        config.shutdown.dry_run = false;
        let mut rule = Rule::default();
        let live = Mutex::new(Live::default());
        for (gap, power, send) in [
            (0, OnBattery, false),
            (interval + 5, Unknown, false),
            (interval, OnBattery, false),
            (interval + 5, Unknown, false),
            (interval, Unknown, true),
        ] {
            sleep(Duration::from_secs(gap)).await;
            let launch = rule.observe(
                &config,
                dir.path(),
                &live,
                sample(power),
                SystemTime::now(),
                None,
            );
            assert_eq!(launch.is_some(), send);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn wall_clock_rollback_cannot_revive_telemetry_or_queued_commands() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let request = rule
        .observe(
            &config,
            dir.path(),
            &live,
            sample(Power::LowBattery),
            SystemTime::now(),
            None,
        )
        .unwrap();
    // The monotonic clock advances while the wall clock stays near acquisition.
    sleep(Duration::from_secs(config.poll_seconds + 9)).await;
    assert_eq!(live.lock().unwrap().current(&config).power, Power::Unknown);
    assert_eq!(live.lock().unwrap().decision(&config).action, Action::Idle);
    rule.observe(
        &config,
        dir.path(),
        &live,
        sample(Power::OnBattery),
        SystemTime::now(),
        None,
    );
    assert_eq!(
        live.lock().unwrap().current(&config).power,
        Power::OnBattery
    );
    assert!(
        attempt(&config, dir.path(), &live, request, |_| async {
            panic!("expired command")
        })
        .await
        .is_none()
    );
}

#[test]
fn shutdown_command_can_only_target_this_pc() {
    let system = Path::new("System32");
    let forced = command(system, true, None);
    assert_eq!(
        forced.as_std().get_args().collect::<Vec<_>>(),
        ["/s", "/t", "0", "/f"]
    );
    let cmd = command(system, false, None);
    assert_eq!(cmd.as_std().get_program(), system.join("shutdown.exe"));
    assert_eq!(
        cmd.as_std().get_args().collect::<Vec<_>>(),
        ["/s", "/t", "0"]
    );
}

#[tokio::test(start_paused = true)]
async fn staggered_missing_metrics_keep_each_qualifying_countdown() {
    use Action::*;
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 4;
    for reverse in [false, true] {
        let mut rule = Rule::default();
        let live = Mutex::new(Live::default());
        let mut calls = 0;
        for (second, expected) in [
            Pending,
            Pending,
            AwaitingMetric,
            Pending,
            Sent,
            Sent,
            Sent,
            Sent,
            Sent,
        ]
        .into_iter()
        .enumerate()
        {
            let mut charge = matches!(second % 4, 0 | 3);
            let mut runtime = matches!(second % 4, 0 | 1);
            if reverse {
                std::mem::swap(&mut charge, &mut runtime);
            }
            let reading = Sample {
                power: Power::OnBattery,
                battery_percent: charge.then_some(10.),
                runtime_seconds: runtime.then_some(200.),
                ..Default::default()
            };
            rule.apply(
                &config,
                dir.path(),
                &live,
                Ok(reading),
                SystemTime::now(),
                || async {
                    calls += 1;
                    assert_eq!(second, 4);
                    Ok(())
                },
            )
            .await;
            assert_eq!(live.lock().unwrap().decision.action, expected);
            sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(calls, 1);
    }
}

#[tokio::test(start_paused = true)]
async fn recovery_or_expiry_of_one_metric_does_not_reset_the_other() {
    use Action::*;
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 50;
    for recovered in [false, true] {
        for return_charge in [false, true] {
            let mut rule = Rule::default();
            let live = Mutex::new(Live::default());
            let gap = if recovered { 5 } else { 31 };
            // Charge was last low at t=0. Runtime is confirmed again at t=30.
            for (seconds, charge, runtime, expected) in [
                (0, Some(10.), Some(200.), Pending),
                (30, recovered.then_some(80.), Some(200.), Pending),
                (gap, None, None, AwaitingMetric),
                (
                    20,
                    return_charge.then_some(10.),
                    (!return_charge).then_some(200.),
                    if return_charge { Pending } else { Shutdown },
                ),
            ] {
                sleep(Duration::from_secs(seconds)).await;
                let reading = Sample {
                    power: Power::OnBattery,
                    battery_percent: charge,
                    runtime_seconds: runtime,
                    ..Default::default()
                };
                rule.observe(
                    &config,
                    dir.path(),
                    &live,
                    Ok(reading),
                    SystemTime::now(),
                    None,
                );
                assert_eq!(live.lock().unwrap().decision.action, expected);
            }
        }
    }
}

#[test]
fn simultaneous_confirmation_after_a_gap_does_not_backdate_a_new_trigger() {
    let mut config = example();
    config.shutdown.delay_seconds = 20;
    config.shutdown.dry_run = false;
    let start = Instant::now();
    for reverse in [false, true] {
        for gap in [Power::Unknown, Power::OnBattery] {
            let mut rule = Rule::default();
            for (seconds, first, second, left) in [
                (0, Some(true), Some(false), Some(20.)),
                (5, None, None, None),
                (10, Some(true), Some(true), Some(10.)),
                (15, None, None, None),
                (20, Some(false), Some(true), Some(10.)),
                (25, Some(false), Some(true), Some(5.)),
                (30, Some(false), Some(true), Some(0.)),
            ] {
                let (charge, runtime) = if reverse {
                    (second, first)
                } else {
                    (first, second)
                };
                let reading = Sample {
                    power: if charge.is_none() {
                        gap
                    } else {
                        Power::OnBattery
                    },
                    battery_percent: charge.map(|low| if low { 20. } else { 80. }),
                    runtime_seconds: runtime.map(|low| if low { 200. } else { 500. }),
                    ..Default::default()
                };
                let decision = rule.evaluate(
                    &config.shutdown,
                    &reading,
                    start + Duration::from_secs(seconds),
                );
                match left {
                    None => assert_eq!(decision.action, Action::AwaitingMetric),
                    Some(0.) => assert_eq!(decision.action, Action::Shutdown),
                    Some(delay) => {
                        assert_eq!(decision.remaining_seconds, Some(delay), "t={seconds}")
                    }
                }
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn mains_recovery_cancels_a_running_command_before_it_completes() {
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut readings = [Power::LowBattery, Power::Online].into_iter();
    let poll = || std::future::ready(sample(readings.next().unwrap_or(Power::Online)));
    let started = Cell::new(false);
    let send = || async {
        started.set(true);
        sleep(Duration::from_secs(2)).await;
        panic!("command continued after recovery");
    };
    let worker = drive(&config, dir.path(), &live, poll, |_| send());
    assert!(timeout(Duration::from_secs(4), worker).await.is_err());
    assert!(started.get());
    assert_eq!(live.lock().unwrap().decision.action, Action::Idle);
}

#[tokio::test(start_paused = true)]
async fn expired_queued_emergency_does_not_repeat_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    rule.observe(
        &config,
        dir.path(),
        &live,
        sample(Power::ForcedShutdown),
        SystemTime::now(),
        Some(Urgency::Normal),
    );
    assert!(rule.queued.is_some());
    sleep(Duration::from_secs(config.poll_seconds + 9)).await;
    assert!(
        rule.finish(&config, dir.path(), &live, Urgency::Normal, Ok(()))
            .is_none()
    );
}

// Enumerate five polls with each metric low, recovered or absent, plus a
// completely failed poll. Check the final decision against the raw history.
#[test]
fn all_five_poll_combinations_respect_shared_and_independent_delays() {
    let mut config = example();
    config.shutdown.delay_seconds = 3;
    config.shutdown.dry_run = false;
    let start = Instant::now();
    let values = [None, Some(true), Some(false)];
    for mut code in 0..100_000 {
        let mut rule = Rule::default();
        let mut history = [[None; 2]; 5];
        let mut action = Action::Idle;
        for (i, pair) in history.iter_mut().enumerate() {
            let digit = code % 10;
            code /= 10;
            let mut reading = Sample::default();
            if digit < 9 {
                *pair = [values[digit / 3], values[digit % 3]];
                reading.power = Power::OnBattery;
                reading.battery_percent = pair[0].map(|low| if low { 10. } else { 90. });
                reading.runtime_seconds = pair[1].map(|low| if low { 200. } else { 500. });
            }
            action = rule
                .evaluate(
                    &config.shutdown,
                    &reading,
                    start + Duration::from_secs(i as u64),
                )
                .action;
        }

        // At second four, either every poll since second one qualified, or
        // the currently active metric also qualified by second one and never recovered.
        let continuous = history[1..].iter().all(|pair| pair.contains(&Some(true)));
        let resumed = (0..2).any(|metric| {
            history[4][metric] == Some(true)
                && (0..=1).any(|i| {
                    history[i][metric] == Some(true)
                        && history[i..].iter().all(|pair| pair[metric] != Some(false))
                })
        });
        assert_eq!(
            action == Action::Shutdown,
            continuous || resumed,
            "{history:?}"
        );
    }
}

#[tokio::test]
async fn before_hook_preserves_fresh_fsd_across_contact_loss_but_respects_calibration() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.delay_seconds = 0;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.dry_run = false;
    let exe = std::env::current_exe().unwrap();
    std::fs::write(
        dir.path().join("hooks.yaml"),
        format!(
            "- event: before_shutdown\n  program: '{}'\n  args: ['--list']",
            exe.display()
        ),
    )
    .unwrap();
    for (reading, expected) in [
        (Err("offline".into()), true),
        (sample(Power::Calibrating), false),
        (sample(Power::OnBattery), false),
    ] {
        let mut rule = Rule::default();
        let live = Mutex::new(Live {
            hooks: Hooks::load(dir.path()).unwrap(),
            ..Default::default()
        });
        let request = rule
            .observe(
                &config,
                dir.path(),
                &live,
                sample(Power::ForcedShutdown),
                SystemTime::now(),
                None,
            )
            .unwrap();
        let mut ran = false;
        let invoke = attempt(&config, dir.path(), &live, request, |_| async {
            ran = true;
            Ok(())
        });
        let poll = async {
            rule.observe(
                &config,
                dir.path(),
                &live,
                reading,
                SystemTime::now(),
                Some(Urgency::Normal),
            );
        };
        tokio::join!(biased; invoke,poll);
        assert_eq!(ran, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn failed_shutdown_reason_rechecks_eligibility_before_fallback() {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    use std::{cell::Cell, process::ExitStatus};
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.reason = Some("6:12".into());
    config.poll_seconds = 1;
    config.shutdown.action = PowerAction::Hibernate;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    for (after, delay, expected) in [
        (Power::Calibrating, 1, 1),
        (Power::OnBattery, 1, 1),
        (Power::LowBattery, 1, 2),
        (Power::Unknown, 1, 2),
        (Power::Unknown, 10, 1),
    ] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        rule.observe(
            &config,
            dir.path(),
            &live,
            sample(Power::LowBattery),
            SystemTime::now(),
            None,
        )
        .unwrap();
        let calls = Cell::new(0);
        let command = dispatch(&config, dir.path(), &live, |reason| {
            calls.set(calls.get() + 1);
            async move {
                if reason.is_some() {
                    sleep(Duration::from_secs(delay)).await;
                    Ok(ExitStatus::from_raw(0x100))
                } else {
                    Ok(ExitStatus::default())
                }
            }
        });
        let poll = async {
            sleep(Duration::from_millis(delay * 1000 - 100)).await;
            rule.observe(
                &config,
                dir.path(),
                &live,
                sample(after),
                SystemTime::now(),
                Some(Urgency::Normal),
            );
        };
        let (result, ()) = tokio::join!(biased;command,poll);
        assert_eq!(calls.get(), expected, "after={after:?} delay={delay}");
        assert_eq!(result.is_ok(), expected == 2);
    }
}

#[test]
fn only_accepted_requests_release_the_secondary_until_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    let (release, released) = tokio::sync::watch::channel(false);
    let live = Mutex::new(Live {
        release: Some(release),
        ..Default::default()
    });
    let mut rule = Rule::default();
    rule.finish(
        &config,
        dir.path(),
        &live,
        Urgency::Normal,
        Err("failed".into()),
    );
    assert!(!*released.borrow());
    rule.finish(&config, dir.path(), &live, Urgency::Suspend, Ok(()));
    assert!(!*released.borrow());
    rule.finish(&config, dir.path(), &live, Urgency::ForcedShutdown, Ok(()));
    assert!(*released.borrow());
    rule.observe(
        &config,
        dir.path(),
        &live,
        sample(Power::Online),
        SystemTime::now(),
        None,
    );
    assert!(!*released.borrow());
}

#[tokio::test(start_paused = true)]
async fn suspend_is_only_for_ordinary_battery_and_never_blocks_emergencies() {
    use std::cell::RefCell;
    let dir = tempfile::tempdir().unwrap();
    for action in [PowerAction::Sleep, PowerAction::Hibernate] {
        for stall in [true, false] {
            let mut config = example();
            config.poll_seconds = 1;
            config.shutdown.action = action;
            config.shutdown.force = true;
            config.shutdown.dry_run = false;
            config.shutdown.on_battery_seconds = Some(0);
            config.shutdown.delay_seconds = 0;
            let live = Mutex::new(Live::default());
            let mut readings = [Power::OnBattery, Power::LowBattery].into_iter();
            let sent = RefCell::new(Vec::new());
            let poll =
                || std::future::ready(sample(readings.next().unwrap_or(Power::ForcedShutdown)));
            let send = |level| {
                sent.borrow_mut().push(level);
                async move {
                    if stall && level == Urgency::Suspend {
                        sleep(Duration::from_secs(10)).await;
                    }
                    Ok(())
                }
            };
            let _ = timeout(
                Duration::from_secs(3),
                drive(&config, dir.path(), &live, poll, send),
            )
            .await;
            assert_eq!(*sent.borrow(), [Urgency::Suspend, Urgency::LowBattery]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn controls_bind_to_a_live_countdown_and_cannot_defer_an_emergency() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 10;
    config.shutdown.contact_loss_seconds = Some(20);
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut observe = |power| {
        live.lock().unwrap().begin_poll();
        rule.observe(
            &config,
            dir.path(),
            &live,
            sample(power),
            SystemTime::now(),
            None,
        );
        live.lock().unwrap().decision(&config)
    };
    let choose = |id, choice| live.lock().unwrap().choose(&config, id, choice);
    let id = || live.lock().unwrap().controls(&config).unwrap().id;
    observe(Power::OnBattery);
    let first = id();
    assert!(choose(first, Choice::Extend));
    assert!(!choose(first, Choice::Extend));
    tokio::time::advance(Duration::from_secs(11)).await;
    assert_eq!(observe(Power::OnBattery).remaining_seconds, Some(59.));
    assert_eq!(observe(Power::LowBattery).action, Action::DryRun);
    assert!(!choose(first, Choice::Now));
    observe(Power::Online);
    observe(Power::OnBattery);
    assert!(!choose(first, Choice::Now));
    assert!(choose(id(), Choice::Now));
    assert_eq!(observe(Power::Online).action, Action::Idle);
    observe(Power::OnBattery);
    let latest = id();
    assert!(choose(latest, Choice::Now));
    assert_eq!(observe(Power::Unknown).action, Action::Pending);
    assert!(!choose(latest, Choice::Extend));
    assert_eq!(observe(Power::OnBattery).action, Action::Pending);
    assert!(choose(id(), Choice::Now));
    assert_eq!(observe(Power::OnBattery).action, Action::DryRun);
}

#[tokio::test(start_paused = true)]
async fn contact_loss_preempts_stalled_suspend() {
    use std::cell::RefCell;
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.contact_loss_seconds = Some(2);
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    let live = Mutex::new(Live::default());
    let mut polls = [
        sample(Power::OnBattery),
        Err("offline".into()),
        Err("offline".into()),
    ]
    .into_iter();
    let sent = RefCell::new(Vec::new());
    let mut alert = None;
    let poll = || {
        let state = live.lock().unwrap();
        if state.first_miss {
            assert_eq!(state.decision(&config).action, Action::Sleep);
            alert = crate::tray::Tray::from_live(&state, None).alert(None);
        }
        std::future::ready(polls.next().unwrap_or_else(|| sample(Power::OnBattery)))
    };
    let send = |level| {
        sent.borrow_mut().push(level);
        async move {
            if level == Urgency::Suspend {
                sleep(Duration::from_secs(5)).await;
            }
            Ok(())
        }
    };
    let _ = timeout(
        Duration::from_secs(6),
        drive(&config, dir.path(), &live, poll, send),
    )
    .await;
    assert_eq!(
        alert,
        Some("UPS readings unavailable. Contact loss countdown started.")
    );
    assert_eq!(*sent.borrow(), [Urgency::Suspend, Urgency::Normal]);
}

#[tokio::test(start_paused = true)]
async fn failed_suspend_before_tray_refresh_preserves_contact_loss_alert() {
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.action = PowerAction::Hibernate;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    config.shutdown.contact_loss_seconds = Some(2);
    let dir = tempfile::tempdir().unwrap();
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let request = rule
        .observe(
            &config,
            dir.path(),
            &live,
            sample(Power::OnBattery),
            SystemTime::now(),
            None,
        )
        .unwrap();
    assert_eq!(request.level, Urgency::Suspend);
    let prior = crate::tray::Tray::from_live(&live.lock().unwrap(), None);
    sleep(Duration::from_secs(1)).await;
    rule.observe(
        &config,
        dir.path(),
        &live,
        Err("offline".into()),
        SystemTime::now(),
        Some(request.level),
    );
    rule.finish(
        &config,
        dir.path(),
        &live,
        request.level,
        Err("rejected".into()),
    );
    let state = live.lock().unwrap();
    assert_eq!(state.decision(&config).action, Action::LocalError);
    let tray = crate::tray::Tray::from_live(&state, Some(prior));
    assert_eq!(
        tray.alert(Some(prior)),
        Some("UPS readings unavailable. Contact loss countdown started.")
    );
    assert_eq!(tray.alert(Some(tray)), None);
}

#[tokio::test(start_paused = true)]
async fn extension_follows_resuming_charge_timer() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.delay_seconds = 10;
    config.shutdown.dry_run = false;
    let mut rule = Rule::default();
    let live = Mutex::new(Live::default());
    for (index, (charge, runtime)) in [
        (Some(10.), None),
        (None, None),
        (None, Some(90.)),
        (Some(10.), None),
    ]
    .into_iter()
    .enumerate()
    {
        let sample = Sample {
            power: Power::OnBattery,
            battery_percent: charge,
            runtime_seconds: runtime,
            ..Default::default()
        };
        let request = rule.observe(
            &config,
            dir.path(),
            &live,
            Ok(sample),
            SystemTime::now(),
            None,
        );
        assert!(request.is_none(), "unexpected dispatch at poll {index}");
        if index == 0 {
            let mut state = live.lock().unwrap();
            let id = state.controls(&config).unwrap().id;
            assert!(state.choose(&config, id, Choice::Extend));
        }
        if index == 3 {
            let state = live.lock().unwrap();
            assert!(state.controls(&config).unwrap().extended);
            assert_eq!(state.decision(&config).remaining_seconds, Some(55.));
        }
        tokio::time::advance(Duration::from_secs(5)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn accepted_shortcut_does_not_skip_future_delays() {
    let dir = tempfile::tempdir().unwrap();
    for action in [
        PowerAction::Shutdown,
        PowerAction::Sleep,
        PowerAction::Hibernate,
    ] {
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.on_battery_seconds = Some(0);
        config.shutdown.action = action;
        config.shutdown.delay_seconds = 600;
        let mut rule = Rule::default();
        let live = Mutex::new(Live::default());
        let poll = |rule: &mut Rule| {
            live.lock().unwrap().begin_poll();
            rule.observe(
                &config,
                dir.path(),
                &live,
                sample(Power::OnBattery),
                SystemTime::now(),
                None,
            )
        };
        assert!(poll(&mut rule).is_none());
        let id = live.lock().unwrap().controls(&config).unwrap().id;
        assert!(live.lock().unwrap().choose(&config, id, Choice::Now));
        let request = poll(&mut rule).unwrap();
        let (level, result) = attempt(&config, dir.path(), &live, request, |_| async { Ok(()) })
            .await
            .unwrap();
        rule.finish(&config, dir.path(), &live, level, result);
        for _ in 0..24 {
            tokio::time::advance(Duration::from_secs(5)).await;
            assert!(poll(&mut rule).is_none());
        }
        let state = live.lock().unwrap();
        assert_ne!(state.controls(&config).unwrap().id, id);
        let expected = if action == PowerAction::Shutdown {
            480.
        } else {
            600.
        };
        assert_eq!(state.decision(&config).remaining_seconds, Some(expected));
    }
}

#[test]
fn missing_data_keeps_the_running_operation_visible() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    for (mode, expected) in [
        (PowerAction::Sleep, Action::Sleep),
        (PowerAction::Hibernate, Action::Hibernate),
    ] {
        config.shutdown.action = mode;
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let request = rule
            .observe(
                &config,
                dir.path(),
                &live,
                sample(Power::OnBattery),
                SystemTime::now(),
                None,
            )
            .unwrap();
        assert_eq!(live.lock().unwrap().decision.action, expected);
        rule.observe(
            &config,
            dir.path(),
            &live,
            Err("offline".into()),
            SystemTime::now(),
            Some(request.level),
        );
        assert_eq!(live.lock().unwrap().decision.action, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn suspend_restarts_the_loss_interval_without_refreshing_old_data() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.contact_loss_seconds = Some(30);
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    config.shutdown.dry_run = false;
    config.poll_seconds = 1;
    for (seconds, poll_first) in [
        (35, false),
        (35, true),
        (61, false),
        (600, false),
        (600, true),
    ] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let observe = |rule: &mut Rule, reading| {
            rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None)
        };
        let request = observe(&mut rule, sample(Power::OnBattery)).unwrap();
        let command = attempt(&config, dir.path(), &live, request, |_| {
            std::future::pending()
        });
        tokio::pin!(command);
        tokio::select! {
            biased;
            _ = &mut command => panic!("unexpected completion"),
            _ = std::future::ready(()) => {}
        }
        if poll_first {
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(
                rule.observe(
                    &config,
                    dir.path(),
                    &live,
                    Err("before sleep".into()),
                    SystemTime::now(),
                    Some(request.level)
                )
                .is_none()
            );
        }
        tokio::time::advance(Duration::from_secs(seconds)).await;
        assert_eq!(live.lock().unwrap().current(&config).power, Power::Unknown);
        if poll_first {
            assert!(
                rule.observe(
                    &config,
                    dir.path(),
                    &live,
                    Err("offline".into()),
                    SystemTime::now(),
                    Some(request.level)
                )
                .is_none()
            );
        }
        rule.finish(&config, dir.path(), &live, request.level, Ok(()));
        assert_eq!(live.lock().unwrap().current(&config).power, Power::Unknown);
        for seconds in [0, 5, 24] {
            tokio::time::advance(Duration::from_secs(seconds)).await;
            assert!(observe(&mut rule, Err("offline".into())).is_none());
        }
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(
            observe(&mut rule, Err("offline".into())).unwrap().level,
            Urgency::Normal
        );
    }
}

#[tokio::test(start_paused = true)]
async fn rejected_suspend_retries_only_the_selected_action() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.action = PowerAction::Hibernate;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    let live = Mutex::new(Live::default());
    let poll = || std::future::ready(sample(Power::OnBattery));
    let sent = std::cell::RefCell::new(Vec::new());
    let send = |level| {
        sent.borrow_mut().push(level);
        std::future::ready(Err("unsupported".into()))
    };
    let _ = timeout(
        Duration::from_secs(75),
        drive(&config, dir.path(), &live, poll, send),
    )
    .await;
    assert_eq!(sent.into_inner(), [Urgency::Suspend; 3]);
}

#[tokio::test(start_paused = true)]
async fn returning_older_metric_cannot_shorten_an_extended_countdown() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.delay_seconds = 60;
    let mut rule = Rule::default();
    let live = Mutex::new(Live::default());
    for (index, (charge, runtime)) in [
        (Some(10.), None),
        (None, None),
        (None, Some(90.)),
        (Some(10.), Some(90.)),
        (Some(10.), Some(700.)),
    ]
    .into_iter()
    .enumerate()
    {
        rule.observe(
            &config,
            dir.path(),
            &live,
            Ok(Sample {
                power: Power::OnBattery,
                battery_percent: charge,
                runtime_seconds: runtime,
                ..Default::default()
            }),
            SystemTime::now(),
            None,
        );
        {
            let mut state = live.lock().unwrap();
            if index == 2 {
                let id = state.controls(&config).unwrap().id;
                assert!(state.choose(&config, id, Choice::Extend));
            }
            if index >= 2 {
                let control = state.controls(&config).unwrap();
                assert!(!state.choose(&config, control.id, Choice::Extend));
                assert_eq!(
                    state.decision(&config).remaining_seconds,
                    Some(130. - 5. * index as f64)
                );
            }
        }
        tokio::time::advance(Duration::from_secs(5)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn suspend_helper_can_report_success_immediately_after_a_long_sleep() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.action = PowerAction::Hibernate;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let request = rule
        .observe(
            &config,
            dir.path(),
            &live,
            sample(Power::OnBattery),
            SystemTime::now(),
            None,
        )
        .unwrap();
    let command = attempt(&config, dir.path(), &live, request, |_| async {
        sleep(Duration::from_millis(45_020)).await;
        Ok(())
    });
    tokio::pin!(command);
    tokio::select! {
        biased;
        _ = &mut command => panic!("suspend completed too early"),
        _ = tokio::time::advance(Duration::from_secs(45)) => {}
    }
    assert!(matches!(command.await, Some((Urgency::Suspend, Ok(())))));
}

#[tokio::test(start_paused = true)]
async fn run_now_waits_for_a_poll_started_after_the_choice() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 60;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut calls = 0;
    let poll = || {
        calls += 1;
        let call = calls;
        let live = &live;
        let config = &config;
        async move {
            if call == 2 {
                let mut state = live.lock().unwrap();
                let id = state.controls(config).unwrap().id;
                assert!(state.choose(config, id, Choice::Now));
            }
            if call >= 3 {
                sleep(Duration::from_millis(100)).await;
                sample(Power::Online)
            } else {
                sample(Power::OnBattery)
            }
        }
    };
    let _ = timeout(
        Duration::from_millis(1500),
        drive(&config, dir.path(), &live, poll, |_| async {
            panic!("a reading already underway authorized Run now")
        }),
    )
    .await;
    assert_eq!(calls, 3);
    assert_eq!(live.lock().unwrap().sample.power, Power::Online);
}

#[tokio::test(start_paused = true)]
async fn run_now_survives_an_older_metric_rejoining_the_countdown() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.delay_seconds = 60;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut readings = [
        (Some(10.), None),
        (None, None),
        (None, Some(90.)),
        (Some(10.), Some(90.)),
    ]
    .into_iter();
    let poll = || {
        let (battery_percent, runtime_seconds) = readings.next().unwrap();
        std::future::ready(Ok(Sample {
            power: Power::OnBattery,
            battery_percent,
            runtime_seconds,
            ..Default::default()
        }))
    };
    let sent = std::cell::Cell::new(false);
    let send = |_| {
        sent.set(true);
        std::future::ready(Ok(()))
    };
    let worker = drive(&config, dir.path(), &live, poll, send);
    let user = async {
        sleep(Duration::from_millis(2500)).await;
        {
            let mut state = live.lock().unwrap();
            let id = state.controls(&config).unwrap().id;
            assert!(state.choose(&config, id, Choice::Now));
        }
        sleep(Duration::from_millis(100)).await;
    };
    tokio::select! { _=worker=>unreachable!(), _=user=>{} }
    assert!(sent.get());
}

#[test]
fn short_wake_separates_failures_but_a_stalled_suspend_does_not() {
    let mut config = example();
    config.shutdown.contact_loss_seconds = Some(2);
    config.shutdown.dry_run = false;
    let start = Instant::now();
    for (wake, expected) in [(10, Action::Shutdown), (11, Action::Pending)] {
        let mut rule = Rule {
            last_battery: Some(start),
            missed_poll: true,
            ..Default::default()
        };
        let mut state = Live {
            checked: Some(SystemTime::now()),
            observed: Some(start),
            resume: Some(Resume {
                last_wake: Some(10),
                paused_at: None,
            }),
            ..Default::default()
        };
        let now = start + Duration::from_secs(3);
        rule.check_resume(&mut state, &config, now, || Some(wake));
        let decision = rule.evaluate(&config.shutdown, &Sample::default(), now);
        assert_eq!(decision.action, expected);
        assert_eq!(decision.remaining_seconds, (wake == 11).then_some(2.));
        assert_eq!(
            rule.evaluate(
                &config.shutdown,
                &sample(Power::ForcedShutdown).unwrap(),
                now
            )
            .action,
            Action::Shutdown
        );
    }
}

#[tokio::test(start_paused = true)]
async fn contact_loss_survives_early_success_or_late_timeout_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.action = PowerAction::Hibernate;
    config.shutdown.contact_loss_seconds = Some(30);
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    config.shutdown.dry_run = false;
    for (early, woke) in [(true, false), (false, true), (false, false)] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let poll = |rule: &mut Rule, reading| {
            rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None)
        };
        let request = poll(&mut rule, sample(Power::OnBattery)).unwrap();
        let command = attempt(&config, dir.path(), &live, request, |_| async {
            if !early {
                sleep(Duration::from_secs(605)).await;
            }
            Ok(())
        });
        tokio::pin!(command);
        if !early {
            tokio::select! {
                biased;
                _ = &mut command => panic!("unexpected completion"),
                _ = tokio::time::advance(Duration::from_secs(600)) => {}
            }
        }
        let (level, result) = command.await.unwrap();
        assert_eq!(result.is_ok(), early);
        if woke {
            let mut state = live.lock().unwrap();
            state.resume.as_mut().unwrap().last_wake = Some(10);
            rule.check_resume(&mut state, &config, Instant::now(), || Some(11));
        }
        rule.finish(&config, dir.path(), &live, level, result);
        if early {
            tokio::time::advance(Duration::from_secs(600)).await;
        }
        assert!(poll(&mut rule, Err("offline".into())).is_none());
        tokio::time::advance(Duration::from_secs(29)).await;
        assert!(poll(&mut rule, Err("offline".into())).is_none());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(
            poll(&mut rule, Err("offline".into())).map(|r| r.level),
            (early || woke).then_some(Urgency::Normal),
            "early={early}, woke={woke}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_suspend_timeout_while_disconnected_still_backs_off() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let start = Instant::now();
    let poll = || {
        std::future::ready(if (1..35).contains(&start.elapsed().as_secs()) {
            Err("offline".into())
        } else {
            sample(Power::OnBattery)
        })
    };
    let sent = std::cell::RefCell::new(Vec::new());
    let send = |level| {
        assert_eq!(level, Urgency::Suspend);
        sent.borrow_mut().push(start.elapsed().as_secs());
        std::future::pending()
    };
    let _ = timeout(
        Duration::from_secs(65),
        drive(&config, dir.path(), &live, poll, send),
    )
    .await;
    let times = sent.into_inner();
    assert_eq!(times.len(), 2);
    assert!(times[1] >= 60, "retried too soon at {times:?}");
    assert!(live.lock().unwrap().shutdown_error.is_some());
}

#[tokio::test(start_paused = true)]
async fn extension_does_not_follow_an_unrelated_trigger_after_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let config = example();
    for charge in [Some(90.), None] {
        let mut rule = Rule::default();
        let live = Mutex::new(Live::default());
        for (index, (battery_percent, runtime_seconds)) in
            [(Some(10.), None), (None, None), (charge, Some(90.))]
                .into_iter()
                .enumerate()
        {
            rule.observe(
                &config,
                dir.path(),
                &live,
                Ok(Sample {
                    power: Power::OnBattery,
                    battery_percent,
                    runtime_seconds,
                    ..Default::default()
                }),
                SystemTime::now(),
                None,
            );
            if index == 0 {
                let mut state = live.lock().unwrap();
                let id = state.controls(&config).unwrap().id;
                assert!(state.choose(&config, id, Choice::Extend));
            }
            if index == 2 {
                let state = live.lock().unwrap();
                assert_eq!(state.decision(&config).remaining_seconds, Some(60.));
                assert!(!state.controls(&config).unwrap().extended);
            }
            tokio::time::advance(Duration::from_secs(5)).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_helper_timeout_cannot_reuse_run_now_after_wake() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.action = PowerAction::Hibernate;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 600;
    config.shutdown.dry_run = false;
    for confirmed in [false, true] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let poll = |rule: &mut Rule| {
            live.lock().unwrap().begin_poll();
            rule.observe(
                &config,
                dir.path(),
                &live,
                sample(Power::OnBattery),
                SystemTime::now(),
                None,
            )
        };
        assert!(poll(&mut rule).is_none());
        let id = live.lock().unwrap().controls(&config).unwrap().id;
        assert!(live.lock().unwrap().choose(&config, id, Choice::Now));
        let request = poll(&mut rule).unwrap();
        live.lock().unwrap().resume = Some(Resume {
            last_wake: confirmed.then_some(10),
            paused_at: None,
        });
        tokio::time::advance(Duration::from_secs(600)).await;
        if confirmed {
            let mut state = live.lock().unwrap();
            rule.check_resume(&mut state, &config, Instant::now(), || Some(11));
        }
        rule.finish(
            &config,
            dir.path(),
            &live,
            request.level,
            Err("command timed out".into()),
        );
        for _ in 0..=24 {
            assert!(poll(&mut rule).is_none());
            tokio::time::advance(Duration::from_secs(5)).await;
        }
        let state = live.lock().unwrap();
        assert_eq!(
            state.decision.remaining_seconds,
            Some(if confirmed { 600. } else { 480. })
        );
        assert_ne!(state.controls(&config).unwrap().id, id);
        assert_eq!(state.shutdown_error.is_none(), confirmed);
    }
}

#[tokio::test]
async fn failed_poll_during_before_hook_revokes_run_now() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.delay_seconds = 600;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.dry_run = false;
    std::fs::write(
        dir.path().join("hooks.yaml"),
        format!(
            "- event: before_shutdown\n  program: '{}'\n  args: ['--list']",
            std::env::current_exe().unwrap().display()
        ),
    )
    .unwrap();
    let live = Mutex::new(Live {
        hooks: Hooks::load(dir.path()).unwrap(),
        ..Default::default()
    });
    let mut rule = Rule::default();
    let poll = |rule: &mut Rule| {
        rule.observe(
            &config,
            dir.path(),
            &live,
            sample(Power::OnBattery),
            SystemTime::now(),
            None,
        )
    };
    assert!(poll(&mut rule).is_none());
    {
        let mut state = live.lock().unwrap();
        let id = state.controls(&config).unwrap().id;
        assert!(state.choose(&config, id, Choice::Now));
        state.begin_poll();
    }
    let request = poll(&mut rule).unwrap();
    let invoke = attempt(&config, dir.path(), &live, request, |_| async {
        panic!("Run now dispatched after connection loss");
    });
    let missing = async {
        rule.observe(
            &config,
            dir.path(),
            &live,
            Err("offline".into()),
            SystemTime::now(),
            Some(request.level),
        );
    };
    let (result, ()) = tokio::join!(biased;invoke,missing);
    assert!(result.is_none());
    assert!(poll(&mut rule).is_none());
}

#[tokio::test(start_paused = true)]
async fn shutdown_failure_backs_off_even_if_the_ups_now_qualifies_for_sleep() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    config.shutdown.action = PowerAction::Sleep;
    let live = Mutex::new(Live::default());
    let mut first = true;
    let poll = || {
        std::future::ready(sample(if std::mem::take(&mut first) {
            Power::LowBattery
        } else {
            Power::OnBattery
        }))
    };
    let sent = std::cell::RefCell::new(Vec::new());
    let send = |level| {
        sent.borrow_mut().push(level);
        async {
            sleep(Duration::from_millis(1500)).await;
            Err("failed".into())
        }
    };
    let worker = drive(&config, dir.path(), &live, poll, send);
    tokio::pin!(worker);
    let _ = timeout(Duration::from_secs(31), &mut worker).await;
    assert_eq!(*sent.borrow(), [Urgency::LowBattery]);
    assert!(live.lock().unwrap().shutdown_error.is_some());
    let _ = timeout(Duration::from_secs(2), &mut worker).await;
    assert_eq!(*sent.borrow(), [Urgency::LowBattery, Urgency::Suspend]);
}

#[tokio::test(start_paused = true)]
async fn late_suspend_result_does_not_restart_the_loss_interval_twice() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.contact_loss_seconds = Some(30);
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let poll = |rule: &mut Rule, reading, running| {
        rule.observe(
            &config,
            dir.path(),
            &live,
            reading,
            SystemTime::now(),
            running,
        )
    };
    let request = poll(&mut rule, sample(Power::OnBattery), None).unwrap();
    {
        let mut state = live.lock().unwrap();
        state.resume = Some(Resume {
            last_wake: Some(10),
            paused_at: None,
        });
        rule.check_resume(&mut state, &config, Instant::now(), || Some(11));
    }
    for _ in 0..4 {
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(poll(&mut rule, Err("offline".into()), Some(request.level)).is_none());
    }
    rule.finish(
        &config,
        dir.path(),
        &live,
        request.level,
        Err("command timed out".into()),
    );
    tokio::time::advance(Duration::from_secs(10)).await;
    assert_eq!(
        poll(&mut rule, Err("offline".into()), None).map(|r| r.level),
        Some(Urgency::Normal)
    );
}

#[tokio::test(start_paused = true)]
async fn pause_before_suspend_dispatch_does_not_rearm_contact_loss() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.contact_loss_seconds = Some(30);
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let poll = |rule: &mut Rule, reading, running| {
        rule.observe(
            &config,
            dir.path(),
            &live,
            reading,
            SystemTime::now(),
            running,
        )
    };
    let request = poll(&mut rule, sample(Power::OnBattery), None).unwrap();
    // A poll completes after an unrelated pause while the before hook is
    // still pending. No suspend helper has been dispatched.
    tokio::time::advance(Duration::from_secs(65)).await;
    assert!(poll(&mut rule, Err("offline".into()), Some(request.level)).is_none());
    assert!(
        attempt(&config, dir.path(), &live, request, |_| async {
            panic!("expired suspend request");
        })
        .await
        .is_none()
    );
    for _ in 0..=30 {
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(poll(&mut rule, Err("offline".into()), None).is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn emergency_during_suspend_suppression_cannot_start_an_ordinary_timer() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.action = PowerAction::Sleep;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut actions = Vec::new();
    for elapsed in (0..=180).step_by(5) {
        if elapsed > 0 {
            tokio::time::advance(Duration::from_secs(5)).await;
        }
        let (power, charge) = match elapsed {
            65 => (Power::LowBattery, 20.),
            70..=175 => (Power::OnBattery, 30.),
            _ => (Power::OnBattery, 25.),
        };
        let reading = Ok(Sample {
            power,
            battery_percent: Some(charge),
            ..Default::default()
        });
        if let Some(request) =
            rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None)
        {
            let (level, result) =
                attempt(&config, dir.path(), &live, request, |level| async move {
                    if level == Urgency::Suspend {
                        Ok(())
                    } else {
                        Err("rejected".into())
                    }
                })
                .await
                .unwrap();
            actions.push((elapsed, level));
            rule.finish(&config, dir.path(), &live, level, result);
        }
    }
    assert_eq!(actions, [(60, Urgency::Suspend), (65, Urgency::LowBattery)]);
    assert_eq!(live.lock().unwrap().decision.remaining_seconds, Some(60.));
}

#[tokio::test(start_paused = true)]
async fn poll_before_suspend_success_does_not_start_the_next_countdown() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.dry_run = false;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 60;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let poll = |rule: &mut Rule, running| {
        rule.observe(
            &config,
            dir.path(),
            &live,
            sample(Power::OnBattery),
            SystemTime::now(),
            running,
        )
    };
    for _ in 0..12 {
        assert!(poll(&mut rule, None).is_none());
        tokio::time::advance(Duration::from_secs(5)).await;
    }
    let request = poll(&mut rule, None).unwrap();
    // No wake timestamp. A fresh battery poll wins the race with a
    // successful helper after the cached telemetry has expired.
    live.lock().unwrap().resume = Some(Resume::default());
    tokio::time::advance(Duration::from_secs(600)).await;
    assert!(poll(&mut rule, Some(request.level)).is_none());
    rule.finish(&config, dir.path(), &live, request.level, Ok(()));
    for _ in 0..24 {
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(poll(&mut rule, None).is_none());
    }
    let state = live.lock().unwrap();
    assert_eq!(state.decision.remaining_seconds, Some(60.));
    assert!(state.controls(&config).is_some());
}

#[tokio::test(start_paused = true)]
async fn failed_suspend_does_not_restore_an_outage_after_a_long_poll_gap() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    config.shutdown.contact_loss_seconds = Some(30);
    for poll_first in [false, true] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let poll = |rule: &mut Rule, reading, running| {
            rule.observe(
                &config,
                dir.path(),
                &live,
                reading,
                SystemTime::now(),
                running,
            )
        };
        let request = poll(&mut rule, sample(Power::OnBattery), None).unwrap();
        let outcome = attempt(&config, dir.path(), &live, request, |_| async {
            Err("rejected".into())
        })
        .await
        .unwrap();
        tokio::time::advance(Duration::from_secs(65)).await;
        if poll_first {
            assert!(poll(&mut rule, Err("offline".into()), Some(request.level)).is_none());
        }
        rule.finish(&config, dir.path(), &live, outcome.0, outcome.1);
        for _ in 0..=31 {
            assert!(poll(&mut rule, Err("offline".into()), None).is_none());
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        assert!(rule.last_battery.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn rejected_suspend_after_a_short_pause_keeps_the_run_now_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.action = PowerAction::Hibernate;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 600;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let poll = |rule: &mut Rule| {
        live.lock().unwrap().begin_poll();
        rule.observe(
            &config,
            dir.path(),
            &live,
            sample(Power::OnBattery),
            SystemTime::now(),
            None,
        )
    };
    assert!(poll(&mut rule).is_none());
    let id = live.lock().unwrap().controls(&config).unwrap().id;
    assert!(live.lock().unwrap().choose(&config, id, Choice::Now));
    let request = poll(&mut rule).unwrap();
    let (level, result) = attempt(&config, dir.path(), &live, request, |_| async {
        sleep(Duration::from_secs(10)).await;
        Err("rejected".into())
    })
    .await
    .unwrap();
    rule.finish(&config, dir.path(), &live, level, result);
    for _ in 0..30 {
        assert!(poll(&mut rule).is_none());
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    assert_eq!(poll(&mut rule).map(|r| r.level), Some(Urgency::Suspend));
}

#[tokio::test(start_paused = true)]
async fn emergency_failure_preserves_run_now_only_while_a_threshold_stays_active() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 600;
    for action in [
        PowerAction::Sleep,
        PowerAction::Hibernate,
        PowerAction::Shutdown,
    ] {
        config.shutdown.action = action;
        for charge in [Some(15.), Some(80.), None] {
            let live = Mutex::new(Live::default());
            let mut rule = Rule::default();
            let mut attempts = Vec::new();
            for seconds in (0..=40).step_by(5) {
                if seconds > 0 {
                    tokio::time::advance(Duration::from_secs(5)).await;
                }
                live.lock().unwrap().begin_poll();
                let reading = Ok(Sample {
                    power: if seconds == 10 {
                        Power::LowBattery
                    } else {
                        Power::OnBattery
                    },
                    battery_percent: if seconds == 10 { charge } else { Some(15.) },
                    ..Default::default()
                });
                rule.apply(
                    &config,
                    dir.path(),
                    &live,
                    reading,
                    SystemTime::now(),
                    || async {
                        attempts.push(seconds);
                        Err("rejected".into())
                    },
                )
                .await;
                if seconds == 0 {
                    let mut state = live.lock().unwrap();
                    let id = state.controls(&config).unwrap().id;
                    assert!(state.choose(&config, id, Choice::Now));
                }
            }
            if charge == Some(15.) {
                assert_eq!(attempts, [5, 10, 40]);
            } else {
                assert_eq!(attempts, [5, 10]);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn accepted_shutdown_cannot_shorten_the_delay_after_suspend() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.action = PowerAction::Sleep;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut attempts = Vec::new();
    for seconds in (0..=240).step_by(5) {
        if seconds > 0 {
            tokio::time::advance(Duration::from_secs(5)).await;
        }
        let reading = Ok(Sample {
            power: match seconds {
                65 | 70 => Power::LowBattery,
                75 | 80 => Power::ForcedShutdown,
                _ => Power::OnBattery,
            },
            battery_percent: Some(20.),
            ..Default::default()
        });
        rule.apply(
            &config,
            dir.path(),
            &live,
            reading,
            SystemTime::now(),
            || async {
                attempts.push(seconds);
                Ok(())
            },
        )
        .await;
    }
    assert_eq!(attempts, [60, 65, 75, 240]);
}

#[tokio::test(start_paused = true)]
async fn emergency_after_a_gap_does_not_transfer_an_extension() {
    use Power::*;
    let dir = tempfile::tempdir().unwrap();
    for (gap, urgent) in [(OnBattery, LowBattery), (Unknown, ForcedShutdown)] {
        for (charge, deadline) in [(90., 70), (10., 120)] {
            let mut config = example();
            config.shutdown.dry_run = false;
            let live = Mutex::new(Live::default());
            let mut rule = Rule::default();
            let mut attempts = Vec::new();
            for t in (0..=deadline).step_by(5) {
                let (power, battery_percent, runtime_seconds) = match t {
                    0 => (OnBattery, Some(10.), None),
                    5 => (gap, None, None),
                    10 => (urgent, Some(charge), Some(90.)),
                    _ => (OnBattery, Some(charge), Some(90.)),
                };
                let reading = Ok(Sample {
                    power,
                    battery_percent,
                    runtime_seconds,
                    ..Default::default()
                });
                rule.apply(
                    &config,
                    dir.path(),
                    &live,
                    reading,
                    SystemTime::now(),
                    || async {
                        attempts.push(t);
                        Err("rejected".into())
                    },
                )
                .await;
                if t == 0 {
                    let mut state = live.lock().unwrap();
                    let id = state.controls(&config).unwrap().id;
                    assert!(state.choose(&config, id, Choice::Extend));
                }
                if t == 15 {
                    let state = live.lock().unwrap();
                    assert_eq!(
                        state.decision.remaining_seconds,
                        Some((deadline - t) as f64)
                    );
                    assert_eq!(state.controls(&config).unwrap().extended, deadline == 120);
                }
                tokio::time::advance(Duration::from_secs(5)).await;
            }
            assert_eq!(attempts, [10, deadline]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn overlapping_metrics_keep_independent_extensions_after_another_gap() {
    let dir = tempfile::tempdir().unwrap();
    let config = example();
    for (extend_runtime, resume_charge, deadline) in [
        (false, false, 70),
        (false, true, 120),
        (true, false, 130),
        (true, true, 120),
    ] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        for t in (0..=deadline).step_by(5) {
            let (battery_percent, runtime_seconds) = match t {
                0 => (Some(10.), None),
                5 | 20 => (None, None),
                10 if extend_runtime => (None, Some(200.)),
                10 | 15 => (Some(10.), Some(200.)),
                _ if resume_charge => (Some(10.), Some(500.)),
                _ => (Some(80.), Some(200.)),
            };
            let reading = Ok(Sample {
                power: Power::OnBattery,
                battery_percent,
                runtime_seconds,
                ..Default::default()
            });
            rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None);
            {
                let mut state = live.lock().unwrap();
                if t == 0 || (t == 10 && extend_runtime) {
                    let id = state.controls(&config).unwrap().id;
                    assert!(state.choose(&config, id, Choice::Extend));
                }
                if t == 25 {
                    assert_eq!(
                        state.controls(&config).unwrap().extended,
                        resume_charge || extend_runtime
                    );
                    assert_eq!(
                        state.decision.remaining_seconds,
                        Some((deadline - t) as f64)
                    );
                }
                assert_eq!(state.decision.action == Action::DryRun, t == deadline);
            }
            tokio::time::advance(Duration::from_secs(5)).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn expired_run_now_during_hook_preserves_only_a_fresh_emergency() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.on_battery_seconds = Some(0);
    std::fs::write(
        dir.path().join("hooks.yaml"),
        format!(
            "- event: before_shutdown\n  program: '{}'\n  args: ['--list']",
            std::env::current_exe().unwrap().display()
        ),
    )
    .unwrap();
    for (urgent, after, gap_ms, expected) in [
        (
            Power::ForcedShutdown,
            Err("offline".into()),
            8200,
            Some(Urgency::ForcedShutdown),
        ),
        (
            Power::LowBattery,
            Err("offline".into()),
            8200,
            Some(Urgency::LowBattery),
        ),
        (Power::ForcedShutdown, Err("offline".into()), 9200, None),
        (
            Power::ForcedShutdown,
            sample(Power::Calibrating),
            8200,
            None,
        ),
    ] {
        let mut rule = Rule::default();
        let live = Mutex::new(Live {
            hooks: Hooks::load(dir.path()).unwrap(),
            ..Default::default()
        });
        let poll = |rule: &mut Rule, reading, running| {
            rule.observe(
                &config,
                dir.path(),
                &live,
                reading,
                SystemTime::now(),
                running,
            )
        };
        assert!(poll(&mut rule, sample(Power::OnBattery), None).is_none());
        {
            let mut state = live.lock().unwrap();
            let id = state.controls(&config).unwrap().id;
            assert!(state.choose(&config, id, Choice::Now));
            state.begin_poll();
        }
        let request = poll(&mut rule, sample(Power::OnBattery), None).unwrap();
        let invoke = attempt(&config, dir.path(), &live, request, |_| async { Ok(()) });
        tokio::pin!(invoke);
        tokio::select! {
            biased;
            _ = &mut invoke => panic!("hook did not yield"),
            _ = std::future::ready(()) => {}
        }
        // The original request expires at 9s and the emergency at 10s.
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(poll(&mut rule, sample(urgent), Some(request.level)).is_none());
        tokio::time::advance(Duration::from_millis(gap_ms)).await;
        assert!(poll(&mut rule, after, Some(request.level)).is_none());
        let result = invoke.await;
        assert_eq!(result.as_ref().map(|r| r.0), expected);
        if let Some((level, outcome)) = result {
            assert!(
                rule.finish(&config, dir.path(), &live, level, outcome)
                    .is_none()
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn rejected_suspend_preserves_failures_across_a_short_pause() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.action = PowerAction::Sleep;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 0;
    config.shutdown.contact_loss_seconds = Some(10);
    for accepted in [false, true] {
        let mut rule = Rule::default();
        let live = Mutex::new(Live::default());
        let poll = |rule: &mut Rule, reading, running| {
            rule.observe(
                &config,
                dir.path(),
                &live,
                reading,
                SystemTime::now(),
                running,
            )
        };
        let request = poll(&mut rule, sample(Power::OnBattery), None).unwrap();
        let (level, outcome) = attempt(&config, dir.path(), &live, request, |_| async {
            if accepted {
                Ok(())
            } else {
                Err("rejected".into())
            }
        })
        .await
        .unwrap();
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(poll(&mut rule, Err("offline".into()), Some(level)).is_none());
        tokio::time::advance(Duration::from_secs(10)).await;
        rule.finish(&config, dir.path(), &live, level, outcome);
        if accepted {
            tokio::time::advance(Duration::from_secs(10)).await;
            assert!(poll(&mut rule, Err("offline".into()), None).is_none());
        }
        assert_eq!(
            poll(&mut rule, Err("offline".into()), None).unwrap().level,
            Urgency::Normal
        );
    }
}

#[test]
fn service_handoff_requires_idle_mains_for_live_monitoring() {
    use crate::updates::safe_to_install;
    let mut config = example();
    let mut live = Live::default();
    assert!(safe_to_install(&live, &config));
    config.shutdown.dry_run = false;
    assert!(!safe_to_install(&live, &config));
    live.checked = Some(SystemTime::now());
    live.observed = Some(Instant::now());
    live.sample.power = Power::Online;
    assert!(safe_to_install(&live, &config));
    // The last completed decision was online. A newer FSD is waiting
    // for the other feeds, so neither handoff can use the old decision.
    live.checking_feeds = Some(Arc::default());
    live.stage(&Poll::from(sample(Power::ForcedShutdown)));
    assert!(!safe_to_install(&live, &config));
    live.sample.power = Power::Unknown;
    config.shutdown.dry_run = true;
    assert!(!safe_to_install(&live, &config));
    live.checking_feeds = None;
    live.pending_sample = None;
    config.shutdown.dry_run = false;
    live.sample.power = Power::OnBattery;
    assert!(!safe_to_install(&live, &config));
    live.decision.action = Action::Pending;
    config.shutdown.dry_run = true;
    assert!(!safe_to_install(&live, &config));
}

#[test]
fn tray_waits_for_two_failed_polls_but_never_delays_protection() {
    use crate::tray::Tray;
    use Power::*;
    let dir = tempfile::tempdir().unwrap();
    for power in [Online, OnBattery, LowBattery, ForcedShutdown] {
        let mut config = example();
        config.shutdown.contact_loss_seconds = None;
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut previous = None;
        let mut refresh = |reading: Option<Reading>| {
            if let Some(reading) = reading {
                rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None);
            }
            let state = live.lock().unwrap();
            let tray = Tray::from_live(&state, previous);
            let alert = tray.alert(previous);
            previous = Some(tray);
            (tray, alert)
        };
        let miss = || Some(Err("offline".into()));
        assert_eq!(refresh(miss()).1, None);
        let initial = refresh(Some(sample(power))).1;
        assert_eq!(initial.is_some(), power != Online);
        let (tray, alert) = refresh(miss());
        assert!(tray.tip().contains("unavailable"));
        assert_eq!(alert, None);
        assert_eq!(refresh(None).1, None);
        assert_eq!(refresh(Some(sample(power))).1, None);
        assert_eq!(refresh(miss()).1, None);
        assert!(refresh(miss()).1.unwrap().contains("unavailable"));
        assert_eq!(refresh(miss()).1, None);
        assert!(
            refresh(Some(sample(Online)))
                .1
                .unwrap()
                .contains("restored")
        );
    }

    let mut config = example();
    config.shutdown.contact_loss_seconds = Some(30);
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    for reading in [sample(OnBattery), Err("offline".into())] {
        rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None);
    }
    let state = live.lock().unwrap();
    let tray = Tray::from_live(&state, None);
    assert!(tray.alert(None).unwrap().contains("Contact loss countdown"));
}

#[tokio::test(start_paused = true)]
async fn tray_distinguishes_resumed_and_new_countdowns_after_one_miss() {
    use crate::tray::Tray;

    let mut config = example();
    config.shutdown.battery_below = Some(25);
    config.shutdown.runtime_below_seconds = Some(300);
    config.shutdown.contact_loss_seconds = None;
    let dir = tempfile::tempdir().unwrap();
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut previous = None;
    let battery = |charge, runtime| {
        Ok(Sample {
            power: Power::OnBattery,
            battery_percent: charge,
            runtime_seconds: Some(runtime),
            ..Default::default()
        })
    };
    let mut poll = |reading| {
        rule.observe(&config, dir.path(), &live, reading, SystemTime::now(), None);
        let tray = Tray::from_live(&live.lock().unwrap(), previous);
        let alert = tray.alert(previous);
        previous = Some(tray);
        alert
    };
    assert!(
        poll(battery(Some(20.), 600.))
            .unwrap()
            .contains("Countdown started")
    );
    for (missing, charge, runtime, new) in [
        (false, Some(20.), 600., false),
        (true, Some(20.), 600., false),
        (true, None, 200., true),
        (false, Some(20.), 600., true),
        (true, Some(40.), 200., true),
    ] {
        sleep(Duration::from_secs(5)).await;
        assert_eq!(poll(Err("offline".into())), None);
        sleep(Duration::from_secs(5)).await;
        if missing {
            assert_eq!(poll(battery(None, 600.)), None);
            sleep(Duration::from_secs(5)).await;
        }
        let alert = poll(battery(charge, runtime));
        assert_eq!(
            alert,
            new.then_some("Countdown started. Open the dashboard for details.")
        );
        assert_eq!(poll(battery(charge, runtime)), None);
    }
}

#[tokio::test(start_paused = true)]
async fn randomized_polls_only_dispatch_authorized_power_actions() {
    use Power::*;
    use std::cell::Cell;

    let dir = tempfile::tempdir().unwrap();
    let mut dispatched = [0; 4];
    // Seed 690319 queues forced shutdown behind a low-battery request,
    // then loses contact before the first request completes.
    for seed in (1..=36u64).chain([690319]) {
        let mut config = example();
        config.poll_seconds = 2;
        let rules = &mut config.shutdown;
        rules.action = [
            PowerAction::Shutdown,
            PowerAction::Hibernate,
            PowerAction::Sleep,
        ][seed as usize % 3];
        rules.force = seed % 2 == 0;
        rules.dry_run = seed % 5 == 0;
        rules.contact_loss_seconds = (seed % 4 != 0).then_some(5);
        rules.on_battery_seconds = Some(0);
        rules.battery_below = None;
        rules.runtime_below_seconds = None;
        rules.delay_seconds = seed % 6;
        // A fixed seed makes every failure reproducible. Track authorization
        // independently of the monitor, using only completed polls.
        let random = Cell::new(seed);
        let draw = || {
            let n = random
                .get()
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1);
            random.set(n);
            n >> 32
        };
        let live = Mutex::new(Live::default());
        let outage = Cell::new(None);
        let last_battery = Cell::new(None);
        let last_poll = Cell::new(Unknown);
        let misses = Cell::new(0);
        let running = Cell::new(None);
        let queued = Cell::new(None);
        let poll = || async {
            sleep(Duration::from_millis(draw() % 4000)).await;
            let power = match draw() % 12 {
                0..=2 => Online,
                3 => Calibrating,
                4 => ForcedShutdown,
                5 => LowBattery,
                6..=8 => Unknown,
                _ => OnBattery,
            };
            last_poll.set(power);
            if power == Unknown {
                misses.set(misses.get() + 1);
                return Err("offline".into());
            }
            misses.set(0);
            if power == Online {
                running.set(None);
            }
            let emergency = match power {
                LowBattery => Some(Urgency::LowBattery),
                ForcedShutdown => Some(Urgency::ForcedShutdown),
                _ => None,
            };
            // Any valid reading supersedes the earlier emergency. Only a
            // missed poll can leave the queued escalation in effect.
            queued.set(
                emergency
                    .filter(|&new| running.get().is_some_and(|old| new > old))
                    .map(|level| (level, Instant::now())),
            );
            if matches!(power, Online | Calibrating) {
                outage.set(None);
                last_battery.set(None);
            } else {
                outage.set(outage.get().or(Some(Instant::now())));
                last_battery.set(Some(Instant::now()));
            }
            sample(power)
        };
        let calls = Cell::new([0; 4]);
        let escalated_offline = Cell::new(false);
        let send = |level| {
            assert!(!config.shutdown.dry_run, "seed {seed}");
            let power = last_poll.get();
            assert_eq!(live.lock().unwrap().sample.power, power, "seed {seed}");
            let escalation = queued.take();
            let expected = match power {
                Online | Calibrating => panic!("dispatch on {power:?}, seed {seed}"),
                LowBattery => Urgency::LowBattery,
                ForcedShutdown => Urgency::ForcedShutdown,
                Unknown if level > Urgency::Normal => {
                    if level == Urgency::ForcedShutdown {
                        escalated_offline.set(true);
                    }
                    let (urgent, at) = escalation.expect("emergency must have been queued");
                    assert!(at.elapsed() <= Duration::from_secs(config.poll_seconds + 8));
                    urgent
                }
                Unknown => {
                    assert!(misses.get() >= 2, "seed {seed}");
                    let limit = config.shutdown.contact_loss_seconds.unwrap();
                    assert!(
                        last_battery.get().unwrap().elapsed().as_secs() >= limit,
                        "seed {seed}"
                    );
                    Urgency::Normal
                }
                OnBattery => {
                    assert!(
                        outage.get().unwrap().elapsed().as_secs() >= config.shutdown.delay_seconds,
                        "seed {seed}"
                    );
                    if config.shutdown.action == PowerAction::Shutdown {
                        Urgency::Normal
                    } else {
                        Urgency::Suspend
                    }
                }
            };
            assert_eq!(level, expected, "seed {seed}");
            let mut counts = calls.get();
            counts[level as usize] += 1;
            calls.set(counts);
            running.set(Some(level));
            async {
                sleep(Duration::from_millis(draw() % 5000)).await;
                running.set(None);
                if draw() % 3 == 0 {
                    Err("failed".into())
                } else {
                    Ok(())
                }
            }
        };
        let worker = drive(&config, dir.path(), &live, poll, send);
        timeout(
            Duration::from_secs(180),
            crate::log::SILENT.scope((), worker),
        )
        .await
        .unwrap_err();
        if seed == 690319 {
            assert!(escalated_offline.get(), "Lost the queued forced shutdown");
        }
        for (sum, count) in dispatched.iter_mut().zip(calls.get()) {
            *sum += count;
        }
    }
    assert!(dispatched.iter().all(|&n| n > 0), "{dispatched:?}");
}

#[test]
fn backup_needs_confirmed_utility_power_and_enabled_output() {
    for (power, status, expected) in [
        (Power::Online, "OL CHRG", true),
        (Power::Calibrating, "CAL OL", true),
        (Power::Online, "OL OFF", false),
        (Power::Calibrating, "CAL OB", false),
        (Power::ForcedShutdown, "OL FSD", false),
        (Power::Unknown, "OL OB", false),
        (Power::OnBattery, "OB", false),
    ] {
        assert_eq!(
            backup_available(&Sample {
                power,
                status: Some(status.into()),
                ..Default::default()
            }),
            expected,
            "{status}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn backup_revokes_countdowns_and_dispatch_without_changing_telemetry() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.contact_loss_seconds = Some(10);
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut observe = |reading, on_backup| {
        let poll = Poll {
            on_backup,
            ..Poll::from(reading)
        };
        rule.observe_poll(&config, dir.path(), &live, poll, None)
    };
    assert!(observe(sample(Power::OnBattery), false).is_none());
    assert!(live.lock().unwrap().controls(&config).is_some());
    let request = observe(sample(Power::ForcedShutdown), false).unwrap();
    for reading in [
        sample(Power::LowBattery),
        sample(Power::ForcedShutdown),
        Err("missing".into()),
        Err("missing".into()),
    ] {
        let power = reading.as_ref().map_or(Power::Unknown, |s| s.power);
        sleep(Duration::from_secs(6)).await;
        assert!(observe(reading, true).is_none());
        let state = live.lock().unwrap();
        assert_eq!(state.current(&config).power, power);
        assert_eq!(state.decision(&config).action, Action::Idle);
        assert!(state.controls(&config).is_none());
        assert!(state.dispatch_level(&config, request).is_none());
    }
    assert!(observe(sample(Power::LowBattery), false).is_some());
}

#[tokio::test(start_paused = true)]
async fn waiting_for_a_backup_does_not_refresh_the_main_reading() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let poll = Poll::from(sample(Power::ForcedShutdown));
    let stamp = (poll.acquired, poll.observed);
    sleep(Duration::from_secs(5)).await;
    let request = Rule::default()
        .observe_poll(&config, dir.path(), &live, poll, None)
        .unwrap();
    assert_eq!((request.acquired, request.observed), stamp);
    assert!(
        live.lock()
            .unwrap()
            .dispatch_level(&config, request)
            .is_some()
    );
    sleep(Duration::from_secs(5)).await;
    let state = live.lock().unwrap();
    assert_eq!(state.current(&config).power, Power::Unknown);
    assert!(state.dispatch_level(&config, request).is_none());
}

#[tokio::test(start_paused = true)]
async fn backup_pauses_contact_loss_only_for_a_confirmed_outage() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.contact_loss_seconds = Some(10);
    for (initial, recovery, expect_shutdown) in [
        (Power::OnBattery, None, true),
        (Power::LowBattery, Some(Power::Online), false),
        (Power::ForcedShutdown, Some(Power::Calibrating), false),
        (Power::Unknown, None, false),
    ] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut observe = |power, backup| {
            let reading = if power == Power::Unknown {
                Err("missing".into())
            } else {
                sample(power)
            };
            let mut poll = Poll::from(reading);
            poll.on_backup = backup;
            rule.observe_poll(&config, dir.path(), &live, poll, None)
        };
        assert!(observe(initial, true).is_none());
        if let Some(power) = recovery {
            assert!(observe(power, false).is_none());
        }
        for _ in 0..3 {
            sleep(Duration::from_secs(5)).await;
            assert!(observe(Power::Unknown, true).is_none());
        }
        for _ in 0..2 {
            sleep(Duration::from_secs(5)).await;
            assert!(observe(Power::Unknown, false).is_none());
        }
        sleep(Duration::from_secs(5)).await;
        assert_eq!(observe(Power::Unknown, false).is_some(), expect_shutdown);
    }
}

#[tokio::test(start_paused = true)]
async fn contact_loss_starts_when_the_last_backup_finishes_responding() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.contact_loss_seconds = Some(2);
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut observe = |poll| rule.observe_poll(&config, dir.path(), &live, poll, None);
    let outage = Poll {
        on_backup: true,
        ..Poll::from(sample(Power::OnBattery))
    };
    assert!(observe(outage).is_none());
    let missing = || Poll::from(Err("missing".into()));
    let first = missing();
    sleep(Duration::from_secs(5)).await;
    assert!(observe(first).is_none());
    assert_eq!(
        live.lock().unwrap().decision(&config).remaining_seconds,
        Some(2.)
    );
    sleep(Duration::from_secs(1)).await;
    assert!(observe(missing()).is_none());
    sleep(Duration::from_secs(1)).await;
    assert!(observe(missing()).is_some());
}

#[tokio::test(start_paused = true)]
async fn backup_recovery_preserves_accepted_commands_and_retry_backoff() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    for accepted in [false, true] {
        let (release, released) = tokio::sync::watch::channel(false);
        let live = Mutex::new(Live {
            release: Some(release),
            ..Default::default()
        });
        let mut rule = Rule::default();
        let result = if accepted {
            Ok(())
        } else {
            Err("failed".into())
        };
        rule.finish(&config, dir.path(), &live, Urgency::ForcedShutdown, result);
        for on_backup in [true, false] {
            let poll = Poll {
                on_backup,
                ..Poll::from(sample(Power::ForcedShutdown))
            };
            assert!(
                rule.observe_poll(&config, dir.path(), &live, poll, None)
                    .is_none()
            );
            assert_eq!(*released.borrow(), accepted);
            if accepted {
                assert_eq!(live.lock().unwrap().decision(&config).action, Action::Sent);
            }
        }
        sleep(Duration::from_secs(if accepted { 121 } else { 31 })).await;
        let poll = Poll::from(sample(Power::ForcedShutdown));
        assert!(
            rule.observe_poll(&config, dir.path(), &live, poll, None)
                .is_some()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn backup_cancels_reason_fallback_but_keeps_the_failed_attempt() {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    use std::{cell::Cell, process::ExitStatus};
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.reason = Some("6:12".into());
    config.poll_seconds = 1;
    let live = Mutex::new(Live::default());
    let attempts = Cell::new(0);
    let send = |_| {
        dispatch(&config, dir.path(), &live, |reason| {
            assert!(reason.is_some(), "fallback while on backup");
            attempts.set(attempts.get() + 1);
            async {
                sleep(Duration::from_millis(1500)).await;
                Ok(ExitStatus::from_raw(0x100))
            }
        })
    };
    let cycles = Cell::new(0);
    let poll = || async {
        cycles.set(cycles.get() + 1);
        let mut poll = Poll::from(sample(Power::ForcedShutdown));
        if cycles.get() == 2 {
            live.lock().unwrap().checking_feeds = Some(Arc::default());
            sleep(Duration::from_secs(1)).await;
            poll.on_backup = true;
        }
        poll
    };
    let worker = drive(&config, dir.path(), &live, poll, send);
    tokio::pin!(worker);
    assert!(timeout(Duration::from_secs(31), &mut worker).await.is_err());
    assert_eq!(attempts.get(), 1);
    assert!(timeout(Duration::from_secs(2), &mut worker).await.is_err());
    assert_eq!(attempts.get(), 2);
}

#[tokio::test(start_paused = true)]
async fn completed_poll_releases_both_command_and_update_waiters() {
    let dir = tempfile::tempdir().unwrap();
    let config = example();
    let live = Mutex::new(Live {
        checking_feeds: Some(Arc::default()),
        ..Live::default()
    });
    let finish = async {
        sleep(Duration::from_secs(5)).await;
        Rule::default().observe(
            &config,
            dir.path(),
            &live,
            sample(Power::OnBattery),
            SystemTime::now(),
            None,
        );
    };
    let both = async {
        tokio::join!(
            after_feeds(&live, |_, waited| waited),
            after_feeds(&live, |_, waited| waited),
            finish
        )
    };
    let (command, update, ()) = timeout(Duration::from_secs(6), both).await.unwrap();
    assert!(command && update);
    assert!(!after_feeds(&live, |_, waited| waited).await);
    assert!(!crate::updates::safe_to_install(
        &live.lock().unwrap(),
        &config
    ));
}

#[tokio::test(start_paused = true)]
async fn only_an_in_flight_emergency_can_outlast_a_second_feed_timeout() {
    let mut config = example();
    config.poll_seconds = 1;
    let mut live = Live::default();
    let request = Request {
        level: Urgency::ForcedShutdown,
        checked_backups: false,
        acquired: SystemTime::now(),
        observed: Instant::now(),
    };
    sleep(Duration::from_secs(11)).await;
    assert!(!live.request_fresh(&config, request, Power::Unknown));
    let request = Request {
        checked_backups: true,
        ..request
    };
    assert!(live.request_fresh(&config, request, Power::Unknown));
    assert!(!live.request_fresh(&config, request, Power::ForcedShutdown));
    assert!(!live.request_fresh(
        &config,
        Request {
            level: Urgency::Normal,
            ..request
        },
        Power::Unknown
    ));
    assert!(!live.request_fresh(
        &config,
        Request {
            acquired: SystemTime::now() - Duration::from_secs(20),
            ..request
        },
        Power::Unknown
    ));
    live.on_backup = true;
    assert!(!live.request_fresh(&config, request, Power::Unknown));
    live.on_backup = false;
    sleep(Duration::from_secs(4)).await;
    assert!(!live.request_fresh(&config, request, Power::Unknown));
}

#[tokio::test(start_paused = true)]
async fn a_new_backup_check_blocks_a_command_woken_by_the_previous_poll() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let request = rule
        .observe(
            &config,
            dir.path(),
            &live,
            sample(Power::ForcedShutdown),
            SystemTime::now(),
            None,
        )
        .unwrap();
    live.lock().unwrap().checking_feeds = Some(Arc::default());
    let command = attempt(&config, dir.path(), &live, request, |_| async {
        panic!("dispatched before checking the new backup")
    });
    tokio::pin!(command);
    assert!(
        timeout(Duration::from_millis(1), &mut command)
            .await
            .is_err()
    );
    {
        let mut state = live.lock().unwrap();
        state.checking_feeds.take().unwrap().notify_waiters();
        state.checking_feeds = Some(Arc::default());
    }
    assert!(
        timeout(Duration::from_millis(1), &mut command)
            .await
            .is_err()
    );
    rule.observe_poll(
        &config,
        dir.path(),
        &live,
        Poll {
            on_backup: true,
            ..Poll::from(sample(Power::ForcedShutdown))
        },
        Some(request.level),
    );
    assert!(command.await.is_none());
}

#[tokio::test(start_paused = true)]
async fn new_main_reading_updates_the_badge_without_exposing_obsolete_controls() {
    let mut config = example();
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 60;
    let dir = tempfile::tempdir().unwrap();
    let live = Mutex::new(Live::default());
    Rule::default().observe(
        &config,
        dir.path(),
        &live,
        sample(Power::OnBattery),
        SystemTime::now(),
        None,
    );
    let mut state = live.lock().unwrap();
    let id = state.controls(&config).unwrap().id;
    state.checking_feeds = Some(Arc::default());
    for power in [Power::ForcedShutdown, Power::Online] {
        state.stage(&Poll::from(sample(power)));
        assert_eq!(state.telemetry(&config).unwrap().power, power);
        assert_eq!(state.current(&config).power, Power::OnBattery);
        assert!(state.controls(&config).is_none());
        assert_eq!(state.decision(&config).action, Action::AwaitingMetric);
    }
    state.stage(&Poll::from(sample(Power::OnBattery)));
    state.feed_poll_started = Some(Instant::now());
    let mut backup = Live::default();
    let mut online = sample(Power::Online).unwrap();
    online.status = Some("OL".into());
    backup.record(online, None, SystemTime::now(), Instant::now(), 1);
    state.backups = Arc::new([(config.nut.clone(), Arc::new(Mutex::new(backup)))]);
    assert_eq!(state.decision(&config).action, Action::Idle);
    assert!(state.controls(&config).is_none());
    assert!(!state.choose(&config, id, Choice::Now));
}

#[tokio::test(start_paused = true)]
async fn replacing_a_backup_mid_poll_defers_the_loss_timer_and_pending_hook() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    config.shutdown.contact_loss_seconds = Some(2);
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 60;
    for reading in [Err("missing".into()), sample(Power::OnBattery)] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut observe = |poll| rule.observe_poll(&config, dir.path(), &live, poll, None);
        assert!(
            observe(Poll {
                on_backup: true,
                ..Poll::from(sample(Power::OnBattery))
            })
            .is_none()
        );
        let obsolete = Poll::from(reading);
        sleep(Duration::from_secs(4)).await;
        live.lock().unwrap().set_backups(&[]);
        assert!(observe(obsolete).is_none());
        {
            let mut state = live.lock().unwrap();
            assert!(state.checking_feeds());
            assert_ne!(state.decision.action, Action::Pending);
            state.feeds_changed = false;
        }
        let replacement = Poll::from(Err("missing".into()));
        sleep(Duration::from_secs(5)).await;
        assert!(observe(replacement).is_none());
        assert_eq!(
            live.lock().unwrap().decision(&config).remaining_seconds,
            Some(2.)
        );
        sleep(Duration::from_secs(2)).await;
        assert!(observe(Poll::from(Err("missing".into()))).is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn staged_failures_and_backup_replies_belong_to_the_current_poll() {
    let config = example();
    let mut live = Live::default();
    let mut backup = Live::default();
    backup.record(
        sample(Power::Online).unwrap(),
        None,
        SystemTime::now(),
        Instant::now(),
        config.poll_seconds,
    );
    sleep(Duration::from_secs(1)).await;
    let start = Instant::now();
    live.stage(&Poll::from(Err("new error".into())));
    assert_eq!(live.telemetry(&config).unwrap().power, Power::Unknown);
    assert_eq!(live.read_error(&config), Some("new error"));
    assert_eq!(backup.current(&config).power, Power::Online);
    assert!(!backup.replied_since(start));
    backup.record(
        sample(Power::Online).unwrap(),
        None,
        SystemTime::now(),
        Instant::now(),
        config.poll_seconds,
    );
    assert!(backup.replied_since(start));
    live.stage(&Poll::from(sample(Power::ForcedShutdown)));
    assert_eq!(live.read_error(&config), None);
}

#[test]
fn history_allows_two_consecutive_timeouts_only_for_coordinated_polls() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    for (backups, seconds, gap) in [(false, 11, true), (true, 11, false), (true, 15, true)] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let poll = Poll::from(Err("timeout".into()));
        {
            let mut state = live.lock().unwrap();
            if backups {
                state.stage(&poll);
            }
            state.record(
                sample(Power::Online).unwrap(),
                None,
                poll.acquired - Duration::from_secs(seconds),
                poll.observed - Duration::from_secs(seconds),
                1,
            );
        }
        rule.observe_poll(&config, dir.path(), &live, poll, None);
        let points = live.lock().unwrap().history.snapshot();
        assert_eq!(
            serde_json::to_value(points.last().unwrap()).unwrap()["gap"],
            gap
        );
    }
}

#[tokio::test(start_paused = true)]
async fn feed_edit_cannot_preserve_run_now_or_a_recovered_threshold() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.delay_seconds = 10;
    config.shutdown.battery_below = Some(30);
    config.shutdown.on_battery_seconds = None;
    let battery = |percent| {
        Ok(Sample {
            power: Power::OnBattery,
            battery_percent: Some(percent),
            ..Default::default()
        })
    };
    for gap in [true, false] {
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut observe =
            |reading| rule.observe_poll(&config, dir.path(), &live, Poll::from(reading), None);
        assert!(observe(battery(20.)).is_none());
        {
            let mut state = live.lock().unwrap();
            let id = state.controls(&config).unwrap().id;
            if gap {
                assert!(state.choose(&config, id, Choice::Now));
            }
            state.begin_poll();
            state.set_backups(&[]);
        }
        sleep(Duration::from_secs(if gap { 1 } else { 10 })).await;
        assert!(
            observe(if gap {
                Err("offline".into())
            } else {
                battery(80.)
            })
            .is_none()
        );
        live.lock().unwrap().feeds_changed = false;
        assert!(observe(battery(20.)).is_none());
        assert_eq!(
            live.lock().unwrap().decision(&config).remaining_seconds,
            Some(if gap { 9. } else { 10. })
        );
    }
}

#[tokio::test(start_paused = true)]
async fn feed_edit_between_misses_still_confirms_the_main_outage() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.shutdown.contact_loss_seconds = Some(2);
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut observe = |poll| rule.observe_poll(&config, dir.path(), &live, poll, None);
    let missing = || Poll::from(Err("missing".into()));
    assert!(observe(Poll::from(sample(Power::OnBattery))).is_none());
    assert!(observe(missing()).is_none());
    live.lock().unwrap().set_backups(&[]);
    assert!(observe(Poll::from(sample(Power::OnBattery))).is_none());
    live.lock().unwrap().feeds_changed = false;
    let replacement = missing();
    sleep(Duration::from_secs(5)).await;
    assert!(observe(replacement).is_none());
    assert!(observe(missing()).is_some());
}

#[tokio::test(start_paused = true)]
async fn editing_a_slow_feed_keeps_the_active_countdown_and_its_deadline() {
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.on_battery_seconds = Some(0);
    config.shutdown.delay_seconds = 60;
    let dir = tempfile::tempdir().unwrap();
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let mut id = None;
    for (edit, left) in [(false, 55.), (true, 49.)] {
        let reading = Poll::from(sample(Power::OnBattery));
        live.lock().unwrap().stage(&reading);
        if edit {
            live.lock().unwrap().set_backups(&[]);
        }
        sleep(READ_TIMEOUT).await;
        assert!(
            rule.observe_poll(&config, dir.path(), &live, reading, None)
                .is_none()
        );
        {
            let state = live.lock().unwrap();
            assert_eq!(state.decision.action, Action::Pending);
            assert_eq!(state.decision(&config).remaining_seconds, Some(left));
            let current = state.controls(&config).unwrap().id;
            assert_eq!(*id.get_or_insert(current), current);
        }
        sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn activating_the_first_backup_during_fsd_allows_two_feed_timeouts() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.poll_seconds = 1;
    config.shutdown.dry_run = false;
    let live = Mutex::new(Live::default());
    let mut rule = Rule::default();
    let fsd = Poll::from(sample(Power::ForcedShutdown));
    {
        let mut state = live.lock().unwrap();
        state.set_backups(&[]);
        state.backups = Arc::new([(config.nut.clone(), Arc::default())]);
    }
    let request = rule
        .observe_poll(&config, dir.path(), &live, fsd, None)
        .unwrap();
    for _ in 0..2 {
        let poll = Poll::from(Err("lost main".into()));
        {
            let mut state = live.lock().unwrap();
            state.feeds_changed = false;
            state.stage(&poll);
        }
        sleep(READ_TIMEOUT).await;
        rule.observe_poll(&config, dir.path(), &live, poll, Some(request.level));
        assert_eq!(
            live.lock().unwrap().dispatch_level(&config, request),
            Some(Urgency::ForcedShutdown)
        );
        sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn staged_battery_metrics_must_still_qualify_for_countdown_controls() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.battery_below = Some(25);
    config.shutdown.runtime_below_seconds = Some(60);
    config.shutdown.delay_seconds = 60;
    let live = Mutex::new(Live::default());
    let battery = |charge, runtime| {
        Poll::from(Ok(Sample {
            power: Power::OnBattery,
            battery_percent: charge,
            runtime_seconds: runtime,
            ..Default::default()
        }))
    };
    Rule::default().observe_poll(&config, dir.path(), &live, battery(Some(20.), None), None);
    let mut state = live.into_inner().unwrap();
    let id = state.controls(&config).unwrap().id;
    for charge in [None, Some(80.)] {
        state.stage(&battery(charge, None));
        assert!(state.controls(&config).is_none());
        assert!(!state.choose(&config, id, Choice::Extend));
        assert!(!state.choose(&config, id, Choice::Now));
    }
    state.stage(&battery(None, Some(40.)));
    assert_eq!(state.controls(&config).unwrap().id, id);
    config.shutdown.on_battery_seconds = Some(3);
    sleep(Duration::from_secs(3)).await;
    state.stage(&battery(None, None));
    assert_eq!(state.controls(&config).unwrap().id, id);
}

#[tokio::test(start_paused = true)]
async fn replacing_an_online_feed_does_not_announce_an_unconfirmed_emergency() {
    use crate::tray::Tray;
    let dir = tempfile::tempdir().unwrap();
    let mut config = example();
    config.shutdown.dry_run = false;
    config.poll_seconds = 1;
    for power in [Power::LowBattery, Power::ForcedShutdown] {
        for recovered in [false, true] {
            let live = Mutex::new(Live::default());
            let mut rule = Rule::default();
            let emergency = || Poll::from(sample(power));
            let mut observe =
                |poll, running| rule.observe_poll(&config, dir.path(), &live, poll, running);
            assert!(
                observe(
                    Poll {
                        on_backup: true,
                        ..emergency()
                    },
                    None
                )
                .is_none()
            );
            let before = Tray::from_live(&live.lock().unwrap(), None);
            let old = emergency();
            let mut nut = config.nut.clone();
            nut.ups = "replacement".into();
            nut.backup_priority = Some(1);
            live.lock().unwrap().set_backups(&[Observer {
                nut,
                interval: 1,
                live: Arc::default(),
                task: None,
            }]);
            let request = observe(old, None).unwrap();
            {
                let mut state = live.lock().unwrap();
                assert!(state.checking_feeds());
                let interim = Tray::from_live(&state, Some(before));
                assert!(interim.alert(Some(before)).is_none());
                assert_eq!(state.decision(&config).action, Action::AwaitingMetric);
                state.feeds_changed = false;
            }
            let replacement = Poll {
                on_backup: recovered,
                ..Poll::from(Err("lost main".into()))
            };
            sleep(READ_TIMEOUT).await;
            observe(replacement, (!recovered).then_some(request.level));
            let state = live.lock().unwrap();
            assert!(!state.checking_feeds());
            assert_eq!(state.on_backup, recovered);
            assert_eq!(state.dispatch_level(&config, request).is_some(), !recovered);
        }
    }
}

#[test]
fn protected_feeds_share_the_fastest_interval_and_ignore_independent_monitors() {
    let mut config = example();
    config.nut.poll_seconds = Some(12);
    let mut live = Live::default();
    let observer = |rank, interval| Observer {
        nut: Nut {
            backup_priority: rank,
            ..config.nut.clone()
        },
        interval,
        live: Arc::default(),
        task: None,
    };
    live.set_backups(&[
        observer(None, 1),
        observer(Some(1), 20),
        observer(Some(2), 3),
    ]);
    assert_eq!(live.poll_interval(&config), 3);
    live.set_backups(&[observer(Some(1), 20)]);
    assert_eq!(live.poll_interval(&config), 12);
    live.set_backups(&[]);
    assert_eq!(live.poll_interval(&config), 12);
}
