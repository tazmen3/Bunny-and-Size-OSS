#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(not(target_os = "android"))]
fn main() -> Result<(), slint::PlatformError> {
    sortsize_slint_spike::run()
}

#[cfg(target_os = "android")]
fn main() {}
