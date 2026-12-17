use super::{
    direct_relay_entries, direct_relay_failed, filter_failed_relay_entries,
    is_shared_relay_endpoint, pick_direct_relay_host, pick_relay_host,
    probe_relay_entries_one_at_a_time, relay_entries, relay_log_host, FAILED_RELAY_HOSTS,
    RELAY_FAILURE_PENALTY_MS, RELAY_OVER_TLS, RELAY_PROBES, RELAY_PROBE_MAX_AGE,
};
use hbb_common::{config, log, tokio};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(20);
const CONFIRM: Duration = Duration::from_secs(35);

tokio::task_local! {
    pub(crate) static PRECONNECT: ();
}

pub(crate) fn preconnecting() -> bool {
    PRECONNECT.try_with(|_| ()).is_ok()
}

pub(crate) fn relay_host(endpoint: &str) -> Option<String> {
    if config::use_ws()
        || !config::HARD_SETTINGS
            .read()
            .unwrap()
            .get(RELAY_OVER_TLS)
            .is_some_and(|v| v == "Y")
    {
        return None;
    }
    let host = relay_log_host(endpoint);
    (is_shared_relay_endpoint(endpoint) || direct_relay_entries().contains(&host)).then_some(host)
}

// Like direct_relay(), compare against every shared entry before applying the
// shared-entry exclusion list. The actual dial still has to land on this host.
fn best_host(peer: &str, scores: &[(String, Option<f64>)], now: Instant) -> Option<String> {
    let entries = relay_entries();
    let direct = direct_relay_entries();
    let fresh = Some(Duration::ZERO);
    if !direct_relay_failed(peer) {
        if let Some(host) =
            pick_direct_relay_host(entries.first()?, &entries, &direct, scores, fresh)
        {
            return available(host, now).then(|| host.to_owned());
        }
    }
    let available = filter_failed_relay_entries(entries, &FAILED_RELAY_HOSTS.lock().unwrap(), now);
    Some(pick_relay_host(available.first()?, &available, scores, fresh).to_owned())
}

fn available(host: &str, now: Instant) -> bool {
    !filter_failed_relay_entries(
        vec![host.to_owned()],
        &FAILED_RELAY_HOSTS.lock().unwrap(),
        now,
    )
    .is_empty()
}

pub(crate) fn still_available(peer: &str, host: &str, now: Instant) -> bool {
    available(host, now)
        && (relay_entries().iter().any(|h| h == host)
            || (!direct_relay_failed(peer) && direct_relay_entries().iter().any(|h| h == host)))
}

#[derive(Default)]
pub(crate) struct Schedule {
    next: Option<Instant>,
    failures: u32,
}

impl Schedule {
    fn due(&self, now: Instant) -> bool {
        self.next.map_or(true, |next| now >= next)
    }

    pub(crate) fn failed(&mut self, now: Instant) {
        self.next = Some(now + Duration::from_secs(300 << self.failures));
        self.failures = (self.failures + 1).min(2);
    }

    pub(crate) fn switched(&mut self, now: Instant) {
        self.next = Some(now + Duration::from_secs(600));
        self.failures = 0;
    }
}

#[derive(Default)]
pub(crate) struct Activity {
    pub files: bool,
    pub busy: bool,
    pub buttons: i32,
    pub input: Option<Instant>,
    pub clipboard: Option<Instant>,
}

impl Activity {
    pub(crate) fn blocked(&self, now: Instant) -> bool {
        self.files
            || self.busy
            || self.buttons != 0
            || self
                .input
                .is_some_and(|t| now.duration_since(t).as_secs() < 1)
            || self
                .clipboard
                .is_some_and(|t| now.duration_since(t).as_secs() < 30)
    }
}

#[derive(Default)]
pub(crate) struct Watch {
    samples: VecDeque<(Instant, u32)>,
    probing: Option<Instant>,
    candidate: Option<(String, Instant)>,
    confirmed: Option<Instant>,
}

impl Watch {
    pub(crate) fn evaluating(&self) -> bool {
        self.probing.is_some() || self.candidate.is_some()
    }

    pub(crate) fn delay(&mut self, now: Instant, ms: u32) {
        self.trim(now);
        if ms != 0 {
            self.samples.push_back((now, ms));
        }
    }

