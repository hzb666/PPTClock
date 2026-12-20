//! Load the eleven clock glyphs once. Only their outlines use the two scale factors.
use gpui_kit::{
    canvas, div, point, px, Bounds, Hsla, IntoElement, ParentElement, Path, PathBuilder, Pixels,
    SharedString, Styled,
};
use std::{cell::RefCell, fs, path::PathBuf, rc::Rc};
use ttf_parser::{Face, OutlineBuilder};

#[derive(Clone, Copy)]
enum Segment {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

#[derive(Default)]
struct Outline(Vec<Segment>);
impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.push(Segment::Move(x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.push(Segment::Line(x, y));
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.0.push(Segment::Quad(a, b, x, y));
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.0.push(Segment::Cubic(a, b, c, d, x, y));
    }
    fn close(&mut self) {
        self.0.push(Segment::Close);
    }
}

pub struct Digits {
    glyphs: Vec<Outline>,
    digit_width: f32,
    colon_width: f32,
    top: f32,
    bottom: f32,
    colon_shift: f32,
    // One entry only: pointer and opacity changes don't alter the clock geometry.
    last_path: RefCell<Option<(SharedString, Bounds<Pixels>, Path)>>,
}

impl Digits {
    pub fn load() -> Option<Rc<Self>> {
        let dir = PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
        ["arial.ttf", "segoeui.ttf", "tahoma.ttf"]
            .into_iter()
            .find_map(|name| {
                let bytes = fs::read(dir.join(name)).ok()?;
                Self::parse(&Face::parse(&bytes, 0).ok()?).map(Rc::new)
            })
    }

    fn parse(face: &Face<'_>) -> Option<Self> {
        let mut glyphs = Vec::with_capacity(11);
        let (mut top, mut bottom) = (i16::MIN, i16::MAX);
        let (mut digit_top, mut digit_bottom) = (i16::MIN, i16::MAX);
        let mut colon_center = 0;
        for (index, ch) in "0123456789:".chars().enumerate() {
            let mut glyph = Outline::default();
            let bounds = face.outline_glyph(face.glyph_index(ch)?, &mut glyph)?;
            top = top.max(bounds.y_max);
            bottom = bottom.min(bounds.y_min);
            if index == 10 {
                colon_center = i32::from(bounds.y_max) + i32::from(bounds.y_min);
            } else {
                digit_top = digit_top.max(bounds.y_max);
                digit_bottom = digit_bottom.min(bounds.y_min);
            }
            glyphs.push(glyph);
        }
        let advance = |ch| face.glyph_hor_advance(face.glyph_index(ch)?).map(f32::from);
        let digit_width = advance('0')?;
        let colon_width = advance(':')?;
        (top > bottom && digit_width > 0.).then_some(Self {
            glyphs,
            digit_width,
            colon_width,
            top: top.into(),
            bottom: bottom.into(),
            colon_shift: (i32::from(digit_top) + i32::from(digit_bottom) - colon_center) as f32
                / 2.,
            last_path: RefCell::new(None),
        })
    }

    fn path(&self, time: SharedString, bounds: Bounds<Pixels>) -> Option<Path> {
        let mut cached = self.last_path.borrow_mut();
        if let Some((text, area, path)) = cached.as_ref() {
            if *text == time && *area == bounds {
                return Some(path.clone());
            }
        }
        let mut fill = PathBuilder::fill();
        self.draw(&time, bounds, &mut fill);
        let path = fill.build().ok()?;
        *cached = Some((time, bounds, path.clone()));
        Some(path)
    }

    fn draw(&self, time: &str, bounds: Bounds<Pixels>, path: &mut PathBuilder) {
        let advance_width = time.bytes().fold(0., |width, byte| {
            width
                + match byte {
                    b'0'..=b'9' => self.digit_width,
                    b':' => self.colon_width,
                    _ => 0.,
                }
        });
        let sx = bounds.size.width * 0.92 / advance_width;
        let sy = bounds.size.height * 0.80 / (self.top - self.bottom);
        let mut left = bounds.origin.x + bounds.size.width * 0.04;
        let baseline = bounds.origin.y + bounds.size.height * 0.10 + sy * self.top;
        for byte in time.bytes() {
            let ix = match byte {
                b'0'..=b'9' => (byte - b'0') as usize,
                b':' => 10,
                _ => continue,
            };
            let shift = if ix == 10 { self.colon_shift } else { 0. };
            let p = |x: f32, y: f32| point(left + sx * x, baseline - sy * (y + shift));
            for &cmd in &self.glyphs[ix].0 {
                match cmd {
                    Segment::Move(x, y) => path.move_to(p(x, y)),
                    Segment::Line(x, y) => path.line_to(p(x, y)),
                    Segment::Quad(a, b, x, y) => path.curve_to(p(x, y), p(a, b)),
                    Segment::Cubic(a, b, c, d, x, y) => {
                        path.cubic_bezier_to(p(x, y), p(a, b), p(c, d))
                    }
                    Segment::Close => path.close(),
                }
            }
            left += sx
                * if ix == 10 {
                    self.colon_width
                } else {
                    self.digit_width
                };
        }
    }
}

pub fn display(
    font: Option<Rc<Digits>>,
    time: SharedString,
    ink: Hsla,
    size: gpui_kit::Size<Pixels>,
) -> gpui_kit::AnyElement {
    let Some(font) = font else {
        let em = px((size.width.as_f32() / (time.len() as f32 * 0.53)).min(size.height.as_f32()));
        return div()
            .text_size(em)
            .line_height(em)
            .text_color(ink)
            .child(time)
            .into_any_element();
    };
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            if let Some(path) = font.path(time, bounds) {
                window.paint_path(path, ink);
            }
        },
    )
    .size_full()
    .into_any_element()
}
