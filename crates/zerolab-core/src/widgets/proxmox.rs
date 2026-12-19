//! `proxmox` widget: cluster resources from `GET /api2/json/cluster/resources` with an API token.
use crate::http::{Http, Request};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde::Deserialize;

/// Proxmox VE tile. `url` is the web root (`https://pve.example.test:8006`).
pub struct Proxmox {
    pub name: String,
    pub url: String,
    /// `USER@REALM`, e.g. `root@pam`.
    pub user: String,
    /// API token name (`NAME` in `PVEAPIToken=USER@REALM!NAME=SECRET`).
    pub token_name: String,
    pub secret: String,
    /// Accept a self-signed certificate: Proxmox ships one, so this defaults to true.
    pub insecure: bool,
}

impl Default for Proxmox {
    fn default() -> Self {
        Self {
            name: String::new(),
            url: String::new(),
            user: String::new(),
            token_name: String::new(),
            secret: String::new(),
            insecure: true,
        }
    }
}

impl Proxmox {
    pub fn new(
        name: impl Into<String>,
        url: impl Into<String>,
        user: impl Into<String>,
        token_name: impl Into<String>,
        secret: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            url: url.into(),
            user: user.into(),
            token_name: token_name.into(),
            secret: secret.into(),
            ..Self::default()
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ClusterResources {
    data: Vec<Resource>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Resource {
    #[serde(rename = "type")]
    kind: String,
    node: String,
    id: String,
    vmid: Option<u64>,
    name: String,
    storage: String,
    status: String,
    cpu: Option<f64>,
    maxcpu: Option<f64>,
    mem: Option<f64>,
    maxmem: Option<f64>,
    disk: Option<f64>,
    maxdisk: Option<f64>,
}

fn fmt_pct(pct: f64) -> String {
    if (pct - pct.round()).abs() < 0.05 {
        format!("{pct:.0}")
    } else {
        format!("{pct:.1}")
    }
}

fn gib(bytes: f64) -> String {
    let v = if bytes.is_finite() && bytes > 0.0 { bytes / 1_073_741_824.0 } else { 0.0 };
    format!("{v:.1}")
}

fn non_empty<'a>(s: &'a str, fallback: &'static str) -> &'a str {
    let t = s.trim();
    if t.is_empty() {
        fallback
    } else {
        t
    }
}

fn tile(resources: &[Resource]) -> WidgetState {
    let mut node_total = 0usize;
    let mut node_online = 0usize;
    let mut node_offline = false;
    let mut vm_total = 0usize;
    let mut vm_running = 0usize;
    let mut ct_total = 0usize;
    let mut ct_running = 0usize;
    let mut cpu_weighted = 0.0f64;
    let mut cpu_weight = 0.0f64;
    let mut node_lines = Vec::new();
    let mut guest_lines = Vec::new();
    let mut storage_lines = Vec::new();
    let mut storage_warn = false;

    for r in resources {
        match r.kind.as_str() {
            "node" => {
                node_total += 1;
                let online = r.status.eq_ignore_ascii_case("online");
                let health = if online { Health::Ok } else { Health::Down };
                if online {
                    node_online += 1;
                } else {
                    node_offline = true;
                }
                let cpu_frac = r.cpu.unwrap_or(0.0).clamp(0.0, 1.0);
                if online {
                    let weight = r.maxcpu.filter(|w| w.is_finite() && *w > 0.0).unwrap_or(1.0);
                    cpu_weighted += cpu_frac * weight;
                    cpu_weight += weight;
                }
                let label = if !r.node.trim().is_empty() {
                    r.node.trim()
                } else if !r.name.trim().is_empty() {
                    r.name.trim()
                } else {
                    "?"
                };
                let status = non_empty(&r.status, "unknown");
                let text = format!(
                    "node {label} · {status} · {} % CPU · {}/{} GiB",
                    fmt_pct(cpu_frac * 100.0),
                    gib(r.mem.unwrap_or(0.0)),
                    gib(r.maxmem.unwrap_or(0.0)),
                );
                node_lines.push(Line { text, health });
            }
            "qemu" | "lxc" => {
                let is_vm = r.kind == "qemu";
                let running = r.status.eq_ignore_ascii_case("running");
                if is_vm {
                    vm_total += 1;
                    if running {
                        vm_running += 1;
                    }
                } else {
                    ct_total += 1;
                    if running {
                        ct_running += 1;
                    }
                }
                let kind = if is_vm { "VM" } else { "CT" };
                let id = match r.vmid {
                    Some(v) => v.to_string(),
                    None => r.id.rsplit('/').next().unwrap_or("").to_string(),
                };
                let status = non_empty(&r.status, "unknown");
                let node = non_empty(&r.node, "-");
                let name = r.name.trim();
                let text = if name.is_empty() {
                    format!("{kind} {id} · {status} · {node}")
                } else {
                    format!("{kind} {id} {name} · {status} · {node}")
                };
                guest_lines.push(Line { text, health: if running { Health::Ok } else { Health::Warn } });
            }
            "storage" => {
                let name = if !r.storage.trim().is_empty() {
                    r.storage.trim()
                } else if !r.name.trim().is_empty() {
                    r.name.trim()
                } else if !r.id.trim().is_empty() {
                    r.id.trim()
                } else {
                    "?"
                };
                let node = non_empty(&r.node, "-");
                let used = r.disk.unwrap_or(0.0).max(0.0);
                let total = r.maxdisk.unwrap_or(0.0).max(0.0);
                let mut health =
                    if !r.status.trim().is_empty() && !r.status.eq_ignore_ascii_case("available") { Health::Warn } else { Health::Ok };
                let text = if total > 0.0 {
                    let pct = (used / total * 100.0).clamp(0.0, 100.0);
                    if pct > 90.0 {
                        health = worse(health, Health::Warn);
                    }
                    format!("storage {name} on {node} · {} % · {}/{} GiB", fmt_pct(pct), gib(used), gib(total))
                } else {
                    format!("storage {name} on {node} · usage unknown")
                };
                if health == Health::Warn {
                    storage_warn = true;
                }
                storage_lines.push(Line { text, health });
            }
            _ => {}
        }
    }

    let cluster_cpu = if cpu_weight > 0.0 { cpu_weighted / cpu_weight * 100.0 } else { 0.0 };
    let health = if node_offline {
        Health::Down
    } else if storage_warn {
        Health::Warn
    } else {
        Health::Ok
    };
    let mut lines = Vec::with_capacity(node_lines.len() + guest_lines.len() + storage_lines.len());
    lines.extend(node_lines);
    lines.extend(guest_lines);
    lines.extend(storage_lines);
    WidgetState {
        health,
        main: format!("{} % CPU", fmt_pct(cluster_cpu)),
        detail: format!("{node_online}/{node_total} nodes · {vm_running}/{vm_total} VM · {ct_running}/{ct_total} CT"),
        lines,
    }
}

fn worse(a: Health, b: Health) -> Health {
    match (a, b) {
        (Health::Down, _) | (_, Health::Down) => Health::Down,
        (Health::Warn, _) | (_, Health::Warn) => Health::Warn,
        _ => Health::Ok,
    }
}

impl Widget for Proxmox {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let req = Request {
            method: "GET",
            url: format!("{base}/api2/json/cluster/resources"),
            headers: vec![("Authorization".to_string(), format!("PVEAPIToken={}!{}={}", self.user, self.token_name, self.secret))],
            insecure: self.insecure,
            ..Default::default()
        };
        let reply = match http.send(&req) {
            Ok(r) => r,
            Err(e) => return WidgetState::down(e),
        };
        if matches!(reply.status, 401 | 403) {
            return WidgetState::down("authentication failed");
        }
        if !(200..300).contains(&reply.status) {
            return WidgetState::down(format!("HTTP {}", reply.status));
        }
        let resources: ClusterResources = match serde_json::from_str(&reply.body) {
            Ok(r) => r,
            Err(e) => return WidgetState::down(format!("bad JSON: {e}")),
        };
        tile(&resources.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::sync::Mutex;

    const RESOURCES: &str = r#"{
        "data": [
            {"id":"node/pve1","type":"node","node":"pve1","status":"online","cpu":0.10,"maxcpu":8,"mem":8589934592,"maxmem":34359738368},
            {"id":"node/pve2","type":"node","node":"pve2","status":"online","cpu":0.40,"maxcpu":4,"mem":4294967296,"maxmem":17179869184},
            {"id":"qemu/100","type":"qemu","vmid":100,"name":"web","node":"pve1","status":"running"},
            {"id":"qemu/101","type":"qemu","vmid":101,"name":"db","node":"pve2","status":"stopped"},
            {"id":"lxc/200","type":"lxc","vmid":200,"name":"dns","node":"pve1","status":"running"},
            {"id":"storage/pve1/local","type":"storage","node":"pve1","storage":"local","status":"available","disk":42949672960,"maxdisk":107374182400},
            {"id":"pool/pve1","type":"pool","pool":"dev"}
        ]
    }"#;

    const STORAGE_EXACTLY_90: &str = r#"{"data":[
        {"id":"node/pve1","type":"node","node":"pve1","status":"online","cpu":0.5,"maxcpu":2},
        {"id":"storage/pve1/local","type":"storage","node":"pve1","storage":"local","status":"available","disk":96636764160,"maxdisk":107374182400}
    ]}"#;

    const STORAGE_FULL: &str = r#"{"data":[
        {"id":"node/pve1","type":"node","node":"pve1","status":"online","cpu":0.5,"maxcpu":2},
        {"id":"storage/pve1/local","type":"storage","node":"pve1","storage":"local","status":"available","disk":103079215104,"maxdisk":107374182400}
    ]}"#;

    const OFFLINE_NODE: &str = r#"{"data":[
        {"id":"node/pve1","type":"node","node":"pve1","status":"online","cpu":0.2,"maxcpu":2},
        {"id":"node/pve2","type":"node","node":"pve2","status":"offline","cpu":0.9,"maxcpu":4},
        {"id":"storage/pve1/local","type":"storage","node":"pve1","storage":"local","status":"available","disk":960,"maxdisk":1000}
    ]}"#;

    const URL: &str = "http://pve.test:8006";
    const PATH: &str = "/api2/json/cluster/resources";

    fn widget() -> Proxmox {
        Proxmox::new("pve", URL, "root@pam", "dashboard", "test-secret")
    }

    fn header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
        req.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    struct Spy {
        fake: Fake,
        log: Mutex<Vec<Request>>,
    }

    impl Spy {
        fn new(answers: Vec<(&'static str, u16, &'static str)>) -> Self {
            Self { fake: Fake(answers), log: Mutex::new(Vec::new()) }
        }

        fn requests(&self) -> Vec<Request> {
            self.log.lock().expect("spy log").clone()
        }
    }

    impl Http for Spy {
        fn send(&self, req: &Request) -> Result<Response, String> {
            self.log.lock().expect("spy log").push(req.clone());
            self.fake.send(req)
        }
    }

    #[test]
    fn ok_tile_computes_weighted_cpu_and_lists_nodes_guests_storage() {
        let mut w = widget();
        let spy = Spy::new(vec![(PATH, 200, RESOURCES)]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);
        // (0.10*8 + 0.40*4) / 12 = 20 %
        assert_eq!(st.main, "20 % CPU");
        assert_eq!(st.detail, "2/2 nodes · 1/2 VM · 1/1 CT");
        assert_eq!(st.lines.len(), 6);
        assert_eq!(st.lines[0].text, "node pve1 · online · 10 % CPU · 8.0/32.0 GiB");
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].text, "node pve2 · online · 40 % CPU · 4.0/16.0 GiB");
        assert_eq!(st.lines[2].text, "VM 100 web · running · pve1");
        assert_eq!(st.lines[2].health, Health::Ok);
        assert_eq!(st.lines[3].text, "VM 101 db · stopped · pve2");
        assert_eq!(st.lines[3].health, Health::Warn);
        assert_eq!(st.lines[4].text, "CT 200 dns · running · pve1");
        assert_eq!(st.lines[4].health, Health::Ok);
        assert_eq!(st.lines[5].text, "storage local on pve1 · 40 % · 40.0/100.0 GiB");
        assert_eq!(st.lines[5].health, Health::Ok);
        assert_eq!(w.name(), "pve");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, format!("{URL}{PATH}"));
        assert_eq!(header(&reqs[0], "Authorization"), Some("PVEAPIToken=root@pam!dashboard=test-secret"));
        assert!(reqs[0].insecure, "insecure by default");
        assert!(reqs[0].body.is_none());
        assert!(reqs[0].unix_socket.is_none());

        // The constructor defaults to insecure; clearing it is passed through, and a trailing slash is ignored.
        w.insecure = false;
        w.url = format!("{URL}/");
        let spy = Spy::new(vec![(PATH, 200, RESOURCES)]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);
        let reqs = spy.requests();
        assert_eq!(reqs[0].url, format!("{URL}{PATH}"));
        assert!(!reqs[0].insecure);
        assert!(Proxmox::default().insecure);
    }

    #[test]
    fn storage_above_90_percent_warns_but_exactly_90_does_not() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![(PATH, 200, STORAGE_FULL)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "50 % CPU");
        assert_eq!(st.detail, "1/1 nodes · 0/0 VM · 0/0 CT");
        assert_eq!(st.lines.len(), 2);
        assert_eq!(st.lines[1].text, "storage local on pve1 · 96 % · 96.0/100.0 GiB");
        assert_eq!(st.lines[1].health, Health::Warn);

        let st = w.fetch(&Fake(vec![(PATH, 200, STORAGE_EXACTLY_90)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.lines[1].health, Health::Ok);
        assert_eq!(st.lines[1].text, "storage local on pve1 · 90 % · 90.0/100.0 GiB");
    }

    #[test]
    fn offline_node_is_down_even_with_full_storage() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![(PATH, 200, OFFLINE_NODE)]));
        assert_eq!(st.health, Health::Down);
        // Only the online node contributes to cluster CPU.
        assert_eq!(st.main, "20 % CPU");
        assert_eq!(st.detail, "1/2 nodes · 0/0 VM · 0/0 CT");
        assert_eq!(st.lines.len(), 3);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].text, "node pve2 · offline · 90 % CPU · 0.0/0.0 GiB");
        assert_eq!(st.lines[1].health, Health::Down);
        assert_eq!(st.lines[2].health, Health::Warn);
    }

    #[test]
    fn missing_fields_and_empty_cluster_are_tolerated() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![(PATH, 200, r#"{"data":[{"type":"node","node":"pve1","status":"online"}]}"#)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0 % CPU");
        assert_eq!(st.detail, "1/1 nodes · 0/0 VM · 0/0 CT");
        assert_eq!(st.lines[0].text, "node pve1 · online · 0 % CPU · 0.0/0.0 GiB");

        let st = w.fetch(&Fake(vec![(PATH, 200, r#"{"data":[]}"#)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0 % CPU");
        assert_eq!(st.detail, "0/0 nodes · 0/0 VM · 0/0 CT");
        assert!(st.lines.is_empty());
    }

    #[test]
    fn http_and_json_errors_are_down() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "unreachable");
        assert!(st.lines.is_empty());

        let st = w.fetch(&Fake(vec![(PATH, 401, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![(PATH, 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "HTTP 500");

        let st = w.fetch(&Fake(vec![(PATH, 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("bad JSON:"), "{}", st.detail);
    }
}
