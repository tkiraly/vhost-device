// VIRTIO I2C Emulation via vhost-user
//
// Copyright 2021 Linaro Ltd. All Rights Reserved.
//          Viresh Kumar <viresh.kumar@linaro.org>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

use std::{path::PathBuf, process::exit};

use clap::Parser;
use log::error;
use vhost_device_i2c::{start_backend, I2cConfiguration};

#[derive(Parser, Debug)]
#[clap(author, version, about, long_about = None)]
struct I2cArgs {
    /// Location of vhost-user Unix domain socket. This is suffixed by
    /// 0,1,2..socket_count-1.
    #[clap(short, long, value_name = "SOCKET")]
    socket_path: PathBuf,

    /// Number of guests (sockets) to connect to.
    #[clap(short = 'c', long, default_value_t = 1)]
    socket_count: usize,

    /// List of I2C bus and clients in format
    /// `<bus-name>:<client_addr>[:<client_addr>][,<bus-name>:<client_addr>[:
    /// <client_addr>]]`.
    #[clap(short = 'l', long)]
    device_list: String,
}

fn main() {
    env_logger::init();

    let args = I2cArgs::parse();
    let result = I2cConfiguration::new(args.socket_path, args.socket_count, &args.device_list)
        .and_then(start_backend);
    if let Err(e) = result {
        error!("{e}");
        exit(1);
    }
}
