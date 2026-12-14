//! Icons growing under the pointer, the nearest most.

/// How much larger the icon right under the pointer gets.
pub const GROWTH: f32 = 0.35;
/// How far the effect reaches, in buttons.
const REACH: f32 = 2.0;
/// One frame, and how much the effect comes or goes in it.
pub const FRAME_MS: u32 = 15;
const STEP: f32 = 0.125;
/// How much thicker the dock gets with the effect fully in (DIP), so the
/// largest icon keeps its room.
const SWELL: f32 = 10.0;

/// The effect on one dock: the pointer's place along it (DIP), and how far
/// the effect has come in (0 to 1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lens {
    pub at: f32,
    pub strength: f32,
    pub on: bool,
}

/// Custom settings are kept outside the original lens state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub enabled: bool,
    pub growth: f32,
    pub reach: f32,
    pub duration: f32,
    pub displace: bool,
    pub spacing: f32,
}

impl Default for Style {
    fn default() -> Self {
        Self { enabled: false, growth: GROWTH, reach: REACH, duration: 120.0, displace: false, spacing: 0.0 }
    }
}

impl Style {
    pub fn from_config(c: &crate::config::CustomCfg) -> Self {
        if !c.magnification { return Self { spacing:c.dock_icon_spacing.min(20) as f32, ..Self::default() }; }
        Self { enabled: true, growth: c.magnification_scale.clamp(100, 200) as f32 / 100.0 - 1.0,
            reach: c.magnification_range.clamp(1, 4) as f32,
            duration: c.magnification_spring_ms.clamp(50, 200) as f32, displace: true, spacing:c.dock_icon_spacing.min(20) as f32 }
    }

    pub fn rest_swell(self) -> f32 {
        if self.enabled { SWELL.max(30.0 * self.growth) } else { SWELL }
    }

    pub fn pace(self, original: f32) -> f32 {
        if self.enabled { self.duration / 120.0 } else { original }
    }
}

impl Lens {
    /// How large the icon centred at `centre` is, buttons being `cell` long.
    pub fn scale(&self, centre: f32, cell: f32) -> f32 {
        self.scale_with(centre, cell, Style::default())
    }

    pub fn scale_with(&self, centre: f32, cell: f32, style: Style) -> f32 {
        let d = ((centre - self.at) / cell.max(1.0)).abs() / style.reach;
        if d >= 1.0 || self.strength <= 0.0 {
            return 1.0;
        }
        let near = (d * std::f32::consts::FRAC_PI_2).cos();
        let influence=if style.enabled{self.strength.clamp(0.0,1.0)}else{self.eased()};
        1.0 + style.growth * influence * near * near
    }

    /// Starts and ends gently.
    fn eased(&self) -> f32 {
        self.strength * self.strength * (3.0 - 2.0 * self.strength)
    }

    /// How much thicker the dock is now (DIP).
    pub fn swell(&self) -> f32 {
        SWELL * self.eased()
    }

    /// The effect fully in, right at `centre`.
    pub fn full(centre: f32) -> Lens {
        Lens { at: centre, strength: 1.0, on: true }
    }

    /// Neither in nor coming.
    pub fn at_rest(&self) -> bool {
        !self.on && self.strength <= 0.0
    }

    /// The next frame; `None` when the effect is fully in or out. A `pace`
    /// over 1 takes longer (see `BarSpeed`).
    pub fn step(self, pace: f32) -> Option<Lens> {
        let to = if self.on { 1.0 } else { 0.0 };
        let by = STEP / pace.max(0.1);
        let strength = if self.on { (self.strength + by).min(1.0) } else { (self.strength - by).max(0.0) };
        (self.strength != to).then_some(Lens { strength, ..self })
    }
}

