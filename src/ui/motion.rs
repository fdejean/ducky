//! Brief surface feedback, with fixed geometry and immediately readable text.

use super::*;

const DURATION: Duration = Duration::from_millis(160);
const FRAME_MILLIS: u128 = 20;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Surface {
    #[default]
    Chat,
    Completion(Completing),
    Panel(Tab),
}

#[derive(Clone, Copy, Default)]
pub(super) struct Motion {
    surface: Surface,
    started: Option<Instant>,
}

impl Motion {
    pub(super) fn observe(&mut self, surface: Surface, enabled: bool, now: Instant) {
        if surface != self.surface {
            self.surface = surface;
            self.started = (enabled && surface != Surface::Chat).then_some(now);
        }
        if !enabled {
            self.started = None;
        }
    }

    pub(super) fn frame(self, enabled: bool, now: Instant) -> Option<u8> {
        enabled.then_some(self.started).flatten().and_then(|start| {
            let elapsed = now.saturating_duration_since(start);
            (elapsed < DURATION).then_some((elapsed.as_millis() / FRAME_MILLIS) as u8)
        })
    }

    fn color(self, normal: Color, enabled: bool, now: Instant) -> Color {
        let Some(frame) = self.frame(enabled, now) else {
            return normal;
        };
        let (Color::Rgb(r, g, b), Color::Rgb(nr, ng, nb)) = (theme().primary, normal) else {
            return normal;
        };
        // Ease out: most of the change happens early, then settles gently.
        let remaining = 8 - u16::from(frame);
        let blend = |from: u8, to: u8| {
            ((u16::from(from) * remaining * remaining
                + u16::from(to) * (64 - remaining * remaining))
                / 64) as u8
        };
        Color::Rgb(blend(r, nr), blend(g, ng), blend(b, nb))
    }
}

impl App<'_> {
    pub(super) fn observe_surface(&self, surface: Surface) {
        let mut motion = self.motion.get();
        motion.observe(surface, self.animations, Instant::now());
        self.motion.set(motion);
    }

    pub(super) fn surface_border(&self, normal: Color) -> Color {
        self.motion
            .get()
            .color(normal, self.animations, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_finishes_without_restarting_on_every_frame() {
        let now = Instant::now();
        let mut motion = Motion::default();
        motion.observe(Surface::Panel(Tab::Status), true, now);
        let normal = theme().border;
        assert_eq!(motion.frame(true, now), Some(0));
        assert_eq!(motion.color(normal, true, now), theme().primary);
        motion.observe(Surface::Panel(Tab::Status), true, now + DURATION);
        assert_eq!(motion.frame(true, now + DURATION), None);
        assert_eq!(motion.color(normal, true, now + DURATION), normal);
        motion.observe(Surface::Panel(Tab::Stats), true, now + DURATION);
        assert_eq!(motion.frame(true, now + DURATION), Some(0));
        motion.observe(Surface::Chat, true, now + DURATION);
        assert_eq!(motion.frame(true, now + DURATION), None);
    }

    #[test]
    fn reduced_motion_settles_immediately_and_never_replays_old_feedback() {
        let now = Instant::now();
        let mut motion = Motion::default();
        motion.observe(Surface::Completion(Completing::Commands), true, now);
        assert_eq!(motion.frame(false, now), None);
        motion.observe(Surface::Completion(Completing::Commands), false, now);
        assert_eq!(motion.color(theme().border, false, now), theme().border);
        motion.observe(Surface::Completion(Completing::Commands), true, now);
        assert_eq!(motion.frame(true, now), None);
    }
}
