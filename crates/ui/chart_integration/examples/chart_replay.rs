//! Run with a desktop GPU using
//! `cargo run --release -p aeris_chart_integration --example chart_replay --all-features --locked`.
//! Readback is outside the timed loop.
use aeris_chart_integration::AerisChartView;
use aeris_design_system::AerisTheme;
use gpui::{AppContext, HeadlessAppContext, MouseMoveEvent, PlatformInput, point, px, size};
use std::sync::Arc;
use web_time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = HeadlessAppContext::with_platform(
        gpui_platform::current_text_system(),
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let handle = app.open_window(size(px(960.), px(540.)), |_, cx| {
        cx.new(|_| AerisChartView::new())
    })?;
    for theme in [AerisTheme::dark(), AerisTheme::light()] {
        handle.update(&mut app, |view, _, cx| {
            view.set_theme(&theme);
            view.freeze_clock(1_780_000_000);
            cx.notify();
        })?;
        for (scale, width, height) in [
            (1., 960, 540),
            (1.25, 1200, 675),
            (1.5, 1440, 810),
            (2., 1920, 1080),
        ] {
            verify_frame(&mut app, handle, theme.mode, scale, (width, height))?;
        }
    }
    Ok(())
}

fn verify_frame(
    app: &mut HeadlessAppContext,
    handle: gpui::WindowHandle<AerisChartView>,
    mode: impl std::fmt::Debug,
    scale: f32,
    (width, height): (u32, u32),
) -> Result<(), Box<dyn std::error::Error>> {
    let draw = |app: &mut HeadlessAppContext| {
        app.update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))
    };
    app.simulate_window_scale_factor_change(handle.into(), scale);
    draw(app)?;
    app.update_window(handle.into(), |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(80.), px(200.)),
                ..Default::default()
            }),
            cx,
        );
    })?;
    draw(app)?;
    let first = app.capture_screenshot(handle.into())?;
    assert_eq!(first.dimensions(), (width, height));
    assert!(first.pixels().any(|p| p != first.get_pixel(0, 0)));
    draw(app)?;
    let second = app.capture_screenshot(handle.into())?;
    let stable = handle
        .update(app, |chart, _, _| chart.last_frame_metrics())?
        .ok_or("missing stable frame")?;
    assert!(
        stable.geometry_replays > 0,
        "unchanged geometry was rebuilt"
    );
    assert_eq!(stable.geometry_paints, 0);
    println!(
        "stable paints={} replays={}",
        stable.geometry_paints, stable.geometry_replays
    );
    if first != second {
        let changed = first
            .enumerate_pixels()
            .filter(|(x, y, p)| second.get_pixel(*x, *y) != *p);
        let bounds = changed.fold((width, height, 0, 0, 0), |(l, t, r, b, n), (x, y, _)| {
            (l.min(x), t.min(y), r.max(x), b.max(y), n + 1)
        });
        panic!("unchanged chart pixels diverged at {scale}: {bounds:?}");
    }
    measure_hover(app, handle, mode, scale)?;
    assert!(
        first != app.capture_screenshot(handle.into())?,
        "hover did not change chart pixels"
    );
    Ok(())
}

fn measure_hover(
    app: &mut HeadlessAppContext,
    handle: gpui::WindowHandle<AerisChartView>,
    mode: impl std::fmt::Debug,
    scale: f32,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut samples = Vec::with_capacity(128);
    let mut replays = 0;
    let mut paints = 0;
    for step in 0..128_u16 {
        let start = Instant::now();
        app.update_window(handle.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(100. + 4. * f32::from(step)), px(200.)),
                    ..Default::default()
                }),
                cx,
            );
        })?;
        // GPUI test mode draws dirty windows while flushing the event. A second
        // draw here would measure a stationary replay instead of the hover.
        samples.push(start.elapsed().as_micros());
        let metrics = handle
            .update(app, |chart, _, _| chart.last_frame_metrics())?
            .ok_or("missing chart frame")?;
        assert_eq!(
            metrics.glyph_paint_failures
                + metrics.image_paint_failures
                + metrics.image_release_failures,
            0
        );
        replays += metrics.geometry_replays;
        paints += metrics.geometry_paints;
    }
    samples.sort_unstable();
    println!(
        "{:?} {scale}x hover CPU us p50={} p95={} p99={} paints={paints} replays={replays}",
        mode, samples[63], samples[121], samples[126]
    );
    Ok(())
}
