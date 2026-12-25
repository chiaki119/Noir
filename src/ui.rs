//! Transient chrome. Layout and hit testing use the same logical coordinates.
use crate::lang::{chinese, tr};
use windows::{
    Win32::Graphics::{
        Direct2D::{Common::*, *},
        DirectWrite::*,
    },
    core::{Interface, Result, w},
};
use windows_numerics::Vector2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    Prev,
    Next,
    Minus,
    Plus,
    Actual,
    Fit,
    Full,
    Info,
    Min,
    Max,
    Close,
    First,
    Last,
    Reload,
    Matte,
    Camera,
    Develop,
}
use Action::*;

#[derive(Default, Clone, Copy, PartialEq)]
pub enum Edge {
    #[default]
    None,
    Top,
    Bottom,
}

#[derive(Clone, Copy)]
pub struct Layout {
    pub w: f32,
    pub h: f32,
    pub dpi: f32,
    pub empty: bool,
    pub full: bool,
    pub max: bool,
    pub edge: Edge,
}

impl Layout {
    fn buttons(self, mut visit: impl FnMut(Action, [f32; 4])) {
        if self.empty || self.edge == Edge::Top {
            for (i, a) in [Close, Max, Min].into_iter().enumerate() {
                if self.full && a != Close {
                    continue;
                }
                visit(a, [self.w - 23. - 46. * i as f32, 20., 46., 40.]);
            }
            if !self.empty {
                visit(Open, [25., 20., 46., 40.]);
            }
        }
        if self.empty {
            let width = if chinese() { 144. } else { 164. };
            visit(Open, [self.w / 2., self.h / 2. + 54., width, 42.]);
        } else if self.edge == Edge::Bottom {
            let mut x = self.w / 2. - 166.;
            // Put the visual gaps inside the two outer zoom buttons, keeping hit areas contiguous.
            for (action, width) in [
                (Prev, 38.),
                (Next, 38.),
                (Minus, 50.),
                (Actual, 42.),
                (Plus, 50.),
                (Fit, 38.),
                (Info, 38.),
                (Full, 38.),
            ] {
                visit(action, [x + width * 0.5, self.h - 44., width, 38.]);
                x += width;
            }
        }
    }
    pub fn hit(self, x: f32, y: f32) -> Option<Action> {
        let mut hit = None;
        self.buttons(|a, [cx, cy, w, h]| {
            if x >= cx - w / 2. && x < cx + w / 2. && (y - cy).abs() < h / 2. {
                hit = Some(a);
            }
        });
        hit
    }
}

pub struct Overlay<'a> {
    pub layout: Layout,
    pub opacity: f32,
    pub hover: Option<Action>,
    pub pressed: Option<Action>,
    pub title: &'a str,
    pub info: Option<&'a str>,
    pub status: Option<&'a str>,
    pub error: Option<&'a str>,
    pub scale: f64,
}

pub struct Fonts {
    factory: IDWriteFactory,
    normal: IDWriteTextFormat,
    small: IDWriteTextFormat,
    wordmark: IDWriteTextFormat,
    title: IDWriteTextFormat,
    dpi: f32,
}

