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

## Reprise (handoff 2026-12-20, written before a /clear)

**Where things stand.** Git repo `main`, 7 commits, pushed to the PRIVATE repo `sukoshi1507/ZeroLab` (stays private until the Store publication, owner's decision). Identity: `sukoshi1507 <17269210+sukoshi1507@users.noreply.github.com>`. Last green state before the pages work: fmt, clippy -D warnings, 353 tests. Packages built so far: rev1..rev4 in `dist/` (ignored by git); the device (installed rev2) has `/tmp/zerolab.deb` = rev4, **not installed**: `sudo` needs the owner.

**Pages are done, committed and pushed** (2026-12-20, 94+185+58 tests, PNGs looked at: Tab next page, `,` previous page, 1-9 go to page N, L grid/list, `page` name in the config, `N/M` in the title bar, 6 tiles per page at 320x170 and 9 at 320x240, `--demo --page N`). Footers at 320x170 no longer show K and E hints on the dashboard (no room): they are in the help (H). The working tree was clean after the push. Packages: rev5 = everything up to the pages; it was copied to the device as `/tmp/zerolab.deb` if the device was reachable (not installed).

**Then, in order.** (1) Commit messages are drafted by a DeepSeek agent that only writes a text file (the owner's wish); git itself is done by Claude, never by an agent: it needs the owner's GitHub session. (2) Ask the owner to `sudo apt install /tmp/zerolab.deb` and test with the screen in view: arrows F Z X C, K test, F2 language, S services (create a Home Assistant token from the device), P entity picker, actions (`"actions": true` + double press), pages, E external screen, light theme (T). Then read `~/.local/share/zerolab/zerolab.log` over ssh for fps and draw times. (3) Before any Store publication: real icon (current one is generated), screenshots in `screenshot/`, a real `description` in `app-builder.json` (still "TODO"), locales ja/zh, a short video; `czdev publish` / tags / releases ONLY on the owner's explicit decision.

**Done and checked on real servers (2026-12-19/20).** Home Assistant long-lived token creation (login flow + websocket, `cargo run -p zerolab-core --example ha_token`) and Proxmox sign-in + widget (`--example signin`, `ZL_KIND=proxmox`), both by the owner with credentials typed at run time. The owner tried the device (rev1..rev3): grid, colours, accents, keys, external screen OK.
**Never tried on a real server:** TrueNAS sign-in and widget, pihole, adguard, docker, uptime_kuma, servarr, prowlarr, qbittorrent, jellyseerr/overseerr, speedtest (unit bytes/s assumed, `API_SPEED_TO_MBPS`), tls_cert, the http JSON widget, the actions, `wss://` (via `openssl s_client`), `zerolab --add`. Not measured: fps on the device.

**Working method that worked.** Parallel DeepSeek agents, one batch = disjoint files (list them in the prompt, forbid git, ask for fmt/clippy/tests and for LOOKING at the PNGs), Claude re-reads everything before accepting. Launch: `opencode run --agent build --auto -m onion/opencode/deepseek-v4.1-flash-free "<prompt>" > /tmp/claude-1000/zl/<name>.out 2>&1 &`. Tell each agent to use `CARGO_TARGET_DIR=/tmp/claude-1000/zl/<name>`, `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0` and to delete that dir at the end: **/tmp has a tight quota** (a full /tmp made 13 tests fail with "Disk quota exceeded": clean `/tmp/claude-1000/zl/*/` build dirs first when tests fail oddly). Fake servers hid a real bug once (HA `client_icon` must be a string): prefer a real-server run when one is available.

**Device facts.** aarch64 Debian 13, `curl` 8.14.1 (the CLI has no websocket), `openssl` 3.5, `fonts-noto-cjk` present. The address is NEVER written in a versioned file: ask the owner each session (a `ssh` login exists with keys; `sudo` asks a password). An app must be launched from the launcher, not from ssh. Keys on the Cardputer: arrows are Fn+F/Z/X/C (up/left/down/right); plain F Z X C also move; the connection test is K; Esc long is reserved to the OS.
