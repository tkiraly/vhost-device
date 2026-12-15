// VIRTIO SPI Emulation via vhost-user
//
// Copyright (c) 2024 Qualcomm Innovation Center, Inc. All rights reserved.
//          Haixu Cui <quic_haixcui@quicinc.com>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

pub mod linux_spi;
pub mod spi;
pub mod vhu_spi;
pub mod virtio_spi;

use std::{
    any::Any,
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, RwLock},
    thread,
};

use spi::{PhysDevice, SpiController, SpiDevice};
use thiserror::Error as ThisError;
use vhost_user_backend::VhostUserDaemon;
use vhu_spi::VhostUserSpiBackend;
use vm_memory::{GuestMemoryAtomic, GuestMemoryMmap};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, ThisError)]
/// Errors related to low level spi helpers
pub enum Error {
    #[error("SPI device file doesn't exists or can't be accessed")]
    AccessDeviceFailure(spi::Error),
    #[error("Could not create backend: {0}")]
    CouldNotCreateBackend(vhu_spi::Error),
    #[error("Could not create daemon: {0}")]
    CouldNotCreateDaemon(vhost_user_backend::Error),
    #[error("Fatal error: {0}")]
    ServeFailed(vhost_user_backend::Error),
    #[error("Thread `{0}` panicked")]
    ThreadPanic(String, Box<dyn Any + Send>),
}

#[derive(PartialEq, Debug)]
pub struct SpiConfiguration {
    pub socket_path: PathBuf,
    pub socket_count: usize,
    pub device: PathBuf,
    /// Keep chip select asserted after a request whose cs_change is 0,
    /// until the next request (`SpiController::set_hold_cs`).
    pub hold_cs: bool,
}

impl SpiConfiguration {
    pub fn generate_socket_paths(&self) -> Vec<PathBuf> {
        let socket_file_name = self
            .socket_path
            .file_name()
            .expect("socket_path has no filename.");
        let socket_file_parent = self
            .socket_path
            .parent()
            .expect("socket_path has no parent directory.");

        let make_socket_path = |i: usize| -> PathBuf {
            let mut file_name = socket_file_name.to_os_string();
            file_name.push(std::ffi::OsStr::new(&i.to_string()));
            socket_file_parent.join(&file_name)
        };
        (0..self.socket_count).map(make_socket_path).collect()
    }
}

fn start_backend_server<D: 'static + SpiDevice + Send + Sync>(
    socket: PathBuf,
    device: PathBuf,
    hold_cs: bool,
) -> Result<()> {
    loop {
        let spi_dev = D::open(&device).map_err(Error::AccessDeviceFailure)?;
        let mut spi_ctrl = SpiController::<D>::new(spi_dev).map_err(Error::AccessDeviceFailure)?;
        spi_ctrl.set_hold_cs(hold_cs);
        let spi_ctrl = Arc::new(spi_ctrl);

        let backend = Arc::new(RwLock::new(
            VhostUserSpiBackend::new(spi_ctrl.clone()).map_err(Error::CouldNotCreateBackend)?,
        ));

        let mut daemon = VhostUserDaemon::new(
            String::from("vhost-device-spi-backend"),
            backend.clone(),
            GuestMemoryAtomic::new(GuestMemoryMmap::new()),
        )
        .map_err(Error::CouldNotCreateDaemon)?;

        daemon.serve(&socket).map_err(Error::ServeFailed)?;
    }
}

fn start_device_backend<D: 'static + SpiDevice + Send + Sync>(
    config: SpiConfiguration,
) -> Result<()> {
    let mut handles = HashMap::new();

    let (senders, receiver) = std::sync::mpsc::channel();

    for (thread_id, socket) in config.generate_socket_paths().into_iter().enumerate() {
        let name = format!("vhu-vsock-spi-{thread_id:?}");

        let sender = senders.clone();

        let device_ref = config.device.clone();
        let hold_cs = config.hold_cs;

        let handle = thread::Builder::new()
            .name(name.clone())
            .spawn(move || {
                let result = std::panic::catch_unwind(move || {
                    start_backend_server::<D>(socket, device_ref, hold_cs)
                });

                sender.send(thread_id).unwrap();

                result.map_err(|e| Error::ThreadPanic(name, e))?
            })
            .unwrap();

        handles.insert(thread_id, handle);
    }

    while !handles.is_empty() {
        let thread_id = receiver.recv().unwrap();
        handles
            .remove(&thread_id)
            .unwrap()
            .join()
            .map_err(std::panic::resume_unwind)
            .unwrap()?;
    }

    Ok(())
}

/// Serves the host's SPI device of `config` to its sockets.
pub fn start_backend(config: SpiConfiguration) -> Result<()> {
    start_device_backend::<PhysDevice>(config)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use assert_matches::assert_matches;

    use super::*;
    use crate::spi::tests::DummyDevice;

    fn config(path: &str, device: &str, count: usize) -> SpiConfiguration {
        SpiConfiguration {
            socket_path: PathBuf::from(path),
            socket_count: count,
            device: PathBuf::from(device),
            hold_cs: false,
        }
    }

    #[test]
    fn test_parse_successful() {
        let config = config("vspi.sock", "/dev/spidev0.0", 3);

        assert_eq!(
            config.generate_socket_paths(),
            vec![
                Path::new("vspi.sock0").to_path_buf(),
                Path::new("vspi.sock1").to_path_buf(),
                Path::new("vspi.sock2").to_path_buf(),
            ]
        );
    }

    #[test]
    fn test_fail_listener() {
        // This will fail the listeners and thread will panic.
        let config = config("~/path/not/present/spi", "spidev0.0", 1);

        assert_matches!(
            start_device_backend::<DummyDevice>(config).unwrap_err(),
            Error::ServeFailed(_)
        );
    }
}
