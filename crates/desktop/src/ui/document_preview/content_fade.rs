//! Within a dock tab kind or attachment. First mount belongs to the
//! outer drawer or modal animation.
use std::time::{Duration, Instant};

use gpui_kit::component::v_flex;
use gpui_kit::{
    AnyElement, App, IntoElement, ParentElement as _, RenderOnce, Styled as _, Window,
};

use crate::state::app_state::child_threads::ChildKey;

#[derive(PartialEq, Eq)]
pub(in crate::ui) enum Content {
    File {
        path: String,
        rendered: bool,
        expanded: bool,
    },
    Attachment {
        rendered: bool,
    },
    Child {
        key: ChildKey,
        expanded: bool,
    },
}

impl Content {
    pub(in crate::ui) fn fade(self, body: impl IntoElement) -> impl IntoElement {
        Fade {
            content: self,
            body: body.into_any_element(),
        }
    }
}

#[derive(IntoElement)]
struct Fade {
    content: Content,
    body: AnyElement,
}

#[derive(Default)]
struct Transition {
    current: Option<Content>,
    start: Option<Instant>,
}

const LENGTH: Duration = Duration::from_millis(crate::ui::motion::NAVIGATION_MS);

impl Transition {
    fn sample(&mut self, next: Content, now: Instant, reduced: bool) -> Option<f32> {
        if self.current.as_ref() != Some(&next) {
            self.start = self.current.replace(next).map(|_| now);
        }
        let elapsed = now.saturating_duration_since(self.start?);
        if reduced || elapsed >= LENGTH {
            self.start = None;
            return None;
        }
        Some(crate::ui::motion::navigation_alpha(elapsed.as_secs_f32() / LENGTH.as_secs_f32()))
    }
}

impl RenderOnce for Fade {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Never key the wrapper by document: GPUI's descendant scroll and
        // selection state must survive expansion. No geometry interpolation.
        let id = match &self.content {
            Content::Attachment { .. } => "attachment-body-fade",
            _ => "dock-body-fade",
        };
        let state = window.use_keyed_state(id, cx, |_, _| Transition::default());
        let timeline = matches!(&self.content, Content::Child { .. });
        let opacity = state.update(cx, |state, cx| {
            state.sample(self.content, Instant::now(), cx.reduce_motion())
        });
        let body = v_flex().w_full().min_w_0().child(self.body);
        // The timeline lives inside a scroll view, not a bounded viewport.
        let body = if timeline {
            body.flex_shrink_0().items_center()
        } else {
            body.flex_1().min_h_0()
        };
        if let Some(alpha) = opacity {
            window.request_animation_frame();
            body.opacity(alpha)
        } else {
            body
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_fade_attachment_and_child() {
        let mut state = Transition::default();
        let t = Instant::now();
        let child = |call| Content::Child {
            key: ChildKey::new("parent", "turn", call),
            expanded: false,
        };
        assert_eq!(state.sample(child("1"), t, false), None);
        assert!(state.sample(child("2"), t, false).is_some());
        assert_eq!(state.sample(child("2"), t + LENGTH, false), None);
        let mut modal = Transition::default();
        let mode = |rendered| Content::Attachment { rendered };
        assert_eq!(modal.sample(mode(true), t, false), None);
        assert!(modal.sample(mode(false), t, false).is_some());
        assert_eq!(modal.sample(mode(false), t + LENGTH, false), None);
    }

    #[test]
    fn content_fade_only_for_real_switches() {
        let mut state = Transition::default();
        let t = Instant::now();
        let file = |path: &str, rendered, expanded| Content::File {
            path: path.into(),
            rendered,
            expanded,
        };
        let a = || file("a.md", true, false);
        let b = || file("b.md", true, false);
        assert_eq!(state.sample(a(), t, false), None);
        assert_eq!(state.sample(a(), t + LENGTH, false), None);
        let t = t + LENGTH;
        let first = state.sample(b(), t, false).unwrap();
        let sample = state.sample(b(), t + Duration::from_millis(100), false).unwrap();
        assert!((0.85..=0.92).contains(&sample));
        let mid = state.sample(b(), t + LENGTH / 2, false).unwrap();
        assert!(first > 0.5 && first < sample && sample < mid && mid < 1.);
        assert_eq!(state.sample(b(), t + LENGTH, false), None);
        let t = t + LENGTH;
        assert_eq!(
            state.sample(file("b.md", false, false), t, false),
            Some(first)
        );
        assert_eq!(
            state.sample(file("b.md", false, true), t + LENGTH, false),
            Some(first)
        );
        assert_eq!(state.sample(a(), t + LENGTH, true), None);
        assert_eq!(state.sample(a(), t + LENGTH, false), None);
    }
}
