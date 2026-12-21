# RPC Monitor

Rust-based monitoring for Substrate WebSocket RPC endpoints. Runs regional
checks, exports Prometheus metrics, and generates tender-aware service reports.
An optional central companion checks node-version compliance.

- [Public dashboard](https://monitor.rpc-providers.net/)
- [Telegram alerting group](https://t.me/+8TP1EWkPyAA1Njc0)
- Public metrics: [EU Central](http://mon-eu-central.rpc-providers.net/),
  [US East](http://mon-us-east.rpc-providers.net/),
  [AP Southeast](http://mon-ap-southeast.rpc-providers.net/).

## Build

Use a stable Rust toolchain:

```bash
cargo test --locked
cargo build --locked --release --bins
./target/release/rpc-monitor --version
./target/release/rpc-version-check --version
```

The binaries are written to `target/release/`. `rpc-monitor` remains the default
target for `cargo run`; `rpc-version-check` is optional. Release binaries are
platform-specific; GitHub's automatic source archives do not include binaries.

## Configuration

Edit `monitor.toml`:

```toml
output_path = "/var/www/prom/index.txt"
lock_path = "/tmp/rpc-monitor.lock"
concurrency = 1

[timeouts]
connect_secs = 5
archive_secs = 20
get_block_secs = 10
block_height_secs = 10
version_secs = 10

[report]
prometheus_url = "http://localhost:9090"

[report.network_to_chain]
polkadot-bridgehub = "bridge-hub-polkadot"

[[tenders]]
id = "5"
start = "2026-07-01"
end = "2027-01-01"

[[tenders]]
id = "6"
start = "2027-01-01"
end = "2027-07-01"

[[endpoints]]
url = "wss://rpc.example.org"
network = "polkadot-bridgehub"
zone = "eu-central"
provider = "Example"
tenders = ["5", "6"]
```

- `url`: full WebSocket URL (`ws://`/`wss://`), or HTTP URL (`http://`/`https://`) when `flavor = "eth"`.
- `flavor`: optional endpoint protocol flavor — `"substrate"` (default, WebSocket) or `"eth"` (HTTP JSON-RPC for Revive `eth-rpc` proxies: `eth_chainId`, `eth_getBlockByNumber`, `eth_blockNumber`, `eth_getBalance` at `earliest` for archive status, and `web3_clientVersion`).
- `network`: logical chain identifier used for metrics and block-drift grouping.
- `zone`: assigned monitoring region; select it at runtime with `--zone`.
- `provider`: must match the federated Prometheus `job` label for usage totals.
  It is optional, but usage cannot be matched without it.
- `tenders`: case-sensitive IDs from the tender catalogue. Missing/empty means
  non-tender; the endpoint is still monitored.
- `report.network_to_chain`: maps logical networks to federated usage `chain`
  labels. Include a mapping for each network whose usage is reported.

Tender dates use UTC: start inclusive, end exclusive. Omit `end` for an ongoing
tender. Keep historical memberships; add a new tender ID to an unchanged
endpoint rather than duplicating its URL/network/zone identity. Use a separate
entry when the endpoint identity changes. Monitoring checks every endpoint;
tender dates control eligibility in reports and tender metadata.

`block_zero_secs` remains an alias for `archive_secs`. Remove obsolete
`[zero_hashes]` settings before running the strict offline validator.

## Run

```bash
./target/release/rpc-monitor --config monitor.toml validate-config
./target/release/rpc-monitor --config monitor.toml --zone eu-central
./target/release/rpc-monitor --config monitor.toml --zone eu-central --dry-run
```

`validate-config` is offline and writes no metrics or locks. `--dry-run` performs
real checks and prints metrics instead of replacing the output file. Use
`--output /tmp/rpc-monitor-test.txt` to write a separate test result.

Environment equivalents: `RPC_MONITOR_CONFIG`, `RPC_MONITOR_ZONE`,
`RPC_MONITOR_OUTPUT` and `RPC_MONITOR_DRY_RUN`.

For per-IP DNS/TCP/TLS/WebSocket diagnostics:

```bash
./target/release/rpc-monitor --config monitor.toml --zone eu-central --check-ips
./target/release/rpc-monitor --config monitor.toml --check-ips --all-zones
```

Each resolved IP is tested with the original hostname for TLS validation and
the WebSocket handshake. Output identifies the failed connection stage.

## Metrics

Serve the configured textfile over HTTP and scrape it with Prometheus.
Endpoint metrics use `wss`, `network` and `zone` labels.

| Metric | Meaning |
|---|---|
| `rpc_connect` | DNS + TCP + TLS + WebSocket connection time, in seconds |
| `rpc_getblock` | Latest full-block retrieval time, in seconds |
| `rpc_blockheight` | Latest observed block height |
| `rpc_blockdrift` | Height difference from the highest endpoint on the same network in that run |
| `rpc_version` | Observed node version, exposed as a label |
| `rpc_error` | Per-check error state: 0 OK, 1 error |
| `rpc_archive_status` | 1 archive, 0 pruned, -1 unknown |
| `rpc_script` | Total monitor run time, in seconds |
| `rpc_endpoint_info` | Endpoint tender membership metadata |
| `rpc_tender_active` | Whether a tender is currently active |

Archive classification checks historical `:code` state at block 1000 using
`state_getStorageHash`. An explicit pruned-state response means Pruned;
timeouts, unsupported methods and inconclusive results mean Unknown. This is
an indicator, not proof of all historical state. Pruned/Unknown is not an error.
Old block-zero metrics are no longer emitted; their stored history is retained.

Tender metadata preserves existing measurement identities. The reserved
`__current` membership follows active tenders; real tender memberships remain
available for historical selection. Dashboard filtering requires queries that
join this metadata; it is not applied automatically to all usage metrics.

## Reports

```bash
# Eligible endpoints over the last 30 days
rpc-monitor --config monitor.toml report

# Calendar month
rpc-monitor --config monitor.toml report --month 2027-01

# Explicit tender selection, repeat --tender for a union
rpc-monitor --config monitor.toml report --month 2027-01 --tender 6

# Include non-tender endpoints for the complete period
rpc-monitor --config monitor.toml report --month 2027-01 --all-endpoints

# Arbitrary inclusive date range, full or usage-only report
rpc-monitor --config monitor.toml report --start 01-01-2027 --end 20-01-2027
rpc-monitor --config monitor.toml report short --start 01-01-2027 --end 20-01-2027
```

Commands above assume the binary is on `PATH`; otherwise use
`./target/release/rpc-monitor`. Redirect stdout to save a Markdown/MDX report.

Dates accept `DD-MM-YYYY`, `YYYY-MM-DD` or RFC3339. Date-only end boundaries
include that whole UTC day; RFC3339 boundaries are exact. `--month` uses the
actual calendar month and cannot be combined with `--start`/`--end`.

With a tender catalogue, reports default to eligible endpoints and dates.
Overlapping memberships are merged without double-counting. Old configs
without a catalogue retain all-endpoint reporting. Rows without measurement
data are omitted; URL paths and query tokens are hidden in the displayed table.

Full reports use latest-block retrieval metrics for block timing and uptime.
Short reports contain endpoint, zone, network, tender and RPC-call total.
Usage totals are provider/chain-level: do not sum repeated totals across
multiple endpoint rows belonging to the same provider and chain.

## Node version compliance

The optional `rpc-version-check` companion reads existing `rpc_version`
measurements and stable GitHub binary releases. It does not probe or upgrade
RPC nodes. Sources in `version-check.toml` are:

- `paritytech/polkadot-sdk`, asset `polkadot-parachain`, for all networks except
  Encointer.
- `encointer/encointer-parachain`, asset `encointer-collator`, for
  `kusama-encointer`.

```bash
./target/release/rpc-version-check --config version-check.toml
# Force an upstream release refresh
./target/release/rpc-version-check --config version-check.toml --refresh
```

`rpc_version_status` reports 0 Current, 1 Update available within the grace
period, 2 Overdue, or -1 Unknown. Comparison uses numeric versions and stable
binary releases, with a fixed 72-hour upgrade window. A newer release does not
extend an older deadline. Release priority and a separate 24-hour critical
upgrade SLA are not classified automatically.

The supplied timer compares every five minutes and refreshes releases daily.
Release data older than 48 hours becomes Unknown. Missing, unparseable or
multiple observed versions within 30 minutes also produce Unknown.

Adjust `version-check.toml` paths before use. Included service/timer examples
are in `deploy/rpc-version-check.*`; the optional nginx example serves metrics
only at `127.0.0.1:9821/metrics`. Configure a central Prometheus scrape and
dashboard queries separately. Keep the release cache private.

Dashboard queries should require a healthy scrape and a comparison timestamp
less than 15 minutes old; otherwise show Unknown. `rpc_release_source_fresh`
and `rpc_version_query_success` expose source health, and
`rpc_version_style_info` provides optional table-colour styling. Existing
regional measurements and SLA calculations are unchanged.

## Pull request checks

GitHub Actions runs **Config validation and tests** on PRs and pushes. The
offline validator checks TOML, unknown keys, URLs, positive timeouts, tender
dates/references and duplicate endpoint identities. To enforce it, select this
job as a required status check in branch protection after its first run.

**Advisory connectivity** checks new/changed endpoint entries against the PR
base or previous pushed commit. It tests DNS, TLS/WebSocket and
`chain_getHeader`, with a ten-second attempt timeout, one retry and an
approximately ten-minute overall budget. It permits only public IPs on ports
80/443, performs no metric writes, and needs no infrastructure credentials.

```bash
rpc-monitor --config monitor.toml check-connectivity --baseline previous-monitor.toml
```

Without a baseline, every entry is considered new. Removals and membership
reordering do not trigger probes; changes to membership, provider, network or
zone do. Failures are advisory: do not make this job a required check. Runner
geography is not the assigned monitoring region; results are not SLA timings,
archive verification or proof of the correct chain. Fork PRs may require
workflow approval.

## Scheduled operation and troubleshooting

The supplied `deploy/rpc-monitor.service` and `.timer` run a oneshot check every
15 minutes. Install them under `/etc/systemd/system`, adjust the application
path and zone, then enable the timer:

```bash
systemctl daemon-reload
systemctl enable --now rpc-monitor.timer
systemctl list-timers rpc-monitor.timer
journalctl -u rpc-monitor.service -n 100 --no-pager
journalctl -u rpc-monitor.service -p err -n 100 --no-pager
```

Logs include the UTC observation time, check type, endpoint, network, zone and
reason. Typical failures are DNS/TCP/TLS/WebSocket (`connect`), latest block
retrieval (`getblock`), header (`height`) or node version (`version`). Use
`--check-ips` to investigate address-specific routing and handshake failures.
