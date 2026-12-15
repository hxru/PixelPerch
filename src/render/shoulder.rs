//! The curved "shoulders" where a hanging notch meets the top edge: two
//! small corner pieces with a concave edge, filled with the same backdrop
//! and tint as the island. They sit in the island's outer `s` px columns
//! (the body is inset by `s`) and follow it while it animates.

use std::f32::consts::FRAC_PI_2;

use windows::Foundation::Numerics::Vector2;
use windows::Graphics::{IGeometrySource2D, IGeometrySource2D_Impl};
use windows::UI::Composition::{CompositionBrush, CompositionPath, Compositor, ContainerVisual, SpriteVisual};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED};
use windows::Win32::Graphics::Direct2D::{ID2D1Factory, ID2D1Factory1, ID2D1Geometry};
use windows::Win32::System::WinRT::Graphics::Direct2D::{IGeometrySource2DInterop, IGeometrySource2DInterop_Impl};
use windows::core::{HSTRING, Interface, Ref, Result, implement};

/// Hands a closed polygon to the compositor as a D2D geometry
/// (CompositionPath needs this); rebuilt on whichever factory it asks for.
#[implement(IGeometrySource2D, IGeometrySource2DInterop)]
struct GeometrySource {
    geo: ID2D1Geometry,
    pts: Vec<Vector2>,
}

impl IGeometrySource2D_Impl for GeometrySource_Impl {}

impl IGeometrySource2DInterop_Impl for GeometrySource_Impl {
    fn GetGeometry(&self) -> Result<ID2D1Geometry> {
        Ok(self.geo.clone())
    }

    fn TryGetGeometryUsingFactory(&self, factory: Ref<ID2D1Factory>) -> Result<ID2D1Geometry> {
        let f = factory.ok()?;
        polygon(f, &self.pts)
    }
}

fn polygon(factory: &ID2D1Factory, pts: &[Vector2]) -> Result<ID2D1Geometry> {
    unsafe {
        let geo = factory.CreatePathGeometry()?;
        let sink = geo.Open()?;
        sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLines(&pts[1..]);
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        geo.cast()
    }
}

/// Points of a shoulder `s` px square: filled along the top and the side
/// that touches the island, with a quarter-circle hollow facing outward.
pub fn shoulder_points(s: f32, left: bool) -> Vec<Vector2> {
    const ARC_STEPS: usize = 24;
    let mirror = |x: f32| if left { x } else { s - x };
    let mut pts = vec![Vector2 { x: mirror(0.0), y: 0.0 }, Vector2 { x: mirror(s), y: 0.0 }, Vector2 { x: mirror(s), y: s }];
    // Arc centred on the outer bottom corner, from the inner bottom corner up to the outer top.
    for i in 1..ARC_STEPS {
        let t = -FRAC_PI_2 * i as f32 / ARC_STEPS as f32;
        pts.push(Vector2 { x: mirror(s * t.cos()), y: s + s * t.sin() });
    }
    pts
}

/// The screen edge a notch hangs from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

/// A shoulder piece `s` px square for a notch on `edge`: filled along the
/// screen edge and the side touching the body, hollowed away from both.
/// `first` is the piece at the start of the body (left, or top).
pub fn shoulder_piece(edge: Edge, s: f32, first: bool) -> Vec<Vector2> {
    let pts = shoulder_points(s, first);
    let map = |p: Vector2| match edge {
        Edge::Top => p,
        Edge::Bottom => Vector2 { x: p.x, y: s - p.y },
        Edge::Left => Vector2 { x: p.y, y: p.x },
        Edge::Right => Vector2 { x: s - p.y, y: p.x },
    };
    pts.into_iter().map(map).collect()
}

/// Where a piece sits on the island: (x, y) as fractions (0 or 1) of the
/// island's size less the piece's.
pub fn shoulder_corner(edge: Edge, first: bool) -> (f32, f32) {
    let end = if first { 0.0 } else { 1.0 };
    match edge {
        Edge::Top => (end, 0.0),
        Edge::Bottom => (end, 1.0),
        Edge::Left => (0.0, end),
        Edge::Right => (1.0, end),
    }
}

/// The body's clip (offset, size) inside an island of `size`: between the
/// shoulders, and, when hanging, pushed one `radius` past its edge so only
/// the corners away from the edge round.
pub fn body_clip(hang: Option<Edge>, size: Vector2, radius: f32, shoulder: f32) -> (Vector2, Vector2) {
    let (r, sh) = (radius, shoulder);
    let across = |len: f32| (len - 2.0 * sh).max(1.0);
    let v = |x: f32, y: f32| Vector2 { x, y };
    match hang {
        None => (v(sh, 0.0), v(across(size.x), size.y)),
        Some(Edge::Top) => (v(sh, -r), v(across(size.x), size.y + r)),
        Some(Edge::Bottom) => (v(sh, 0.0), v(across(size.x), size.y + r)),
        Some(Edge::Left) => (v(-r, sh), v(size.x + r, across(size.y))),
        Some(Edge::Right) => (v(0.0, sh), v(size.x + r, across(size.y))),
    }
}