impl Fonts {
    pub fn new(dpi: f32) -> Result<Self> {
        let factory: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        Self::create(factory, dpi)
    }
    fn create(factory: IDWriteFactory, dpi: f32) -> Result<Self> {
        let font = |size, serif, align| unsafe {
            let f = factory.CreateTextFormat(
                if serif { w!("Georgia") } else { w!("Segoe UI") },
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                if serif {
                    DWRITE_FONT_STYLE_ITALIC
                } else {
                    DWRITE_FONT_STYLE_NORMAL
                },
                DWRITE_FONT_STRETCH_NORMAL,
                size * dpi,
                if chinese() { w!("zh-CN") } else { w!("en-US") },
            )?;
            f.SetTextAlignment(align)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            if !serif {
                let ellipsis = factory.CreateEllipsisTrimmingSign(&f)?;
                f.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        ..Default::default()
                    },
                    &ellipsis,
                )?;
            }
            Ok::<_, windows::core::Error>(f)
        };
        Ok(Self {
            normal: font(14., false, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            small: font(12., false, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            title: font(13., false, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            wordmark: font(76., true, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            factory,
            dpi,
        })
    }

    fn draw_wordmark(&self, p: &Painter<'_>, x: f32, y: f32) -> Result<()> {
        // Keep the period on the same baseline and let DirectWrite center the full word.
        unsafe {
            let layout = self.factory.CreateTextLayout(
                w!("Noir.").as_wide(),
                &self.wordmark,
                240. * p.d,
                100. * p.d,
            )?;
            layout.cast::<IDWriteTextLayout1>()?.SetCharacterSpacing(
                0.,
                -4.18 * p.d,
                0.,
                DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: 5,
                },
            )?;
            let dot = p.rt.CreateSolidColorBrush(&rgb(0xdf8967), None)?;
            layout.SetDrawingEffect(
                &dot,
                DWRITE_TEXT_RANGE {
                    startPosition: 4,
                    length: 1,
                },
            )?;
            p.pen.SetColor(&rgb(0xfaf8ef));
            p.rt.DrawTextLayout(
                p.pt(x - 120., y - 50.),
                &layout,
                &p.pen,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        Ok(())
    }

    pub fn draw(&mut self, rt: &ID2D1HwndRenderTarget, scene: Overlay) -> Result<()> {
        let l = scene.layout;
        if self.dpi != l.dpi {
            *self = Self::create(self.factory.clone(), l.dpi)?;
        }
        if !l.empty && l.edge == Edge::None && scene.status.is_none() && scene.info.is_none() {
            return Ok(());
        }
        let pen = unsafe {
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            rt.CreateSolidColorBrush(&color(1., 1.), None)?
        };
        let p = Painter { rt, pen, d: l.dpi };
        let (x, y) = (l.w / 2., l.h / 2.);
        if l.empty {
            if let Some(error) = scene.error {
                p.text(&self.normal, error, [x, y - 46., l.w - 42., 28.], 0.92);
                p.text(&self.small, scene.title, [x, y - 18., l.w - 42., 24.], 0.6);
                p.text(
                    &self.small,
                    tr("or drop a photo here", "或将图片拖到这里"),
                    [x, y + 98., 210., 24.],
                    0.56,
                );
            } else if let Some(status) = scene.status {
                p.text(&self.normal, status, [x, y - 34., l.w - 32., 24.], 0.65);
            } else {
                self.draw_wordmark(&p, x, y - 39.)?;
            }
        } else {
            unsafe {
                p.pen.SetOpacity(scene.opacity);
            }
            if l.edge == Edge::Top {
                p.panel([x, 20., l.w, 40.], 0., 0., 0.86);
                let width = l.w - if l.full { 110. } else { 196. };
                p.text(
                    &self.title,
                    scene.title,
                    [50. + width / 2., 20., width, 32.],
                    0.84,
                );
            }
            if l.edge == Edge::Bottom {
                p.panel([x, l.h - 44., 344., 48.], 9., 0.078, 0.96);
            }
            unsafe {
                p.pen.SetOpacity(1.);
            }
            if let Some(info) = scene.info {
                let iy = l.h
                    - 54.
                    - if l.edge == Edge::Bottom {
                        60. * scene.opacity
                    } else {
                        0.
                    };
                let estimate = |s: &str| {
                    s.chars()
                        .map(|c| if c.is_ascii() { 7. } else { 14. })
                        .sum::<f32>()
                };
                let content = estimate(scene.title).max(estimate(info));
                let width = (l.w - 32.).min((content + 40.).clamp(344., 560.));
                p.panel([x, iy, width, 64.], 6., 0.035, 0.92);
                p.text(
                    &self.normal,
                    scene.title,
                    [x, iy - 11., width - 24., 26.],
                    0.96,
                );
                p.text(&self.small, info, [x, iy + 12., width - 12., 22.], 0.72);
            }
            if let Some(text) = scene.status {
                let sy = if l.edge == Edge::Top { 76. } else { 40. };
                let width = (text
                    .chars()
                    .map(|c| if c.is_ascii() { 7.0 } else { 12.0 })
                    .sum::<f32>()
                    + 32.0)
                    .clamp(80., l.w.max(80.));
                p.panel([x, sy, width, 32.], 6., 0.06, 0.90);
                p.text(&self.small, text, [x, sy, width - 12., 30.], 0.96);
            }
            unsafe {
                p.pen.SetOpacity(scene.opacity);
            }
        }
        l.buttons(|a, r @ [cx, cy, w, h]| {
            let hot = scene.hover == Some(a);
            let toolbar = !l.empty && l.edge == Edge::Bottom;
            let col = if hot {
                1.
            } else if !toolbar {
                0.83
            } else if a == Actual {
                0.875
            } else {
                0.79
            };
            if l.empty && a == Open {
                let fill = if hot { 0xfaf8ef } else { 0xeeeae0 };
                p.fill(r, 7., rgb(fill));
                p.folder(cx - w / 2. + 37., cy, 0.085);
                p.text(
                    &self.normal,
                    tr("Open photo", "打开图片"),
                    [cx + 15., cy, w - 48., h],
                    0.085,
                );
                return;
            }
            if hot {
                if a == Close {
                    p.red(r);
                } else if toolbar {
                    let pressed = scene.pressed == Some(a);
                    let width = if a == Actual { 42. } else { 30. };
                    p.panel(
                        [cx, cy, width, 30.],
                        6.,
                        if pressed { 0.22 } else { 0.165 },
                        1.,
                    );
                } else {
                    p.panel([cx, cy, w - 3., h - 4.], 4., 0.2, 1.);
                }
            }
            let line = |x1: f32, y1: f32, x2: f32, y2: f32| {
                p.line(
                    [cx + x1, cy + y1, cx + x2, cy + y2],
                    col,
                    if toolbar { 1.2 } else { 1.25 },
                )
            };
            match a {
                Open => p.folder(cx, cy, col),
                Close => {
                    line(-5., -5., 5., 5.);
                    line(-5., 5., 5., -5.);
                }
                Min => line(-5., 0., 5., 0.),
                Max => {
                    if l.max {
                        p.outline([cx - 1., cy + 1., 8., 8.], 0., col);
                        line(-3., -3., -3., -5.);
                        line(-3., -5., 5., -5.);
                        line(5., -5., 5., 3.);
                        line(5., 3., 3., 3.);
                    } else {
                        p.outline([cx, cy, 10., 10.], 0., col);
                    }
                }
                Prev | Next => {
                    let s = if a == Prev { 1. } else { -1. };
                    line(2.8 * s, -5.6, -3.05 * s, 0.25);
                    line(-3.05 * s, -0.25, 2.8 * s, 5.6);
                }
                Minus | Plus => {
                    line(-6., 0., 6., 0.);
                    if a == Plus {
                        line(0., -6., 0., 6.);
                    }
                }
                Fit => {
                    p.outline([cx, cy, 15., 12.], 1.6, col);
                    p.outline([cx, cy, 8., 5.], 0.55, col);
                }
                Full => {
                    for dx in [-1., 1.] {
                        for dy in [-1., 1.] {
                            let (f, t) = if l.full { (3., 8.) } else { (7., 2.) };
                            line(dx * f, dy * f, dx * t, dy * f);
                            line(dx * f, dy * f, dx * f, dy * t);
                        }
                    }
                }
                Info => {
                    p.ink(col, 1.);
                    unsafe {
                        rt.DrawEllipse(
                            &D2D1_ELLIPSE {
                                point: p.pt(cx, cy),
                                radiusX: 7. * p.d,
                                radiusY: 7. * p.d,
                            },
                            &p.pen,
                            p.d * 1.2,
                            None,
                        );
                    }
                    line(0., -1., 0., 3.8);
                    unsafe {
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: p.pt(cx, cy - 3.45),
                                radiusX: 0.82 * p.d,
                                radiusY: 0.82 * p.d,
                            },
                            &p.pen,
                        );
                    }
                }
                Actual => p.text(&self.small, &percent(scene.scale), r, col),
                _ => {}
            }
        });
        Ok(())
    }
}

pub fn percent(scale: f64) -> String {
    if scale < 0.1 {
        format!("{:.1}%", scale * 100.)
    } else {
        format!("{:.0}%", scale * 100.)
    }
}

fn color(v: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: v,
        g: v,
        b: v,
        a,
    }
}

