//! A short-lived effect without a DOM target or an entry in the document timeline.
use super::*;

/// Style and resolved CSS keyframes for one view-transition pseudo-element.
#[derive(Default)]
pub struct ViewEffect {
    base: Rc<ComputedStyle>,
    animations: Vec<(EffectTiming, Tracks)>,
}

impl Styler {
    pub(crate) fn view_effect(
        &mut self,
        id: NodeId,
        base: u32,
        key: ResultKey,
        lists: &Lists,
    ) -> ViewEffect {
        let Some(base) = self.styles.get(base as usize).cloned() else {
            return ViewEffect::default();
        };
        let mut all = Animations::default();
        let mut animations = Vec::new();
        if base.motion().animation_name.len() <= 8 {
            self.css_animations(&mut all, Key::of(id, 0), base.motion(), 0.0);
            let Some(list) = lists.lists.get(self.list_of(key)) else {
                return ViewEffect::default();
            };
            for a in all.all.iter().flatten() {
                let tracks = self.tracks(a, key, list, &all.budget);
                if all.budget.0.get() > 256 * 1024 {
                    break;
                }
                animations.push((a.timing.clone(), tracks));
            }
        }
        ViewEffect { base, animations }
    }
}

impl ViewEffect {
    /// Duration inherited by the image pair and its children, in milliseconds.
    pub fn duration(&self, inherited: f64) -> f64 {
        self.base
            .motion()
            .animation_duration
            .first()
            .map_or(inherited, |d| d.0)
    }

    /// Computed style, progress of the UA effect if present, and whether it
    /// or an author animation still needs frames.
    pub fn sample(&self, ms: f64, duration: f64) -> (ComputedStyle, Option<f32>, bool) {
        let mut style = (*self.base).clone();
        let m = self.base.motion();
        if m.animation_name.is_empty() {
            let delay = nth(&m.animation_delay, 0, Time(0.0)).0;
            let x = if ms < delay {
                0.0
            } else if duration > 0.0 {
                ((ms - delay) / duration).min(1.0)
            } else {
                1.0
            };
            let p = nth(&m.animation_timing_function, 0, Easing::Ease).at(x, false);
            return (style, Some(p as f32), ms < delay + duration);
        }
        let by = Mixer {
            current: style.text.color,
            registry: None,
            em: style.text.font_size,
            keywords: false,
        };
        let mut running = false;
        for (timing, tracks) in &self.animations {
            let mut timing = timing.clone();
            if m.animation_duration.is_empty() {
                timing.duration = duration;
            }
            running |= ms < timing.end_time();
            let Some(p) = timing.at(ms, 1.0).progress else {
                continue;
            };
            for t in tracks.iter() {
                if matches!(
                    t.prop,
                    Prop::Long(P::Opacity | P::Transform | P::Translate | P::Rotate | P::Scale)
                ) {
                    if let Val::Long(value) = t.sample(p, &t.prop.of(&style), &by) {
                        style.set(&value);
                    }
                }
            }
        }
        (style, None, running)
    }
}
