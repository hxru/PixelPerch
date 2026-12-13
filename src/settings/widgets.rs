//! The Settings window's controls, drawn on glass: cards, switches,
//! segmented choices, sliders, buttons and the sidebar's icon tiles. Each
//! one lights up under the pointer and dims a little while pressed.

use crate::config::Rgba;
use crate::layout::RectF;
use crate::ui::painter::{Align, Painter, TextStyle};

pub const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);

/// White at `a`: on dark glass, the higher the brighter.
pub fn faint(a: u8) -> Rgba {
    Rgba(0xFF, 0xFF, 0xFF, a)
}

/// How a control looks: as it is, under the pointer, or pressed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Look {
    #[default]
    Idle,
    Hover,
    Pressed,
}

/// Where the mouse is, and whether its button is down.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Pointer {
    pub at: Option<(f32, f32)>,
    pub down: bool,
}

impl Pointer {
    /// How something at `r` looks with the pointer where it is.
    pub fn look(&self, r: RectF) -> Look {
        match self.at {
            Some((x, y)) if x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h => {
                if self.down { Look::Pressed } else { Look::Hover }
            }
            _ => Look::Idle,
        }
    }
}

/// Corners: cards, the controls in them, and the parts of those controls.
pub const R_CARD: f32 = 12.0;
pub const R_CONTROL: f32 = 8.0;
pub const R_INNER: f32 = 6.0;
/// From a card's edge to what is in it.
pub const INSET: f32 = 18.0;

/// Under raised things.
const SHADOW: Rgba = Rgba(0, 0, 0, 0x40);
/// The knob of a switch that is on.
const INK: Rgba = Rgba(0x12, 0x14, 0x18, 0xFF);
/// Laid over coloured things while pressed.
const PRESS_SHADE: Rgba = Rgba(0, 0, 0, 0x26);

/// White at `a`, brighter under the pointer and a little less so while pressed.
pub fn lit(a: u8, look: Look) -> Rgba {
    faint(match look {
        Look::Idle => a,
        Look::Hover => a.saturating_add(0x0A),
        Look::Pressed => a.saturating_add(0x04),
    })
}

/// A frosted glass card with a fine edge, lit from above.
pub fn card(p: &mut Painter, r: RectF) {
    p.round_rect(r, R_CARD, faint(0x0B));
    p.sheen(r, R_CARD, WHITE, 0x07);
    p.round_rect_stroke(r, R_CARD, 1.0, faint(0x13));
}

/// A thin line between the rows of a card.
pub fn hairline(p: &mut Painter, x: f32, y: f32, w: f32) {
    p.round_rect(RectF { x, y, w, h: 1.0 }, 0.0, faint(0x10));
}

/// A page's icon: its glyph in white on its own colour.
pub fn tile(p: &mut Painter, r: RectF, colour: Rgba, glyph: char) {
    let radius = r.h * 0.3;
    p.round_rect(r, radius, colour);
    p.sheen(r, radius, WHITE, 0x40);
    p.icon(glyph, r, r.h * 0.54, WHITE);
}

pub const SWITCH_W: f32 = 40.0;
const SWITCH_H: f32 = 20.0;

/// An on/off switch with its right edge at `right`; returns its rect.
pub fn switch(p: &mut Painter, right: f32, cy: f32, on: bool) -> RectF {
    switch_as(p, right, cy, on, Look::Idle)
}

/// The same, looking as `look` says.
pub fn switch_as(p: &mut Painter, right: f32, cy: f32, on: bool, look: Look) -> RectF {
    let t = RectF { x: right - SWITCH_W, y: cy - SWITCH_H / 2.0, w: SWITCH_W, h: SWITCH_H };
    let r = SWITCH_H / 2.0;
    if on {
        p.round_rect(t, r, p.theme.accent);
        match look {
            Look::Hover => p.round_rect(t, r, faint(0x22)),
            Look::Pressed => p.round_rect(t, r, PRESS_SHADE),
            Look::Idle => {}
        }
        p.sheen(t, r, WHITE, 0x38);
    } else {
        p.round_rect(t, r, lit(0x08, look));
        p.round_rect_stroke(t, r, 1.0, faint(if look == Look::Idle { 0x78 } else { 0xA0 }));
    }
    // The knob stretches toward the middle while pressed.
    let kr = if on { 7.0 } else if look == Look::Idle { 5.0 } else { 5.5 };
    let stretch = if look == Look::Pressed { 4.0 } else { 0.0 };
    let kx = if on { t.x + t.w - r - kr - stretch } else { t.x + r - kr };
    let knob = RectF { x: kx, y: cy - kr, w: 2.0 * kr + stretch, h: 2.0 * kr };
    p.round_rect(knob, kr, if on { INK } else { faint(if look == Look::Idle { 0xC8 } else { 0xEE }) });
    t
}

