use std::cell::OnceCell;
use std::mem::ManuallyDrop;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{PCWSTR, Result, w};
use windows_numerics::Vector2;

use crate::theme;

#[derive(Clone, Copy, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
}

#[derive(Clone, Copy)]
pub enum Font {
    Caption,
    CaptionRight,
    Body,
    BodyWrap,
    Strong,
    Large,
    LargeRight,
    Title,
    Icon,
    IconSmall,
}

thread_local! {
    /// For `caption_width`; never released, the process ends with it.
    static CAPTION: OnceCell<ManuallyDrop<(IDWriteFactory, IDWriteTextFormat)>> = const { OnceCell::new() };
}

/// Width of a text in the caption font, for buttons sized by their label.
pub fn caption_width(text: &str) -> f32 {
    let units: Vec<u16> = text.encode_utf16().collect();
    let measured = CAPTION.with(|c| unsafe {
        let (factory, format) = &**c.get()?;
        let layout = factory.CreateTextLayout(&units, format, 1000.0, 100.0).ok()?;
        let mut metrics = Default::default();
        layout.GetMetrics(&mut metrics).ok()?;
        Some(metrics.width)
    });
    measured.unwrap_or(units.len() as f32 * 6.5)
}

pub struct Fonts {
    pub factory: ID2D1Factory,
    formats: Vec<IDWriteTextFormat>,
}

impl Fonts {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut collection = None;
            dwrite.GetSystemFontCollection(&mut collection, false)?;
            let has = |name: PCWSTR| {
                let (mut index, mut exists) = (0u32, Default::default());
                collection
                    .as_ref()
                    .is_some_and(|c| c.FindFamilyName(name, &mut index, &mut exists).is_ok() && exists.as_bool())
            };
            let text = if has(w!("Segoe UI Variable Text")) { w!("Segoe UI Variable Text") } else { w!("Segoe UI") };
            let icons = if has(w!("Segoe Fluent Icons")) { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };

            let make = |family: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT, wrap: bool| -> Result<IDWriteTextFormat> {
                let format = dwrite.CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )?;
                format.SetTextAlignment(align)?;
                format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                if !wrap {
                    format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    let sign = dwrite.CreateEllipsisTrimmingSign(&format)?;
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        ..Default::default()
                    };
                    format.SetTrimming(&trimming, &sign)?;
                }
                Ok(format)
            };
            let normal = DWRITE_FONT_WEIGHT_NORMAL;
            let left = DWRITE_TEXT_ALIGNMENT_LEADING;
            let right = DWRITE_TEXT_ALIGNMENT_TRAILING;
            let center = DWRITE_TEXT_ALIGNMENT_CENTER;
            // Order matches `Font`.
            let formats = vec![
                make(text, 12.0, normal, left, false)?,
                make(text, 12.0, normal, right, false)?,
                make(text, 14.0, normal, left, false)?,
                make(text, 14.0, normal, left, true)?,
                make(text, 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, left, false)?,
                make(text, 16.0, normal, left, false)?,
                make(text, 16.0, normal, right, false)?,
                make(text, 22.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, left, false)?,
                make(icons, 16.0, normal, center, false)?,
                make(icons, 10.0, normal, center, false)?,
            ];
            CAPTION.with(|c| c.set(ManuallyDrop::new((dwrite.clone(), formats[Font::Caption as usize].clone()))).ok());
            Ok(Self { factory, formats })
        }
    }
}

pub struct Canvas {
    pub target: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
}

/// Colours are 0xAARRGGBB.
pub fn color(argb: u32) -> D2D1_COLOR_F {
    let channel = |shift: u32| ((argb >> shift) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: channel(16), g: channel(8), b: channel(0), a: channel(24) }
}

impl Canvas {
    /// Software rendering keeps the GPU driver out of the process.
    pub fn new(fonts: &Fonts, window: HWND, width: u32, height: u32, dpi: f32) -> Result<Self> {
        unsafe {
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            };
            let hwnd = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: window,
                pixelSize: D2D_SIZE_U { width: width.max(1), height: height.max(1) },
                // Frames of a transition repaint only the cells that move.
                presentOptions: D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS,
            };
            let target = fonts.factory.CreateHwndRenderTarget(&properties, &hwnd)?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = target.CreateSolidColorBrush(&color(0), None)?;
            Ok(Self { target, brush })
        }
    }

    fn brush(&self, argb: u32) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color(theme::adapt(argb))) };
        &self.brush
    }

    /// Empties the current clip down to the backdrop.
    pub fn clear(&self) {
        unsafe { self.target.Clear(Some(&color(theme::backdrop()))) };
    }

    pub fn fill(&self, area: Rect, argb: u32) {
        unsafe { self.target.FillRectangle(&area.d2d(), self.brush(argb)) };
    }

    pub fn round(&self, area: Rect, radius: f32, argb: u32) {
        let rounded = D2D1_ROUNDED_RECT { rect: area.d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.target.FillRoundedRectangle(&rounded, self.brush(argb)) };
    }

    pub fn outline(&self, area: Rect, radius: f32, argb: u32) {
        let rounded = D2D1_ROUNDED_RECT { rect: area.d2d(), radiusX: radius, radiusY: radius };
        unsafe { self.target.DrawRoundedRectangle(&rounded, self.brush(argb), 1.0, None) };
    }

    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, argb: u32) {
        unsafe {
            self.target.DrawLine(Vector2 { x: x0, y: y0 }, Vector2 { x: x1, y: y1 }, self.brush(argb), 1.0, None)
        };
    }

    pub fn text(&self, fonts: &Fonts, text: &str, font: Font, area: Rect, argb: u32) {
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.target.DrawText(
                &units,
                &fonts.formats[font as usize],
                &area.d2d(),
                self.brush(argb),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        };
    }

    /// A line graph with the region under it filled.
    pub fn area(&self, fonts: &Fonts, points: &[(f32, f32)], floor: f32, stroke: u32, fill: u32) {
        let [first, .., last] = points else { return };
        let vector = |p: &(f32, f32)| Vector2 { x: p.0, y: p.1 };
        unsafe {
            let Ok(path) = fonts.factory.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(vector(&(first.0, floor)), D2D1_FIGURE_BEGIN_FILLED);
            for p in points {
                sink.AddLine(vector(p));
            }
            sink.AddLine(vector(&(last.0, floor)));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_ok() {
                self.target.FillGeometry(&path, self.brush(fill), None);
            }
        }
        for pair in points.windows(2) {
            self.line(pair[0].0, pair[0].1, pair[1].0, pair[1].1, stroke);
        }
    }

    pub fn image(&self, bitmap: &ID2D1Bitmap, area: Rect) {
        unsafe {
            self.target.DrawBitmap(bitmap, Some(&area.d2d()), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None)
        };
    }

    pub fn clip(&self, area: Rect) {
        unsafe { self.target.PushAxisAlignedClip(&area.d2d(), D2D1_ANTIALIAS_MODE_ALIASED) };
    }

    pub fn unclip(&self) {
        unsafe { self.target.PopAxisAlignedClip() };
    }
}
