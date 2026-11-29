# Changelog
## Unreleased

### Added

- vhost-device-i2c: Let other crates serve their own clients through the public
  `I2cBus` trait and `VhostUserI2cBackend`

### Changed

- vhost-device-i2c: Split into a library crate and a binary crate

### Fixed

- vhost-device-i2c: Report the messages of a transfer that completed before a
  failed one as successful

### Deprecated

## v0.1.0

First release

