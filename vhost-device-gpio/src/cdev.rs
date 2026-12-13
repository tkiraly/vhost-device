// GPIO backend device on the Linux GPIO character device's v2 uAPI
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

//! Host GPIO lines through `/dev/gpiochipN`'s ioctls (the kernel's
//! `include/uapi/linux/gpio.h`, v2 uAPI, Linux 5.10 and later), without
//! libgpiod: it builds wherever `libc` does, musl included.

use std::{
    fs::File,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{Arc, Mutex},
};

use vmm_sys_util::{eventfd::EventFd, ioctl::ioctl_with_mut_ref, ioctl_ior_nr, ioctl_iowr_nr};

use crate::{
    gpio::{Error, GpioDevice, Result},
    virtio_gpio::*,
};

const GPIO_MAX_NAME_SIZE: usize = 32;
const GPIO_V2_LINES_MAX: usize = 64;
const GPIO_V2_LINE_NUM_ATTRS_MAX: usize = 10;

const GPIO_V2_LINE_FLAG_INPUT: u64 = 1 << 2;
const GPIO_V2_LINE_FLAG_OUTPUT: u64 = 1 << 3;
const GPIO_V2_LINE_FLAG_EDGE_RISING: u64 = 1 << 4;
const GPIO_V2_LINE_FLAG_EDGE_FALLING: u64 = 1 << 5;
const GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES: u32 = 2;

