// VIRTIO SPI Emulation via vhost-user
//
// Copyright (c) 2024 Qualcomm Innovation Center, Inc. All rights reserved.
//          Haixu Cui <quic_haixcui@quicinc.com>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

use std::{num::NonZeroUsize, path::PathBuf, process::exit};

use clap::Parser;
use log::error;
use vhost_device_spi::{start_backend, SpiConfiguration};

#[derive(Parser, Debug)]
#[clap(author, version, about, long_about = None)]
struct SpiArgs {
    /// Location of vhost-user Unix domain socket. This is suffixed by
    /// 0,1,2..socket_count-1.
    #[clap(short, long)]
    socket_path: PathBuf,

    /// Number of guests (sockets) to connect to.
    #[clap(short = 'c', long, default_value_t = NonZeroUsize::new(1).unwrap())]
    socket_count: NonZeroUsize,

    /// SPI device full path
    #[clap(short = 'l', long)]
    device: PathBuf,

    /// Keep chip select asserted after a request whose cs_change is 0, until
    /// the next request, as the virtio spec says, rather than ending the
    /// host's message with each batch of requests. For a guest driver that
    /// sets cs_change on the last transfer of each message.
    #[clap(long)]
    hold_cs: bool,
}

impl From<SpiArgs> for SpiConfiguration {
    fn from(args: SpiArgs) -> Self {
        SpiConfiguration {
            socket_path: args.socket_path,
            socket_count: args.socket_count.get(),
            device: args.device,
            hold_cs: args.hold_cs,
        }
    }
}

fn main() {
    env_logger::init();

    if let Err(e) = start_backend(SpiArgs::parse().into()) {
        error!("{e}");
        exit(1);
    }
}