    fn trim(&mut self, now: Instant) {
        while self
            .samples
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > WINDOW)
        {
            self.samples.pop_front();
        }
    }

    pub(crate) fn slow(&mut self, now: Instant) -> Option<f64> {
        self.trim(now);
        // The peer measures one round trip at a time, so a route that takes seconds per trip
        // leaves only a few samples in the window. Those are the routes most in need of a switch.
        let stalled = self.samples.len() >= 2 && self.samples.iter().all(|(_, ms)| *ms >= 1000);
        if self.samples.len() < 5 && !stalled {
            return None;
        }
        let mut values: Vec<_> = self.samples.iter().map(|(_, ms)| *ms).collect();
        values.sort_unstable();
        let n = values.len();
        let median = (values[(n - 1) / 2] as f64 + values[n / 2] as f64) / 2.0;
        (median >= 150.0).then_some(median)
    }

    fn compare(
        &mut self,
        schedule: &mut Schedule,
        now: Instant,
        current: Option<f64>,
        best: Option<(&str, f64)>,
    ) {
        let faster = best.filter(|(_, score)| {
            *score < RELAY_FAILURE_PENALTY_MS
                && current.is_some_and(|ms| *score + 80.0_f64.max(ms * 0.3) <= ms)
        });
        // An old finding says nothing about the routes now, so it has to be made again.
        self.candidate = self
            .candidate
            .take()
            .filter(|(_, at)| now.duration_since(*at) < RELAY_PROBE_MAX_AGE);
        // One probe can spike, so the session itself has to be that slow too.
        let stalled = self.slow(now).is_some_and(|ms| ms >= 500.0);
        match (self.candidate.as_ref().map(|c| c.0.as_str()), faster) {
            // A route this much worse is not noise, and confirming it would prolong the stall.
            (None, Some((host, score)))
                if stalled && current.is_some_and(|ms| ms >= 500.0 && score * 3.0 <= ms) =>
            {
                self.candidate = Some((host.to_owned(), now));
                self.confirmed = Some(now);
            }
            (None, Some((host, _))) => {
                self.candidate = Some((host.to_owned(), now));
                schedule.next = Some(now + CONFIRM);
            }
            (Some(first), Some((host, _))) if first == host && schedule.due(now) => {
                self.confirmed = Some(now);
            }
            _ => {
                self.candidate = None;
                schedule.failed(now);
            }
        }
    }

    fn take_target(&mut self, now: Instant, activity: &Activity) -> Option<String> {
        self.confirmed?;
        // A route that has recovered needs measuring again before it is left.
        if self.slow(now).is_none() {
            self.confirmed = None;
            self.candidate = None;
            return None;
        }
        if activity.blocked(now) {
            return None;
        }
        self.confirmed = None;
        self.candidate.take().map(|c| c.0)
    }

    pub(crate) fn tick(
        &mut self,
        schedule: &mut Schedule,
        now: Instant,
        peer: &str,
        current: &str,
        activity: &Activity,
    ) -> Option<String> {
        if let Some(start) = self.probing {
            let state = RELAY_PROBES.lock().unwrap();
            if state.running {
                return None;
            }
            self.probing = None;
            // Never mix partial results with saved scores, or count one batch twice.
            if state.started_at != Some(start) || !state.finished_at.is_some_and(|t| t >= start) {
                self.candidate = None;
                schedule.failed(now);
                log::info!("Reroute skipped: incomplete probe");
                return None;
            }
            let scores = state.scores.clone();
            drop(state);
            let score = |host: &str| scores.iter().find(|s| s.0 == host).and_then(|s| s.1);
            let host = best_host(peer, &scores, now);
            let best = host.as_deref().and_then(|h| score(h).map(|ms| (h, ms)));
            let ms = score(current);
            self.compare(schedule, now, ms, best);
            let result = match (&self.candidate, self.confirmed) {
                (None, _) => "no consistent improvement",
                (_, None) => "awaiting confirmation",
                _ => "confirmed",
            };
            log::info!("Reroute {current}={ms:?} best={best:?}: {result}");
        }
        if let Some(confirmed) = self.confirmed {
            if now.duration_since(confirmed) >= RELAY_PROBE_MAX_AGE {
                self.confirmed = None;
                self.candidate = None;
                schedule.failed(now);
                log::info!("Reroute skipped: confirmation expired while busy");
                return None;
            }
            return self.take_target(now, activity);
        }
        if !schedule.due(now) {
            return None;
        }
        let delay = self.slow(now)?;
        {
            let state = RELAY_PROBES.lock().unwrap();
            if state.running
                || state
                    .finished_at
                    .is_some_and(|t| now.duration_since(t) < CONFIRM)
            {
                return None;
            }
        }
        probe_relay_entries_one_at_a_time();
        let start = RELAY_PROBES.lock().unwrap().started_at;
        if let Some(t) = start.filter(|t| *t >= now) {
            self.probing = Some(t);
            log::info!("Reroute probe: {current} median={delay} ms");
        } else {
            self.candidate = None;
            schedule.failed(now);
            log::info!("Reroute skipped: probe unavailable");
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slow_session(now: Instant) -> Watch {
        let mut watch = Watch::default();
        for delay in [290, 300, 90, 320, 305] {
            watch.delay(now, delay);
        }
        watch
    }

    #[test]
    fn kh11_waits_for_two_hong_kong_results_and_idle_input() {
        let first = Instant::now();
        let mut watch = slow_session(first);
        let mut schedule = Schedule::default();
        let mut activity = Activity::default();
        let hk = Some(("relay.fancr.top", 90.0));
        assert_eq!(watch.slow(first), Some(300.0));
        watch.compare(&mut schedule, first, Some(300.0), hk);
        assert_eq!(watch.take_target(first, &activity), None);
        assert!(!schedule.due(first + Duration::from_secs(34)));
        let second = first + Duration::from_secs(35);
        assert!(schedule.due(second));
        assert_eq!(watch.slow(second), None);
        for _ in 0..4 {
            watch.delay(second, 300);
        }
        assert_eq!(watch.slow(second), None);
        watch.delay(second, 300);
        watch.compare(&mut schedule, second, Some(300.0), hk);
        activity.files = true;
        assert_eq!(watch.take_target(second, &activity), None);
        activity.files = false;
        activity.input = Some(second);
        assert_eq!(watch.take_target(second, &activity), None);
        assert_eq!(
            watch
                .take_target(second + Duration::from_secs(1), &activity)
                .as_deref(),
            Some("relay.fancr.top")
        );
    }

    #[test]
    fn noisy_or_insufficient_improvement_does_not_switch() {
        let t = Instant::now();
        let next = t + CONFIRM;
        for (current, host, best) in [
            (Some(100.0), "hk", 90.0),
            (Some(300.0), "other", 90.0),
            (Some(200.0), "hk", 125.0),
            (Some(400.0), "hk", 290.0),
            (Some(3000.0), "hk", 1500.0),
            (None, "hk", 90.0),
        ] {
            let mut watch = slow_session(next);
            let mut schedule = Schedule::default();
            watch.compare(&mut schedule, t, Some(300.0), Some(("hk", 90.0)));
            watch.compare(&mut schedule, next, current, Some((host, best)));
            assert_eq!(watch.take_target(next, &Activity::default()), None);
        }
    }

    // 2026-12-17: r1 answered in 5-7 s for three minutes and the session never probed.
    #[test]
    fn a_stalled_route_switches_after_one_probe() {
        let now = Instant::now();
        let mut watch = Watch::default();
        for delay in [5200, 6800, 7100] {
            watch.delay(now, delay);
        }
        assert_eq!(watch.slow(now), Some(6800.0));
        let mut schedule = Schedule::default();
        watch.compare(&mut schedule, now, Some(1067.0), Some(("dmit", 61.0)));
        assert_eq!(
            watch.take_target(now, &Activity::default()).as_deref(),
            Some("dmit")
        );
    }

    #[test]
    fn a_stale_first_result_needs_confirming_again() {
        let t = Instant::now();
        let later = t + RELAY_PROBE_MAX_AGE;
        let hk = Some(("hk", 90.0));
        let mut watch = slow_session(later);
        let mut schedule = Schedule::default();
        watch.compare(&mut schedule, t, Some(300.0), hk);
        watch.compare(&mut schedule, later, Some(300.0), hk);
        assert_eq!(watch.take_target(later, &Activity::default()), None);
    }

    #[test]
    fn failed_evaluations_back_off_and_success_cools_down_across_rounds() {
        let mut now = Instant::now();
        let mut schedule = Schedule::default();
        for seconds in [300, 600, 1200, 1200] {
            Watch::default().compare(&mut schedule, now, Some(180.0), Some(("hk", 150.0)));
            assert!(!schedule.due(now + Duration::from_secs(seconds - 1)));
            now += Duration::from_secs(seconds);
            assert!(schedule.due(now));
        }
        schedule.switched(now);
        assert!(!schedule.due(now + Duration::from_secs(599)));
        assert!(schedule.due(now + Duration::from_secs(600)));
    }
}
