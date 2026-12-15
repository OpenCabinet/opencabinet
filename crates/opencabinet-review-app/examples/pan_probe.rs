// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Measures how long moving around a drawing takes, without a screen:
//! `cargo run --release -p opencabinet-review-app --example pan_probe`.
//! It opens the drawing given, or a dense 36" × 24" sheet, adds markups
//! (`OC_MARKUPS`, 60) and times dragging the page, turning the wheel,
//! zooming and drawing a markup over the others, frame by frame,
//! painting the window each time. `OC_PAGE` says
//! how big the page's part of the window is: `1400x800x1.25` is 1400 by
//! 800 logical pixels on a screen at 125 %. `OC_ZOOM` says how many
//! notches to zoom in first (6).

use std::rc::Rc;
use std::time::Instant;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize};

struct Offscreen {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

#[expect(clippy::too_many_lines, reason = "one measurement, step by step")]
fn main() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen {
        window: window.clone(),
    }))
    .expect("a platform was already set");
    let dir = std::env::temp_dir().join(format!("oc-pan-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // A drawing given on the command line, or a dense sample sheet.
    let pdf = std::env::args_os().nth(1).map_or_else(
        || {
            let pdf = dir.join("dense.pdf");
            std::fs::write(
                &pdf,
                opencabinet_pdf::sample::sheets(
                    3,
                    2592.0,
                    1728.0,
                    std::env::var("OC_LINES")
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(3000),
                ),
            )
            .unwrap();
            pdf
        },
        std::path::PathBuf::from,
    );
    opencabinet_review_app::probe::measure();
    let review = opencabinet_review_app::create_apart(&[pdf]).unwrap();
    review.show().unwrap();
    // The page's part of the window, in logical pixels, and the screen's
    // scale: `OC_PAGE=1400x800x1.25`, or a small screen.
    let page: Vec<f32> = std::env::var("OC_PAGE")
        .unwrap_or_else(|_| "820x420x1".into())
        .split('x')
        .filter_map(|v| v.parse().ok())
        .collect();
    let [w, h, scale] = page[..] else {
        panic!("OC_PAGE is width x height x scale");
    };
    window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "pixels"
    )]
    let (pw, ph) = (((w + 540.0) * scale) as u32, ((h + 340.0) * scale) as u32);
    window.set_size(PhysicalSize::new(pw, ph));
    review.invoke_resized(w, h);
    review.invoke_fit();
    // Some markups, as a real review has.
    for n in 0..std::env::var("OC_MARKUPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60)
    {
        let x = 100.0 + f32::from(u8::try_from(n % 10).unwrap()) * 60.0;
        let y = 100.0 + f32::from(u8::try_from(n / 10).unwrap()) * 40.0;
        review.invoke_choose_tool(3);
        review.invoke_pressed(x, y, 0);
        review.invoke_dragged(x + 30.0, y + 20.0);
        review.invoke_released(x + 30.0, y + 20.0);
    }
    review.invoke_choose_tool(0);
    // Close enough to read the drawing, as when reviewing it; `OC_ZOOM`
    // notches, 6, or 0 to see the whole sheet and every markup on it.
    let notches: u32 = std::env::var("OC_ZOOM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6);
    for _ in 0..notches {
        review.invoke_zoom_in();
    }
    let mut screen = vec![
        slint::platform::software_renderer::PremultipliedRgbaColor::default();
        (pw * ph) as usize
    ];
    // One frame: what the window does between frames (pieces drawn apart
    // come in), the step, and painting; how long each took.
    let mut frame = |step: &mut dyn FnMut()| {
        let start = Instant::now();
        slint::platform::update_timers_and_animations();
        step();
        let work = start.elapsed();
        let painted = Instant::now();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut screen, pw as usize);
        });
        let paint = painted.elapsed();
        // The screen shows about 60 frames a second.
        std::thread::sleep(std::time::Duration::from_millis(16).saturating_sub(start.elapsed()));
        (work, paint)
    };
    let mut time = |name: &str, frames: u32, step: &mut dyn FnMut(u32)| {
        let (renders, pixels) = opencabinet_review_app::probe::drawn();
        let (mut working, mut painting, mut worst) = (0.0, 0.0, 0.0_f64);
        let (mut sharp, mut empty) = (0, 0.0);
        for i in 0..frames {
            let (work, paint) = frame(&mut || step(i));
            let (work, paint) = (work.as_secs_f64() * 1e3, paint.as_secs_f64() * 1e3);
            working += work;
            painting += paint;
            worst = worst.max(work + paint);
            sharp += u32::from(opencabinet_review_app::probe::sharp());
            empty += opencabinet_review_app::probe::empty();
        }
        // Then the hand stops: how long until the page is sharp.
        let rest = Instant::now();
        while !opencabinet_review_app::probe::sharp() && rest.elapsed().as_secs() < 10 {
            frame(&mut || {});
        }
        let settle = rest.elapsed().as_secs_f64() * 1e3;
        let (after, drawn) = opencabinet_review_app::probe::drawn();
        let n = f64::from(frames);
        println!(
            "{name}: work {:.1} ms + paint {:.1} ms a frame, slowest {worst:.1} ms; \
             sharp {:.0} % of frames, {:.1} % not drawn yet, sharp {settle:.0} ms after stopping; \
             drawn {} times, {:.1} Mpx",
            working / n,
            painting / n,
            f64::from(sharp) * 100.0 / n,
            empty * 100.0 / n,
            after - renders,
            drawn - pixels,
        );
    };
    time("drag the page", 40, &mut |i| {
        if i == 0 {
            review.invoke_pressed(1200.0, 300.0, 2);
        }
        // Fast, as when throwing the page across.
        let x = 1200.0 - f32::from(u16::try_from(i).unwrap()) * 25.0;
        review.invoke_dragged(x, 300.0);
    });
    review.invoke_released(500.0, 300.0);
    time("scroll with the wheel", 40, &mut |_| {
        review.invoke_wheel(0.0, -30.0, false, 400.0, 200.0);
    });
    // Zooming in, notch by notch, then back out to where it was.
    time("zoom in, 12 notches", 12, &mut |_| {
        review.invoke_wheel(0.0, 60.0, true, 400.0, 200.0);
    });
    time("zoom back out, 12 notches", 12, &mut |_| {
        review.invoke_wheel(0.0, -60.0, true, 400.0, 200.0);
    });
    time("zoom in and out", 20, &mut |i| {
        let dy = if i % 2 == 0 { 60.0 } else { -60.0 };
        review.invoke_wheel(0.0, dy, true, 400.0, 200.0);
    });
    // Drawing a markup over the others: each step of the mouse changes
    // the markup being drawn and what the window shows of it.
    review.invoke_choose_tool(3);
    time("draw a box", 30, &mut |i| {
        let x = 300.0 + f32::from(u16::try_from(i).unwrap()) * 8.0;
        if i == 0 {
            review.invoke_pressed(300.0, 150.0, 0);
        }
        review.invoke_dragged(x, 150.0 + x / 4.0);
    });
    review.invoke_released(540.0, 285.0);
    review.invoke_choose_tool(0);
    // Turning to the next page and back: the window should answer at
    // once, even while the page is drawn.
    time("turn the page", 4, &mut |i| {
        if i % 2 == 0 {
            review.invoke_next_page();
        } else {
            review.invoke_previous_page();
        }
    });
    std::fs::remove_dir_all(&dir).ok();
}