const SEG_H: f32 = 30.0;
/// Between the control's edge and its segments.
const SEG_PAD: f32 = 3.0;
/// Room on each side of a segment's words.
const SEG_ROOM: f32 = 14.0;

fn seg_style(on: bool) -> TextStyle {
    TextStyle { size: 12.0, weight: if on { 600 } else { 400 }, color: if on { WHITE } else { faint(0xB4) }, align: Align::Center, ..TextStyle::default() }
}

fn segment_widths(p: &Painter, labels: &[&str]) -> Vec<f32> {
    // Measured in bold, so a segment doesn't change size when chosen.
    labels.iter().map(|l| p.text_width(l, &seg_style(true)).ceil() + 2.0 * SEG_ROOM).collect()
}

/// How wide `segments` draws these.
pub fn segments_width(p: &Painter, labels: &[&str]) -> f32 {
    segment_widths(p, labels).iter().sum::<f32>() + 2.0 * SEG_PAD
}

/// A segmented control from `x`, centred on `cy`, with `chosen` raised;
/// returns where each segment is.
pub fn segments(p: &mut Painter, ptr: &Pointer, x: f32, cy: f32, labels: &[&str], chosen: Option<usize>) -> Vec<RectF> {
    let widths = segment_widths(p, labels);
    let bg = RectF { x, y: cy - SEG_H / 2.0, w: widths.iter().sum::<f32>() + 2.0 * SEG_PAD, h: SEG_H };
    p.round_rect(bg, R_CONTROL, Rgba(0, 0, 0, 0x1A));
    p.round_rect_stroke(bg, R_CONTROL, 1.0, faint(0x12));
    let mut sx = bg.x + SEG_PAD;
    let mut out = Vec::with_capacity(labels.len());
    for (i, (label, w)) in labels.iter().zip(widths).enumerate() {
        let s = RectF { x: sx, y: bg.y + SEG_PAD, w, h: SEG_H - 2.0 * SEG_PAD };
        let on = chosen == Some(i);
        let look = ptr.look(s);
        if on {
            raised(p, s, look);
        } else if look != Look::Idle {
            p.round_rect(s, R_INNER, lit(0x00, look));
        }
        p.text(label, s, &seg_style(on));
        out.push(s);
        sx += w;
    }
    out
}

/// A chosen segment: a lighter chip with a shadow under it.
fn raised(p: &mut Painter, s: RectF, look: Look) {
    p.round_rect(RectF { y: s.y + 1.0, ..s }, R_INNER, SHADOW);
    let base = match look {
        Look::Idle => 0x50,
        Look::Hover => 0x5A,
        Look::Pressed => 0x48,
    };
    p.round_rect(s, R_INNER, Rgba(base, base + 2, base + 6, 0xFF));
    p.sheen(s, R_INNER, WHITE, 0x18);
    p.round_rect_stroke(s, R_INNER, 1.0, faint(0x18));
}

/// Radius of a slider's thumb, and of the dot in it.
const THUMB_R: f32 = 10.0;

/// A slider along `track` at `frac` (0..=1).
pub fn slider(p: &mut Painter, track: RectF, frac: f32, look: Look) {
    let accent = p.theme.accent;
    let cy = track.y + track.h / 2.0;
    let bar = RectF { x: track.x, y: cy - 2.0, w: track.w, h: 4.0 };
    p.round_rect(bar, 2.0, faint(0x26));
    let x = track.x + track.w * frac.clamp(0.0, 1.0);
    p.round_rect(RectF { w: (x - track.x).max(4.0), ..bar }, 2.0, accent);
    p.circle(x, cy + 1.0, THUMB_R, SHADOW);
    p.circle(x, cy, THUMB_R, Rgba(0x3A, 0x3D, 0x44, 0xFF));
    let ring = RectF { x: x - THUMB_R, y: cy - THUMB_R, w: 2.0 * THUMB_R, h: 2.0 * THUMB_R };
    p.round_rect_stroke(ring, THUMB_R, 1.0, faint(0x20));
    let dot = match look {
        Look::Idle => 5.0,
        Look::Hover => 6.5,
        Look::Pressed => 4.0,
    };
    p.circle(x, cy, dot, accent);
}

const BUTTON_H: f32 = 30.0;
/// Room on each side of a button's words.
const BUTTON_ROOM: f32 = 16.0;

/// Measure a button using exactly the same font and padding as drawing it.
pub fn button_width(p: &Painter, label: &str) -> f32 {
    let st = TextStyle { size: 12.0, weight: 600, color: WHITE, align: Align::Center, ..TextStyle::default() };
    p.text_width(label, &st).ceil() + 2.0 * BUTTON_ROOM
}

