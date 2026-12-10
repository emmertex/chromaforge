#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowState {
    pub focused: bool,
    pub visible: bool,
}

impl WindowState {

    pub fn of(ctx: &egui::Context) -> Self {
        ctx.input(|i| WindowState { focused: i.focused, visible: i.viewport().visible().unwrap_or(true) })
    }
}

#[derive(Debug, Default)]
pub struct FocusWatch {
    last: Option<WindowState>,

    pending: Option<&'static str>,

    follow: Option<&'static str>,

    pub changes: u64,

    pub last_ms: Option<f64>,

    pub worst_ms: f64,
}

pub fn change(before: WindowState, now: WindowState) -> Option<&'static str> {
    match (before.focused, now.focused, before.visible, now.visible) {
        (false, true, ..) => Some("window focus gained"),
        (true, false, ..) => Some("window focus lost"),
        (_, _, false, true) => Some("window shown"),
        (_, _, true, false) => Some("window hidden"),
        _ => None,
    }
}

impl FocusWatch {

    pub fn observe(&mut self, now: WindowState, host_prev_ms: Option<f64>) -> Option<&'static str> {
        if let (Some(what), Some(ms)) = (self.follow.take(), host_prev_ms.filter(|m| m.is_finite())) {
            log::debug!("{what}: {ms:.1} ms host frame (painting and presenting included)");
            if profiling() {
                eprintln!("[profile] {what}: {ms:.1} ms host frame (painting and presenting included)");
            }
        }
        let before = self.last.replace(now);
        self.pending = before.and_then(|b| change(b, now));
        if self.pending.is_some() {
            self.changes = self.changes.saturating_add(1);
        }
        self.pending
    }

    pub fn finish(&mut self, logic_ms: f64, layout_ms: f64) {
        let Some(what) = self.pending.take() else { return };
        self.follow = Some(what);
        let ms = if (logic_ms + layout_ms).is_finite() { (logic_ms + layout_ms).max(0.0) } else { 0.0 };
        self.last_ms = Some(ms);
        self.worst_ms = self.worst_ms.max(ms);
        log::debug!("{what}: {ms:.1} ms on the UI thread (logic {logic_ms:.1} ms, layout {layout_ms:.1} ms)");
        if profiling() {
            eprintln!("[profile] {what}: {ms:.1} ms on the UI thread (logic {logic_ms:.1} ms, layout {layout_ms:.1} ms)");
        }
    }
}

fn profiling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| lcc_brand::env_is_set("PROFILE"))
}

#[cfg(test)]
mod tests {
    use super::*;

    impl FocusWatch {
        fn observe_t(&mut self, now: WindowState) -> Option<&'static str> {
            self.observe(now, Some(f64::NAN))
        }
    }

    const FV: WindowState = WindowState { focused: true, visible: true };
    const BV: WindowState = WindowState { focused: false, visible: true };
    const BH: WindowState = WindowState { focused: false, visible: false };

    #[test]
    fn changes_are_named_and_counted_once() {
        let mut w = FocusWatch::default();
        assert_eq!(w.observe_t(FV), None, "the first frame is no change");
        assert_eq!(w.observe_t(FV), None);
        assert_eq!(w.observe_t(BV), Some("window focus lost"));
        assert_eq!(w.observe_t(BH), Some("window hidden"));
        assert_eq!(w.observe_t(BH), None);
        assert_eq!(w.observe_t(FV), Some("window focus gained"));
        assert_eq!(w.changes, 3);
    }

    #[test]
    fn finish_records_only_changed_frames_and_survives_bad_times() {
        let mut w = FocusWatch::default();
        w.observe_t(FV);
        w.finish(5.0, 5.0);
        assert_eq!(w.last_ms, None);
        w.observe_t(BV);
        w.finish(f64::NAN, 1.0);
        assert_eq!(w.last_ms, Some(0.0));
        w.observe_t(FV);
        w.finish(-3.0, 1.0);
        assert_eq!(w.last_ms, Some(0.0));
        assert!(w.worst_ms.is_finite());
    }
}
