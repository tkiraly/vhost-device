# Changelog
## Unreleased

### Added

- vhost-device-gpio: The `phys` feature, on by default, serves host gpiochips;
  without it the library builds without libgpiod

- vhost-device-gpio: Let other crates serve their own lines through the public
  `GpioDevice` trait, `GpioController` and `VhostUserGpioBackend`

### Changed

- vhost-device-gpio: Split into a library crate and a binary crate

### Fixed

- [[#981]](https://github.com/rust-vmm/vhost-device/issues/981) vhost-device-gpio: Return 1 for active lines in `GET_VALUE`

### Deprecated

## v0.1.0

First release

