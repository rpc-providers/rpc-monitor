use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

const CONFIG: &str = "output_path='unused-metrics'\nlock_path='unused-lock'\n[[tenders]]\nid='6'\nstart='2027-01-01'\nend='2027-07-01'\n[[endpoints]]\nurl='wss://rpc.example.org'\nnetwork='polkadot'\nzone='eu-central'\ntenders=['6']\n";

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "rpc-ci-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn run(&self, config: &str, args: &[&str]) -> std::process::Output {
        fs::write(self.0.join("config.toml"), config).unwrap();
        Command::new(env!("CARGO_BIN_EXE_rpc-monitor"))
            .current_dir(&self.0)
            .args(["--config", "config.toml"])
            .args(args)
            .env_remove("RPC_MONITOR_CONFIG")
            .env_remove("RPC_MONITOR_ZONE")
            .env_remove("RPC_MONITOR_OUTPUT")
            .env_remove("RPC_MONITOR_CHECK_IPS")
            .env_remove("RPC_MONITOR_ALL_ZONES")
            .env_remove("RPC_MONITOR_DRY_RUN")
            .output()
            .unwrap()
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn offline_validation_has_no_monitor_side_effects() {
    let s = Sandbox::new();
    let r = s.run(CONFIG, &["validate-config"]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(!s.0.join("unused-metrics").exists());
    assert!(!s.0.join("unused-lock").exists());
}

#[test]
fn invalid_configuration_fails_validation() {
    let s = Sandbox::new();
    for bad in [
        CONFIG.replace("tenders=['6']", "tenders=['missing']"),
        CONFIG.replace("end='2027-07-01'", "end='2026-07-01'"),
        CONFIG.replace("tenders=['6']", "tender=['6']"),
        CONFIG.replace("wss://rpc.example.org", "https://rpc.example.org"),
        format!("{CONFIG}\n[timeouts]\nconnect_secs=0\n"),
        format!("{CONFIG}\n[[endpoints]]\nurl='wss://rpc.example.org'\nnetwork='polkadot'\nzone='eu-central'\n"),
        format!("{CONFIG}\n[[endpoints]\n"),
    ] {
        let r = s.run(&bad, &["validate-config"]);
        assert!(!r.status.success(), "unexpectedly accepted {bad}");
    }
}

#[test]
fn unchanged_entries_do_not_trigger_network_checks() {
    let s = Sandbox::new();
    fs::write(s.0.join("base.toml"), CONFIG).unwrap();
    let r = s.run(CONFIG, &["check-connectivity", "--baseline", "base.toml"]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(String::from_utf8_lossy(&r.stdout).contains("0 new/changed"));
    assert!(!s.0.join("unused-lock").exists());
}

#[test]
fn private_endpoint_is_advisory_failure_without_metric_writes() {
    let s = Sandbox::new();
    let r = s.run(
        &CONFIG.replace("rpc.example.org", "127.0.0.1"),
        &["check-connectivity"],
    );
    assert!(!r.status.success());
    assert!(String::from_utf8_lossy(&r.stdout).contains("non-public address"));
    assert!(!s.0.join("unused-metrics").exists());
    assert!(!s.0.join("unused-lock").exists());
}

#[test]
fn eth_http_endpoint_validation_and_private_refusal() {
    let s = Sandbox::new();
    let eth_cfg = "output_path='unused-metrics'\nlock_path='unused-lock'\n[[tenders]]\nid='6'\nstart='2027-01-01'\nend='2027-07-01'\n[[endpoints]]\nurl='https://eth.example.org'\nnetwork='polkadot-assethub-eth'\nzone='ap-southeast'\nflavor='eth'\ntenders=['6']\n";
    let ok = s.run(eth_cfg, &["validate-config"]);
    assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));

    let bad_scheme = eth_cfg.replace("https://", "wss://");
    let bad = s.run(&bad_scheme, &["validate-config"]);
    assert!(!bad.status.success(), "unexpectedly accepted {bad_scheme}");

    let private = eth_cfg.replace("eth.example.org", "127.0.0.1");
    let r = s.run(&private, &["check-connectivity"]);
    assert!(!r.status.success());
    assert!(String::from_utf8_lossy(&r.stdout).contains("non-public address"));
    assert!(!s.0.join("unused-metrics").exists());
    assert!(!s.0.join("unused-lock").exists());
}
