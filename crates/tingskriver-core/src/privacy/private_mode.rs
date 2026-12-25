//! Private mode: while it is on, dictation saves no text, audio or timings and
//! approved delivery pauses. It lives in memory only, so it is always off
//! after a restart.
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy)]
struct On {
    /// Both clocks: `Instant` may stand still while the machine sleeps and
    /// `SystemTime` can be set back.
    until: Option<(Instant, SystemTime)>,
}

#[derive(Clone, Copy)]
struct State {
    on: Option<On>,
    /// When the mode was last switched off or ran out.
    last_off: Option<Instant>,
}

pub struct PrivateMode(Mutex<State>);

impl Default for PrivateMode {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL: PrivateMode = PrivateMode::new();

/// The one switch of the running app (tray, settings page, pill).
pub fn global() -> &'static PrivateMode {
    &GLOBAL
}

impl PrivateMode {
    pub const fn new() -> Self {
        Self(Mutex::new(State {
            on: None,
            last_off: None,
        }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Switch on; `hours` 0 means until switched off.
    pub fn enable(&self, hours: u32) {
        self.enable_for((hours > 0).then(|| Duration::from_secs(u64::from(hours) * 60 * 60)));
    }

    fn enable_for(&self, duration: Option<Duration>) {
        let until = duration.map(|d| (Instant::now() + d, SystemTime::now() + d));
        self.state().on = Some(On { until });
        log::info!("Privacy: private mode on");
    }

    pub fn disable(&self) {
        let mut state = self.state();
        if state.on.take().is_some() {
            state.last_off = Some(Instant::now());
            log::info!("Privacy: private mode off");
        }
    }

    /// Also switches the mode off when its time is up.
    pub fn is_active(&self) -> bool {
        let mut state = self.state();
        let expired = state
            .on
            .and_then(|on| on.until)
            .is_some_and(|(instant, wall)| Instant::now() >= instant || SystemTime::now() >= wall);
        if expired {
            state.on = None;
            state.last_off = Some(Instant::now());
            log::info!("Privacy: private mode ran out");
        }
        state.on.is_some()
    }

    /// Whether the mode was on at any time from `start` until now, so a
    /// dictation begun in private mode stays private.
    pub fn active_since(&self, start: Instant) -> bool {
        self.is_active() || self.state().last_off.is_some_and(|off| off >= start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_starts_off_switches_and_runs_out() {
        let mode = PrivateMode::new();
        assert!(!mode.is_active());
        mode.enable(0);
        assert!(mode.is_active());
        let began = Instant::now();
        mode.disable();
        assert!(!mode.is_active());
        assert!(mode.active_since(began));
        assert!(!mode.active_since(Instant::now() + Duration::from_secs(1)));
        mode.enable(8);
        assert!(mode.is_active());
        mode.enable_for(Some(Duration::ZERO));
        assert!(!mode.is_active());
    }
}
