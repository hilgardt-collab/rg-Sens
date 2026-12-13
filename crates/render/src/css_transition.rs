//! The transitions between the themes of a CSS Template cycle.
//!
//! The next theme is already live in the panel; what is drawn here is a
//! picture of the previous one, on top of it, on its way out.

use cairo::Context;
use rg_sens_types::display_configs::css_template::CssCycleTransition;

/// How far along the transition looks at `t` (0 to 1) of its time.
///
/// This is the feel of every effect in one place: it starts and ends
/// gently (a cubic ease in and out). A linear `t` reads as mechanical, an
/// ease-out only (`1 - (1 - t)^3`) as a quick shove that settles.
pub fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// The number of strips of the Blinds effect.
const BLINDS: usize = 12;

/// Draw `old`, the picture of the theme that is leaving, over a panel of
/// `width` x `height` at `t` (0: all of it, 1: nothing) of `effect`.
/// `Random` and `None` are resolved by the caller
/// (`CssCycleTransition::effect`); here they draw as a fade.
pub fn draw_transition(
    cr: &Context,
    old: &cairo::ImageSurface,
    width: f64,
    height: f64,
    effect: CssCycleTransition,
    t: f64,
) {
    use CssCycleTransition as T;
    let (pw, ph) = (old.width() as f64, old.height() as f64);
    if t >= 1.0 || width <= 0.0 || height <= 0.0 || pw <= 0.0 || ph <= 0.0 {
        return;
    }
    let e = ease(t);
    cr.save().ok();
    // nothing leaves the panel
    cr.rectangle(0.0, 0.0, width, height);
    cr.clip();
    let mut alpha = 1.0;
    match effect {
        T::SlideLeft => cr.translate(-e * width, 0.0),
        T::SlideRight => cr.translate(e * width, 0.0),
        T::SlideUp => cr.translate(0.0, -e * height),
        T::SlideDown => cr.translate(0.0, e * height),
        T::WipeRight => {
            cr.rectangle(e * width, 0.0, width, height);
            cr.clip();
        }
        T::WipeDown => {
            cr.rectangle(0.0, e * height, width, height);
            cr.clip();
        }
        T::Iris => {
            // everything but a circle that grows to the corners
            let radius = e * (width * width + height * height).sqrt() / 2.0;
            cr.set_fill_rule(cairo::FillRule::EvenOdd);
            cr.rectangle(0.0, 0.0, width, height);
            cr.new_sub_path();
            cr.arc(
                width / 2.0,
                height / 2.0,
                radius,
                0.0,
                std::f64::consts::TAU,
            );
            cr.clip();
        }
        T::Blinds => {
            let strip = height / BLINDS as f64;
            for i in 0..BLINDS {
                cr.rectangle(0.0, i as f64 * strip + e * strip, width, strip * (1.0 - e));
            }
            cr.clip();
        }
        T::Zoom => {
            let scale = 1.0 + 0.35 * e;
            cr.translate(width / 2.0, height / 2.0);
            cr.scale(scale, scale);
            cr.translate(-width / 2.0, -height / 2.0);
            alpha = 1.0 - e;
        }
        T::Fade | T::None | T::Random => alpha = 1.0 - e,
    }
    // the picture may have been taken at another scale than it is drawn
    cr.scale(width / pw, height / ph);
    if cr.set_source_surface(old, 0.0, 0.0).is_ok() {
        if alpha < 1.0 {
            cr.paint_with_alpha(alpha).ok();
        } else {
            cr.paint().ok();
        }
    }
    cr.restore().ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairo::{Format, ImageSurface};

    const W: i32 = 120;
    const H: i32 = 96;

    /// The alpha of what `effect` at `t` leaves of an opaque picture, at
    /// each of `points`.
    fn alphas(effect: CssCycleTransition, t: f64, points: &[(i32, i32)]) -> Vec<u8> {
        let old = ImageSurface::create(Format::ARgb32, W, H).unwrap();
        {
            let cr = Context::new(&old).unwrap();
            cr.set_source_rgb(1.0, 0.0, 0.0);
            cr.paint().unwrap();
        }
        let mut out = ImageSurface::create(Format::ARgb32, W, H).unwrap();
        {
            let cr = Context::new(&out).unwrap();
            draw_transition(&cr, &old, W as f64, H as f64, effect, t);
        }
        let stride = out.stride() as usize;
        let data = out.data().unwrap();
        points
            .iter()
            .map(|&(x, y)| data[y as usize * stride + x as usize * 4 + 3])
            .collect()
    }

    #[test]
    fn every_effect_starts_whole_and_ends_with_nothing() {
        let points = [
            (2, 2),
            (W / 2, H / 2),
            (W - 3, H - 3),
            (5, H - 5),
            (W - 5, 4),
        ];
        for effect in CssCycleTransition::EFFECTS {
            assert_eq!(
                alphas(effect, 0.0, &points),
                [255; 5],
                "{effect:?} at the start"
            );
            assert_eq!(
                alphas(effect, 1.0, &points),
                [0; 5],
                "{effect:?} at the end"
            );
            let near_end = alphas(effect, 0.97, &points);
            let left: u32 = near_end.iter().map(|a| *a as u32).sum();
            assert!(
                left < 255 * 2,
                "{effect:?} is nearly gone at 97%: {near_end:?}"
            );
        }
    }

    #[test]
    fn each_effect_leaves_in_its_own_way() {
        use CssCycleTransition as T;
        let (left, right) = ((10, H / 2), (W - 10, H / 2));
        let (top, bottom) = ((W / 2, 8), (W / 2, H - 8));
        let centre = (W / 2, H / 2);
        // halfway, the picture has left the side it moves away from
        assert_eq!(alphas(T::SlideLeft, 0.5, &[left, right]), [255, 0]);
        assert_eq!(alphas(T::SlideRight, 0.5, &[left, right]), [0, 255]);
        assert_eq!(alphas(T::SlideUp, 0.5, &[top, bottom]), [255, 0]);
        assert_eq!(alphas(T::SlideDown, 0.5, &[top, bottom]), [0, 255]);
        assert_eq!(alphas(T::WipeRight, 0.5, &[left, right]), [0, 255]);
        assert_eq!(alphas(T::WipeDown, 0.5, &[top, bottom]), [0, 255]);
        assert_eq!(alphas(T::Iris, 0.5, &[centre, (2, 2)]), [0, 255]);
        // a fade thins everywhere alike
        let fade = alphas(T::Fade, 0.5, &[left, centre, right]);
        assert!(fade.iter().all(|a| (120..=135).contains(a)), "{fade:?}");
        // a blind: the top of each strip is open, the bottom still shut
        let strip = H / BLINDS as i32;
        assert_eq!(
            alphas(T::Blinds, 0.5, &[(W / 2, 1), (W / 2, strip - 1)]),
            [0, 255]
        );
    }

    #[test]
    fn the_ease_runs_from_nought_to_one_without_turning_back() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert_eq!(ease(-3.0), 0.0);
        assert_eq!(ease(7.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-9);
        let mut last = 0.0;
        for i in 0..=100 {
            let v = ease(i as f64 / 100.0);
            assert!(v >= last);
            last = v;
        }
    }
}
