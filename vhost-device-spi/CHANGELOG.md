# Changelog
## Unreleased

### Added

- `--hold-cs`: chip select stays asserted after a request with `cs_change` 0,
  across notifications.

### Changed

### Fixed

- The device's mode is set around a transfer only when it needs another one:
  each set deselected the device.

### Deprecated

## v0.1.0

First release

