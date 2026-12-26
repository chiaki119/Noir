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
    Histogram,
    Play,
    KeepView,
    Min,
    Max,
    Close,
    First,
    Last,
    Reload,
    Matte,
    Camera,
    Develop,
    Clockwise,
    Counterclockwise,
    Browse,
    Help,
}
use Action::*;

#[derive(Default, Clone, Copy, PartialEq)]
pub enum Edge {
    #[default]
    None,
    Top,
    Bottom,
}

impl Edge {
    // The reveal band hugs the controls. Leave a little room on the way out
    // so a hand hovering at its boundary doesn't repeatedly flash the bar.
    pub fn at(self, y: f32, height: f32) -> Self {
        if y <= 40. || (self == Self::Top && y <= 46.) {
            Self::Top
        } else if y > height - 72. || (self == Self::Bottom && y > height - 82.) {
            Self::Bottom
        } else {
            Self::None
        }
    }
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

pub struct Caption {
    pub position: String,
    pub details: String,
    pub preview: bool,
}

pub struct Overlay<'a> {
    pub layout: Layout,
    pub opacity: f32,
    pub hover: Option<Action>,
    pub hint: bool,
    pub pressed: Option<Action>,
    pub title: &'a str,
    pub info: Option<&'a Caption>,
    pub metadata: Option<&'a crate::photo::Info>,
    pub histogram: bool,
    pub distribution: Option<&'a crate::histogram::Histogram>,
    pub animated: bool,
    pub help: bool,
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
    note: IDWriteTextFormat,
    value: IDWriteTextFormat,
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
            note: font(12., false, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            value: font(12., false, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
            wordmark: font(76., true, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            factory,
            dpi,
        })
    }

    fn width(&self, text: &str) -> f32 {
        if text.is_empty() {
            return 0.;
        }
        let units: Vec<_> = text.encode_utf16().collect();
        let mut metrics = DWRITE_TEXT_METRICS::default();
        let measured = unsafe {
            self.factory
                .CreateTextLayout(&units, &self.note, 4096., 96. * self.dpi)
                .and_then(|l| l.GetMetrics(&mut metrics))
        };
        if measured.is_ok() {
            (metrics.width / self.dpi).ceil()
        } else {
            text.chars()
                .map(|c| if c.is_ascii() { 7. } else { 12. })
                .sum()
        }
    }

