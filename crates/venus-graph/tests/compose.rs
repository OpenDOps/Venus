//! ss-cluster step-compose.
//! Profile off: default `docker compose` does not start the six SurrealDB processes.
//! Six processes: `--profile graph` makes :28730, :28731, :28732, :28733, :28734,
//! and :28735 healthy at 1g each (scale-audit L20: all six, with their `-init`
//! services, are asserted; before, three of them were).
//! Independent disk: a row on :28731 survives a recreate of :28732.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use venus_graph::SURREAL_IMAGE;

/// The SurrealDB services of profile `graph`: the service, its loopback port,
/// and the named volume it alone mounts at `/data`.
const SERVICES: [(&str, u16, &str); 6] = [
    ("surreal-graph", 28730, "surreal-graph-data"),
    ("surreal-graph-1", 28734, "surreal-graph-1-data"),
    ("surreal-graph-2", 28735, "surreal-graph-2-data"),
    ("surreal-search-0", 28731, "surreal-search-0-data"),
    ("surreal-search-1", 28732, "surreal-search-1-data"),
    ("surreal-search-2", 28733, "surreal-search-2-data"),
];
const ONE_GIB: &str = "1073741824";
const CACHE: &str = "64MB";
/// The SurrealDB image's own user; a service must not override it with root.
const IMAGE_USER: &str = "65532";

fn service_names() -> Vec<&'static str> {
    SERVICES.iter().map(|(service, _, _)| *service).collect()
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn docker(args: &[&str]) -> Output {
    Command::new("docker")
        .args(args)
        .current_dir(repo_root())
        .output()
        .unwrap_or_else(|err| panic!("docker {}: {err}", args.join(" ")))
}

fn compose(args: &[&str]) -> String {
    let mut full = vec!["compose"];
    full.extend_from_slice(args);
    let out = docker(&full);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "docker {} failed\n{stderr}\n{stdout}",
        full.join(" ")
    );
    stdout
}

fn service_lines(config_services: &str) -> Vec<&str> {
    config_services
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect()
}

/// The resolved configuration of profile `graph`, as `compose config` prints
/// it in JSON: one object per service, the `-init` ones included.
fn graph_config() -> serde_json::Value {
    let with = compose(&["--profile", "graph", "config", "--format", "json"]);
    serde_json::from_str(&with).unwrap_or_else(|err| panic!("compose config json: {err}"))
}

fn service_of<'a>(config: &'a serde_json::Value, service: &str) -> &'a serde_json::Value {
    config["services"].get(service).unwrap_or_else(|| {
        panic!(
            "profile graph must define {service}: {}",
            config["services"]
        )
    })
}

/// Default `up` does not include the graph profile, and under the profile each
/// of the six SurrealDB services publishes one loopback port, mounts its own
/// named volume only, is capped at 1g with the 64MB block cache, runs as the
/// image user, and waits for an `-init` of the same profile that hands it `/data`.
#[test]
fn profile_off() {
    let file = include_str!("../../../docker-compose.yml");
    assert!(
        file.contains("profiles: [\"graph\"]"),
        "surreal services must sit on profile graph"
    );
    assert!(file.contains(SURREAL_IMAGE));
    assert!(file.contains("SURREAL_ROCKSDB_BLOCK_CACHE_SIZE: 64MB"));
    assert!(!file.contains("SURREAL_ROCKSDB_BLOCK_CACHE_SIZE: ${"));

    let plain = compose(&["config", "--services"]);
    let names = service_lines(&plain);
    for (service, _, _) in SERVICES {
        let init = format!("{service}-init");
        assert!(
            !names.contains(&service),
            "default compose config must not start {service}: {plain}"
        );
        assert!(
            !names.contains(&init.as_str()),
            "default compose config must not start {init}: {plain}"
        );
    }
    assert!(
        names.contains(&"postgres") && names.contains(&"hub") && names.contains(&"web"),
        "default path stays postgres hub web: {plain}"
    );

    let with = graph_config();
    let graph = serde_json::json!(["graph"]);
    for (service, port, volume) in SERVICES {
        let row = service_of(&with, service);
        assert_eq!(
            row["profiles"], graph,
            "{service} must sit on profile graph"
        );
        assert_eq!(row["image"], SURREAL_IMAGE, "{service} image");
        // Loopback-only publish of exactly its port, to the container's 8000.
        let ports = row["ports"]
            .as_array()
            .unwrap_or_else(|| panic!("{service} ports"));
        assert_eq!(ports.len(), 1, "{service} publishes one port: {ports:?}");
        assert_eq!(ports[0]["host_ip"], "127.0.0.1", "{service} host publish");
        assert_eq!(ports[0]["published"], port.to_string(), "{service} port");
        assert_eq!(ports[0]["target"], 8000, "{service} container port");
        // Its own named volume at /data, and no other.
        let mounts = row["volumes"]
            .as_array()
            .unwrap_or_else(|| panic!("{service} volumes"));
        assert_eq!(mounts.len(), 1, "{service} mounts one volume: {mounts:?}");
        assert_eq!(mounts[0]["source"], *volume, "{service} volume");
        assert_eq!(mounts[0]["target"], "/data", "{service} mount target");
        // The cap, the cache, and the image user.
        assert_eq!(row["mem_limit"], ONE_GIB, "{service} mem_limit");
        assert_eq!(
            row["environment"]["SURREAL_ROCKSDB_BLOCK_CACHE_SIZE"], CACHE,
            "{service} block cache"
        );
        assert!(
            row.get("user").is_none_or(serde_json::Value::is_null),
            "{service} must run as the image user, not as {:?}",
            row["user"]
        );
        // The -init service of the same profile hands /data to the image user.
        let init = format!("{service}-init");
        let hand = service_of(&with, &init);
        assert_eq!(hand["profiles"], graph, "{init} must sit on profile graph");
        assert_eq!(hand["volumes"][0]["source"], *volume, "{init} volume");
        assert_eq!(hand["network_mode"], "none", "{init} must have no network");
        assert!(hand["ports"].is_null(), "{init} must publish no port");
        assert_eq!(
            row["depends_on"][&init]["condition"], "service_completed_successfully",
            "{service} must wait for {init}"
        );
    }
    // Six volumes, all distinct.
    let mut volumes: Vec<&str> = SERVICES.iter().map(|(_, _, volume)| *volume).collect();
    volumes.sort_unstable();
    volumes.dedup();
    assert_eq!(
        volumes.len(),
        SERVICES.len(),
        "volumes must be distinct: {volumes:?}"
    );
}

