//! Offline CI validation and a bounded, advisory public-network preflight.
use super::*;
use std::net::IpAddr;
use tokio_tungstenite::{client_async_tls_with_config, tungstenite::protocol::WebSocketConfig};

#[derive(ClapArgs, Debug)]
pub(super) struct ConnectivityArgs {
    /// Compare complete endpoint entries with this previous configuration.
    /// Without a baseline, every endpoint is considered new.
    #[arg(long)]
    baseline: Option<PathBuf>,
}

pub(super) fn validate(path: &Path, config: &Config) -> Result<()> {
    validate_config(config, false)?;
    let raw: toml::Value = toml::from_str(&fs::read_to_string(path)?)?;
    known_keys(
        &raw,
        &[
            "zone",
            "output_path",
            "lock_path",
            "concurrency",
            "timeouts",
            "report",
            "tenders",
            "endpoints",
        ],
    )?;
    for (name, keys) in [
        (
            "timeouts",
            &[
                "connect_secs",
                "archive_secs",
                "block_zero_secs",
                "get_block_secs",
                "block_height_secs",
                "version_secs",
            ][..],
        ),
        ("report", &["prometheus_url", "network_to_chain"][..]),
    ] {
        if let Some(value) = raw.get(name) {
            known_keys(value, keys).with_context(|| format!("invalid {name} configuration"))?;
        }
    }
    for (name, keys) in [
        (
            "endpoints",
            &["url", "network", "zone", "provider", "tenders", "flavor"][..],
        ),
        ("tenders", &["id", "start", "end"][..]),
    ] {
        if let Some(values) = raw.get(name).and_then(toml::Value::as_array) {
            for value in values {
                known_keys(value, keys).with_context(|| format!("invalid {name} entry"))?;
            }
        }
    }
    if [
        config.timeouts.connect_secs,
        config.timeouts.archive_secs,
        config.timeouts.get_block_secs,
        config.timeouts.block_height_secs,
        config.timeouts.version_secs,
    ]
    .contains(&0)
    {
        bail!("timeouts must be greater than zero");
    }
    for endpoint in &config.endpoints {
        endpoint_url(&endpoint.url, endpoint.flavor)?;
        if endpoint
            .provider
            .as_deref()
            .is_some_and(|p| p.trim().is_empty())
        {
            bail!("endpoint provider must not be blank");
        }
    }
    Ok(())
}

fn known_keys(value: &toml::Value, allowed: &[&str]) -> Result<()> {
    let table = value.as_table().context("expected a TOML table")?;
    for key in table.keys() {
        if !allowed.contains(&key.as_str()) {
            bail!("unknown configuration key {key:?}");
        }
    }
    Ok(())
}

fn endpoint_url(value: &str, flavor: EndpointFlavor) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(value).context("invalid endpoint URL")?;
    let valid_scheme = match flavor {
        EndpointFlavor::Substrate => matches!(url.scheme(), "ws" | "wss"),
        EndpointFlavor::Eth => matches!(url.scheme(), "http" | "https"),
    };
    if !valid_scheme
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        let expected = match flavor {
            EndpointFlavor::Substrate => "ws/wss",
            EndpointFlavor::Eth => "http/https",
        };
        bail!(
            "endpoint must be a {expected} URL with a host, without credentials, whitespace or fragments"
        );
    }
    Ok(url)
}

fn same_entry(a: &Endpoint, b: &Endpoint) -> bool {
    a.url == b.url
        && a.network == b.network
        && a.zone == b.zone
        && a.provider == b.provider
        && a.flavor == b.flavor
        && a.tenders.iter().collect::<HashSet<_>>() == b.tenders.iter().collect::<HashSet<_>>()
}

fn changed<'a>(config: &'a Config, baseline: Option<&Config>) -> Vec<&'a Endpoint> {
    config
        .endpoints
        .iter()
        .filter(|e| {
            baseline.is_none_or(|old| !old.endpoints.iter().any(|before| same_entry(e, before)))
        })
        .collect()
}

// Conservative allowlist: ordinary globally routed IPv4 and IPv6 unicast only.
// Resolve once, reject the entire answer if any address is non-public, then
// connect to those exact addresses. Never re-resolve or follow redirects.
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && a != 0
                && a < 224
                && !(a == 100 && (64..=127).contains(&b))
                && !(a == 192 && b == 0 && c == 0)
                && !(a == 198 && (b == 18 || b == 19))
                && !(a == 192 && b == 88 && c == 99)
        }
        IpAddr::V6(v) => {
            let s = v.segments();
            (s[0] & 0xe000) == 0x2000
                && !(s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8))
                && s[0] != 0x2002
                && s[0] != 0x3fff
        }
    }
}

