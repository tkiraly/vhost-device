// VIRTIO GPIO Emulation via vhost-user
//
// Copyright 2022 Linaro Ltd. All Rights Reserved.
//          Viresh Kumar <viresh.kumar@linaro.org>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

//! A vhost-user backend for virtio-gpio devices.
//!
//! [`start_backend()`] serves host gpiochips, as the vhost-device-gpio
//! binary does, with the `phys` feature (on by default; it needs
//! libgpiod). To serve other lines, implement [`GpioDevice`] and serve it
//! with [`start_device_backend()`], or with a [`VhostUserGpioBackend`] of
//! one's own daemon.

mod backend;
pub mod gpio;
#[cfg(any(test, feature = "mock_gpio"))]
mod mock_gpio;
pub mod vhu_gpio;
pub mod virtio_gpio;

pub use backend::{start_backend, start_device_backend, Error, GpioConfiguration, Result};
pub use gpio::{GpioController, GpioDevice};
pub use vhu_gpio::VhostUserGpioBackend;