    fn information(&self, p: &Painter<'_>, s: &Overlay<'_>, info: &Caption) -> f32 {
        let l = s.layout;
        let mut size = "";
        let mut exposure = "";
        let mut equipment = String::new();
        let mut date = "";
        if let Some(data) = s.metadata {
            size = &data.size;
            exposure = &data.settings;
            date = &data.taken;
            equipment = [data.camera.as_str(), data.lens.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("   ·   ");
        }
        let mut lines = [exposure, equipment.as_str(), date];
        let (extra, chart) = information_space(l.h, s.histogram, &mut lines);
        let rows = lines.iter().filter(|v| !v.is_empty()).count();
        let height = 64. + extra + chart;
        let width = (l.w - 32.).min(if rows > 0 || s.histogram || s.title.chars().count() > 36 {
            448.
        } else {
            392.
        });
        let x = l.w / 2.;
        let gap = if l.edge == Edge::Bottom {
            58. * s.opacity
        } else {
            0.
        };
        let top = l.h - 20. - gap - height;
        p.panel([x, top + height / 2., width, height], 8., 0.057, 0.95);
        let inner = width - 32.;
        let left = |y: f32, reserve: f32| [x - reserve / 2., top + y, inner - reserve, 22.];
        let right = |y: f32, max: f32| [x + (inner - max) / 2., top + y, max, 22.];
        let count = (self.width(&info.position) + 12.).min(inner * 0.55);
        p.text(&self.title, s.title, left(21., count), 0.97);
        if !info.position.is_empty() {
            p.text(&self.value, &info.position, right(21., count), 0.66);
        }
        let zoom = percent(s.scale);
        let reserved = self.width(&zoom) + 12.;
        let mut specs = info.details.clone();
        let mut size_on_date = false;
        if !size.is_empty() {
            let extended = format!("{specs}   ·   {size}");
            if self.width(&extended) <= inner - reserved {
                specs = extended;
            } else {
                size_on_date = !date.is_empty();
            }
        }
        p.text(&self.note, &specs, left(43., reserved), 0.73);
        p.text(&self.value, &zoom, right(43., reserved), 0.935);
        if s.histogram {
            self.chart(
                p,
                s.distribution,
                info.preview,
                [x, top + 62. + extra, inner, chart],
            );
        }
        if rows == 0 {
            return top;
        }
        let line = ((top + 62.) * p.d).floor() / p.d + 0.5 / p.d;
        p.line([x - inner / 2., line, x + inner / 2., line], 0.22, 1. / p.d);
        let mut y = 82.;
        for (i, text) in lines.into_iter().enumerate() {
            if !text.is_empty() {
                let (font, ink) = match i {
                    0 => (&self.title, 0.94),
                    1 => (&self.note, 0.77),
                    _ => (&self.note, 0.64),
                };
                if i == 2 && size_on_date {
                    p.text(font, text, left(y, 84.), ink);
                    p.text(&self.value, size, right(y, 84.), ink);
                } else {
                    p.text(font, text, left(y, 0.), ink);
                }
                y += 20.;
            }
        }
        top
    }

    fn chart(
        &self,
        p: &Painter<'_>,
        data: Option<&crate::histogram::Histogram>,
        preview: bool,
        [x, y, width, height]: [f32; 4],
    ) {
        let left = x - width * 0.5;
        let right = x + width * 0.5;
        let rule = (y * p.d).floor() / p.d + 0.5 / p.d;
        p.line([left, rule, right, rule], 0.22, 1. / p.d);
        let label = if preview {
            tr("Luma · preview", "亮度 · 预览")
        } else {
            tr("Luma · sRGB", "亮度 · sRGB")
        };
        p.text(&self.note, label, [x, y + 16., width, 20.], 0.83);
        let value = match data {
            None => "…".into(),
            Some(d) if d.samples == 0 => tr("Fully transparent", "全透明").into(),
            Some(d) => format!(
                "{} {}   ·   {} {}",
                tr("Black", "纯黑"),
                fraction(d.black),
                tr("White", "纯白"),
                fraction(d.white)
            ),
        };
        let reserved = self.width(label) + 8.;
        p.text(
            &self.value,
            &value,
            [x + reserved / 2., y + 16., width - reserved, 20.],
            0.68,
        );
        // Align adjacent bars to the device grid. Each column is a single
        // code-value bin, including gaps in the original distribution.
        let top = ((y + 31.) * p.d).round();
        let bottom = ((y + height - 11.) * p.d).round();
        let start = (left * p.d).round();
        let span = (right * p.d).round() - start;
        let boundary = |i: usize| start + (span * i as f32 / 256.).round();
        for i in [64, 128, 192] {
            let dx = (boundary(i) + 0.5) / p.d;
            p.line([dx, top / p.d, dx, bottom / p.d], 0.18, 1. / p.d);
        }
        if let Some(data) = data {
            p.ink(0.80, 1.);
            for (i, &amplitude) in data.heights.iter().enumerate() {
                if amplitude > 0. {
                    let h = ((bottom - top) * amplitude).round().max(1.);
                    let bar = D2D_RECT_F {
                        left: boundary(i),
                        right: boundary(i + 1),
                        top: bottom - h,
                        bottom,
                    };
                    unsafe { p.rt.FillRectangle(&bar, &p.pen) };
                }
            }
        }
        let base = (bottom + 0.5) / p.d;
        p.line([left, base, right, base], 0.26, 1. / p.d);
    }

    fn shortcuts(&self, p: &Painter<'_>, l: Layout, animated: bool) {
        let compact = l.h < 326.;
        let mut items = Vec::with_capacity(14);
        items.push(if compact {
            (tr("Open / reload", "打开 / 重新加载"), "Ctrl + O   F5")
        } else {
            (tr("Open photos", "打开图片"), "Ctrl + O")
        });
        items.extend([
            (tr("Previous / next", "上一张 / 下一张"), "←   →"),
            (tr("First / last", "第一张 / 最后一张"), "Home   End"),
        ]);
        if compact {
            items.push((
                tr("Fit / 100% / zoom", "适窗 / 原像素 / 缩放"),
                "0   1   −   +",
            ));
        } else {
            items.push((tr("Fit / actual pixels", "适应窗口 / 实际像素"), "0   1"));
            items.push((tr("Zoom", "缩放"), "−   +"));
        }
        items.extend([
            (
                tr("Peek at the pointer", "临时检查指针处细节"),
                tr("Hold Z", "按住 Z"),
            ),
            (
                tr("Pan / nudge", "平移 / 单像素微调"),
                "Shift / Ctrl + ↑↓←→",
            ),
            (
                tr("Rotate right / left", "向右 / 向左旋转"),
                "R   Shift + R",
            ),
            (tr("Keep view across photos", "翻图时保留视角"), "L"),
            (tr("Info / histogram", "图片信息 / 直方图"), "I   H"),
        ]);
        items.push(if animated {
            (tr("Play / pause GIF", "播放 / 暂停动图"), "P")
        } else {
            (tr("Camera JPEG / RAW", "相机 JPEG / RAW 显影"), "C   D")
        });
        if compact {
            items.push((tr("Matte / full screen", "透明底色 / 全屏"), "T   F11"));
        } else {
            items.push((tr("Black / white matte", "透明区域黑底 / 白底"), "T"));
            items.push((tr("Reload", "重新加载"), "F5"));
            items.push((tr("Full screen", "全屏"), "F   F11"));
        }
        let count = items.len();
        let x = l.w / 2.;
        let y = l.h / 2.;
        let width = (l.w - 32.).min(420.);
        let margin = if compact { 46. } else { 64. };
        let step = ((l.h - margin - 24.) / count as f32).clamp(16., 26.);
        let height = count as f32 * step + margin;
        let inner = width - 40.;
        let top = y - height / 2.;
        let heading = if compact { 17. } else { 23. };
        let rule = if compact { 33. } else { 42. };
        p.panel([x, y, l.w, l.h], 0., 0., 0.56);
        p.panel([x, y, width, height], 10., 0.071, 0.99);
        p.text(
            &self.title,
            tr("Keyboard shortcuts", "键盘快捷键"),
            [x - 30., top + heading, inner - 60., 26.],
            0.98,
        );
        p.text(&self.value, "Esc", [x, top + heading, inner, 22.], 0.60);
        p.line(
            [x - inner / 2., top + rule, x + inner / 2., top + rule],
            0.23,
            1. / p.d,
        );
        for (i, (label, keys)) in items.into_iter().enumerate() {
            let cy = top + rule + if compact { 5. } else { 9. } + (i as f32 + 0.5) * step;
            p.text(
                &self.note,
                label,
                [x - inner * 0.22, cy, inner * 0.56, 20.],
                0.76,
            );
            p.text(
                &self.value,
                keys,
                [x + inner * 0.28, cy, inner * 0.44, 20.],
                0.97,
            );
        }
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
        if !l.empty
            && !scene.help
            && l.edge == Edge::None
            && scene.status.is_none()
            && scene.info.is_none()
        {
            return Ok(());
        }
        let pen = unsafe {
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            rt.CreateSolidColorBrush(&color(1., 1.), None)?
        };
        let p = Painter { rt, pen, d: l.dpi };
        if scene.help {
            self.shortcuts(&p, l, scene.animated);
            return Ok(());
        }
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
                if scene.hint && scene.hover == Some(Open) {
                    p.text(
                        &self.small,
                        tr(
                            "Drop photos here   ·   F1 shortcuts",
                            "拖入图片   ·   F1 快捷键",
                        ),
                        [x, y + 98., 256., 24.],
                        0.60,
                    );
                }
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
            let info_top = scene
                .info
                .map(|info| self.information(&p, &scene, info))
                .unwrap_or(l.h - 78.);
            if let Some(text) = scene.status {
                let ideal: f32 = if l.edge == Edge::Top { 76. } else { 40. };
                let sy = ideal.min((info_top - 21.).max(17.));
                let width = (self.width(text) + 32.).clamp(80., l.w.max(80.));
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
            if toolbar && l.w >= 64. && hot && scene.hint && scene.info.is_none() {
                let label = match a {
                    Prev => tr("Previous   ←", "上一张   ←"),
                    Next => tr("Next   →", "下一张   →"),
                    Minus => tr("Zoom out   −", "缩小   −"),
                    Plus => tr("Zoom in   +", "放大   +"),
                    Actual => tr("Actual pixels   1", "实际像素   1"),
                    Fit => tr("Fit to window   0", "适应窗口   0"),
                    Info => tr("Info  I   ·   Histogram  H", "图片信息  I   ·   直方图  H"),
                    Full if l.full => tr("Exit full screen   F11", "退出全屏   F11"),
                    Full => tr("Full screen   F11", "全屏   F11"),
                    _ => "",
                };
                let width = (self.width(label) + 24.).min(l.w - 16.);
                let margin = width * 0.5 + 8.;
                let tip = [cx.clamp(margin, l.w - margin), cy - 46., width, 28.];
                p.panel(tip, 6., 0.06, 0.96);
                p.text(&self.small, label, tip, 0.93);
            }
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
                let fill = if hot && scene.pressed == Some(Open) {
                    0xddd8cd
                } else if hot {
                    0xfaf8ef
                } else {
                    0xeeeae0
                };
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
            // Snap only the glyph. The hit area and hover plate stay put
            // when a window moves between displays with different DPI.
            let (cx, cy, weight) = if toolbar {
                let pixels = (1.16 * p.d).round().max(1.);
                let snap = |v: f32| ((v * p.d - pixels * 0.5).round() + pixels * 0.5) / p.d;
                // Keep one-pixel and two-pixel strokes optically close at
                // 125% and 150% while retaining their aligned centerlines.
                (snap(cx), snap(cy), (pixels / p.d).clamp(1.10, 1.25))
            } else {
                (cx, cy, 1.25)
            };
            let line = |x1: f32, y1: f32, x2: f32, y2: f32| {
                p.line([cx + x1, cy + y1, cx + x2, cy + y2], col, weight)
            };
            let span = |n: f32| (n * p.d).round() / p.d;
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
                    let tip = -2.8 * s;
                    for y in [-5.25, 5.25] {
                        line(2.45 * s, y, tip, 0.);
                    }
                    p.dot(cx + tip, cy, weight / 2., col);
                }
                Minus | Plus => {
                    let len = span(5.5);
                    line(-len, 0., len, 0.);
                    if a == Plus {
                        line(0., -len, 0., len);
                    }
                }
                Fit => {
                    let frame = [cx, cy, 2. * span(7.5), 2. * span(6.)];
                    let inner = [cx, cy, 2. * span(4.), 2. * span(2.5)];
                    p.stroke_box(frame, 1.65, col, weight);
                    p.stroke_box(inner, 0.7, col, weight * 0.85);
                }
                Full => {
                    for dx in [-1., 1.] {
                        for dy in [-1., 1.] {
                            let (f, t) = if l.full {
                                (span(2.8), span(7.5))
                            } else {
                                (span(6.5), span(2.))
                            };
                            line(dx * f, dy * f, dx * t, dy * f);
                            line(dx * f, dy * f, dx * f, dy * t);
                            p.dot(cx + dx * f, cy + dy * f, weight / 2., col);
                        }
                    }
                }
                Info => {
                    let ink = if scene.info.is_some() {
                        p.dot(cx, cy, 7.2, col);
                        0.09
                    } else {
                        p.stroke_box([cx, cy, 14., 14.], 7., col, weight);
                        col
                    };
                    p.line([cx, cy - 1., cx, cy + 3.6], ink, weight);
                    p.dot(cx, cy - 3.45, 0.84, ink);
                }
                Actual => p.text(&self.small, &percent(scene.scale), r, col),
                _ => {}
            }
        });
        Ok(())
    }
}

