// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sheets closer to what CAD programs write, all made here from scratch:
//! compressed content, an embedded TrueType font (the bundled Noto Sans),
//! dashed lines, door-swing arcs, filled hatches, a picture in the title
//! block, and a scanned sheet stored as a JPEG. Measured the same way as
//! the plain sheet set.

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Arc;
use std::time::Instant;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::{Pixmap, RenderContext, Resources};
use hayro::{RenderCache, RenderSettings, render};

use crate::{SCREEN, SHEET, TILE, assemble, ms, scale, tile};

const FONT: &str = "../../assets/fonts/noto-sans/NotoSans-Regular.ttf";

pub fn run(pages: usize, segments: usize) {
    let started = Instant::now();
    let bytes = cad_set(pages, segments);
    std::fs::write("out/cad.pdf", &bytes).unwrap();
    println!(
        "\nCAD-like set: {pages} sheets, compressed, embedded font, picture, {:.1} MB, written in {}",
        bytes.len() as f64 / 1e6,
        ms(started.elapsed())
    );
    measure("cad", bytes);

    for dpi in [200, 300] {
        let started = Instant::now();
        let bytes = scan(dpi);
        std::fs::write(format!("out/scan-{dpi}.pdf"), &bytes).unwrap();
        println!(
            "\nscanned sheet, gray JPEG at {dpi} dpi: {:.1} MB, written in {}",
            bytes.len() as f64 / 1e6,
            ms(started.elapsed())
        );
        measure(&format!("scan-{dpi}"), bytes);
    }
}

fn measure(name: &str, bytes: Vec<u8>) {
    let started = Instant::now();
    let pdf = Pdf::new(Arc::new(bytes)).expect("hayro opens it");
    println!("open: {}", ms(started.elapsed()));
    let settings = InterpreterSettings::default();
    let cache = RenderCache::new();
    let page = &pdf.pages()[0];
    let fit = (SCREEN.0 / SHEET.0).min(SCREEN.1 / SHEET.1) as f32;
    for label in ["fit to screen, first", "fit to screen, again"] {
        let started = Instant::now();
        let pixmap = render(
            page,
            &cache,
            &settings,
            &RenderSettings::default(),
            &scale(fit),
        );
        println!("{label}: {}", ms(started.elapsed()));
        std::fs::write(format!("out/{name}-fit.png"), pixmap.into_png().unwrap()).unwrap();
    }
    let zoom = 4.0;
    let mut times = Vec::new();
    let mut ctx = RenderContext::new(TILE, TILE);
    let mut pixmap = Pixmap::new(TILE, TILE);
    let mut resources = Resources::default();
    for row in 0..3 {
        for column in 0..3 {
            // Around the title block's picture, lower right.
            let origin = (
                1950.0 * zoom + f64::from(column) * f64::from(TILE),
                (SHEET.1 - 400.0) * zoom + f64::from(row) * f64::from(TILE),
            );
            let started = Instant::now();
            tile(
                page,
                &cache,
                &settings,
                (&mut ctx, &mut pixmap, &mut resources),
                origin,
                zoom,
            );
            times.push(started.elapsed());
        }
    }
    std::fs::write(
        format!("out/{name}-tile.png"),
        pixmap.clone().into_png().unwrap(),
    )
    .unwrap();
    times.sort();
    println!(
        "tile {TILE}×{TILE} at 400 %: median {}, slowest {}",
        ms(times[times.len() / 2]),
        ms(times[times.len() - 1])
    );
    // The middle at 400 %, to look at the lines and the text.
    tile(
        page,
        &cache,
        &settings,
        (&mut ctx, &mut pixmap, &mut resources),
        (SHEET.0 * zoom / 2.0, SHEET.1 * zoom / 2.0),
        zoom,
    );
    std::fs::write(format!("out/{name}-middle.png"), pixmap.into_png().unwrap()).unwrap();
    let started = Instant::now();
    render(
        page,
        &cache,
        &settings,
        &RenderSettings::default(),
        &scale(150.0 / 72.0),
    );
    println!("full sheet at 150 dpi: {}", ms(started.elapsed()));
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut object = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    object.extend_from_slice(data);
    object.extend_from_slice(b"\nendstream");
    object
}

