#[cfg(not(target_os = "android"))]
include!("desktop.rs");

#[cfg(target_os = "android")]
mod android_controller;
#[cfg(any(target_os = "android", test))]
mod android_folders;
#[cfg(target_os = "android")]
mod android_inventory;
#[cfg(target_os = "android")]
mod android_jobs;
#[cfg(target_os = "android")]
mod android_platform;
#[cfg(target_os = "android")]
mod treemap;
// Shared with the host so that its logic is tested off the device.
#[cfg(any(target_os = "android", test))]
mod tablet_criteria;
#[cfg(any(target_os = "android", test))]
mod tablet_status;

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: slint::android::AndroidApp) {
    let bridge = android_platform::Bridge::new(&app);
    if let Err(error) = slint::android::init(app) {
        eprintln!("Initialisation Android impossible : {error}");
        return;
    }
    if let Err(error) = android_controller::run(bridge) {
        eprintln!("Bunny and Size : {error}");
    }
}
