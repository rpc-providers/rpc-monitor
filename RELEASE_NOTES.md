# RPC Monitor v1.3.0

This release adds optional node-version compliance monitoring and automated
configuration checks for endpoint contributions.

## Highlights

- **Version compliance:** the optional `rpc-version-check` companion compares
  observed node versions with stable upstream binary releases. It reports
  Current, Update available, Overdue or Unknown using a 72-hour upgrade window.
  Polkadot SDK and Encointer releases are handled separately; newer releases
  do not extend an existing upgrade deadline.
- **Configuration checks:** GitHub Actions runs offline configuration validation
  and Rust tests on pull requests and pushes. The new `validate-config` command
  checks configuration without DNS/RPC calls or metric writes.
- **Advisory connectivity:** new or changed endpoint entries receive a bounded
  DNS, TLS/WebSocket and header-RPC check, with one retry. Failures are advisory;
  GitHub runner results are not regional SLA measurements.
- **Updated catalogue:** endpoint updates since v1.2.0, including Tender 6 dates
  and memberships. Existing tender memberships are preserved.
- **Two binaries:** `rpc-monitor` remains the default Cargo run target;
  `rpc-version-check` is an optional companion. Both support `--version`.

## Upgrade notes

- Existing monitoring and reporting commands, metric identities and SLA
  calculations are unchanged. No Prometheus data migration is required.
- The version checker requires its own configuration, scheduled execution and
  Prometheus scrape. Included systemd and localhost-only nginx examples support
  this setup; dashboard version colours require corresponding queries/styling.
- Version compliance currently uses a fixed 72-hour grace period. It does not
  classify release priority or implement a separate 24-hour critical-release SLA.
- Run `rpc-monitor --config monitor.toml validate-config` before deployment.
  Remove unknown/obsolete configuration keys such as `[zero_hashes]`;
  `block_zero_secs` is still accepted as an alias for `archive_secs`.
- After the first successful workflow run, require **Config validation and
  tests** in GitHub branch protection. Do not require **Advisory connectivity**.

See the [README](https://github.com/rpc-providers/rpc-monitor/blob/v1.3.0/README.md)
for configuration and usage, and the
[changelog](https://github.com/rpc-providers/rpc-monitor/blob/v1.3.0/CHANGELOG.md)
for the release history.
