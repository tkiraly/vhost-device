// VIRTIO GPIO Emulation via vhost-user
//
// Copyright 2022 Linaro Ltd. All Rights Reserved.
//          Viresh Kumar <viresh.kumar@linaro.org>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

#[cfg(target_env = "gnu")]
mod cli {
    use std::{path::PathBuf, process::exit};

    use clap::Parser;
    use env_logger::Env;
    use log::error;
    use vhost_device_gpio::{start_backend, GpioConfiguration};

    const GPIO_AFTER_HELP: &str = "Each device number here will be used to access the corresponding \
                                   /dev/gpiochipX or simulate a GPIO device with N pins (when feature \
                                   enabled). Example, \"-c 4 -l 3:s4:6:s1\"\n";

    #[derive(Parser, Debug)]
    #[clap(author, version, about, long_about = None, after_help = GPIO_AFTER_HELP)]
    struct GpioArgs {
        /// Location of vhost-user Unix domain socket. This is suffixed by
        /// 0,1,2..socket_count-1.
        #[clap(short, long)]
        socket_path: PathBuf,

        /// Number of guests (sockets) to connect to.
        #[clap(short = 'c', long, default_value_t = 1)]
        socket_count: usize,

        /// List of GPIO devices, one for each guest, in the format
        /// `[s]<N1>[:[s]<N2>]`.
        #[clap(short = 'l', long)]
        device_list: String,
    }

    pub(crate) fn gpio_init() {
        let env = Env::default().filter_or("RUST_LOG", "info");
        env_logger::init_from_env(env);

        let args = GpioArgs::parse();
        let result = GpioConfiguration::new(args.socket_path, args.socket_count, &args.device_list)
            .and_then(start_backend);
        if let Err(e) = result {
            error!("Fatal error starting backend: {e}");
            exit(1);
        }
    }
}

#[cfg(target_env = "gnu")]
fn main() {
    cli::gpio_init()
}

// Rust vmm container (https://github.com/rust-vmm/rust-vmm-container) doesn't
// have tools to do a musl build at the moment, and adding that support is
// tricky as well to the container. Skip musl builds until the time pre-built
// libgpiod library is available for musl.
#[cfg(target_env = "musl")]
fn main() {}