/// `compose up --wait` fails at once on a container Docker still reports
/// `unhealthy` after an unpause, or whose name a removal from another test
/// binary still holds. Both clear within seconds.
fn graph_up(services: &[&str]) {
    let mut args = vec![
        "compose",
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "300",
    ];
    args.extend_from_slice(services);
    for attempt in 1..=5 {
        for service in services {
            wait_healthy(&format!("venus-{service}-1"));
        }
        let out = docker(&args);
        if out.status.success() {
            return;
        }
        assert!(
            attempt < 5,
            "docker {}\n{}\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        thread::sleep(Duration::from_secs(2));
    }
}

/// Docker reports a container `unhealthy` while paused and until its next probe
/// after unpause. `compose up --wait` fails on that instead of waiting.
fn wait_healthy(id: &str) {
    for _ in 0..60 {
        let out = docker(&[
            "inspect",
            "-f",
            "{{.State.Running}} {{if .State.Health}}{{.State.Health.Status}}{{end}}",
            id,
        ]);
        let text = String::from_utf8_lossy(&out.stdout);
        if text.trim() != "true unhealthy" {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn live_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

struct GraphProfile {
    volumes: Vec<String>,
}

fn surreal_volume_names() -> Vec<String> {
    compose(&["--profile", "graph", "config"])
        .lines()
        .filter_map(|line| {
            let name = line.trim().strip_prefix("name: ")?;
            name.contains("surreal-").then(|| name.to_string())
        })
        .collect()
}

fn assert_host_port_free(port: u16) {
    let out = docker(&["ps", "--format", "{{.Names}}\t{{.Ports}}"]);
    let text = String::from_utf8_lossy(&out.stdout);
    let needle = format!(":{port}->");
    let holders: Vec<_> = text
        .lines()
        .filter(|line| line.contains(&needle) && !line.starts_with("venus-surreal-"))
        .collect();
    assert!(
        holders.is_empty(),
        "host port {port} is already published; stop that container before this test:\n{}",
        holders.join("\n")
    );
}

impl GraphProfile {
    fn start() -> Self {
        for port in [28730u16, 28731, 28732, 28733, 28734, 28735] {
            assert_host_port_free(port);
        }
        let profile = Self {
            volumes: surreal_volume_names(),
        };
        graph_up(&service_names());
        profile
    }
}

impl Drop for GraphProfile {
    fn drop(&mut self) {
        let mut args = vec!["compose", "--profile", "graph", "rm", "-sfv"];
        args.extend_from_slice(&service_names());
        let _ = docker(&args);
        for volume in &self.volumes {
            let _ = docker(&["volume", "rm", volume]);
        }
    }
}

fn container_id(service: &str) -> String {
    compose(&["--profile", "graph", "ps", "-q", service])
        .trim()
        .to_string()
}

fn mount_volume(service: &str) -> String {
    let id = container_id(service);
    let out = docker(&[
        "inspect",
        "-f",
        "{{range .Mounts}}{{.Destination}} {{.Name}}\n{{end}}",
        &id,
    ]);
    assert!(out.status.success(), "inspect mounts {service}");
    let text = String::from_utf8_lossy(&out.stdout);
    let data = text
        .lines()
        .find(|line| line.starts_with("/data "))
        .unwrap_or_else(|| panic!("{service} has no /data mount: {text}"));
    data.trim_start_matches("/data ").trim().to_string()
}

fn memory_bytes(service: &str) -> String {
    let id = container_id(service);
    let out = docker(&["inspect", "-f", "{{.HostConfig.Memory}}", &id]);
    assert!(out.status.success(), "inspect memory {service}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn health_ok(port: u16) {
    let url = format!("http://127.0.0.1:{port}/health");
    let out = Command::new("curl")
        .args(["-sf", "--max-time", "5", &url])
        .output()
        .unwrap_or_else(|err| panic!("curl {url}: {err}"));
    assert!(
        out.status.success(),
        "{url} not healthy: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// :28730 through :28735 are healthy, 1g each, as the image user.
#[test]
fn three_processes() {
    let _guard = live_lock();
    let _profile = GraphProfile::start();
    for (service, port, _) in SERVICES {
        let status = compose(&[
            "--profile",
            "graph",
            "ps",
            "--format",
            "{{.Status}}",
            service,
        ]);
        assert!(status.contains("healthy"), "{service} status: {status}");
        assert_eq!(memory_bytes(service), ONE_GIB, "{service} mem_limit");
        health_ok(port);
        let user = docker(&[
            "inspect",
            "-f",
            "{{.Config.User}}",
            &container_id(service),
        ]);
        assert_eq!(
            String::from_utf8_lossy(&user.stdout).trim(),
            IMAGE_USER,
            "{service} must run as the image user, not root"
        );
        let init = compose(&[
            "--profile",
            "graph",
            "ps",
            "-a",
            "--format",
            "{{.Status}}",
            &format!("{service}-init"),
        ]);
        assert!(
            init.contains("Exited (0)"),
            "{service}-init must hand /data to {IMAGE_USER} and exit 0: {init}"
        );
    }
}

fn sql(port: u16, body: &str) -> String {
    let url = format!("http://127.0.0.1:{port}/sql");
    let out = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "10",
            "-u",
            "venus:venus",
            "-H",
            "Accept: application/json",
            "-H",
            "Content-Type: text/plain",
            "--data-binary",
            body,
            &url,
        ])
        .output()
        .unwrap_or_else(|err| panic!("curl {url}: {err}"));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "sql :{port} failed: {}\n{text}",
        String::from_utf8_lossy(&out.stderr)
    );
    text
}

/// A row written on :28731 is still there after :28732 is recreated, and :28732 never had it.
#[test]
fn independent_disk() {
    let _guard = live_lock();
    let profile = GraphProfile::start();
    assert_ne!(
        mount_volume("surreal-search-0"),
        mount_volume("surreal-search-1"),
        "search nodes must use different volumes: {:?}",
        profile.volumes
    );

    let write = "USE NS probe DB disk; UPSERT probe:keep SET ok = true;";
    let on_primary = sql(28731, write);
    assert!(
        on_primary.contains("\"status\":\"OK\"") && on_primary.contains("probe:keep"),
        "row missing on :28731: {on_primary}"
    );

    let on_other = sql(28732, "USE NS probe DB disk; SELECT * FROM probe:keep;");
    assert!(
        !on_other.contains("probe:keep"),
        ":28732 must not see :28731's row: {on_other}"
    );

    compose(&[
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "180",
        "--force-recreate",
        "surreal-search-1",
    ]);

    let after = sql(28731, "USE NS probe DB disk; SELECT * FROM probe:keep;");
    assert!(
        after.contains("\"status\":\"OK\"") && after.contains("probe:keep"),
        "row on :28731 did not survive recreate of :28732: {after}"
    );
}

/// Every one of the six services mounts a volume of its own, distinct from the
/// others' (scale-audit L20: before, only the two search nodes were compared),
/// and the graph copy nodes keep their disks apart the same way: a row on
/// :28734 is still there after :28735 is recreated, and :28735 never had it.
#[test]
fn six_distinct_volumes() {
    let _guard = live_lock();
    let _profile = GraphProfile::start();
    // Docker names a compose volume `{project}_{volume}`.
    let project: String = graph_config()["name"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!project.is_empty(), "compose config names no project");
    let mut mounted: Vec<(String, String)> = Vec::new();
    for (service, _, volume) in SERVICES {
        let name = mount_volume(service);
        assert_eq!(
            name,
            format!("{project}_{volume}"),
            "{service} must mount its own volume"
        );
        mounted.push((name, service.to_string()));
    }
    mounted.sort();
    let mut names: Vec<String> = mounted.iter().map(|(name, _)| name.clone()).collect();
    names.dedup();
    assert_eq!(
        names.len(),
        SERVICES.len(),
        "the six volumes must be distinct: {mounted:?}"
    );

    let write = "USE NS probe DB disk; UPSERT probe:graph SET ok = true;";
    let on_primary = sql(28734, write);
    assert!(
        on_primary.contains("\"status\":\"OK\"") && on_primary.contains("probe:graph"),
        "row missing on :28734: {on_primary}"
    );
    let on_other = sql(28735, "USE NS probe DB disk; SELECT * FROM probe:graph;");
    assert!(
        !on_other.contains("probe:graph"),
        ":28735 must not see :28734's row: {on_other}"
    );

    compose(&[
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "180",
        "--force-recreate",
        "surreal-graph-2",
    ]);

    let after = sql(28734, "USE NS probe DB disk; SELECT * FROM probe:graph;");
    assert!(
        after.contains("\"status\":\"OK\"") && after.contains("probe:graph"),
        "row on :28734 did not survive recreate of :28735: {after}"
    );
}
