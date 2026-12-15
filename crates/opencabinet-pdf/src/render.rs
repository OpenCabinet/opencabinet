// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Drawing part of a page with hayro.

use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{InterpreterSettings, RenderContent};
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{Dict, Name, Stream};
use hayro::kurbo::{Affine, Rect};
use hayro::vello_cpu::color::AlphaColor;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};

use crate::{Document, Error, Point};

/// The gray around a page.
const DESK: [u8; 4] = [0x80, 0x80, 0x80, 0xff];

/// The largest side of a bitmap hayro draws into.
const MAX_SIDE: u32 = u16::MAX as u32;

/// Which part of a page to draw, and how large.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// The page, from 0.
    pub page: usize,
    /// Pixels per point: 1.0 shows the page at 72 dpi.
    pub zoom: f64,
    /// Where the bitmap's top left corner falls, in page space pixels: the
    /// page's own top left corner, times `zoom`, is at (0, 0).
    pub origin: Point,
    /// The bitmap's width, in pixels.
    pub width: u32,
    /// The bitmap's height, in pixels.
    pub height: u32,
    /// Quarter turns clockwise the page is seen turned, without changing
    /// the file (see [`crate::Page::turned`]).
    pub turn: u8,
}

/// An image: rows of RGBA pixels, 4 bytes each, top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width × height × 4` bytes.
    pub pixels: Vec<u8>,
}

impl Bitmap {
    /// The pixel at `x`, `y`, as RGBA.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[at],
            self.pixels[at + 1],
            self.pixels[at + 2],
            self.pixels[at + 3],
        ]
    }
}

/// Draws `view` of `document`: the page white, its content and its
/// annotations on it, and gray around it.
///
/// # Errors
/// When the page does not exist, the view is empty or too large, or the
/// document can no longer be read.
pub fn render(document: &Document, view: View) -> Result<Bitmap, Error> {
    render_many(document, &[view])?.pop().ok_or(Error::Invalid)
}

/// Draws several views of `document` at once, such as the tiles of a
/// window: the PDF is read and its fonts prepared once for all of them.
///
/// # Errors
/// As [`render`], for any of them.
pub fn render_many(document: &Document, views: &[View]) -> Result<Vec<Bitmap>, Error> {
    render_many_on(document, views, DESK)
}

/// As [`render`], with nothing around the page: the pixels outside it
/// are left clear, so that pieces of a page laid on the window show the
/// window's own color there.
///
/// # Errors
/// As [`render`].
pub fn render_clear(document: &Document, view: View) -> Result<Bitmap, Error> {
    render_many_on(document, &[view], [0, 0, 0, 0])?
        .pop()
        .ok_or(Error::Invalid)
}

fn render_many_on(
    document: &Document,
    views: &[View],
    desk: [u8; 4],
) -> Result<Vec<Bitmap>, Error> {
    with_renderer(document, |renderer| {
        views
            .iter()
            .map(|&view| renderer.draw(view, desk))
            .collect()
    })?
}

/// Draws views of one document, one after another, keeping what it
/// learned of the PDF between them: the file read, its fonts prepared and
/// the outlines of the letters drawn. Made by [`with_renderer`].
pub struct Renderer<'a> {
    document: &'a Document,
    pages: &'a hayro::hayro_syntax::page::Pages<'a>,
    cache: RenderCache<'a>,
}

impl Renderer<'_> {
    /// The document it draws.
    #[must_use]
    pub fn document(&self) -> &Document {
        self.document
    }

    /// As [`render`], keeping what was learned for the next view.
    ///
    /// # Errors
    /// As [`render`].
    pub fn render(&mut self, view: View) -> Result<Bitmap, Error> {
        self.draw(view, DESK)
    }

    /// As [`render_clear`], keeping what was learned for the next view.
    ///
    /// # Errors
    /// As [`render`].
    pub fn render_clear(&mut self, view: View) -> Result<Bitmap, Error> {
        self.draw(view, [0, 0, 0, 0])
    }

    fn draw(&self, view: View, desk: [u8; 4]) -> Result<Bitmap, Error> {
        draw(self.document, self.pages, &self.cache, view, desk)
    }
}

