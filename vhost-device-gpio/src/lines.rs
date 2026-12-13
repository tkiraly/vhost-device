// A GPIO device limited to some of another device's lines
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

use crate::gpio::{Error, GpioDevice, Result};

/// The lines `lines` of `device`, as lines 0, 1, ... of a device of their
/// own: the guest can reach no other line of the host's chip.
pub(crate) struct Lines<D: GpioDevice> {
    device: D,
    lines: Vec<u16>,
}

impl<D: GpioDevice> Lines<D> {
    /// Refuses a line `device` does not have.
    pub(crate) fn new(device: D, lines: Vec<u16>) -> Result<Self> {
        let n = device.num_gpios()?;
        if let Some(&l) = lines.iter().find(|&&l| l >= n) {
            return Err(Error::GpioInvalid(l));
        }
        Ok(Self { device, lines })
    }

    fn host(&self, gpio: u16) -> Result<u16> {
        self.lines
            .get(usize::from(gpio))
            .copied()
            .ok_or(Error::GpioInvalid(gpio))
    }
}

impl<D: GpioDevice> GpioDevice for Lines<D> {
    fn num_gpios(&self) -> Result<u16> {
        // At most a u16's worth: the device list's lines are u16s, each once.
        Ok(self.lines.len() as u16)
    }

    fn gpio_name(&self, gpio: u16) -> Result<String> {
        self.device.gpio_name(self.host(gpio)?)
    }

    fn direction(&self, gpio: u16) -> Result<u8> {
        self.device.direction(self.host(gpio)?)
    }

    fn set_direction(&self, gpio: u16, dir: u8, value: u32) -> Result<()> {
        self.device.set_direction(self.host(gpio)?, dir, value)
    }

    fn value(&self, gpio: u16) -> Result<u8> {
        self.device.value(self.host(gpio)?)
    }

    fn set_value(&self, gpio: u16, value: u32) -> Result<()> {
        self.device.set_value(self.host(gpio)?, value)
    }

    fn set_irq_type(&self, gpio: u16, value: u16) -> Result<()> {
        self.device.set_irq_type(self.host(gpio)?, value)
    }

    fn wait_for_interrupt(&self, gpio: u16) -> Result<bool> {
        self.device.wait_for_interrupt(self.host(gpio)?)
    }

    fn wait_started(&self, gpio: u16) {
        if let Ok(g) = self.host(gpio) {
            self.device.wait_started(g)
        }
    }

    fn wait_finished(&self, gpio: u16) {
        if let Ok(g) = self.host(gpio) {
            self.device.wait_finished(g)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{mock_gpio::MockGpioDevice, virtio_gpio::*};

    fn mock(n: u16) -> MockGpioDevice {
        let mut d = MockGpioDevice::new(n);
        d.num_gpios_result = Ok(n);
        d
    }

    #[test]
    fn test_lines_map() {
        let lines = Lines::new(mock(8), vec![4, 6]).unwrap();
        assert_eq!(lines.num_gpios().unwrap(), 2);
        assert_eq!(lines.gpio_name(0).unwrap(), "dummy4");
        assert_eq!(lines.gpio_name(1).unwrap(), "dummy6");
        lines
            .set_direction(1, VIRTIO_GPIO_DIRECTION_OUT, 1)
            .unwrap();
        assert_eq!(
            lines.device.direction(6).unwrap(),
            VIRTIO_GPIO_DIRECTION_OUT
        );
        assert_eq!(
            lines.device.direction(4).unwrap(),
            VIRTIO_GPIO_DIRECTION_NONE
        );
    }

    #[test]
    fn test_lines_refused() {
        assert_eq!(
            Lines::new(mock(8), vec![4, 8]).err(),
            Some(Error::GpioInvalid(8))
        );
        let lines = Lines::new(mock(8), vec![4]).unwrap();
        assert_eq!(lines.gpio_name(1).err(), Some(Error::GpioInvalid(1)));
        assert_eq!(
            lines.set_direction(1, VIRTIO_GPIO_DIRECTION_OUT, 1).err(),
            Some(Error::GpioInvalid(1))
        );
    }
}