#[repr(C)]
#[derive(Default)]
struct GpiochipInfo {
    name: [u8; GPIO_MAX_NAME_SIZE],
    label: [u8; GPIO_MAX_NAME_SIZE],
    lines: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct GpioV2LineAttribute {
    id: u32,
    padding: u32,
    // A union of flags, values and debounce_period_us; values is the one
    // used here.
    value: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct GpioV2LineConfigAttribute {
    attr: GpioV2LineAttribute,
    mask: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct GpioV2LineConfig {
    flags: u64,
    num_attrs: u32,
    padding: [u32; 5],
    attrs: [GpioV2LineConfigAttribute; GPIO_V2_LINE_NUM_ATTRS_MAX],
}

#[repr(C)]
struct GpioV2LineRequest {
    offsets: [u32; GPIO_V2_LINES_MAX],
    consumer: [u8; GPIO_MAX_NAME_SIZE],
    config: GpioV2LineConfig,
    num_lines: u32,
    event_buffer_size: u32,
    padding: [u32; 5],
    fd: i32,
}

#[repr(C)]
#[derive(Default)]
struct GpioV2LineValues {
    bits: u64,
    mask: u64,
}

#[repr(C)]
#[derive(Default)]
struct GpioV2LineInfo {
    name: [u8; GPIO_MAX_NAME_SIZE],
    consumer: [u8; GPIO_MAX_NAME_SIZE],
    offset: u32,
    num_attrs: u32,
    flags: u64,
    attrs: [GpioV2LineAttribute; GPIO_V2_LINE_NUM_ATTRS_MAX],
    padding: [u32; 4],
}

#[repr(C)]
#[derive(Default)]
struct GpioV2LineEvent {
    timestamp_ns: u64,
    id: u32,
    offset: u32,
    seqno: u32,
    line_seqno: u32,
    padding: [u32; 6],
}

const GPIO_IOC_MAGIC: u32 = 0xB4;
ioctl_ior_nr!(GPIO_GET_CHIPINFO_IOCTL, GPIO_IOC_MAGIC, 0x01, GpiochipInfo);
ioctl_iowr_nr!(
    GPIO_V2_GET_LINEINFO_IOCTL,
    GPIO_IOC_MAGIC,
    0x05,
    GpioV2LineInfo
);
ioctl_iowr_nr!(
    GPIO_V2_GET_LINE_IOCTL,
    GPIO_IOC_MAGIC,
    0x07,
    GpioV2LineRequest
);
ioctl_iowr_nr!(
    GPIO_V2_LINE_SET_CONFIG_IOCTL,
    GPIO_IOC_MAGIC,
    0x0D,
    GpioV2LineConfig
);
ioctl_iowr_nr!(
    GPIO_V2_LINE_GET_VALUES_IOCTL,
    GPIO_IOC_MAGIC,
    0x0E,
    GpioV2LineValues
);
ioctl_iowr_nr!(
    GPIO_V2_LINE_SET_VALUES_IOCTL,
    GPIO_IOC_MAGIC,
    0x0F,
    GpioV2LineValues
);

/// The errno of the last failed call.
fn errno() -> Error {
    Error::CdevFailed(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

/// `ioctl` on `fd`, its errno as the error.
fn ioctl<F: AsRawFd, T>(fd: &F, req: libc::c_ulong, arg: &mut T) -> Result<()> {
    // SAFETY: every request here is defined with the size of T, and the
    // kernel writes no more than that into arg.
    if unsafe { ioctl_with_mut_ref(fd, req, arg) } < 0 {
        Err(errno())
    } else {
        Ok(())
    }
}

/// A NUL-terminated name as a string, without what follows the NUL.
fn c_name(name: &[u8]) -> String {
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..end]).into_owned()
}

/// Line flags and output value of a line's configuration.
fn line_config(flags: u64, value: Option<u32>) -> GpioV2LineConfig {
    let mut config = GpioV2LineConfig {
        flags,
        ..Default::default()
    };
    if let Some(v) = value {
        config.num_attrs = 1;
        config.attrs[0] = GpioV2LineConfigAttribute {
            attr: GpioV2LineAttribute {
                id: GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES,
                padding: 0,
                value: u64::from(v & 1),
            },
            // The request's only line.
            mask: 1,
        };
    }
    config
}

#[derive(Default)]
struct CdevLineState {
    // Shared with a thread waiting in wait_for_interrupt(), which must not
    // see the descriptor closed and reused under it.
    request: Option<Arc<OwnedFd>>,
    flags: u64,
    irq: bool,
}

/// A host gpiochip, each line requested on its own when the guest sets its
/// direction.
pub(crate) struct CdevDevice {
    chip: File,
    ngpio: u16,
    state: Vec<Mutex<CdevLineState>>,
    // Written when a line's interrupt is disabled, so that a thread waiting
    // in wait_for_interrupt() returns at once: the guest may enable it
    // again right away, and Linux warns if the event buffer it queued
    // before has not come back by then (virtio_gpio_irq_prepare()).
    wake: Vec<EventFd>,
}

impl CdevDevice {
    pub(crate) fn open(device: u32) -> Result<Self> {
        let chip = File::open(format!("/dev/gpiochip{device}"))
            .map_err(|e| Error::CdevFailed(e.raw_os_error().unwrap_or(0)))?;
        let mut info = GpiochipInfo::default();
        ioctl(&chip, GPIO_GET_CHIPINFO_IOCTL(), &mut info)?;
        let ngpio = u16::try_from(info.lines).map_err(|_| Error::GpioInvalid(u16::MAX))?;
        let mut state = Vec::new();
        state.resize_with(ngpio.into(), Default::default);
        let wake = (0..ngpio)
            .map(|_| {
                EventFd::new(libc::EFD_NONBLOCK)
                    .map_err(|e| Error::CdevFailed(e.raw_os_error().unwrap_or(0)))
            })
            .collect::<Result<_>>()?;
        Ok(CdevDevice {
            chip,
            ngpio,
            state,
            wake,
        })
    }

    /// Line `gpio`'s interrupt is off: wakes a thread waiting for it.
    fn irq_off(&self, gpio: u16, state: &mut CdevLineState) {
        if state.irq {
            state.irq = false;
            let _ = self.wake[gpio as usize].write(1);
        }
    }

    fn line_info(&self, gpio: u16) -> Result<GpioV2LineInfo> {
        let mut info = GpioV2LineInfo {
            offset: gpio.into(),
            ..Default::default()
        };
        ioctl(&self.chip, GPIO_V2_GET_LINEINFO_IOCTL(), &mut info)?;
        Ok(info)
    }

    /// Requests line `gpio` with `config`, or reconfigures it if requested.
    fn configure(
        &self,
        gpio: u16,
        state: &mut CdevLineState,
        config: GpioV2LineConfig,
    ) -> Result<()> {
        if let Some(fd) = &state.request {
            let mut config = config;
            ioctl(fd.as_ref(), GPIO_V2_LINE_SET_CONFIG_IOCTL(), &mut config)?;
        } else {
            let mut req = GpioV2LineRequest {
                offsets: [0; GPIO_V2_LINES_MAX],
                consumer: [0; GPIO_MAX_NAME_SIZE],
                config,
                num_lines: 1,
                event_buffer_size: 0,
                padding: [0; 5],
                fd: -1,
            };
            req.offsets[0] = gpio.into();
            req.consumer[..8].copy_from_slice(b"vhu-gpio");
            ioctl(&self.chip, GPIO_V2_GET_LINE_IOCTL(), &mut req)?;
            // SAFETY: the kernel gave this new descriptor to us alone.
            state.request = Some(Arc::new(unsafe { OwnedFd::from_raw_fd(req.fd) }));
        }
        state.flags = config.flags;
        Ok(())
    }
}

impl GpioDevice for CdevDevice {
    fn num_gpios(&self) -> Result<u16> {
        Ok(self.ngpio)
    }

    fn gpio_name(&self, gpio: u16) -> Result<String> {
        Ok(c_name(&self.line_info(gpio)?.name))
    }

    fn direction(&self, gpio: u16) -> Result<u8> {
        let flags = self.line_info(gpio)?.flags;
        Ok(if flags & GPIO_V2_LINE_FLAG_OUTPUT != 0 {
            VIRTIO_GPIO_DIRECTION_OUT
        } else if flags & GPIO_V2_LINE_FLAG_INPUT != 0 {
            VIRTIO_GPIO_DIRECTION_IN
        } else {
            VIRTIO_GPIO_DIRECTION_NONE
        })
    }

    fn set_direction(&self, gpio: u16, dir: u8, value: u32) -> Result<()> {
        let mut state = self.state[gpio as usize].lock().unwrap();
        let config = match dir {
            VIRTIO_GPIO_DIRECTION_NONE => {
                self.irq_off(gpio, &mut state);
                state.request = None;
                return Ok(());
            }
            VIRTIO_GPIO_DIRECTION_IN => line_config(GPIO_V2_LINE_FLAG_INPUT, None),
            VIRTIO_GPIO_DIRECTION_OUT => line_config(GPIO_V2_LINE_FLAG_OUTPUT, Some(value)),
            _ => return Err(Error::GpioDirectionInvalid(value)),
        };
        // A new direction ends edge detection.
        self.irq_off(gpio, &mut state);
        self.configure(gpio, &mut state, config)
    }

    fn value(&self, gpio: u16) -> Result<u8> {
        let state = self.state[gpio as usize].lock().unwrap();
        let fd = state.request.as_ref().ok_or(Error::GpioDirectionInvalid(
            VIRTIO_GPIO_DIRECTION_NONE as u32,
        ))?;
        let mut values = GpioV2LineValues { bits: 0, mask: 1 };
        ioctl(fd.as_ref(), GPIO_V2_LINE_GET_VALUES_IOCTL(), &mut values)?;
        Ok((values.bits & 1) as u8)
    }

    fn set_value(&self, gpio: u16, value: u32) -> Result<()> {
        let state = self.state[gpio as usize].lock().unwrap();
        // Direction change can follow value change, don't fail here for
        // invalid direction.
        if let Some(fd) = &state.request {
            let mut values = GpioV2LineValues {
                bits: u64::from(value & 1),
                mask: 1,
            };
            ioctl(fd.as_ref(), GPIO_V2_LINE_SET_VALUES_IOCTL(), &mut values)?;
        }
        Ok(())
    }

    fn set_irq_type(&self, gpio: u16, value: u16) -> Result<()> {
        let mut state = self.state[gpio as usize].lock().unwrap();
        let edges = match value {
            VIRTIO_GPIO_IRQ_TYPE_EDGE_RISING => GPIO_V2_LINE_FLAG_EDGE_RISING,
            VIRTIO_GPIO_IRQ_TYPE_EDGE_FALLING => GPIO_V2_LINE_FLAG_EDGE_FALLING,
            VIRTIO_GPIO_IRQ_TYPE_EDGE_BOTH => {
                GPIO_V2_LINE_FLAG_EDGE_RISING | GPIO_V2_LINE_FLAG_EDGE_FALLING
            }
            VIRTIO_GPIO_IRQ_TYPE_NONE => 0,
            // Only edge IRQs are supported, as by the libgpiod backend.
            _ => return Err(Error::GpioIrqTypeNotSupported(value)),
        };
        let flags = GPIO_V2_LINE_FLAG_INPUT | edges;
        // Edge detection needs an input, requested here if the guest has not
        // set a direction: Linux does not for a chip that can sleep
        // (gpiochip_lock_as_irq()). An output keeps its direction when the
        // interrupt goes off.
        let input = state.request.is_some() && state.flags & GPIO_V2_LINE_FLAG_INPUT != 0;
        if edges != 0 || input {
            self.configure(gpio, &mut state, line_config(flags, None))?;
        }
        if edges == 0 {
            self.irq_off(gpio, &mut state);
        } else {
            state.irq = true;
        }
        Ok(())
    }

    fn wait_for_interrupt(&self, gpio: u16) -> Result<bool> {
        // The state lock is not held while waiting, so that set_irq_type()
        // can disable the interrupt meanwhile; the descriptor is kept open
        // by its Arc until this call is done with it.
        let fd = {
            let state = self.state[gpio as usize].lock().unwrap();
            if !state.irq {
                return Err(Error::GpioIrqNotEnabled);
            }
            state
                .request
                .clone()
                .ok_or(Error::GpioLineRequestNotConfigured)?
        };
        let wake = &self.wake[gpio as usize];
        let mut pfd = [fd.as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: two valid pollfds.
        match unsafe { libc::poll(pfd.as_mut_ptr(), 2, 1000) } {
            0 => return Ok(false),
            n if n < 0 => {
                let e = errno();
                return if e == Error::CdevFailed(libc::EINTR) {
                    Ok(false)
                } else {
                    Err(e)
                };
            }
            _ => {}
        }
        if pfd[1].revents != 0 {
            let _ = wake.read();
        }
        let state = self.state[gpio as usize].lock().unwrap();
        if !state.irq {
            return Err(Error::GpioIrqNotEnabled);
        }
        // Woken only, the interrupt enabled again meanwhile: wait anew (the
        // request's descriptor blocks).
        if pfd[0].revents & libc::POLLIN == 0 {
            return Ok(false);
        }
        let mut event = GpioV2LineEvent::default();
        let size = std::mem::size_of::<GpioV2LineEvent>();
        // SAFETY: event is writable for size bytes; the kernel writes whole
        // events only.
        let n = unsafe {
            libc::read(
                fd.as_raw_fd(),
                (&mut event as *mut GpioV2LineEvent).cast(),
                size,
            )
        };
        if n != size as isize {
            return Err(errno());
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use super::*;

    #[test]
    fn test_uapi_layout() {
        // The sizes in the kernel's include/uapi/linux/gpio.h.
        assert_eq!(size_of::<GpiochipInfo>(), 68);
        assert_eq!(size_of::<GpioV2LineAttribute>(), 16);
        assert_eq!(size_of::<GpioV2LineConfigAttribute>(), 24);
        assert_eq!(size_of::<GpioV2LineConfig>(), 272);
        assert_eq!(size_of::<GpioV2LineRequest>(), 592);
        assert_eq!(size_of::<GpioV2LineValues>(), 16);
        assert_eq!(size_of::<GpioV2LineInfo>(), 256);
        assert_eq!(size_of::<GpioV2LineEvent>(), 48);
    }

    #[test]
    fn test_ioctl_numbers() {
        // As the kernel's _IOR/_IOWR(0xB4, ...) give them.
        assert_eq!(GPIO_GET_CHIPINFO_IOCTL(), 0x8044_b401);
        assert_eq!(GPIO_V2_GET_LINEINFO_IOCTL(), 0xc100_b405);
        assert_eq!(GPIO_V2_GET_LINE_IOCTL(), 0xc250_b407);
        assert_eq!(GPIO_V2_LINE_SET_CONFIG_IOCTL(), 0xc110_b40d);
        assert_eq!(GPIO_V2_LINE_GET_VALUES_IOCTL(), 0xc010_b40e);
        assert_eq!(GPIO_V2_LINE_SET_VALUES_IOCTL(), 0xc010_b40f);
    }

    #[test]
    fn test_line_config() {
        let c = line_config(GPIO_V2_LINE_FLAG_OUTPUT, Some(3));
        assert_eq!(c.flags, GPIO_V2_LINE_FLAG_OUTPUT);
        assert_eq!(c.num_attrs, 1);
        assert_eq!(c.attrs[0].attr.id, GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES);
        assert_eq!(c.attrs[0].attr.value, 1);
        assert_eq!(c.attrs[0].mask, 1);
        assert_eq!(line_config(GPIO_V2_LINE_FLAG_INPUT, None).num_attrs, 0);
    }

    #[test]
    fn test_c_name() {
        let mut name = [0u8; GPIO_MAX_NAME_SIZE];
        name[..5].copy_from_slice(b"GPIO4");
        name[6] = b'x';
        assert_eq!(c_name(&name), "GPIO4");
        assert_eq!(c_name(b"full"), "full");
    }

    #[test]
    fn test_open_missing() {
        assert!(matches!(
            CdevDevice::open(u32::MAX),
            Err(Error::CdevFailed(libc::ENOENT))
        ));
    }
}
