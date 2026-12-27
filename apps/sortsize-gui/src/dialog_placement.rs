//! Opens the secondary windows on the screen of the main one (#210). Without
//! this, the desktop puts each of them on the primary screen.
use slint::{ComponentHandle, PhysicalPosition, PlatformError, Window};

/// Offset from the main window, so that its title bar stays visible.
const STEP: f32 = 32.0;

fn beside(owner: PhysicalPosition, scale: f32) -> PhysicalPosition {
    let step = if scale.is_finite() && scale > 0.0 {
        (STEP * scale).round() as i32
    } else {
        STEP as i32
    };
    PhysicalPosition::new(owner.x.saturating_add(step), owner.y.saturating_add(step))
}

/// Shows `dialog` beside `owner`. A dialog that is already open stays where the
/// user put it. Wayland ignores positions and keeps its own placement.
pub(crate) fn show_near<T: ComponentHandle + 'static>(
    dialog: &T,
    owner: &Window,
) -> Result<(), PlatformError> {
    let window = dialog.window();
    // A minimized window reports a position outside every screen.
    let place = !window.is_visible() && owner.is_visible() && !owner.is_minimized();
    if place {
        window.set_position(beside(owner.position(), owner.scale_factor()));
    }
    dialog.show()?;
    #[cfg(windows)]
    if place {
        // The scale of the target screen reaches Slint through the event loop.
        let weak = dialog.as_weak();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let Some(dialog) = weak.upgrade() {
                crate::window_placement::fit_to_work_area(dialog.window(), (460.0, 400.0));
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_opens_beside_its_owner_on_any_screen() {
        let at = |x, y, scale| {
            let p = beside(PhysicalPosition::new(x, y), scale);
            (p.x, p.y)
        };
        assert_eq!(at(200, 100, 1.0), (232, 132));
        assert_eq!(at(-2300, 100, 1.25), (-2260, 140));
        assert_eq!(at(-8, -8, f32::NAN), (24, 24));
        assert_eq!(at(i32::MAX, 0, 1.0), (i32::MAX, 32));
    }
}