/// Mirror a damped spring for layout and hit testing. The envelope is
/// bounded so that icons never exceed the space reserved for them.
pub fn spring_step(x:f32,v:f32,target:f32,dt:f32,period_ms:f32)->(f32,f32){
    let omega=2.0*std::f32::consts::PI/(period_ms.clamp(50.0,200.0)/1000.0);
    let damping=0.72;
    let wd=omega*(1.0_f32-damping*damping).sqrt();
    let decay=damping*omega;
    let displacement=x-target;
    let b=(v+decay*displacement)/wd;
    let dt=dt.clamp(0.0,0.05);
    let (sn,cs)=(wd*dt).sin_cos();
    let e=(-decay*dt).exp();
    let next=target+e*(displacement*cs+b*sn);
    let vel=e*(-displacement*wd*sn+b*wd*cs-decay*(displacement*cs+b*sn));
    if !(0.0..=1.0).contains(&next)||(next-target).abs()<0.001&&vel.abs()<0.1{(target,0.0)}else{(next,vel)}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_under_the_pointer_grows_most_and_far_ones_not_at_all() {
        let l = Lens { at: 100.0, strength: 1.0, on: true };
        assert!((l.scale(100.0, 36.0) - (1.0 + GROWTH)).abs() < 1e-5);
        let (near, next) = (l.scale(136.0, 36.0), l.scale(160.0, 36.0));
        assert!(near > next && next > 1.0);
        assert_eq!(l.scale(200.0, 36.0), 1.0);
        assert_eq!(Lens { strength: 0.0, ..l }.scale(100.0, 36.0), 1.0);
    }

    #[test]
    fn custom_scale_reach_and_duration_are_independent_of_original() {
        let style = Style::from_config(&crate::config::CustomCfg { magnification: true, magnification_range: 3, ..Default::default() });
        let l = Lens::full(0.0);
        assert!((l.scale_with(0.0, 36.0, style) - 1.7).abs() < 1e-5);
        assert!(l.scale_with(72.0, 36.0, style) > 1.0);
        assert_eq!(l.scale_with(108.0, 36.0, style), 1.0);
        assert_eq!(style.duration,85.0);
        assert!(style.displace);
        assert_eq!(Style::from_config(&Default::default()), Style::default());
    }

    #[test]
    fn spring_is_bounded_and_settles_after_reversal(){
        for period in [50.0,85.0,200.0]{
            let (mut x,mut v)=(0.0,0.0);
            for i in 0..100{let target=if i<4{1.0}else{0.0};(x,v)=spring_step(x,v,target,0.015,period);assert!((0.0..=1.0).contains(&x));}
            assert_eq!((x,v),(0.0,0.0));
        }
    }

    #[test]
    fn the_dock_swells_with_its_icons() {
        assert_eq!(Lens::default().swell(), 0.0);
        assert_eq!(Lens::full(0.0).swell(), SWELL);
        let half = Lens { strength: 0.5, ..Lens::full(0.0) };
        assert!((half.swell() - SWELL / 2.0).abs() < 1e-4);
        assert!(Lens::default().at_rest() && !half.at_rest());
    }

    fn run(mut l: Lens, pace: f32) -> (f32, i32) {
        let mut n = 0;
        while let Some(next) = l.step(pace) {
            (l, n) = (next, n + 1);
        }
        (l.strength, n)
    }

    #[test]
    fn it_comes_and_goes_in_steps_and_then_rests() {
        assert_eq!(run(Lens { at: 0.0, strength: 0.0, on: true }, 1.0), (1.0, 8));
        assert_eq!(run(Lens { at: 0.0, strength: 1.0, on: false }, 1.0), (0.0, 8));
    }

    #[test]
    fn a_calm_dock_zooms_in_more_steps_and_a_quick_one_in_fewer() {
        let steps = |pace| run(Lens { at: 0.0, strength: 0.0, on: true }, pace);
        assert_eq!(steps(1.5).0, 1.0);
        assert!(steps(1.5).1 > 8 && steps(0.6).1 < 8, "{:?} {:?}", steps(1.5), steps(0.6));
    }
}
