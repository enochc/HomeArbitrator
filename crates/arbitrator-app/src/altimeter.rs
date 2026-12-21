//! Measuring how high a flight of stairs is, with a phone's barometer: start
//! at one end, walk the stairs, stand still a while, finish. The app saves the
//! difference as the floor's height, which room presence uses to count floors.
//!
//! Only the Android shell has a barometer (`FloorMeter.kt`). Elsewhere
//! [available] is false and the rest do nothing, so the UI just offers to
//! type the height in. Another platform with a barometer plugs in here.

/// Whether this device can measure.
pub fn available() -> bool {
    imp::available()
}

/// Start measuring. False when there is no barometer.
pub fn start() -> bool {
    imp::start()
}

/// Metres climbed so far (negative going down); `None` while the starting
/// height is still being read.
pub fn climb() -> Option<f32> {
    imp::climb()
}

/// Stop and return the metres from the start to the last few seconds, or
/// `None` when there was too little to tell.
pub fn finish() -> Option<f32> {
    imp::finish()
}

/// Stop without a result.
pub fn cancel() {
    imp::cancel()
}

#[cfg(target_os = "android")]
mod imp {
    use crate::android;

    pub fn available() -> bool {
        android::floor_meter_available()
    }
    pub fn start() -> bool {
        android::floor_meter_start()
    }
    pub fn climb() -> Option<f32> {
        android::floor_meter_climb()
    }
    pub fn finish() -> Option<f32> {
        android::floor_meter_finish()
    }
    pub fn cancel() {
        android::floor_meter_cancel()
    }
}

#[cfg(not(target_os = "android"))]
mod imp {
    pub fn available() -> bool {
        false
    }
    pub fn start() -> bool {
        false
    }
    pub fn climb() -> Option<f32> {
        None
    }
    pub fn finish() -> Option<f32> {
        None
    }
    pub fn cancel() {}
}