async fn probe(endpoint: &Endpoint) -> Result<()> {
    let url = endpoint_url(&endpoint.url, endpoint.flavor)?;
    let port = url.port_or_known_default().context("missing port")?;
    if !matches!(port, 80 | 443) {
        bail!("preflight allows only public ports 80 and 443");
    }
    let host = url
        .host_str()
        .unwrap()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let addresses: Vec<_> = lookup_host((host, port))
        .await
        .context("DNS lookup failed")?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|a| !public_ip(a.ip())) {
        bail!("DNS returned no addresses or a non-public address; refusing connection");
    }
    let mut last_error = anyhow!("no usable address");
    for address in addresses.into_iter().take(4) {
        let result: Result<()> = match endpoint.flavor {
            EndpointFlavor::Substrate => async {
                let stream = TcpStream::connect(address)
                    .await
                    .context("TCP connection failed")?;
                let limits = WebSocketConfig {
                    max_message_size: Some(1024 * 1024),
                    max_frame_size: Some(1024 * 1024),
                    ..Default::default()
                };
                let (mut socket, _) =
                    client_async_tls_with_config(endpoint.url.as_str(), stream, Some(limits), None)
                        .await
                        .context("TLS/WebSocket handshake failed")?;
                socket
                    .send(Message::Text(
                        json!({"jsonrpc":"2.0","id":1,"method":"chain_getHeader","params":[]})
                            .to_string(),
                    ))
                    .await
                    .context("RPC send failed")?;
                while let Some(message) = socket.next().await {
                    let message = message.context("WebSocket read failed")?;
                    if message.is_text() {
                        let value: Value = serde_json::from_str(message.to_text()?)?;
                        if value.get("id") == Some(&json!(1)) {
                            if !valid_header_response(&value) {
                                bail!("chain_getHeader returned an error or invalid header");
                            }
                            return Ok(());
                        }
                    }
                }
                bail!("connection closed before RPC response")
            }
            .await,
            EndpointFlavor::Eth => async {
                let client = reqwest::Client::builder()
                    .resolve(host, address)
                    .redirect(reqwest::redirect::Policy::none())
                    .user_agent("rpc-monitor/1")
                    .build()
                    .context("failed to build HTTP client")?;
                let mut response = client
                    .post(endpoint.url.as_str())
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "eth_getBlockByNumber",
                        "params": ["latest", false]
                    }))
                    .send()
                    .await
                    .context("HTTP RPC request failed")?
                    .error_for_status()
                    .context("HTTP RPC returned error status")?;
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.context("HTTP body read failed")? {
                    if body.len().saturating_add(chunk.len()) > 1024 * 1024 {
                        bail!("HTTP RPC response exceeded 1 MiB limit");
                    }
                    body.extend_from_slice(&chunk);
                }
                let value: Value = serde_json::from_slice(&body)?;
                if !valid_header_response(&value) {
                    bail!("eth_getBlockByNumber returned an error or invalid block");
                }
                Ok(())
            }
            .await,
        };
        match result {
            Ok(()) => return Ok(()),
            Err(e) => last_error = e,
        }
    }
    Err(last_error)
}

fn valid_header_response(value: &Value) -> bool {
    value.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && value.get("id") == Some(&json!(1))
        && value.get("error").is_none()
        && value.get("result").and_then(latest_block_height).is_some()
}

