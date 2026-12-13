// VIRTIO GPIO Emulation via vhost-user
//
// Copyright 2022 Linaro Ltd. All Rights Reserved.
//          Viresh Kumar <viresh.kumar@linaro.org>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

use std::{
    num::ParseIntError,
    path::PathBuf,
    sync::{Arc, RwLock},
    thread::{spawn, JoinHandle},
};

use thiserror::Error as ThisError;
use vhost_user_backend::VhostUserDaemon;
use vm_memory::{GuestMemoryAtomic, GuestMemoryMmap};

#[cfg(feature = "cdev")]
use crate::cdev::CdevDevice as PhysDevice;
#[cfg(not(feature = "cdev"))]
use crate::gpio::PhysDevice;
#[cfg(any(test, feature = "mock_gpio"))]
use crate::mock_gpio::MockGpioDevice;
use crate::{
    gpio::{GpioController, GpioDevice},
    lines::Lines,
    vhu_gpio::VhostUserGpioBackend,
};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, ThisError)]
/// Errors related to low level GPIO helpers
pub enum Error {
    #[error("Invalid socket count: {0}")]
    SocketCountInvalid(usize),
    #[error("Socket count ({0}) doesn't match device count {1}")]
    DeviceCountMismatch(usize, usize),
    #[error("Duplicate device detected: {0}")]
    DeviceDuplicate(u32),
    #[error("Duplicate line {1} of device {0}")]
    LineDuplicate(u32, u16),
    #[error("Failed while parsing to integer: {0:?}")]
    ParseFailure(ParseIntError),
    #[error("Could not open gpio device: {0}")]
    CouldNotOpenDevice(crate::gpio::Error),
    #[error("Could not create gpio controller: {0}")]
    CouldNotCreateGpioController(crate::gpio::Error),
    #[error("Could not create gpio backend: {0}")]
    CouldNotCreateBackend(crate::vhu_gpio::Error),
    #[error("Could not create daemon: {0}")]
    CouldNotCreateDaemon(vhost_user_backend::Error),
    #[error("Fatal error: {0}")]
    ServeFailed(vhost_user_backend::Error),
}

#[derive(Debug, Clone, PartialEq)]
enum GpioDeviceType {
    PhysicalDevice {
        id: u32,
        /// Only these lines of the chip, as the guest's lines 0, 1, ...
        lines: Option<Vec<u16>>,
    },
    #[cfg(any(test, feature = "mock_gpio"))]
    SimulatedDevice { num_gpios: u32 },
}

