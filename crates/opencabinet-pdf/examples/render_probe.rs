// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Times drawing a window's worth of a page: in one pass, row by row on
//! their own, and row by row with the PDF read once.
//! `cargo run --release -p opencabinet-pdf --example render_probe [file.pdf]`

use std::time::Instant;

use opencabinet_pdf::{Document, Point, View, render_clear, render_many};

fn main() {
    let bytes = std::env::args_os().nth(1).map_or_else(
        || opencabinet_pdf::sample::sheets(1, 2592.0, 1728.0, 3000),
        |p| std::fs::read(p).unwrap(),
    );
    let start = Instant::now();
    let document = Document::open(bytes).unwrap();
    println!("open: {:.1} ms", start.elapsed().as_secs_f64() * 1e3);
    let view = |row: u32, rows: u32| View {
        page: 0,
        zoom: 1.0,
        origin: Point::new(512.0, 512.0 + f64::from(row) * 256.0),
        width: 1792,
        height: 256 * rows,
        turn: 0,
    };
    let time = |name: &str, f: &dyn Fn()| {
        f();
        let start = Instant::now();
        for _ in 0..5 {
            f();
        }
        println!(
            "{name}: {:.1} ms",
            start.elapsed().as_secs_f64() * 1e3 / 5.0
        );
    };
    time("one pass, 5 rows", &|| {
        render_clear(&document, view(0, 5)).unwrap();
    });
    time("5 passes, a row each", &|| {
        for row in 0..5 {
            render_clear(&document, view(row, 1)).unwrap();
        }
    });
    time("5 rows, PDF read once", &|| {
        let views: Vec<View> = (0..5).map(|r| view(r, 1)).collect();
        render_many(&document, &views).unwrap();
    });
    let start = Instant::now();
    let snaps = opencabinet_pdf::snaps::Snaps::of(&document, 0).unwrap();
    println!(
        "snaps of the page: {} lines in {:.1} ms",
        snaps.len(),
        start.elapsed().as_secs_f64() * 1e3
    );
    let start = Instant::now();
    for i in 0..100 {
        let at =
            opencabinet_pdf::Point::new(300.0 + f64::from(i) * 7.0, 400.0 + f64::from(i) * 3.0);
        std::hint::black_box(snaps.nearest(at, 8.0));
    }
    println!(
        "nearest snap, as the mouse moves: {:.3} ms",
        start.elapsed().as_secs_f64() * 1e3 / 100.0
    );
    // Finding a word in a set of 30 sheets, as the find box does.
    let set = Document::open(opencabinet_pdf::sample::sheets(30, 2592.0, 1728.0, 3000)).unwrap();
    let start = Instant::now();
    let found: usize = (0..set.pages().len())
        .map(|page| {
            opencabinet_pdf::find::find(&set, page, "A-215")
                .unwrap()
                .len()
        })
        .sum();
    println!(
        "find in 30 sheets: {found} found in {:.1} ms",
        start.elapsed().as_secs_f64() * 1e3
    );
}