pub(super) async fn run(config: &Config, options: &ConnectivityArgs) -> Result<()> {
    let baseline = options.baseline.as_deref().map(load_config).transpose()?;
    if let (Some(path), Some(old)) = (&options.baseline, &baseline) {
        validate(path, old)?;
    }
    let endpoints = changed(config, baseline.as_ref());
    println!(
        "Advisory only: {} new/changed endpoint entries; runner location is not an SLA region.",
        endpoints.len()
    );
    let budget = Instant::now();
    let mut failed = 0;
    for (index, endpoint) in endpoints.iter().enumerate() {
        if budget.elapsed() >= Duration::from_secs(600) {
            bail!(
                "advisory 10-minute budget exhausted; {} entries not checked",
                endpoints.len() - index
            );
        }
        let mut outcome = Err(anyhow!("not checked"));
        for attempt in 0..2 {
            outcome = match timeout(Duration::from_secs(10), probe(endpoint)).await {
                Ok(result) => result,
                Err(_) => Err(anyhow!("DNS/connect/RPC timed out after 10s")),
            };
            if outcome.is_ok() {
                break;
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        match outcome {
            Ok(()) => println!(
                "PASS {:?} {:?} {:?}",
                endpoint.url, endpoint.network, endpoint.zone
            ),
            Err(error) => {
                failed += 1;
                // Debug formatting escapes newlines; do not emit user-supplied
                // strings as GitHub workflow commands or raw Markdown.
                println!(
                    "WARN {:?} {:?} {:?}: {:?}",
                    endpoint.url,
                    endpoint.network,
                    endpoint.zone,
                    format!("{error:#}")
                );
            }
        }
    }
    if failed > 0 {
        bail!("{failed} endpoint preflight check(s) failed (advisory)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> Config {
        toml::from_str("output_path='/must-not-write/metrics'\nlock_path='/must-not-write/lock'\n[[tenders]]\nid='6'\nstart='2027-01-01'\nend='2027-07-01'\n[[endpoints]]\nurl='wss://rpc.example.org'\nnetwork='polkadot'\nzone='eu-central'\nprovider='Example'\ntenders=['6']").unwrap()
    }
    #[test]
    fn selects_only_new_or_changed_entries() {
        let old = config();
        let mut new = config();
        assert!(changed(&new, Some(&old)).is_empty());
        new.endpoints[0].tenders.clear();
        assert_eq!(changed(&new, Some(&old)).len(), 1);
        new.endpoints.clear();
        assert!(changed(&new, Some(&old)).is_empty());
        assert_eq!(changed(&old, None).len(), 1);
    }
    #[test]
    fn membership_order_is_not_a_change_but_provider_or_zone_is() {
        let mut a = config();
        let mut b = config();
        a.endpoints[0].tenders = vec!["5".into(), "6".into()];
        b.endpoints[0].tenders = vec!["6".into(), "5".into()];
        assert!(changed(&a, Some(&b)).is_empty());
        b.endpoints[0].provider = Some("Other".into());
        assert_eq!(changed(&a, Some(&b)).len(), 1);
        b.endpoints[0].provider = a.endpoints[0].provider.clone();
        b.endpoints[0].zone = "us-east".into();
        assert_eq!(changed(&a, Some(&b)).len(), 1);
        b.endpoints[0].zone = a.endpoints[0].zone.clone();
        b.endpoints[0].flavor = EndpointFlavor::Eth;
        assert_eq!(changed(&a, Some(&b)).len(), 1);
    }
    #[test]
    fn rejects_private_and_special_addresses() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "172.26.0.2",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.100.200",
            "0.0.0.0",
            "198.19.0.1",
            "192.0.2.1",
            "224.0.0.1",
            "240.0.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
            "2002:7f00:1::",
            "3fff::1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "8.8.8.8", "2606:4700:4700::1111"] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
    }
    #[test]
    fn rejects_malformed_or_credential_urls() {
        for url in [
            "https://example.org",
            "wss://",
            "wss://user:pass@example.org",
            "wss://example.org/#x",
            "wss://example.org/a\nb",
        ] {
            assert!(endpoint_url(url, EndpointFlavor::Substrate).is_err(), "{url}");
        }
        assert!(endpoint_url("wss://example.org/public-ws", EndpointFlavor::Substrate).is_ok());

        for url in [
            "wss://example.org",
            "https://",
            "https://user:pass@example.org",
            "https://example.org/#x",
            "https://example.org/a\nb",
        ] {
            assert!(endpoint_url(url, EndpointFlavor::Eth).is_err(), "{url}");
        }
        assert!(endpoint_url("https://eth.example.org", EndpointFlavor::Eth).is_ok());
        assert!(endpoint_url("http://eth.example.org/rpc", EndpointFlavor::Eth).is_ok());
    }
    #[test]
    fn unknown_keys_are_errors() {
        let value: toml::Value = toml::from_str("tender=['6']").unwrap();
        assert!(known_keys(&value, &["tenders"]).is_err());
    }

    #[test]
    fn rpc_response_requires_a_matching_valid_result() {
        assert!(valid_header_response(
            &json!({"jsonrpc":"2.0","id":1,"result":{"number":"0x123"}})
        ));
        for value in [
            json!({"jsonrpc":"2.0","id":1,"error":{"code":-32601}}),
            json!({"jsonrpc":"2.0","id":1,"result":null}),
            json!({"jsonrpc":"2.0","id":2,"result":{"number":"0x123"}}),
            json!({"jsonrpc":"2.0","id":1,"result":{"number":"not-a-number"}}),
        ] {
            assert!(!valid_header_response(&value));
        }
    }
}
