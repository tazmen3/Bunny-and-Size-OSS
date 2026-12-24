//! Desktop pointer preference and the Windows digitizer capability probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum InputMode {
    #[default]
    Automatic,
    Mouse,
    Touch,
}

impl InputMode {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Mouse,
            2 => Self::Touch,
            _ => Self::Automatic,
        }
    }

    pub fn decode(value: &str) -> Self {
        match value {
            "mouse" | "false" => Self::Mouse,
            "touch" | "true" => Self::Touch,
            _ => Self::Automatic,
        }
    }

    pub fn effective(self, detected: bool) -> bool {
        match self {
            Self::Automatic => detected,
            Self::Mouse => false,
            Self::Touch => true,
        }
    }
}

#[cfg(windows)]
fn ready_for_touch(flags: u32, contacts: i32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        NID_EXTERNAL_TOUCH, NID_INTEGRATED_TOUCH, NID_READY,
    };
    flags & NID_READY != 0
        && flags & (NID_INTEGRATED_TOUCH | NID_EXTERNAL_TOUCH) != 0
        && contacts > 0
}

#[cfg(windows)]
pub(crate) fn detected() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_DIGITIZER, SM_MAXIMUMTOUCHES,
    };
    // Neither metric takes pointers or requires a window or a device handle.
    unsafe {
        ready_for_touch(
            GetSystemMetrics(SM_DIGITIZER) as u32,
            GetSystemMetrics(SM_MAXIMUMTOUCHES),
        )
    }
}

#[cfg(not(windows))]
pub(crate) fn detected() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display_preferences::Preferences;

    #[test]
    fn input_mode_migrates_overrides_and_round_trips() {
        for (setting, expected) in [
            ("", InputMode::Automatic),
            ("touch_mode=auto", InputMode::Automatic),
            ("touch_mode=invalid", InputMode::Automatic),
            ("touch_mode=true", InputMode::Touch),
            ("touch_mode=false", InputMode::Mouse),
            ("touch_mode=mouse", InputMode::Mouse),
            ("touch_mode=touch", InputMode::Touch),
        ] {
            let config = format!("{}\n{setting}\n", Preferences::default().encode());
            let prefs = Preferences::decode(&config).unwrap();
            assert_eq!(prefs.input_mode, expected);
            assert_eq!(
                Preferences::decode(&prefs.encode()).unwrap().input_mode,
                expected
            );
        }
        for detected in [true, false] {
            assert_eq!(InputMode::Automatic.effective(detected), detected);
            assert!(!InputMode::Mouse.effective(detected));
            assert!(InputMode::Touch.effective(detected));
        }
    }

    #[cfg(windows)]
    #[test]
    fn input_mode_requires_a_ready_touch_digitizer() {
        use windows::Win32::UI::WindowsAndMessaging::{
            NID_EXTERNAL_PEN, NID_EXTERNAL_TOUCH, NID_INTEGRATED_TOUCH, NID_READY,
        };
        for flag in [NID_EXTERNAL_TOUCH, NID_INTEGRATED_TOUCH] {
            assert!(ready_for_touch(NID_READY | flag, 1));
            assert!(!ready_for_touch(flag, 1));
            assert!(!ready_for_touch(NID_READY | flag, 0));
        }
        assert!(!ready_for_touch(NID_READY | NID_EXTERNAL_PEN, 1));
        assert!(!ready_for_touch(0, 0));
    }
}