impl GpioDeviceType {
    fn new(cfg: &str) -> Result<Self> {
        match cfg.strip_prefix('s') {
            #[cfg(any(test, feature = "mock_gpio"))]
            Some(num) => {
                let num_gpios = num.parse::<u32>().map_err(Error::ParseFailure)?;
                Ok(GpioDeviceType::SimulatedDevice { num_gpios })
            }
            _ => {
                let (id, lines) = match cfg.split_once('@') {
                    Some((id, lines)) => (id, Some(lines)),
                    None => (cfg, None),
                };
                let id = id.parse::<u32>().map_err(Error::ParseFailure)?;
                let lines = match lines {
                    None => None,
                    Some(l) => {
                        let mut v: Vec<u16> = Vec::new();
                        for line in l.split(',') {
                            let line = line.parse::<u16>().map_err(Error::ParseFailure)?;
                            if v.contains(&line) {
                                return Err(Error::LineDuplicate(id, line));
                            }
                            v.push(line);
                        }
                        Some(v)
                    }
                };
                Ok(GpioDeviceType::PhysicalDevice { id, lines })
            }
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct DeviceConfig {
    inner: Vec<GpioDeviceType>,
}

impl DeviceConfig {
    fn new() -> Self {
        Self { inner: Vec::new() }
    }

    fn contains_device(&self, id: u32) -> bool {
        self.inner
            .iter()
            .any(|d| matches!(d, GpioDeviceType::PhysicalDevice { id: i, .. } if *i == id))
    }

    /// The number of devices.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether there are no devices.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn push(&mut self, device: GpioDeviceType) -> Result<()> {
        match device {
            GpioDeviceType::PhysicalDevice { id, .. } => {
                if self.contains_device(id) {
                    return Err(Error::DeviceDuplicate(id));
                }
            }
            #[cfg(any(test, feature = "mock_gpio"))]
            GpioDeviceType::SimulatedDevice { num_gpios: _ } => {}
        }

        self.inner.push(device);
        Ok(())
    }
}

impl TryFrom<&str> for DeviceConfig {
    type Error = Error;

    fn try_from(list: &str) -> Result<Self> {
        let list: Vec<&str> = list.split(':').collect();
        let mut devices = DeviceConfig::new();

        for info in list.iter() {
            devices.push(GpioDeviceType::new(info)?)?;
        }
        Ok(devices)
    }
}

#[derive(PartialEq, Debug)]
pub struct GpioConfiguration {
    pub socket_path: PathBuf,
    pub socket_count: usize,
    pub devices: DeviceConfig,
}

fn start_device_backend<D: GpioDevice>(device: D, socket: PathBuf) -> Result<()> {
    let controller = GpioController::new(device).map_err(Error::CouldNotCreateGpioController)?;
    let backend = Arc::new(RwLock::new(
        VhostUserGpioBackend::new(controller).map_err(Error::CouldNotCreateBackend)?,
    ));

    let mut daemon = VhostUserDaemon::new(
        String::from("vhost-device-gpio-backend"),
        backend.clone(),
        GuestMemoryAtomic::new(GuestMemoryMmap::new()),
    )
    .map_err(Error::CouldNotCreateDaemon)?;

    daemon.serve(&socket).map_err(Error::ServeFailed)?;

    Ok(())
}

pub fn start_backend(config: GpioConfiguration) -> Result<()> {
    let mut handles = Vec::new();

    for i in 0..config.socket_count {
        let mut socket = config.socket_path.clone();
        socket.as_mut_os_string().push(i.to_string());

        let cfg = config.devices.inner[i].clone();

        let handle: JoinHandle<Result<()>> = spawn(move || loop {
            // A separate thread is spawned for each socket and can
            // connect to a separate guest. These are run in an
            // infinite loop to not require the daemon to be restarted
            // once a guest exits.
            //
            // However if we fail to spawn (due to bad config or
            // other reason) we will bail out of the spawning and
            // propagate the error back to the caller.
            match &cfg {
                GpioDeviceType::PhysicalDevice { id, lines } => {
                    let controller = PhysDevice::open(*id).map_err(Error::CouldNotOpenDevice)?;
                    match lines {
                        None => start_device_backend(controller, socket.clone())?,
                        Some(l) => {
                            let controller = Lines::new(controller, l.clone())
                                .map_err(Error::CouldNotOpenDevice)?;
                            start_device_backend(controller, socket.clone())?
                        }
                    }
                }
                #[cfg(any(test, feature = "mock_gpio"))]
                GpioDeviceType::SimulatedDevice { num_gpios } => {
                    let controller = MockGpioDevice::open(*num_gpios).unwrap(); // cannot fail
                    start_device_backend(controller, socket.clone())?;
                }
            };
        });

        handles.push(handle);
    }

    for handle in handles {
        handle.join().map_err(std::panic::resume_unwind).unwrap()?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use assert_matches::assert_matches;

    use super::*;

    impl DeviceConfig {
        pub(crate) fn new_with(devices: Vec<u32>) -> Self {
            DeviceConfig {
                inner: devices
                    .into_iter()
                    .map(|id| GpioDeviceType::PhysicalDevice { id, lines: None })
                    .collect(),
            }
        }
    }

    fn get_config(path: PathBuf, devices: &str, count: usize) -> Result<GpioConfiguration> {
        Ok(GpioConfiguration {
            socket_path: path,
            socket_count: count,
            devices: DeviceConfig::try_from(devices)?,
        })
    }

    #[test]
    fn test_gpio_device_config() {
        let mut config = DeviceConfig::new();

        config
            .push(GpioDeviceType::PhysicalDevice { id: 5, lines: None })
            .unwrap();
        config
            .push(GpioDeviceType::PhysicalDevice { id: 6, lines: None })
            .unwrap();

        assert_matches!(
            config
                .push(GpioDeviceType::PhysicalDevice { id: 5, lines: None })
                .unwrap_err(),
            Error::DeviceDuplicate(5)
        );
    }

    #[test]
    fn test_gpio_parse_failure() {
        let socket_name = PathBuf::from("vgpio.sock");

        // Invalid device number
        let config = get_config(socket_name.clone(), "1:4d:5", 3);
        assert_matches!(
            config.unwrap_err(),
            Error::ParseFailure(e) if e == "4d".parse::<u32>().unwrap_err()
        );

        // Duplicate client address: 4
        let config = get_config(socket_name.clone(), "1:4:5:6:4", 5);
        assert_matches!(config.unwrap_err(), Error::DeviceDuplicate(4));

        // Parse mixed device and simulated
        let config = get_config(socket_name, "1:s4", 2);
        assert_matches!(config, Ok(_));
    }

    #[test]
    fn test_gpio_parse_successful() {
        let socket_name = PathBuf::from("vgpio.sock");

        // Match expected and actual configuration
        let config = get_config(socket_name.clone(), "1:4:32:21:5", 5).unwrap();

        let expected_devices = DeviceConfig::new_with(vec![1, 4, 32, 21, 5]);
        let expected_config = GpioConfiguration {
            socket_count: 5,
            socket_path: socket_name,
            devices: expected_devices,
        };

        assert_eq!(config, expected_config);
    }

    #[test]
    fn test_gpio_parse_lines() {
        let devices = DeviceConfig::try_from("0@4,17:1").unwrap();
        assert_eq!(
            devices.inner,
            vec![
                GpioDeviceType::PhysicalDevice {
                    id: 0,
                    lines: Some(vec![4, 17])
                },
                GpioDeviceType::PhysicalDevice { id: 1, lines: None },
            ]
        );
        assert_matches!(
            DeviceConfig::try_from("0@4,4").unwrap_err(),
            Error::LineDuplicate(0, 4)
        );
        assert_matches!(
            DeviceConfig::try_from("0@4:0@5").unwrap_err(),
            Error::DeviceDuplicate(0)
        );
        assert_matches!(
            DeviceConfig::try_from("0@").unwrap_err(),
            Error::ParseFailure(_)
        );
        assert_matches!(
            DeviceConfig::try_from("0@4,x").unwrap_err(),
            Error::ParseFailure(_)
        );
    }

    #[test]
    fn test_gpio_fail_listener_mock() {
        let socket_name = PathBuf::from("~/path/not/present/gpio");
        let config = get_config(socket_name, "s1:s4:s3:s5", 4);

        assert_matches!(
            start_backend(config.unwrap()).unwrap_err(),
            Error::ServeFailed(_)
        );
    }
}