// One physical pixel of bleed behind the body covers the fractional-pixel
// seam between the independently antialiased clips. The outer curve is unchanged.
const JOIN_BLEED: f32 = 1.0;

fn joined_piece(edge: Edge, s: f32, first: bool) -> Vec<Vector2> {
    let mut pts = shoulder_points(s, first);
    let inner = if first { s } else { 0.0 };
    let extended = if first { s + JOIN_BLEED } else { -JOIN_BLEED };
    // Keep the original arc endpoint; extend the straight joining side only.
    pts[1].x = extended;
    pts.insert(2, Vector2 { x: extended, y: s });
    debug_assert_eq!(pts[3].x, inner);
    // Shift the second piece inward in its local coordinates so the clip
    // fits in the enlarged sprite. Its placement compensates for this shift.
    let shift = if first { 0.0 } else { JOIN_BLEED };
    pts.into_iter().map(|p| {
        let x = p.x + shift;
        match edge {
            Edge::Top => Vector2 { x, y: p.y },
            Edge::Bottom => Vector2 { x, y: s - p.y },
            Edge::Left => Vector2 { x: p.y, y: x },
            Edge::Right => Vector2 { x: s - p.y, y: x },
        }
    }).collect()
}

/// A single continuous outline for the top notch. No internal seams and
/// no overlapping glass layers. Fixed topology allows compositor path morphs.
fn top_outline(size: Vector2, radius: f32, shoulder: f32) -> Vec<Vector2> {
    let w=size.x.max(1.0);
    let h=size.y.max(1.0);
    let s=shoulder.max(0.0).min(w/4.0).min(h/2.0);
    let r=radius.max(0.0).min((w-2.0*s)/2.0).min(h-s);
    let mut pts=vec![Vector2{x:0.0,y:0.0},Vector2{x:w,y:0.0}];
    const N: usize=24;
    let mut arc=|cx:f32,cy:f32,rad:f32,start:f32,end:f32| {
        for i in 0..=N {
            let t=start+(end-start)*i as f32/N as f32;
            pts.push(Vector2{x:(cx+rad*t.cos()).clamp(0.0,w),y:(cy+rad*t.sin()).clamp(0.0,h)});
        }
    };
    arc(w,s,s,-FRAC_PI_2,-std::f32::consts::PI);
    arc(w-s-r,h-r,r,0.0,FRAC_PI_2);
    arc(s+r,h-r,r,FRAC_PI_2,std::f32::consts::PI);
    arc(0.0,s,s,0.0,-FRAC_PI_2);
    pts
}

pub fn top_path(factory: &ID2D1Factory1,size:Vector2,radius:f32,shoulder:f32) -> Result<CompositionPath> {
    path(factory,&top_outline(size,radius,shoulder))
}

fn path(factory: &ID2D1Factory1, pts: &[Vector2]) -> Result<CompositionPath> {
    let geo = polygon(&factory.cast()?, pts)?;
    let source: IGeometrySource2D = GeometrySource { geo, pts: pts.to_vec() }.into();
    CompositionPath::Create(&source)
}

struct Piece {
    root: ContainerVisual,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
}

pub struct Shoulders {
    c: Compositor,
    factory: ID2D1Factory1,
    island: ContainerVisual,
    pieces: [Piece; 2],
    size_px: f32,
    edge: Edge,
}

impl Shoulders {
    pub fn new(c: &Compositor, factory: &ID2D1Factory1, parent: &ContainerVisual, island: &ContainerVisual) -> Result<Self> {
        let piece = || -> Result<Piece> {
            let root = c.CreateContainerVisual()?;
            root.SetIsVisible(false)?;
            let backdrop = c.CreateSpriteVisual()?;
            let tint = c.CreateSpriteVisual()?;
            for v in [&backdrop, &tint] {
                v.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
                root.Children()?.InsertAtTop(v)?;
            }
            parent.Children()?.InsertAtBottom(&root)?;
            Ok(Piece { root, backdrop, tint })
        };
        Ok(Self { c: c.clone(), factory: factory.clone(), island: island.clone(), pieces: [piece()?, piece()?], size_px: 0.0, edge: Edge::Top })
    }

    pub fn set_brushes(&self, backdrop: &CompositionBrush, tint: Option<&CompositionBrush>) -> Result<()> {
        for p in &self.pieces {
            p.backdrop.SetBrush(backdrop)?;
            p.tint.SetBrush(tint)?;
        }
        Ok(())
    }

