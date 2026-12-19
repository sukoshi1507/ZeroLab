# ZeroLab - working notes (created 2026-12-19)

Rust equivalent of LabDash (Moo93egy/cardputer-zero-apps/homelab-dashboard, C++/LVGL, MIT). Read `../NOTES-2026-12-19.md` first
(platform, conventions), `../ECRAN-EXTERNE-2026-12-19.md` only if the external screen is wanted.

## Layout (workspace, template of ZeroTivi/ZerOutrun)
- `zerolab-core`: `http` (bounded external `curl`, `Fake` for tests), `widget` (`Health`, `WidgetState`, `Widget::fetch`), `widgets/` (one file per service).
- `zerolab-ui`: tiles, detail, Services screens, i18n (to write; render on a canvas of any size, 320x170 first).
- `zerolab-app`: loop, keyboard, one poller thread per widget (to write). `zerostack-platform` is a copy of `ZeroAIComposer/crates/zerostack-platform` (canvas, fb, gh0st, input, screenshot): do not edit, do not take `gh0st.rs` from zerocart.

## Commands
`cargo fmt --all && cargo clippy --all-targets --locked -- -D warnings`, `cargo test --release`, `packaging/check-version.sh`, `packaging/build-deb.sh`.
State 2026-12-19 (evening): 19 widget types (http, tcp, pihole, adguard, docker, uptime_kuma, proxmox, homeassistant, truenas, speedtest, tls_cert, sonarr/radarr/lidarr/readarr, prowlarr, qbittorrent, jellyseerr/overseerr), detail + connection test (K), external screen wired (E, confirmation, companion view at 10 Hz, stats in the log), 4 languages. All written by DeepSeek agents, reread by Claude: fmt, clippy -D warnings, 200+ tests, PNGs looked at. Device (rev1) tried by the owner: grid, colours, sharpness, accents, keys OK; arrows are Fn+F(up) Z(left) X(down) C(right): plain letters F Z X C map to arrows (rev3); the connection test moved from C to K; external screen OK on the panel (owner). Services wizard (key S) written: Proxmox and TrueNAS sign-in create a token or key, Home Assistant creates a long-lived token over a std websocket client (`ws.rs`, `ha_token.rs`; `wss` goes through `openssl s_client`), token creation checked end to end against a real Home Assistant on 2026-12-19 (the fake server had hidden a bug: client_icon must be a string); `wss` and Proxmox/TrueNAS sign-in still only tested against fakes (`cargo run -p zerolab-core --example ha_token`). UI follows the ZeroStack family look (warm dark palette, frame with cream outline/red band/gold studs, title bar with F2 + language code, key-cap footer); light theme = same structure in white and green; F2 cycles fr/en/ja/zh and the choice (with the theme) is kept in settings.json; priority --lang/--theme > settings.json > config.json > default. NOT done: servarr/qbittorrent/requests/speedtest never tried on real servers, cadence on the device unmeasured. Assumptions to check: Speedtest Tracker download/upload unit (bytes/s assumed, `API_SPEED_TO_MBPS`). The device's curl (8.14) supports ws/wss: a websocket transport for TrueNAS/HA is possible. `packaging/icon.png` is a placeholder.

## Plan (proposed order)
1. Config: JSON with comments (`$ZEROLAB_CONFIG`, `~/.config/zerolab/config.json`, `/etc/zerolab/`), error tile for a bad widget. Credentials in files mode 600, never versioned.
2. Poller (thread per widget, `Arc<Mutex<WidgetState>>`), `--demo` with sample answers in `assets/demo/` and `--png` for deterministic captures.
3. UI: grid (6 tiles) / list (7 rows), detail, help, themes; fonts via `ab_glyph`+`memmap2` on NotoSansCJK (see ZeroTivi/ZeroJanKenPon) for FR/EN/JA/ZH.
4. Widgets, simple to hard: http, tcp, pihole (v6 session + v5), adguard, uptime_kuma, docker (TCP, unix://), servarr x5, qbittorrent, jellyseerr/overseerr, proxmox (API token, `-k`), homeassistant, truenas (**websocket**).
5. On-device sign-in wizard (Proxmox, HA, TrueNAS) creating a token, `services.json` mode 600, 2FA.
6. Actions needing a double key press (pause blocking, alt speed).

## Decisions (owner, 2026-12-19)
- **No websocket client at first.** Home Assistant: REST (`/api/states`, `/api/config`). TrueNAS: REST v2.0 (works on 25.04, deprecated, removal announced for a later release) behind a `Transport` trait, so a websocket (JSON-RPC) transport can replace it when needed. Check on the device whether its `curl` has `--ws`; if not, a rustls client would be the next step (needs a C compile for `ring`: `aarch64-linux-gnu-gcc` exists). Recommended: REST now, decide websocket when REST breaks.
- **Four languages** (fr, en, ja, zh): fonts via `ab_glyph`+`memmap2` on NotoSansCJK, `Depends: fonts-noto-cjk`; copy `font.rs`/`i18n.rs` pattern from ZeroTivi.
- **Licence**: MIT, LabDash's text in `THIRD_PARTY.md`. Copy no code anyway: rewrite from the README.
- **External screen** as in ZeroTivi/ZerOutrun: `crates/zerolab-ext` (copy of `zeroutrun-ext`: panel, 5 V rail with 5 s cool-down, hardware) is in place. Still to write in the app: `ext.rs` (switch key E, worker thread, confirmation, one picture in flight), settings `output`/`ext_confirmed`, a built-in-screen companion view at 10 Hz (SPI bus shared) - take `ZerOutrun/crates/zeroutrun-app/src/ext.rs` as the model. Render at 320x240 with the same UI code (size-independent layout). A dashboard suits the external screen well: more tiles per page. `permissions.external_display` is set to true when it ships.
- Name `ZeroLab`, share_code `ZLAB`: still proposals. `packaging/icon.png` is a generated placeholder.

## Open
- Pi-hole session ids must be released (DELETE /api/auth) or Pi-hole runs out of seats. Docker unix socket: `curl --unix-socket`. TLS: `-k` per widget by default (self-signed), option "must be valid".

## Rules
Never commit the device address, tokens, passwords. Test on device with the owner looking. Publish (`czdev`, tags, push) only on explicit decision. Reread agent work (fmt, clippy, tests, render).
