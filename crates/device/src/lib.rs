pub mod config;
#[cfg(not(target_arch = "wasm32"))]
mod device;
pub mod profile;

pub use config::DeviceConfig;
#[cfg(not(target_arch = "wasm32"))]
pub use device::{Device, DeviceError};
pub use profile::DeviceProfile;