    /// Fade the glass pieces without interfering with geometry animations.
    pub fn set_background_opacity(&self, opacity: f32) -> Result<()> {
        for p in &self.pieces {
            for layer in [&p.backdrop, &p.tint] {
                layer.StopAnimation(&HSTRING::from("Opacity"))?;
                layer.SetOpacity(opacity)?;
                layer.SetIsVisible(opacity > 0.0)?;
            }
        }
        Ok(())
    }

    pub fn fade_background(&self, opacity: f32) -> Result<()> {
        for p in &self.pieces {
            for layer in [&p.backdrop, &p.tint] {
                layer.SetIsVisible(true)?;
                let a = self.c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(1.0, opacity)?;
                a.SetDuration(windows::Foundation::TimeSpan { duration: 1_800_000 })?;
                layer.StartAnimation(&HSTRING::from("Opacity"), &a)?;
            }
        }
        Ok(())
    }

    /// Shows shoulders `s` px wide for a notch on `edge` (0 hides them).
    /// They track the island's animated offset and size through expression
    /// animations.
    pub fn set_size(&mut self, edge: Edge, s: f32) -> Result<()> {
        if s <= 0.0 {
            for p in &self.pieces {
                p.root.SetIsVisible(false)?;
            }
            self.size_px = 0.0;
            return Ok(());
        }
        if (s - self.size_px).abs() > 0.01 || edge != self.edge {
            const EXPR: &str = "Vector3(island.Offset.X + ax * (island.Size.X - pw), island.Offset.Y + ay * (island.Size.Y - ph), 0)";
            for (i, p) in self.pieces.iter().enumerate() {
                let first = i == 0;
                let (pw, ph) = match edge {
                    Edge::Top | Edge::Bottom => (s + JOIN_BLEED, s),
                    Edge::Left | Edge::Right => (s, s + JOIN_BLEED),
                };
                p.root.SetSize(Vector2 { x: pw, y: ph })?;
                let geo = self.c.CreatePathGeometryWithPath(&path(&self.factory, &joined_piece(edge, s, first))?)?;
                p.root.SetClip(&self.c.CreateGeometricClipWithGeometry(&geo)?)?;
                let (ax, ay) = shoulder_corner(edge, first);
                let a = self.c.CreateExpressionAnimationWithExpression(&HSTRING::from(EXPR))?;
                a.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
                a.SetScalarParameter(&HSTRING::from("pw"), pw)?;
                a.SetScalarParameter(&HSTRING::from("ph"), ph)?;
                a.SetScalarParameter(&HSTRING::from("ax"), ax)?;
                a.SetScalarParameter(&HSTRING::from("ay"), ay)?;
                p.root.StartAnimation(&HSTRING::from("Offset"), &a)?;
            }
            self.size_px = s;
            self.edge = edge;
        }
        for p in &self.pieces {
            p.root.SetIsVisible(true)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_shoulder_hugs_the_top_and_its_inner_side() {
        let p = shoulder_points(10.0, true);
        assert_eq!((p[0].x, p[0].y), (0.0, 0.0));
        assert_eq!((p[2].x, p[2].y), (10.0, 10.0));
        // The hollow bows toward the outer bottom corner: its midpoint lies
        // on the circle around (0, 10).
        let mid = p[2 + 12];
        let d = (mid.x * mid.x + (mid.y - 10.0) * (mid.y - 10.0)).sqrt();
        assert!((d - 10.0).abs() < 0.01, "{d}");
        assert!(p.iter().all(|v| (0.0..=10.0).contains(&v.x) && (0.0..=10.0).contains(&v.y)));
    }

    fn on_circle(p: Vector2, cx: f32, cy: f32, r: f32) -> bool {
        (((p.x - cx).powi(2) + (p.y - cy).powi(2)).sqrt() - r).abs() < 0.01
    }

    #[test]
    fn top_pieces_are_the_original_shoulders() {
        assert_eq!(shoulder_piece(Edge::Top, 10.0, true), shoulder_points(10.0, true));
        assert_eq!(shoulder_piece(Edge::Top, 10.0, false), shoulder_points(10.0, false));
    }

    #[test]
    fn each_edge_fills_along_the_screen_edge_and_hollows_away_from_it() {
        // (edge, first piece?, the screen-edge side's two corners, the hollow's centre)
        let cases = [
            (Edge::Bottom, true, [(0.0, 10.0), (10.0, 10.0)], (0.0, 0.0)),
            (Edge::Left, true, [(0.0, 0.0), (0.0, 10.0)], (10.0, 0.0)),
            (Edge::Left, false, [(0.0, 10.0), (0.0, 0.0)], (10.0, 10.0)),
            (Edge::Right, true, [(10.0, 0.0), (10.0, 10.0)], (0.0, 0.0)),
            (Edge::Right, false, [(10.0, 10.0), (10.0, 0.0)], (0.0, 10.0)),
        ];
        for (edge, first, along, (cx, cy)) in cases {
            let p = shoulder_piece(edge, 10.0, first);
            assert_eq!([(p[0].x, p[0].y), (p[1].x, p[1].y)], along, "{edge:?} {first}");
            assert!(on_circle(p[2 + 12], cx, cy, 10.0), "{edge:?} {first}: {:?}", p[14]);
            assert!(p.iter().all(|v| (0.0..=10.0).contains(&v.x) && (0.0..=10.0).contains(&v.y)));
        }
    }

    #[test]
    fn pieces_sit_at_the_two_ends_of_the_body_on_its_edge() {
        // (x, y) as fractions of the island's free room (size - s).
        assert_eq!((shoulder_corner(Edge::Top, true), shoulder_corner(Edge::Top, false)), ((0.0, 0.0), (1.0, 0.0)));
        assert_eq!((shoulder_corner(Edge::Bottom, true), shoulder_corner(Edge::Bottom, false)), ((0.0, 1.0), (1.0, 1.0)));
        assert_eq!((shoulder_corner(Edge::Left, true), shoulder_corner(Edge::Left, false)), ((0.0, 0.0), (0.0, 1.0)));
        assert_eq!((shoulder_corner(Edge::Right, true), shoulder_corner(Edge::Right, false)), ((1.0, 0.0), (1.0, 1.0)));
    }

    #[test]
    fn the_body_runs_past_its_edge_and_between_its_shoulders() {
        let size = Vector2 { x: 100.0, y: 40.0 };
        let v = |x: f32, y: f32| Vector2 { x, y };
        // Top: inset 8 at both ends of x; lifted 12 above y = 0.
        assert_eq!(body_clip(Some(Edge::Top), size, 12.0, 8.0), (v(8.0, -12.0), v(84.0, 52.0)));
        assert_eq!(body_clip(Some(Edge::Bottom), size, 12.0, 8.0), (v(8.0, 0.0), v(84.0, 52.0)));
        let tall = Vector2 { x: 40.0, y: 100.0 };
        assert_eq!(body_clip(Some(Edge::Left), tall, 12.0, 8.0), (v(-12.0, 8.0), v(52.0, 84.0)));
        assert_eq!(body_clip(Some(Edge::Right), tall, 12.0, 8.0), (v(0.0, 8.0), v(52.0, 84.0)));
        // Floating: the whole island, all corners round.
        assert_eq!(body_clip(None, size, 12.0, 0.0), (v(0.0, 0.0), size));
    }

    #[test]
    fn joined_shoulders_bleed_inward_without_changing_outer_arc() {
        let s = 12.0;
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            for first in [true, false] {
                let p = joined_piece(edge, s, first);
                let (w,h) = match edge {
                    Edge::Top | Edge::Bottom => (s+JOIN_BLEED,s),
                    Edge::Left | Edge::Right => (s,s+JOIN_BLEED),
                };
                assert!(p.iter().all(|v| (0.0..=w).contains(&v.x) && (0.0..=h).contains(&v.y)));
                let shift = if first { 0.0 } else { JOIN_BLEED };
                let original = shoulder_piece(edge,s,first);
                for (point,old) in p[3..].iter().zip(&original[2..]) {
                    match edge {
                        Edge::Top | Edge::Bottom => assert!((point.x-shift-old.x).abs()<0.0001 && (point.y-old.y).abs()<0.0001),
                        Edge::Left | Edge::Right => assert!((point.x-old.x).abs()<0.0001 && (point.y-shift-old.y).abs()<0.0001),
                    }
                }
            }
        }
    }

    #[test]
    fn unified_top_outline_has_fixed_topology_and_stays_in_bounds() {
        let small=top_outline(Vector2{x:140.0,y:26.0},17.0,12.0);
        let large=top_outline(Vector2{x:560.0,y:260.0},28.0,12.0);
        assert_eq!(small.len(),large.len());
        assert!(small.iter().all(|p| (0.0..=140.0).contains(&p.x)&&(0.0..=26.0).contains(&p.y)));
        assert!(large.iter().all(|p| (0.0..=560.0).contains(&p.x)&&(0.0..=260.0).contains(&p.y)));
        assert_eq!(small[0],Vector2{x:0.0,y:0.0});
        assert_eq!(small[1],Vector2{x:140.0,y:0.0});
    }

    #[test]
    fn right_shoulder_mirrors_the_left() {
        let l = shoulder_points(10.0, true);
        let r = shoulder_points(10.0, false);
        for (a, b) in l.iter().zip(&r) {
            assert!((a.x - (10.0 - b.x)).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4);
        }
    }
}
