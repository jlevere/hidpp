#[cfg(not(target_arch = "wasm32"))]
mod device;

#[cfg(not(target_arch = "wasm32"))]
pub use device::{Device, DeviceError};
pub use hidpp_core::{DeviceConfig, DeviceProfile, config, profile};
