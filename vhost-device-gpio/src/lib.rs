// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

#[cfg(any(feature = "cdev", all(feature = "phys", target_env = "gnu")))]
mod backend;
#[cfg(feature = "cdev")]
mod cdev;
pub mod gpio;
#[cfg(any(test, any(feature = "cdev", all(feature = "phys", target_env = "gnu"))))]
mod lines;
// Outside tests, only start_backend() serves the mock device.
#[cfg(any(
    test,
    all(
        feature = "mock_gpio",
        any(feature = "cdev", all(feature = "phys", target_env = "gnu"))
    )
))]
mod mock_gpio;
pub mod vhu_gpio;
pub mod virtio_gpio;

#[cfg(any(feature = "cdev", all(feature = "phys", target_env = "gnu")))]
pub use backend::{start_backend, DeviceConfig, Error, GpioConfiguration, Result};
