use super::*;
use gpui::{AnimationExt, Animation, AnyElement, ease_out_quint, hsla};
use std::time::Duration;

fn step(delta: f32, start: f32, len: f32) -> f32 {
    ((delta - start) / len).clamp(0.0, 1.0)
}

impl GitEasy {
    /// Animated start-up screen: a tiny git graph draws itself, then the logo and
    /// title appear, a progress line fills, and the whole thing fades out.
    pub(super) fn splash_view(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.splash == 0 {
            return None;
        }
        let t = cx.theme().clone();
        let fading = self.splash == 2;
        let accent = t.primary;
        let green = t.success;
        let blue = t.info;
        let dot = move |x: f32, y: f32, col: gpui::Hsla, start: f32| {
            div().absolute().left(px(x - 7.)).top(px(y - 7.)).w(px(14.)).h(px(14.)).rounded_full().bg(col)
                .with_animation(("dot", (x * 10. + y) as usize), Animation::new(Duration::from_millis(1600)).with_easing(ease_out_quint()), move |el, d| {
                    let k = step(d, start, 0.25);
                    el.opacity(k).w(px(14. * k)).h(px(14. * k)).left(px(x - 7. * k)).top(px(y - 7. * k))
                })
        };
        let line = move |x: f32, y: f32, h: f32, col: gpui::Hsla, start: f32| {
            div().absolute().left(px(x - 1.5)).top(px(y)).w(px(3.)).h(px(0.)).bg(col).rounded_full()
                .with_animation(("line", (x * 10. + y) as usize), Animation::new(Duration::from_millis(1600)).with_easing(ease_out_quint()), move |el, d| el.h(px(h * step(d, start, 0.3))))
        };
        let graph = div().relative().w(px(120.)).h(px(150.))
            .child(line(40., 20., 110., blue, 0.05))
            .child(line(80., 50., 50., green, 0.30))
            .child(dot(40., 20., blue, 0.0))
            .child(dot(40., 75., blue, 0.18))
            .child(dot(80., 50., green, 0.30))
            .child(dot(80., 100., green, 0.45))
            .child(dot(40., 130., accent, 0.6));
        let card = v_flex()
            .items_center()
            .gap_4()
            .child(graph)
            .child(
                div().text_3xl().font_weight(gpui::FontWeight::BOLD).child("Git Easy")
                    .with_animation("title", Animation::new(Duration::from_millis(1500)).with_easing(ease_out_quint()), |el, d| el.opacity(step(d, 0.35, 0.4)).mt(px(24. * (1. - step(d, 0.35, 0.4))))),
            )
            .child(
                div().text_sm().text_color(t.muted_foreground).child("Version control, without the scary parts")
                    .with_animation("sub", Animation::new(Duration::from_millis(1700)).with_easing(ease_out_quint()), |el, d| el.opacity(step(d, 0.5, 0.4))),
            )
            .child(
                div().w(px(220.)).h(px(4.)).rounded_full().bg(t.border).child(
                    div().h_full().rounded_full().bg(accent).w(px(0.))
                        .with_animation("bar", Animation::new(Duration::from_millis(1900)).with_easing(gpui::ease_in_out), |el, d| el.w(px(220. * d))),
                ),
            );
        let root = div().id("splash").absolute().inset_0().flex().items_center().justify_center().bg(t.background).occlude().child(card);
        if fading {
            return Some(
                root.with_animation("fade", Animation::new(Duration::from_millis(480)).with_easing(ease_out_quint()), |el, d| el.opacity(1.0 - d)).into_any_element(),
            );
        }
        let _ = hsla(0., 0., 0., 0.);
        Some(root.into_any_element())
    }
}
