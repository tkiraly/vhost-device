# Changelog
## Unreleased

### Added

- Let other crates serve their own lines through the public
  `GpioDevice` trait, `GpioController` and `VhostUserGpioBackend`

- `GpioDevice::wait_started()` and `wait_finished()` tell a
  device when a thread waits for an interrupt on one of its lines

- The `phys` feature, on by default, serves host gpiochips through
  libgpiod; without it the library builds without libgpiod

- The `cdev` feature serves host gpiochips through the kernel's GPIO
  character device directly, without libgpiod, so the binary also
  builds for musl targets

- A device in the device list may be limited to some of its lines,
  `<device>@<line>[,<line>...]`, which the guest gets as lines 0, 1, ...

### Changed

- Split into a library crate and a binary crate

### Fixed

- [[#981]](https://github.com/rust-vmm/vhost-device/issues/981) vhost-device-gpio: Return 1 for active lines in `GET_VALUE`

- Refuse line names that contain NUL, which would split the names
  the guest reads
- Refuse a `GET_CONFIG` range past the configuration space, which
  read past it in the backend's memory
- Refuse requests and interrupt buffers for a line number the device
  doesn't have, which panicked the backend
- Return a descriptor chain that can't be served with an error and
  serve the rest, instead of stopping the queue for good
- Never write a response past the guest's buffer, refuse a buffer
  without room for the status, and count only the bytes written in
  the used length
- Accept `IRQ_TYPE` with the type a line already has, which Linux
  sends for lines that are already disabled
- Offer queues of up to 1024 entries, as QEMU on arm64 sets them

### Deprecated

## v0.1.0

First release

