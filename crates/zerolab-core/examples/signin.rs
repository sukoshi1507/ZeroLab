//! Real test of a sign-in (Proxmox or TrueNAS) and of the resulting widget, against a server.
//! `ZL_KIND=proxmox ZL_ADDR=https://host:8006 ZL_USER=root@pam ZL_PASS=... [ZL_OTP=123456] cargo run --release -p zerolab-core --example signin`
//! Prints the outcome and the tile, never the secret. Proxmox: the token `zerolab-<hostname>` stays on the server until you
//! delete it (Datacenter > Permissions > API Tokens).
use zerolab_core::config::{resolve_widgets, Config};
use zerolab_core::http::Curl;
use zerolab_core::services::{sign_in, AuthMode, Credentials, ServiceKind, SignIn};

fn main() {
    let get = |k: &str| std::env::var(k).unwrap_or_default();
    let Some(kind) = ServiceKind::from_id(&get("ZL_KIND")) else {
        println!("ZL_KIND must be proxmox, truenas or homeassistant");
        return;
    };
    let otp = get("ZL_OTP");
    let creds = Credentials {
        kind,
        name: "test".into(),
        address: get("ZL_ADDR"),
        user: get("ZL_USER"),
        secret: get("ZL_PASS"),
        mode: AuthMode::Password,
        otp: (!otp.is_empty()).then_some(otp),
        insecure: true,
    };
    let device = std::fs::read_to_string("/etc/hostname").unwrap_or_default().trim().to_string();
    match sign_in(&creds, &Curl, &device) {
        SignIn::NeedOtp => println!("two-factor code needed: set ZL_OTP"),
        SignIn::Failed(e) => println!("SIGN-IN FAILED: {e}"),
        SignIn::Done { config, note } => {
            println!("SIGN-IN OK. note: {}", if note.is_empty() { "-" } else { &note });
            let secret_len = config.token.as_deref().or(config.api_key.as_deref()).map_or(0, str::len);
            println!("widget type {}, secret kept: {} characters", config.kind, secret_len);
            let slots = resolve_widgets(&Config { widgets: vec![config], ..Config::default() });
            match &slots[0].outcome {
                Err(tile) => println!("widget did not build: {}", tile.detail),
                Ok(_) => {
                    let mut slots = slots;
                    if let Ok(w) = &mut slots[0].outcome {
                        let st = w.fetch(&Curl);
                        println!("TILE [{:?}] {} | {}", st.health, st.main, st.detail);
                        for l in st.lines.iter().take(8) {
                            println!("  [{:?}] {}", l.health, l.text);
                        }
                    }
                }
            }
        }
    }
}