/// A button at (`x`, `y`); returns where it is.
pub fn button(p: &mut Painter, ptr: &Pointer, x: f32, y: f32, label: &str) -> RectF {
    let st = TextStyle { size: 12.0, weight: 600, color: WHITE, align: Align::Center, ..TextStyle::default() };
    let b = RectF { x, y, w: button_width(p, label), h: BUTTON_H };
    let look = ptr.look(b);
    p.round_rect(b, R_CONTROL, lit(0x14, look));
    p.sheen(b, R_CONTROL, WHITE, 0x0E);
    p.round_rect_stroke(b, R_CONTROL, 1.0, faint(0x18));
    p.text(label, b, &st);
    b
}

/// The colour of the user's own entries, so they stand apart from the
/// built-in ones in the accent colour.
pub const OWN: Rgba = Rgba(0x8A, 0x6C, 0xF0, 0xFF);

/// A choice among many, as a chip of a grid: `name`, and under it `sub`
/// if any; the chosen one is in the accent colour with a check mark.
pub fn chip(p: &mut Painter, ptr: &Pointer, r: RectF, name: &str, sub: Option<&str>, on: bool) {
    chip_as(p, ptr, r, name, sub, on.then_some(p.theme.accent), on)
}

/// The user's own entry: marked in its own colour, without a check mark
/// (the × beside it takes it away).
pub fn own_chip(p: &mut Painter, ptr: &Pointer, r: RectF, name: &str, sub: Option<&str>) {
    chip_as(p, ptr, r, name, sub, Some(OWN), false)
}

fn chip_as(p: &mut Painter, ptr: &Pointer, r: RectF, name: &str, sub: Option<&str>, tone: Option<Rgba>, tick: bool) {
    let look = ptr.look(r);
    let marked = tone.is_some();
    match tone {
        Some(t) => {
            p.round_rect(r, R_CONTROL, Rgba(t.0, t.1, t.2, if look == Look::Pressed { 0x30 } else { 0x40 }));
            p.sheen(r, R_CONTROL, WHITE, 0x14);
            p.round_rect_stroke(r, R_CONTROL, 1.5, t);
        }
        None => {
            p.round_rect(r, R_CONTROL, lit(0x0A, look));
            p.sheen(r, R_CONTROL, WHITE, 0x08);
            p.round_rect_stroke(r, R_CONTROL, 1.0, faint(if look == Look::Idle { 0x14 } else { 0x24 }));
        }
    }
    // The check mark sits at the end of the last line, which leaves it room.
    let check = if tick { 22.0 } else { 0.0 };
    let words = RectF { x: r.x + 12.0, w: r.w - 24.0, ..r };
    let short = RectF { w: words.w - check, ..words };
    let st = TextStyle { size: 12.5, weight: if marked { 600 } else { 400 }, color: if marked { WHITE } else { faint(0xDC) }, ..TextStyle::default() };
    let last = match sub {
        Some(sub) => {
            p.text(name, RectF { y: r.y + r.h / 2.0 - 16.0, h: 17.0, ..words }, &st);
            let small = TextStyle { size: 11.0, color: faint(0x96), ..TextStyle::default() };
            let line = RectF { y: r.y + r.h / 2.0 + 1.0, h: 15.0, ..short };
            p.text(sub, line, &small);
            line
        }
        None => {
            p.text(name, short, &st);
            short
        }
    };
    if tick
        && let Some(t) = tone
    {
        p.icon('\u{E73E}', RectF { x: r.x + r.w - 30.0, w: 22.0, ..last }, 12.0, t);
    }
}

/// A small round × in `r` that lights up under the pointer.
pub fn cross(p: &mut Painter, ptr: &Pointer, r: RectF, size: f32) {
    let look = ptr.look(r);
    if look != Look::Idle {
        p.circle(r.x + r.w / 2.0, r.y + r.h / 2.0, r.h.min(r.w) / 2.0 - 3.0, lit(0x10, look));
    }
    p.icon('\u{E711}', r, size, faint(if look == Look::Idle { 0xA8 } else { 0xFF }));
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: RectF = RectF { x: 10.0, y: 10.0, w: 40.0, h: 20.0 };

    #[test]
    fn a_control_lights_under_the_pointer_and_dims_while_pressed() {
        assert_eq!(Pointer::default().look(R), Look::Idle);
        assert_eq!(Pointer { at: Some((5.0, 15.0)), down: false }.look(R), Look::Idle);
        assert_eq!(Pointer { at: Some((5.0, 15.0)), down: true }.look(R), Look::Idle);
        assert_eq!(Pointer { at: Some((30.0, 15.0)), down: false }.look(R), Look::Hover);
        assert_eq!(Pointer { at: Some((30.0, 15.0)), down: true }.look(R), Look::Pressed);
        // The edges count, as they do for a press.
        assert_eq!(Pointer { at: Some((50.0, 30.0)), down: false }.look(R), Look::Hover);
    }
}