/// Runs `f` with a [`Renderer`] of `document`, for drawing several views
/// as they are wanted, such as the pieces of a page while it is looked
/// at, without reading the PDF again for each.
///
/// # Errors
/// When the document can no longer be read.
pub fn with_renderer<R>(
    document: &Document,
    f: impl FnOnce(&mut Renderer<'_>) -> R,
) -> Result<R, Error> {
    let pdf = Pdf::new(document.shared_bytes()).map_err(|_| Error::Invalid)?;
    let mut renderer = Renderer {
        document,
        pages: pdf.pages(),
        cache: RenderCache::new(),
    };
    Ok(f(&mut renderer))
}

/// Whether `page` of `document` shows pictures, as a scanned sheet does.
/// Drawing a picture means decoding all of it each time, however little
/// of it is drawn, so such a page is best drawn in few, larger passes.
#[must_use]
pub fn shows_pictures(document: &Document, page: usize) -> bool {
    let Ok(pdf) = Pdf::new(document.shared_bytes()) else {
        return false;
    };
    pdf.pages()
        .get(page)
        .is_some_and(|p| has_pictures(&p.resources().x_objects, 0))
}

/// Whether `x_objects`, or the forms among them, hold pictures.
fn has_pictures(x_objects: &Dict<'_>, depth: u8) -> bool {
    // Forms inside forms: a few levels are enough, and a loop ends.
    if depth > 4 {
        return false;
    }
    x_objects.keys().any(|name| {
        let Some(stream) = x_objects.get::<Stream<'_>>(name.as_ref()) else {
            return false;
        };
        let dict = stream.dict();
        match dict.get::<Name<'_>>(b"Subtype").as_deref() {
            Some(b"Image") => true,
            Some(b"Form") => dict
                .get::<Dict<'_>>(b"Resources")
                .and_then(|r| r.get::<Dict<'_>>(b"XObject"))
                .is_some_and(|inner| has_pictures(&inner, depth + 1)),
            _ => false,
        }
    })
}

fn draw<'a>(
    document: &Document,
    pages: &'a hayro::hayro_syntax::page::Pages<'a>,
    cache: &RenderCache<'a>,
    view: View,
    desk: [u8; 4],
) -> Result<Bitmap, Error> {
    if view.width == 0
        || view.height == 0
        || view.width > MAX_SIDE
        || view.height > MAX_SIDE
        || !(view.zoom.is_finite() && view.zoom > 0.0)
    {
        return Err(Error::Invalid);
    }
    let unturned = *document.pages().get(view.page).ok_or(Error::Invalid)?;
    let page_size = unturned.turned(view.turn);
    // From the page as the PDF shows it to the page as seen.
    let turn = unturned.to_pdf().then(page_size.to_page).0;
    let page = pages.get(view.page).ok_or(Error::Invalid)?;
    // Checked above: both sides fit in u16.
    let (width, height) = (
        u16::try_from(view.width).map_err(|_| Error::Invalid)?,
        u16::try_from(view.height).map_err(|_| Error::Invalid)?,
    );
    let mut ctx = RenderContext::new(width, height);
    let place = Affine::translate((-view.origin.x, -view.origin.y)) * Affine::scale(view.zoom);
    ctx.set_transform(place);
    ctx.set_paint(AlphaColor::from_rgba8(0xff, 0xff, 0xff, 0xff));
    ctx.fill_rect(&Rect::new(0.0, 0.0, page_size.width, page_size.height));
    let settings = InterpreterSettings {
        render_content: RenderContent::all(),
        ..InterpreterSettings::default()
    };
    render_into(
        page,
        cache,
        &settings,
        &RenderSettings::default(),
        &mut ctx,
        place * Affine::new(turn) * page.initial_transform(true).to_kurbo(),
    );
    ctx.flush();
    let mut pixmap = Pixmap::new(width, height);
    let [r, g, b, a] = desk;
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(AlphaColor::from_rgba8(r, g, b, a)),
            ..Default::default()
        },
    );
    // As drawn, premultiplied, without going through every pixel.
    let pixels = pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied);
    Ok(Bitmap {
        width: view.width,
        height: view.height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanned() -> Document {
        Document::open(crate::sample::scanned(100.0, 100.0)).unwrap()
    }

    fn view(page: usize, y: f64) -> View {
        View {
            page,
            zoom: 1.0,
            origin: Point::new(0.0, y),
            width: 64,
            height: 32,
            turn: 0,
        }
    }

    #[test]
    fn pictures_are_found_even_inside_forms() {
        assert!(shows_pictures(&scanned(), 0));
        let drawn = Document::open(crate::sample::sheets(2, 400.0, 300.0, 10)).unwrap();
        assert!(!shows_pictures(&drawn, 0));
        assert!(!shows_pictures(&drawn, 7), "a page that is not there");
    }

    #[test]
    fn a_renderer_kept_draws_as_drawing_each_view_alone() {
        let document = Document::open(crate::sample::sheets(2, 400.0, 300.0, 40)).unwrap();
        let views = [view(0, 0.0), view(0, 32.0), view(1, 0.0)];
        let kept = with_renderer(&document, |renderer| {
            assert!(renderer.document().is_same(&document));
            views.map(|v| renderer.render_clear(v).unwrap())
        })
        .unwrap();
        for (v, bitmap) in views.iter().zip(kept) {
            assert_eq!(bitmap, render_clear(&document, *v).unwrap());
        }
        let copy = Document::open(document.bytes().to_vec()).unwrap();
        assert!(!copy.is_same(&document), "the same bytes, opened again");
    }
}
