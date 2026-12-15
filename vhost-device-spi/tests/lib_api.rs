// The library as another crate uses it: a controller of its own behind the
// backend.
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

use std::sync::{Arc, Mutex, RwLock};

use vhost_device_spi::{
    spi::{SpiBus, SpiTransReq, TransferError},
    vhu_spi::{VhostUserSpiBackend, VirtioSpiConfig},
    virtio_spi::ConfigMode,
};
use vhost_user_backend::{VhostUserBackendMut, VhostUserDaemon};
use vm_memory::{GuestMemoryAtomic, GuestMemoryMmap};

/// Answers each byte with its complement, and counts the requests.
struct Complement {
    config: VirtioSpiConfig,
    requests: Mutex<usize>,
}

impl SpiBus for Complement {
    fn config(&self) -> &VirtioSpiConfig {
        &self.config
    }

    fn transfer(&self, reqs: &mut [SpiTransReq]) -> Result<(), TransferError> {
        for req in reqs.iter_mut() {
            if req.cs_id != 0 {
                return Err(TransferError);
            }
            for (rx, tx) in req.rx_buf.iter_mut().zip(&req.tx_buf) {
                *rx = !*tx;
            }
        }
        *self.requests.lock().unwrap() += reqs.len();
        Ok(())
    }
}

#[test]
fn serves_a_bus_of_its_user() {
    let bus = Arc::new(Complement {
        config: VirtioSpiConfig {
            cs_max_number: 1,
            cs_change_supported: 1,
            mode_func_supported: (ConfigMode::CPHA_0 | ConfigMode::CPOL_0).bits().into(),
            max_freq_hz: 10_000_000.into(),
            ..VirtioSpiConfig::default()
        },
        requests: Mutex::new(0),
    });

    let mut reqs = [SpiTransReq {
        tx_buf: vec![0x8f, 0x00],
        rx_buf: vec![0; 2],
        trans_len: 2,
        speed_hz: 1_000_000,
        mode: 0,
        delay_usecs: 0,
        bits_per_word: 8,
        cs_change: 0,
        tx_nbits: 1,
        rx_nbits: 1,
        word_delay_usecs: 0,
        cs_id: 0,
    }];
    bus.transfer(&mut reqs).unwrap();
    assert_eq!(reqs[0].rx_buf, [0x70, 0xff]);
    assert_eq!(*bus.requests.lock().unwrap(), 1);

    let backend = VhostUserSpiBackend::new(bus.clone()).unwrap();
    assert_eq!(backend.get_config(0, 1), [1]);
    let backend = Arc::new(RwLock::new(backend));
    VhostUserDaemon::new(
        String::from("lib-api-test"),
        backend,
        GuestMemoryAtomic::new(GuestMemoryMmap::new()),
    )
    .unwrap();
}