fn rgb(hex: u32) -> D2D1_COLOR_F {
    let [_, r, g, b] = hex.to_be_bytes();
    D2D1_COLOR_F {
        r: r as f32 / 255.,
        g: g as f32 / 255.,
        b: b as f32 / 255.,
        a: 1.,
    }
}

struct Painter<'a> {
    rt: &'a ID2D1HwndRenderTarget,
    pen: ID2D1SolidColorBrush,
    d: f32,
}
impl Painter<'_> {
    fn ink(&self, v: f32, a: f32) {
        unsafe { self.pen.SetColor(&color(v, a)) }
    }
    fn pt(&self, x: f32, y: f32) -> Vector2 {
        Vector2 {
            X: x * self.d,
            Y: y * self.d,
        }
    }
    fn rect(&self, [x, y, w, h]: [f32; 4]) -> D2D_RECT_F {
        D2D_RECT_F {
            left: (x - w / 2.) * self.d,
            top: (y - h / 2.) * self.d,
            right: (x + w / 2.) * self.d,
            bottom: (y + h / 2.) * self.d,
        }
    }
    fn rounded(&self, r: [f32; 4], radius: f32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT {
            rect: self.rect(r),
            radiusX: radius * self.d,
            radiusY: radius * self.d,
        }
    }
    fn panel(&self, r: [f32; 4], radius: f32, v: f32, a: f32) {
        self.fill(r, radius, color(v, a));
    }
    fn fill(&self, r: [f32; 4], radius: f32, fill: D2D1_COLOR_F) {
        unsafe {
            self.pen.SetColor(&fill);
            self.rt
                .FillRoundedRectangle(&self.rounded(r, radius), &self.pen)
        }
    }
    fn red(&self, r: [f32; 4]) {
        unsafe {
            self.pen.SetColor(&D2D1_COLOR_F {
                r: 0.77,
                g: 0.12,
                b: 0.18,
                a: 1.,
            });
            self.rt.FillRectangle(&self.rect(r), &self.pen)
        }
    }
    fn outline(&self, r: [f32; 4], radius: f32, v: f32) {
        self.ink(v, 1.);
        unsafe {
            self.rt
                .DrawRoundedRectangle(&self.rounded(r, radius), &self.pen, self.d, None)
        }
    }
    fn line(&self, [x, y, u, v]: [f32; 4], c: f32, w: f32) {
        self.ink(c, 1.);
        unsafe {
            self.rt
                .DrawLine(self.pt(x, y), self.pt(u, v), &self.pen, w * self.d, None)
        }
    }
    fn folder(&self, x: f32, y: f32, c: f32) {
        let points = [
            (-8., 6.),
            (-8., -6.),
            (-2., -6.),
            (0., -4.),
            (8., -4.),
            (8., 6.),
            (-8., 6.),
        ];
        for pair in points.windows(2) {
            self.line(
                [x + pair[0].0, y + pair[0].1, x + pair[1].0, y + pair[1].1],
                c,
                1.3,
            );
        }
    }
    fn text(&self, font: &IDWriteTextFormat, text: &str, r: [f32; 4], c: f32) {
        self.ink(c, 1.);
        let units: Vec<_> = text.encode_utf16().collect();
        unsafe {
            self.rt.DrawText(
                &units,
                font,
                &self.rect(r),
                &self.pen,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_hit_only_while_visible() {
        let mut l = Layout {
            w: 380.,
            h: 256.,
            dpi: 1.5,
            empty: false,
            full: false,
            max: false,
            edge: Edge::None,
        };
        assert_eq!(l.hit(360., 20.), None);
        l.edge = Edge::Top;
        assert_eq!(l.hit(360., 20.), Some(Close));
        assert_eq!(l.hit(312., 20.), Some(Max));
        l.full = true;
        assert_eq!(l.hit(312., 20.), None);
        l.edge = Edge::Bottom;
        assert_eq!(l.hit(44., 212.), Some(Prev));
        assert_eq!(l.hit(338., 212.), Some(Full));
        for x in 24..356 {
            assert!(l.hit(x as f32, 212.).is_some(), "missed x={x}");
        }
        l.empty = true;
        assert_eq!(l.hit(190., 182.), Some(Open));
        assert_eq!(l.hit(190., 202.), Some(Open));
        assert_eq!(l.hit(190., 160.), None);
        assert_eq!(l.hit(190., 204.), None);
        assert_eq!(l.hit(44., 212.), None);
    }
}
