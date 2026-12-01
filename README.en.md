# Together

**Use multiple computers as one: shared keyboard/mouse + screen projection + task-switcher-style display switching.**

Together is an open-source derivative of [Oink](https://github.com/oinkvm/oink) (a peer-to-peer cross-platform software KVM), incorporating architectural and implementation references from [CrossDesk](https://github.com/kunkundi/crossdesk) and [MiniRTC](https://github.com/kunkundi/minirtc) for screen capture, hardware video coding, and low-latency streaming across macOS and Windows.

> [!IMPORTANT]
> Together is an independent derivative project modified from Oink. It is **not** an official Oink product and is not affiliated with or endorsed by the original Oink author.

## Current Status (M0–M6 Completed)

The repository has completed local implementation and integration across milestones **M0–M6**:

- **M0 (Fork & Runtime Isolation)**: Feature parity with Oink v0.3.7 for LAN keyboard/mouse/trackpad sharing, clipboard sync, drag-and-drop files, and audio routing, with isolated runtime identity (bundle ID `io.github.littepointr.together`, mDNS service `_together._udp`, ALPN `together-wire/1` and `together-low/1`, default port `47490`, separate data/cache/log directories, and Windows service/registry identifiers). Upstream auto-update checks, sponsor manifest fetching, and default telemetry reporting are disabled.
- **M1–M2 (Loopback & Streaming)**: Added `together-codec`, `together-video`, and `together-capture` for OpenH264/VideoToolbox encoding, decoding, frame sync, and low-latency screen streaming.
- **M3–M4 (Portal Input & Task Switcher)**: Added Portal remote cursor mapping and a cross-device task-switcher workflow.
- **M5 (Windows Support & Packaging)**: Added Windows capture, virtual display integration, and packaging pipeline support.
- **M6 (Virtual Display & Window Capture)**: Added `together-virtual-display` headless virtual displays, macOS/Windows window-level capture & switching, full `Together` brand assets/copy, and macOS permission prompt handling fixes.

## Documentation

- [中文主页 (README.md)](README.md)
- [Architecture](docs/together/ARCHITECTURE.md)
- [Roadmap](docs/together/ROADMAP.md)
- [M1: Loopback Verification](docs/together/M1-LOOPBACK.md)
- [M2: Low-Latency Screen Streaming](docs/together/M2-STREAMING.md)
- [M3: Portal Remote Input](docs/together/M3-PORTAL-INPUT.md)
- [M4: Cross-Device Task Switcher](docs/together/M4-TASK-SWITCHER.md)
- [M5: Windows Support](docs/together/M5-WINDOWS.md)
- [M6: Virtual Display & Window Capture](docs/together/M6-VIRTUAL-DISPLAY-AND-WINDOWS.md)
- [Licensing & Porting Policy](docs/together/LICENSING.md)
- [Rebrand Inventory](docs/together/rebrand-inventory.md)
- [Upstream Sync Guide](UPSTREAM.md)
- [Modifications Log](MODIFICATIONS.md)
- [Acknowledgements](ACKNOWLEDGEMENTS.md)
- [Archived Upstream Oink READMEs](docs/upstream/oink/README.md)

## Build & Test

Prerequisites:

- Rust toolchain pinned by [rust-toolchain.toml](rust-toolchain.toml) (`1.99.0` with `rustfmt` and `clippy`)
- Node.js and npm (see [package.json](package.json); pass `--engine-strict=false` if your local Node 24 patch version differs)
- macOS 14.2+ or Windows 10 (1809+) / Windows 11

```bash
cargo check --workspace --all-targets
cargo test -p oink-protocol -p oink-network -p oink-foundation -p oink-update -p oink-routing -p oink-display -p oink-autostart

npm ci --engine-strict=false
npm run -w apps/oink typecheck
npm run -w apps/oink test

python3 -m unittest discover -s packaging/tests -p 'test_macos_content.py' -v
```

> Note: Quit any running upstream `Oink.app` before testing Together on the same Mac so system-level input event taps do not contend.

## Acknowledgements

- **[Oink](https://github.com/oinkvm/oink)** by Hachiwii — upstream codebase providing the P2P mesh, input routing, display layout model, clipboard/file sharing, and audio routing.
- **[CrossDesk](https://github.com/kunkundi/crossdesk)** by kunkundi — implementation reference for ScreenCaptureKit / WGC / DXGI screen capture and remote desktop UX.
- **[MiniRTC](https://github.com/kunkundi/minirtc)** by kunkundi — implementation reference for VideoToolbox / WMF hardware codecs, congestion control, and FEC.
- **[oink-ui](https://github.com/oinkvm/oink-ui)** — UI component library used by the desktop app.

See [ACKNOWLEDGEMENTS.md](ACKNOWLEDGEMENTS.md) for pinned commits and license details.

## License

Together's original and modified material is licensed under [GPL-3.0-only](LICENSE), subject to upstream Oink's [additional terms](LICENSE-ADDITIONAL-TERMS.md) (retaining attribution, marking modifications, and no endorsement/promotion using the Oink name). See [NOTICE](NOTICE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for third-party notices.