/// A sheet set the way CAD programs tend to write one.
fn cad_set(pages: usize, segments: usize) -> Vec<u8> {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let font = std::fs::read(FONT).expect("the bundled Noto Sans");
    // A 1200 × 800 picture: a gradient with grain, like a rendering.
    let (w, h) = (1200usize, 800usize);
    let mut picture = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let grain = (next() * 24.0) as u8;
            picture.push((x * 200 / w) as u8 + grain);
            picture.push((y * 180 / h) as u8 + grain);
            picture.push(120 + grain);
        }
    }

    // 1 catalog, 2 page tree, 3 font, 4 descriptor, 5 font file,
    // 6 picture; then a page and its content each.
    let first = 7;
    let mut objects: Vec<Vec<u8>> = Vec::new();
    let kids: String = (0..pages)
        .map(|i| format!("{} 0 R ", first + 2 * i))
        .collect();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>").into_bytes());
    let widths = " 560".repeat(95);
    objects.push(
        format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /NotoSans-Regular \
             /FirstChar 32 /LastChar 126 /Widths [{widths}] \
             /Encoding /WinAnsiEncoding /FontDescriptor 4 0 R >>"
        )
        .into_bytes(),
    );
    objects.push(
        b"<< /Type /FontDescriptor /FontName /NotoSans-Regular /Flags 32 \
          /FontBBox [-621 -389 2800 1067] /ItalicAngle 0 /Ascent 1069 \
          /Descent -293 /CapHeight 714 /StemV 80 /FontFile2 5 0 R >>"
            .to_vec(),
    );
    objects.push(stream(
        &format!("/Filter /FlateDecode /Length1 {}", font.len()),
        &deflate(&font),
    ));
    objects.push(stream(
        &format!(
            "/Type /XObject /Subtype /Image /Width {w} /Height {h} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode"
        ),
        &deflate(&picture),
    ));
    for i in 0..pages {
        let mut content = String::from("0 0 0 RG 0.4 w 1 J\n2 w 36 36 2520 1656 re S 0.4 w\n");
        // Walls, a tenth of them dashed (hidden lines).
        for n in 0..segments {
            let (x, y) = (72.0 + next() * 2448.0, 72.0 + next() * 1584.0);
            let length = 6.0 + next() * 90.0;
            let (dx, dy) = if next() < 0.5 {
                (length, 0.0)
            } else {
                (0.0, length)
            };
            if n % 10 == 0 {
                let _ = writeln!(
                    content,
                    "[6 3] 0 d {x:.2} {y:.2} m {:.2} {:.2} l S [] 0 d",
                    x + dx,
                    y + dy
                );
            } else {
                let _ = writeln!(content, "{x:.2} {y:.2} m {:.2} {:.2} l S", x + dx, y + dy);
            }
        }
        // Door swings: quarter circles of 24" to 36" at 1/4" = 1'-0".
        for _ in 0..500 {
            let (x, y) = (72.0 + next() * 2400.0, 72.0 + next() * 1560.0);
            let r = 18.0 + next() * 9.0;
            let k = r * 0.5523;
            let _ = writeln!(
                content,
                "{:.2} {y:.2} m {:.2} {:.2} {:.2} {:.2} {x:.2} {:.2} c S",
                x + r,
                x + r,
                y + k,
                x + k,
                y + r,
                y + r
            );
        }
        // Hatched areas: a gray fill with 45° lines clipped to it.
        for _ in 0..150 {
            let (x, y) = (72.0 + next() * 2300.0, 72.0 + next() * 1500.0);
            let (bw, bh) = (20.0 + next() * 80.0, 20.0 + next() * 80.0);
            let _ = writeln!(content, "q 0.85 g {x:.2} {y:.2} {bw:.2} {bh:.2} re f");
            let _ = writeln!(content, "{x:.2} {y:.2} {bw:.2} {bh:.2} re W n 0.2 w");
            let mut t = -bh;
            while t < bw {
                let _ = writeln!(
                    content,
                    "{:.2} {y:.2} m {:.2} {:.2} l S",
                    x + t,
                    x + t + bh,
                    y + bh
                );
                t += 4.0;
            }
            content.push_str("Q\n");
        }
        // Labels and dimensions in the embedded font.
        content.push_str("BT /F1 7 Tf\n");
        for n in 0..400 {
            let (x, y) = (72.0 + next() * 2400.0, 72.0 + next() * 1560.0);
            let _ = writeln!(
                content,
                "1 0 0 1 {x:.2} {y:.2} Tm (W{n} 34-1/2\" A-{}) Tj",
                201 + i
            );
        }
        content.push_str("ET\n");
        // The title block's picture, 6" × 4", lower right.
        content.push_str("q 432 0 0 288 2088 60 cm /Im1 Do Q\n");
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] \
                 /Resources << /Font << /F1 3 0 R >> /XObject << /Im1 6 0 R >> >> \
                 /Contents {} 0 R >>",
                SHEET.0,
                SHEET.1,
                first + 1 + 2 * i
            )
            .into_bytes(),
        );
        objects.push(stream("/Filter /FlateDecode", &deflate(content.as_bytes())));
    }
    assemble(&objects)
}

/// One 36" × 24" sheet scanned in gray at `dpi`: paper with grain, lines
/// drawn into the picture, stored as a JPEG.
fn scan(dpi: usize) -> Vec<u8> {
    let mut seed = 0x1234_5678_9abc_def1_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let (w, h) = (36 * dpi, 24 * dpi);
    let mut gray: Vec<u8> = (0..w * h).map(|_| 232 + (next() * 16.0) as u8).collect();
    let thick = dpi / 100;
    for _ in 0..6000 {
        let (x, y) = (
            (next() * (w - 400) as f64) as usize,
            (next() * (h - 400) as f64) as usize,
        );
        let length = (next() * dpi as f64 * 1.3) as usize + 10;
        let horizontal = next() < 0.5;
        for t in 0..length {
            for d in 0..thick {
                let (px, py) = if horizontal {
                    (x + t, y + d)
                } else {
                    (x + d, y + t)
                };
                gray[py * w + px] = 30 + (next() * 30.0) as u8;
            }
        }
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 75)
        .encode(&gray, w as u16, h as u16, jpeg_encoder::ColorType::Luma)
        .unwrap();
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] \
             /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>",
            SHEET.0, SHEET.1
        )
        .into_bytes(),
        stream(
            "",
            format!("q {} 0 0 {} 0 0 cm /Im0 Do Q", SHEET.0, SHEET.1).as_bytes(),
        ),
        stream(
            &format!(
                "/Type /XObject /Subtype /Image /Width {w} /Height {h} \
                 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /DCTDecode"
            ),
            &jpeg,
        ),
    ];
    assemble(&objects)
}
