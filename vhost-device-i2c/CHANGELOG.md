# Changelog
## Unreleased

### Added

- Let other crates serve their own clients through the public
  `I2cBus` trait and `VhostUserI2cBackend`

### Changed

- Split into a library crate and a binary crate

### Fixed

- Check every request's address against the device list, not only the
  first one's: a guest could reach any address on a host adapter by
  putting a listed one first

### Deprecated

## v0.1.0

First release

