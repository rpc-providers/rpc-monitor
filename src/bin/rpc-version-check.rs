//! Central, read-only upstream release and RPC version comparison.
use anyhow::{bail, Context, Result};
use chrono::Utc;
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Parser)]
#[command(
    name = "rpc-version-check",
    version,
    about = "Compare observed RPC node versions with stable upstream releases."
)]
struct Args {
    #[arg(long, default_value = "version-check.toml")]
    config: PathBuf,
    #[arg(long)]
    refresh: bool,
}
#[derive(Deserialize)]
struct Settings {
    monitor_config: PathBuf,
    prometheus_url: String,
    cache_path: PathBuf,
    output_path: PathBuf,
    grace_hours: i64,
    refresh_hours: i64,
    stale_hours: i64,
    sources: BTreeMap<String, Source>,
}
#[derive(Deserialize)]
struct Source {
    repository: String,
    asset: String,
}
#[derive(Deserialize)]
struct Monitor {
    endpoints: Vec<Endpoint>,
}
#[derive(Deserialize)]
struct Endpoint {
    url: String,
    network: String,
    zone: String,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Version(u64, u64, u64);
impl Version {
    // Node commit suffixes are accepted; unrelated strings and prereleases are not.
    fn parse(s: &str) -> Option<Self> {
        let s = s.strip_prefix('v').unwrap_or(s);
        let core = s.split(['-', '+']).next()?;
        let parts: Vec<_> = core.split('.').collect();
        if parts.len() != 3
            || parts
                .iter()
                .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        if let Some(suffix) = s.strip_prefix(core).and_then(|s| s.strip_prefix('-')) {
            if !suffix.bytes().all(|b| b.is_ascii_hexdigit()) || suffix.len() < 7 {
                return None;
            }
        }
        Some(Self(
            parts[0].parse().ok()?,
            parts[1].parse().ok()?,
            parts[2].parse().ok()?,
        ))
    }
    fn text(self) -> String {
        format!("{}.{}.{}", self.0, self.1, self.2)
    }
}
#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    body: Option<String>,
    published_at: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
}
#[derive(Clone, Deserialize, Serialize)]
struct Release {
    version: String,
    published: i64,
}
#[derive(Default, Deserialize, Serialize)]
struct Cache {
    channels: BTreeMap<String, Channel>,
}
#[derive(Default, Deserialize, Serialize)]
struct Channel {
    repository: String,
    asset: String,
    last_attempt: i64,
    last_success: i64,
    releases: Vec<Release>,
}
fn release_version(r: &GithubRelease) -> Option<Version> {
    let tag = r
        .tag_name
        .strip_prefix("polkadot-parachain-v")
        .or_else(|| r.tag_name.strip_prefix("polkadot-v"))
        .unwrap_or(&r.tag_name);
    if let Some(v) = Version::parse(tag) {
        return Some(v);
    }
    let body = r.body.as_deref()?;
    if let Some((_, tail)) = body.split_once("node version for this release is") {
        let value = tail
            .trim_start()
            .trim_start_matches(':')
            .trim_start()
            .strip_prefix("**")?;
        return Version::parse(value.split("**").next()?);
    }
    // Older stable release notes explicitly link their corresponding binary tag.
    let (_, tail) = body.split_once("available under [polkadot-v")?;
    Version::parse(tail.split(']').next()?)
}
fn extract(releases: Vec<GithubRelease>, asset: &str) -> Result<Vec<Release>> {
    let mut versions = BTreeMap::<Version, i64>::new();
    for r in releases {
        if r.draft || r.prerelease || !r.assets.iter().any(|a| a.name == asset) {
            continue;
        }
        let v = release_version(&r).with_context(|| {
            format!(
                "Stable binary release {} has no unambiguous node version",
                r.tag_name
            )
        })?;
        let date = chrono::DateTime::parse_from_rfc3339(
            r.published_at
                .as_deref()
                .context("Missing publication date")?,
        )?
        .timestamp();
        versions
            .entry(v)
            .and_modify(|old| *old = (*old).min(date))
            .or_insert(date);
    }
    if versions.is_empty() {
        bail!("No stable binary releases found");
    }
    Ok(versions
        .into_iter()
        .map(|(v, published)| Release {
            version: v.text(),
            published,
        })
        .collect())
}
async fn upstream(client: &reqwest::Client, source: &Source) -> Result<Vec<Release>> {
    if source.repository.split('/').count() != 2
        || !source
            .repository
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        bail!("Invalid GitHub repository");
    }
    let mut all = Vec::new();
    // Includes older stable trains and releases already past the upgrade deadline.
    for page in 1..=3 {
        let url = format!(
            "https://api.github.com/repos/{}/releases?per_page=100&page={page}",
            source.repository
        );
        let rows: Vec<GithubRelease> = client
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let done = rows.len() < 100;
        all.extend(rows);
        if done {
            break;
        }
    }
    extract(all, &source.asset)
}
fn targets(channel: &Channel, now: i64, grace: i64) -> (Option<Version>, Option<Version>) {
    let mut latest = None;
    let mut required = None;
    for r in &channel.releases {
        if r.published > now {
            continue;
        }
        if let Some(v) = Version::parse(&r.version) {
            latest = latest.max(Some(v));
            if r.published <= now - grace {
                required = required.max(Some(v));
            }
        }
    }
    (latest, required)
}
fn classify(installed: Option<Version>, latest: Option<Version>, required: Option<Version>) -> i8 {
    match (installed, latest) {
        (Some(v), Some(_)) if required.is_some_and(|minimum| v < minimum) => 2,
        (Some(v), Some(latest)) if v < latest => 1,
        (Some(_), Some(_)) => 0,
        _ => -1,
    }
}
fn channel_for(network: &str) -> &'static str {
    if network == "kusama-encointer" {
        "encointer"
    } else {
        "polkadot"
    }
}
fn label(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
fn atomic(path: &Path, data: &str) -> Result<()> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&tmp, data)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}
type Identity = (String, String, String);
#[derive(Deserialize)]
struct Response {
    status: String,
    data: Data,
}
#[derive(Deserialize)]
struct Data {
    result: Vec<Sample>,
}
#[derive(Deserialize)]
struct Sample {
    metric: BTreeMap<String, String>,
}
async fn installed(
    client: &reqwest::Client,
    url: &str,
) -> Result<BTreeMap<Identity, BTreeSet<Version>>> {
    let r: Response = client
        .get(format!("{}/api/v1/query", url.trim_end_matches('/')))
        .query(&[("query", "last_over_time(rpc_version[30m])")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    if r.status != "success" {
        bail!("Prometheus query failed");
    }
    let mut result: BTreeMap<Identity, BTreeSet<Version>> = BTreeMap::new();
    for s in r.data.result {
        let get = |key| s.metric.get(key).cloned().unwrap_or_default();
        let versions = result
            .entry((get("wss"), get("network"), get("zone")))
            .or_default();
        if let Some(v) = Version::parse(&get("version")) {
            versions.insert(v);
        } else {
            versions.insert(Version(0, 0, 0));
        } // Unparseable sample must never become green.
    }
    Ok(result)
}
#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let s: Settings = toml::from_str(&std::fs::read_to_string(args.config)?)?;
    if s.grace_hours != 72 || s.refresh_hours <= 0 || s.stale_hours <= s.refresh_hours {
        bail!("Invalid refresh/staleness/grace settings");
    }
    for name in ["polkadot", "encointer"] {
        if !s.sources.contains_key(name) {
            bail!("Missing source {name}");
        }
    }
    let monitor: Monitor = toml::from_str(&std::fs::read_to_string(&s.monitor_config)?)?;
    let client = reqwest::Client::builder()
        .user_agent("rpc-monitor-version-check/1")
        .timeout(Duration::from_secs(20))
        .build()?;
    let now = Utc::now().timestamp();
    let mut cache: Cache = match std::fs::read_to_string(&s.cache_path) {
        Ok(text) => serde_json::from_str(&text).context("Invalid cache; refusing to overwrite")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Cache::default(),
        Err(e) => return Err(e.into()),
    };
    for (name, source) in &s.sources {
        let c = cache.channels.entry(name.clone()).or_default();
        if c.repository != source.repository || c.asset != source.asset {
            *c = Channel {
                repository: source.repository.clone(),
                asset: source.asset.clone(),
                ..Default::default()
            };
        }
        if args.refresh || now - c.last_attempt >= s.refresh_hours * 3600 {
            c.last_attempt = now;
            match upstream(&client, source).await {
                Ok(releases) => {
                    c.releases = releases;
                    c.last_success = now;
                }
                Err(e) => eprintln!("Release refresh failed for {name}; retaining cache: {e:#}"),
            }
        }
    }
    atomic(&s.cache_path, &serde_json::to_string_pretty(&cache)?)?;
    let samples = match installed(&client, &s.prometheus_url).await {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!("Version query failed: {e:#}");
            None
        }
    };
    let mut out = format!("# HELP rpc_version_check_generated_timestamp_seconds Last completed comparison.\n# TYPE rpc_version_check_generated_timestamp_seconds gauge\nrpc_version_check_generated_timestamp_seconds {now}\n# HELP rpc_version_query_success Whether the last Prometheus query succeeded.\n# TYPE rpc_version_query_success gauge\nrpc_version_query_success {}\n", u8::from(samples.is_some()));
    out.push_str("# HELP rpc_release_source_fresh Whether cached release data is recent enough.\n# TYPE rpc_release_source_fresh gauge\n# HELP rpc_release_last_success_timestamp_seconds Last successful GitHub refresh.\n# TYPE rpc_release_last_success_timestamp_seconds gauge\n# HELP rpc_release_last_attempt_success Whether latest refresh attempt succeeded.\n# TYPE rpc_release_last_attempt_success gauge\n# HELP rpc_release_info Latest and required stable node versions.\n# TYPE rpc_release_info gauge\n");
    for (name, c) in &cache.channels {
        let fresh = c.last_success > 0
            && now >= c.last_success
            && now - c.last_success <= s.stale_hours * 3600;
        let (latest, required) = targets(c, now, s.grace_hours * 3600);
        out.push_str(&format!("rpc_release_source_fresh{{channel=\"{}\"}} {}\nrpc_release_last_success_timestamp_seconds{{channel=\"{}\"}} {}\nrpc_release_last_attempt_success{{channel=\"{}\"}} {}\nrpc_release_info{{channel=\"{}\",latest=\"{}\",required=\"{}\"}} 1\n",label(name),u8::from(fresh),label(name),c.last_success,label(name),u8::from(c.last_success == c.last_attempt && c.last_success > 0),label(name),latest.map(|v|v.text()).unwrap_or_default(),required.map(|v|v.text()).unwrap_or_default()));
    }
    out.push_str("# HELP rpc_version_status 0 current, 1 update within grace, 2 overdue, -1 unknown.\n# TYPE rpc_version_status gauge\n");
    out.push_str("# HELP rpc_version_style_info Display styling derived solely from version status.\n# TYPE rpc_version_style_info gauge\n");
    let mut seen = BTreeSet::new();
    for e in monitor.endpoints {
        let id = (e.url.clone(), e.network.clone(), e.zone.clone());
        if !seen.insert(id.clone()) {
            bail!("Duplicate endpoint identity");
        }
        let name = channel_for(&e.network);
        let c = &cache.channels[name];
        let fresh = c.last_success > 0
            && now >= c.last_success
            && now - c.last_success <= s.stale_hours * 3600;
        let (latest, required) = targets(c, now, s.grace_hours * 3600);
        let v = samples
            .as_ref()
            .and_then(|s| s.get(&id))
            .and_then(|v| {
                if v.len() == 1 {
                    v.first().copied()
                } else {
                    None
                }
            })
            .filter(|v| *v != Version(0, 0, 0));
        let status = if fresh {
            classify(v, latest, required)
        } else {
            -1
        };
        out.push_str(&format!(
            "rpc_version_status{{wss=\"{}\",network=\"{}\",zone=\"{}\",channel=\"{}\"}} {status}\n",
            label(&e.url),
            label(&e.network),
            label(&e.zone),
            name
        ));
        let style = match status {
            0 => r##"{"backgroundColor":"#56A64B","color":"#FFFFFF"}"##,
            1 => r##"{"backgroundColor":"#FF9830","color":"#000000"}"##,
            2 => r##"{"backgroundColor":"#E02F44","color":"#FFFFFF"}"##,
            _ => r##"{"backgroundColor":"#8E8E8E","color":"#FFFFFF"}"##,
        };
        out.push_str(&format!("rpc_version_style_info{{wss=\"{}\",network=\"{}\",zone=\"{}\",version_style=\"{}\"}} 1\n",label(&e.url),label(&e.network),label(&e.zone),label(style)));
    }
    atomic(&s.output_path, &out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exposes_package_version_without_reading_config() {
        let error = Args::try_parse_from(["rpc-version-check", "--version"])
            .err()
            .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);
        assert!(error.to_string().starts_with("rpc-version-check "));
        assert!(error.to_string().contains(env!("CARGO_PKG_VERSION")));
    }
    #[test]
    fn numeric_versions_and_commits() {
        assert!(Version::parse("1.10.0") > Version::parse("1.9.0"));
        assert_eq!(
            Version::parse("1.25.1-7a8daa68e18"),
            Version::parse("v1.25.1")
        );
        assert_eq!(Version::parse("stable2609-1"), None);
        assert_eq!(Version::parse("1.26.0-rc1"), None);
    }
    #[test]
    fn deadlines_and_no_new_release_extension() {
        let c = Channel {
            releases: vec![
                Release {
                    version: "1.25.1".into(),
                    published: 100,
                },
                Release {
                    version: "1.26.0".into(),
                    published: 200,
                },
            ],
            ..Default::default()
        };
        let (l, r) = targets(&c, 250, 100);
        assert_eq!(classify(Version::parse("1.25.0"), l, r), 2);
        assert_eq!(classify(Version::parse("1.25.1"), l, r), 1);
        assert_eq!(classify(Version::parse("1.26.0"), l, r), 0);
        assert_eq!(targets(&c, 300, 100).1, Version::parse("1.26.0"));
        assert_eq!(classify(None, l, r), -1);
    }
    #[test]
    fn channels_and_sdk_release_body() {
        assert_eq!(channel_for("kusama-encointer"), "encointer");
        assert_eq!(channel_for("polkadot-bulletin"), "polkadot");
        let r:GithubRelease=serde_json::from_str(r#"{"tag_name":"polkadot-stable2609-1","body":"The node version for this release is **v1.25.1**.","published_at":"2026-11-02T10:23:38Z","draft":false,"prerelease":false,"assets":[{"name":"polkadot-parachain"}]}"#).unwrap();
        assert_eq!(release_version(&r), Version::parse("1.25.1"));
        assert_eq!(extract(vec![r], "polkadot-parachain").unwrap().len(), 1);
    }
    #[test]
    fn older_sdk_publication_formats() {
        for body in ["The node version for this release is: **v1.24.1**", "The node version for this release is: **1.24.1**", "will be available under [polkadot-v1.24.1](https://github.com/paritytech/polkadot-sdk/releases/tag/polkadot-v1.24.1)."] {
            let r=GithubRelease {tag_name:"polkadot-stable2606-1".into(),body:Some(body.into()),published_at:None,draft:false,prerelease:false,assets:vec![]};
            assert_eq!(release_version(&r),Version::parse("1.24.1"));
        }
    }
    fn fixture(tag: &str, published: &str) -> GithubRelease {
        GithubRelease {
            tag_name: tag.into(),
            body: None,
            published_at: Some(published.into()),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: "polkadot-parachain".into(),
            }],
        }
    }
    #[test]
    fn stable_binary_only_and_earliest_publication() {
        let first = fixture("v1.25.1", "2026-11-01T00:00:00Z");
        let repeat = fixture("v1.25.1", "2026-11-02T00:00:00Z");
        let mut prerelease = fixture("v1.26.0", "2026-11-01T00:00:00Z");
        prerelease.prerelease = true;
        let mut draft = fixture("v1.27.0", "2026-11-01T00:00:00Z");
        draft.draft = true;
        let mut no_binary = fixture("v1.28.0", "2026-11-01T00:00:00Z");
        no_binary.assets.clear();
        let rows = extract(
            vec![repeat, prerelease, draft, no_binary, first],
            "polkadot-parachain",
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].version, "1.25.1");
        assert_eq!(rows[0].published, 1793491200);
    }
    #[test]
    fn unknown_stable_release_is_not_silently_ignored() {
        assert!(extract(
            vec![fixture("new-unrecognized-tag", "2026-11-01T00:00:00Z")],
            "polkadot-parachain"
        )
        .is_err());
        assert!(extract(vec![], "polkadot-parachain").is_err());
    }
    #[test]
    fn backports_future_releases_and_exact_grace_boundary() {
        let c = Channel {
            releases: vec![
                Release {
                    version: "1.25.1".into(),
                    published: 100,
                },
                Release {
                    version: "1.24.9".into(),
                    published: 200,
                },
                Release {
                    version: "1.26.0".into(),
                    published: 400,
                },
            ],
            ..Default::default()
        };
        assert_eq!(targets(&c, 199, 100), (Version::parse("1.25.1"), None));
        assert_eq!(
            targets(&c, 200, 100),
            (Version::parse("1.25.1"), Version::parse("1.25.1"))
        );
        assert_eq!(targets(&c, 350, 100).0, Version::parse("1.25.1"));
        assert_eq!(
            classify(Version::parse("1.25.0"), targets(&c, 199, 100).0, None),
            1
        );
        assert_eq!(
            classify(
                Version::parse("1.25.0"),
                targets(&c, 200, 100).0,
                targets(&c, 200, 100).1
            ),
            2
        );
        assert_eq!(classify(Version::parse("1.25.1"), None, None), -1);
        assert_eq!(label("a\\b\"c\nd"), "a\\\\b\\\"c\\nd");
    }
}
