# Changelog
## Unreleased

### Added

- Let other crates serve their own clients through the public
  `I2cBus` trait and `VhostUserI2cBackend`

### Changed

- Split into a library crate and a binary crate

### Fixed

- Transfer each group of requests that `VIRTIO_I2C_FLAGS_FAIL_NEXT`
  marks on its own, not all the requests of one notification together
- Count only the status byte in the used length of a write request
- Return a descriptor chain that can't be served with an error, with
  the rest of its group, and serve the other groups, instead of
  stopping the queue for good
- Refuse a buffer longer than 65535 bytes, the longest I2C message,
  instead of allocating as much as the guest asks for
- Check every request's address against the device list, not only the
  first one's: a guest could reach any address on a host adapter by
  putting a listed one first

### Deprecated

## v0.1.0

First release

