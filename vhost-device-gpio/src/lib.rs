// VIRTIO GPIO Emulation via vhost-user
//
// Copyright 2022 Linaro Ltd. All Rights Reserved.
//          Viresh Kumar <viresh.kumar@linaro.org>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

#[cfg(target_env = "gnu")]
mod backend;
#[cfg(target_env = "gnu")]
pub mod gpio;
#[cfg(all(target_env = "gnu", any(test, feature = "mock_gpio")))]
mod mock_gpio;
#[cfg(target_env = "gnu")]
pub mod vhu_gpio;
#[cfg(target_env = "gnu")]
pub mod virtio_gpio;

#[cfg(target_env = "gnu")]
pub use backend::{start_backend, Error, GpioConfiguration, Result};
#[cfg(target_env = "gnu")]
pub use gpio::{GpioController, GpioDevice};
#[cfg(target_env = "gnu")]
pub use vhu_gpio::VhostUserGpioBackend;
