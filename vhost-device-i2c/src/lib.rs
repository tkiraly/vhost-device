// VIRTIO I2C Emulation via vhost-user
//
// Copyright 2021 Linaro Ltd. All Rights Reserved.
//          Viresh Kumar <viresh.kumar@linaro.org>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

//! A vhost-user backend for virtio-i2c devices.
//!
//! [`start_backend()`] serves host I2C adapters, as the vhost-device-i2c
//! binary does. To serve other clients, implement [`I2cBus`] and serve it
//! with a [`VhostUserI2cBackend`] of one's own daemon.

mod backend;
mod i2c;
pub mod vhu_i2c;

pub use backend::{start_backend, AdapterIdentifier, Error, I2cConfiguration, Result};
pub use i2c::{I2cBus, I2cReq, TransferError, I2C_M_RD};
pub use vhu_i2c::VhostUserI2cBackend;
