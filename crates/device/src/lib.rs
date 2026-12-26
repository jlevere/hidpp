#[cfg(not(target_arch = "wasm32"))]
mod device;
#[cfg(not(target_arch = "wasm32"))]
mod discovery;

#[cfg(not(target_arch = "wasm32"))]
pub use device::{Device, DeviceError};
#[cfg(not(target_arch = "wasm32"))]
pub use discovery::Endpoint;
pub use hidpp_core::{DeviceConfig, DeviceProfile, config, profile};
