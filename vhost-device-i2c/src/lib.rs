// VIRTIO I2C Emulation via vhost-user
//
// Copyright 2021 Linaro Ltd. All Rights Reserved.
//          Viresh Kumar <viresh.kumar@linaro.org>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

mod backend;
mod i2c;
mod vhu_i2c;

pub use backend::{start_backend, AdapterIdentifier, Error, I2cConfiguration, Result};
