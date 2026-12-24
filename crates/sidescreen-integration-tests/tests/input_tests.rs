//! Input coordinate mapping integration tests.
use sidescreen_input::*;

#[test]
fn center_maps_correctly() {
    assert_eq!(normalized_to_pixels(0.5, 0.5, 100, 200).unwrap(), PixelPoint { x: 50, y: 100 });
}

#[test]
fn clamps_over_1() {
    assert_eq!(normalized_to_pixels(2.0, -1.0, 10, 20).unwrap(), PixelPoint { x: 9, y: 0 });
}

#[test]
fn zero_width_errors() {
    assert_eq!(normalized_to_pixels(0.5, 0.5, 0, 100), Err(InputError::InvalidViewport));
}

#[test]
fn zero_height_errors() {
    assert_eq!(normalized_to_pixels(0.5, 0.5, 100, 0), Err(InputError::InvalidViewport));
}

#[test]
fn fit_viewport_landscape_into_square() {
    let (ox, oy, rw, rh) = fit_viewport(1920, 1080, 1000, 1000).unwrap();
    assert_eq!(rw, 1000);
    assert_eq!(rh, 563);
    assert_eq!(ox, 0);
    assert_eq!(oy, 218); // (1000 - 563) / 2, rounded down
}

#[test]
fn fit_viewport_same_ratio() {
    assert_eq!(fit_viewport(1920, 1080, 1920, 1080).unwrap(), (0, 0, 1920, 1080));
}

#[test]
fn fit_viewport_portrait_stream() {
    let (ox, oy, rw, rh) = fit_viewport(1080, 1920, 1920, 1080).unwrap();
    assert_eq!(rh, 1080);
    assert!(rw < 1920);
    assert!(ox > 0);
    assert_eq!(oy, 0);
}

#[test]
fn fit_viewport_zero_stream_errors() {
    assert_eq!(fit_viewport(0, 1080, 1920, 1080), Err(InputError::InvalidDisplay));
    assert_eq!(fit_viewport(1920, 0, 1920, 1080), Err(InputError::InvalidDisplay));
}

#[test]
fn fit_viewport_zero_display_errors() {
    assert_eq!(fit_viewport(1920, 1080, 0, 1080), Err(InputError::InvalidViewport));
}

#[test]
fn touch_center_of_video_area() {
    let (mx, my) = touch_to_mac_normalized(0.5, 0.5, 1920, 1080, 1000, 1000).unwrap();
    assert!((mx - 0.5).abs() < 0.01, "x center expected ~0.5, got {mx}");
    assert!((my - 0.5).abs() < 0.02, "y center expected ~0.5, got {my}");
}

#[test]
fn touch_outside_clamped_to_border() {
    let (_, my) = touch_to_mac_normalized(0.5, 0.0, 1920, 1080, 1000, 1000).unwrap();
    assert!((0.0..=1.0).contains(&my), "y should be clamped, got {my}");
}

#[test]
fn touch_corner_maps_to_corner() {
    let (mx, _my) = touch_to_mac_normalized(0.0, 0.5, 1920, 1080, 1920, 1080).unwrap();
    assert!((mx - 0.0).abs() < 0.01, "left edge expected ~0.0, got {mx}");
    let (mx2, _) = touch_to_mac_normalized(1.0, 0.5, 1920, 1080, 1920, 1080).unwrap();
    assert!((mx2 - 1.0).abs() < 0.01, "right edge expected ~1.0, got {mx2}");
}