// Always leave room for the toolbar. Keep the most useful metadata lines
// even if only one or two can fit, with the chart absorbing spare height.
fn information_space(h: f32, histogram: bool, lines: &mut [&str; 3]) -> (f32, f32) {
    let available = h - 114. - 64.;
    let minimum = if histogram { 78. } else { 0. };
    let mut extra = 0.;
    for line in lines.iter_mut().filter(|line| !line.is_empty()) {
        let needed = if extra == 0. { 38. } else { extra + 20. };
        if available >= needed + minimum {
            extra = needed;
        } else {
            *line = "";
        }
    }
    (
        extra,
        if histogram {
            (available - extra).clamp(78., 94.)
        } else {
            0.
        },
    )
}

fn fraction(value: f64) -> String {
    if value == 0. || value == 1. {
        format!("{}%", value * 100.)
    } else if value < 0.0001 {
        "<0.01%".into()
    } else if value > 0.9999 {
        ">99.99%".into()
    } else {
        format!("{:.2}%", value * 100.)
    }
}

pub fn percent(scale: f64) -> String {
    let value = scale * 100.;
    if value > 0. && value < 0.1 {
        "<0.1%".into()
    } else if scale != 1. && (99.5..=100.5).contains(&value) {
        // Reserve 100% for actual pixels, including near-equal fitted sizes.
        if ((value * 10.).round() - 1000.).abs() < 0.5 {
            if scale < 1. { "<100%" } else { ">100%" }.into()
        } else {
            format!("{value:.1}%")
        }
    } else if scale < 0.1 {
        format!("{value:.1}%")
    } else {
        format!("{value:.0}%")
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
        self.stroke_box(r, radius, v, 1.);
    }
    fn stroke_box(&self, r: [f32; 4], radius: f32, v: f32, weight: f32) {
        self.ink(v, 1.);
        unsafe {
            self.rt
                .DrawRoundedRectangle(&self.rounded(r, radius), &self.pen, weight * self.d, None)
        }
    }
    fn dot(&self, x: f32, y: f32, r: f32, c: f32) {
        self.ink(c, 1.);
        unsafe {
            self.rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: self.pt(x, y),
                    radiusX: r * self.d,
                    radiusY: r * self.d,
                },
                &self.pen,
            )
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
    fn exact_magnification_has_a_distinct_label() {
        assert_eq!(percent(1000. / 1004.), "99.6%");
        assert_eq!(percent(0.99999), "<100%");
        assert_eq!(percent(1.), "100%");
        assert_eq!(percent(1.00001), ">100%");
        assert_eq!(percent(1.004), "100.4%");
        assert_eq!(percent(1. / 32768.), "<0.1%");
    }

    #[test]
    fn shrinking_a_chart_preserves_exposure_and_space_for_controls() {
        for h in 256..=400 {
            let mut lines = ["exposure", "lens", "date"];
            let (extra, chart) = information_space(h as f32, true, &mut lines);
            assert!(64. + extra + chart <= h as f32 - 114.);
            assert_eq!(!lines[0].is_empty(), h >= 294);
            assert_eq!(!lines[1].is_empty(), h >= 314);
            assert_eq!(!lines[2].is_empty(), h >= 334);
        }
        let mut lines = ["", "lens", "date"];
        assert_eq!(information_space(294., true, &mut lines), (38., 78.));
        assert_eq!(lines, ["", "lens", ""]);
    }

    #[test]
    fn revealing_and_leaving_the_toolbar_use_different_thresholds() {
        let edge = Edge::None.at(730., 800.);
        assert!(edge == Edge::Bottom);
        assert!(edge.at(724., 800.) == Edge::Bottom);
        assert!(Edge::None.at(724., 800.) == Edge::None);
        assert!(edge.at(710., 800.) == Edge::None);
        assert!(Edge::Top.at(43., 800.) == Edge::Top);
        assert!(Edge::None.at(43., 800.) == Edge::None);
    }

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
