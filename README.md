<div align="center">

<img src="assets/nihility_logo.jpg" alt="Nihility Logo" width="160" />

# Nihility

**A lightweight, zero-log, pure-Rust private web browser.**

[![Rust](https://img.shields.io/badge/Rust-2021_Edition-7c5cff?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![Release](https://img.shields.io/github/v/release/xyanncat/Nihility?style=for-the-badge&color=9f8cff)](https://github.com/xyanncat/Nihility/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-10b981?style=for-the-badge)](LICENSE)
[![Security Policy](https://img.shields.io/badge/Security-Policy-8b5cf6?style=for-the-badge)](SECURITY.md)
[![Open In Colab](https://img.shields.io/badge/Colab-Build_%26_Test-f9ab00?style=for-the-badge&logo=googlecolab&logoColor=white)](https://colab.research.google.com/github/xyanncat/Nihility/blob/main/notebooks/nihility_colab_build.ipynb)

</div>

---

## Why Nihility?

Nihility is built from the ground up in pure Rust to stay **minimal, transparent, and private**:

- **Zero Disk Logs & Zero Telemetry** — Browsing history, blocked-domain counters, RAM cookies, `localStorage`, imported bookmarks, and logins stay strictly in RAM and vanish on exit or `nihility://clear-session`.
- **Built-In Privacy Shield** — Pre-dial and post-redirect blocking of ads, trackers, malware/cryptojacking, plaintext `http://`, and unsafe cross-origin leaks (`fetch()`, `<img>`, `<script>`, `<video>`/`<audio>`).
- **Sandboxed Pure-Rust Web Engine** — Pure-Rust HTML5 (`html5ever`), CSS Flexbox/Grid/Tables/Positioning/Rounded Corners/Opacity (`taffy`, `--*` vars, `@media`, `overflow` clipping, clipped `<iframe>`), `<canvas>` 2D rasterizer, animated GIF/WebP & SVG (`resvg` + `image`), sandboxed JS/ES-modules/WebAssembly (`boa_engine` + `wasmi` with step/fuel limits, multi-method `fetch()`, `WebSocket`, BOM/`crypto`/`Blob`/`DOMParser`/`indexedDB`), and progressive `Range` / HLS `.m3u8` / fragmented `MP4` / AV1/Opus/`Audio()` media playback (`rav1d-safe` + `opus-decoder` + `symphonia` + `rodio`, plus opt-in `--features h264`).
- **Developer Tools & Multi-Tab Shell** — Tabbed desktop shell (`winit` + `softbuffer`) with Element Picker, Network filter pills, and interactive JS Console REPL (`F12`).
- **Chrome & Brave Import** — One-click RAM import for Chromium `Bookmarks` JSON and RFC-4180 exported `Passwords.csv` vaults.

---

## Architecture

Nihility uses a clean, modular pure-Rust browser pipeline:

```mermaid
flowchart LR
    UI["ui.rs / main.rs / devtools.rs\nTabs, Chrome & DevTools"] --> Browser["browser.rs\nTabs & RAM Session"]
    Browser --> Shield["shield.rs\nAd / Malware / HTTPS Gate"]
    Shield --> Net["net.rs\nureq TLS + about: + file://"]
    Net --> DOM["dom.rs\nhtml5ever Arena DOM"]
    DOM --> Script["script.rs\nboa_engine JS + fetch + WASM"]
    Script --> DOM
    DOM --> Media["media.rs\nAV1 / Opus / MP4 + rodio"]
    DOM --> Style["style.rs\nUA + Vars + @media Cascade"]
    Style --> Layout["layout.rs\ntaffy + Position + Table + iframe"]
    Media --> Paint["paint.rs\nGlyphs, Images/SVG & Video"]
    Layout --> Paint
    Paint --> UI
    Import["importer.rs\nChrome / Brave Import"] --> Browser
```

| Module | Responsibility |
|---|---|
| [`src/net.rs`](src/net.rs) & [`src/ws.rs`](src/ws.rs) | `about:`, `file://`, and `http(s)://` fetching (`ureq`) with HTTP methods/header sanitizer, progressive `Range` streaming, CORS, and shielded `WebSocket` (`wss://`) |
| [`src/shield.rs`](src/shield.rs) | Pre-dial & post-redirect domain blocklist (ads, trackers, malware), HTTPS-only enforcement, origin isolation |
| [`src/dom.rs`](src/dom.rs) | Flat arena DOM (`NodeId`) via `html5ever`, selector queries, `classList`/DOM mutations, CSS/JS/media/iframe discovery |
| [`src/script.rs`](src/script.rs) | Per-tab sandboxed JS (`boa_engine`), ES `<script type="module">`, `wasmi`, async `fetch()`, `WebSocket`, `Audio()`, `crypto`/`URL`/`history`, `sessionStorage`/`document.cookie`, DOM/observers |
| [`src/media.rs`](src/media.rs) | Bounded pure-Rust media pipeline: `rav1d-safe` AV1, `opus-decoder` Opus, `matroska-demuxer`, ISO-BMFF & fragmented `MP4` (`moof`/`traf`), HLS `.m3u8`, `symphonia`, `rodio`, CI-verified `--features h264` |
| [`src/style.rs`](src/style.rs) | UA stylesheet, `--*`/`var()` custom properties, `@media` queries, selector specificity, Flexbox/Grid/position/table cascade |
| [`src/layout.rs`](src/layout.rs) | `taffy` Flexbox/Grid, `relative`/`absolute`/`fixed` positioning, `z-index`, `<table>` layout, clipped sandboxed `<iframe>`, hitboxes |
| [`src/image_cache.rs`](src/image_cache.rs) | Bounded RAM decoder/cache for PNG, JPEG, animated GIF/WebP sprites, and pure-Rust SVG (`resvg`) |
| [`src/forms.rs`](src/forms.rs) & [`src/cookies.rs`](src/cookies.rs) | Interactive HTML form state, two-way JS bindings, Vault autofill, clipboard ops, and RAM-only `SameSite`/`Secure` cookies |
| [`src/paint.rs`](src/paint.rs) | `fontdb` + `fontdue` glyph cache, embedded logo, image/animated/video frame blitting, clipped `softbuffer` canvas |
| [`src/devtools.rs`](src/devtools.rs) & [`src/importer.rs`](src/importer.rs) | Element Picker, computed styles, Network filter pills, Console REPL (`F12`), and Chrome/Brave `Bookmarks` + `Passwords.csv` RAM import |
| [`src/browser.rs`](src/browser.rs), [`src/ui.rs`](src/ui.rs) & [`src/main.rs`](src/main.rs) | Multi-tab session orchestration, async workers, custom dark toolbar, CLI flags, `winit` event loop |

---

## Privacy & Security Guarantees

1. **No Disk Persistence (`RAM-only`)** — Nihility writes zero history files, zero media/image cache files, zero cookies, zero `localStorage`, and zero crash/analytics logs to disk. Clicking **Clear All Session Data** (`nihility://clear-session`) immediately wipes in-memory state across all tabs.
2. **Pre-Dial & Post-Redirect Filtering** — Documents, stylesheets, images, scripts, JS `fetch()`, and media streams are checked against the ad/tracker and malware blocklists before opening a socket and after HTTP redirects resolve.
3. **Sandboxed Script & Media Caps** — JS execution is bounded (`MAX_JS_LOOP_ITERATIONS`, `MAX_JS_STACK_SIZE`), WebAssembly is fuel-metered (`wasmi`), and images/media frames enforce strict byte and resolution bounds. Autoplay is disabled by default.
4. **HTTPS-Only & No `Referer` Leakage** — Plaintext `http://` connections are blocked outside local loopback hosts, and outgoing requests omit `Referer` headers.

---

## Importing from Google Chrome & Brave

### Bookmarks (Automatic + File Path)
Nihility automatically scans standard Chrome and Brave profile paths (`Default`, `Profile 1`–`3`) on startup and when clicking **Scan Chrome & Brave Profiles Now** in `about:bookmarks`:
- **Windows:** `%LOCALAPPDATA%\Google\Chrome\User Data\<Profile>\Bookmarks` and `%LOCALAPPDATA%\BraveSoftware\Brave-Browser\User Data\<Profile>\Bookmarks`
- **Linux:** `~/.config/google-chrome/<Profile>/Bookmarks`, `~/.config/chromium/<Profile>/Bookmarks`, and `~/.config/BraveSoftware/Brave-Browser/<Profile>/Bookmarks`

### Saved Logins (`Passwords.csv`, RAM-Only)
Modern Chrome (`v127+`) and Brave on Windows protect `Login Data` SQLite databases with OS App-Bound Encryption tied to signed browser binaries. To keep Nihility lightweight, pure-Rust, and free of native C/SQLite dependencies, Nihility imports standard exported CSVs (`name,url,username,password,note`) strictly into memory:
1. Export passwords as CSV in Chrome (`chrome://password-manager/settings`) or Brave (`brave://password-manager/settings`).
2. Open `about:vault` in Nihility and click **Scan Downloads for Chrome/Brave CSV**, pass `--import-logins <path>`, or enter `import-logins:<PATH_TO_CSV>` in the address bar.
3. Passwords stay masked (`••••••••`) in `about:vault` until toggled and are wiped when Nihility closes.

---

## Built-In Pages, Shortcuts & CLI

### Internal Pages
- `about:nihility` — Private start page with quick controls and verified HTTPS destinations
- `about:shield` — Live session block counters, HTTPS-only & ad-blocker toggles, and recent RAM-only block log
- `about:bookmarks` — Browse imported Chrome & Brave bookmarks and re-scan profiles
- `about:vault` — Inspect imported logins (masked by default) or scan Downloads for `Passwords.csv`
- `nihility://clear-session` — Wipe all RAM session state

### Keyboard & Mouse Controls
- `Ctrl + T` / `Ctrl + W` / `Ctrl + Tab` — Open, close, and switch tabs
- `F12` / `Ctrl + Shift + I` — Toggle Developer Tools (`Elements`, `Network`, `Console`)
- `Ctrl + L` — Focus and select the URL bar (`Enter` to navigate; supports `import-logins:<PATH>` and `import-bookmarks:<PATH>`)
- `Alt + Left` / `Alt + Right` — Navigate back and forward
- `F5` / `Ctrl + R` — Reload current page
- `Mouse Wheel` / `PageUp` / `PageDown` / `Home` / `End` — Scroll viewport

### CLI Options
```bash
# Launch desktop browser
cargo run

# Launch with specific URL and pre-loaded Chrome/Brave exports
cargo run -- --import-bookmarks /path/to/Bookmarks --import-logins /path/to/Passwords.csv https://example.com

# Run headless end-to-end fetch + layout + pixel render verification
cargo run -- --headless-check about:nihility

# Optional patent-encumbered H.264 MP4 build (OpenH264; pure-Rust default excludes H.264)
cargo build --release --features h264
```

---

## Build & Verify

### Local Build
```bash
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --headless-check about:nihility
cargo run -- --headless-check https://doubleclick.net/pixel
cargo build --release
```

### Google Colab Build (Linux + Windows Cross-Compile)
Open [`notebooks/nihility_colab_build.ipynb`](notebooks/nihility_colab_build.ipynb) in [Google Colab](https://colab.research.google.com/github/xyanncat/Nihility/blob/main/notebooks/nihility_colab_build.ipynb) to run `cargo clippy`, `cargo test`, headless rendering & shield checks, Xvfb window launch verification, Linux `release` builds, and Windows `x86_64-pc-windows-gnu` `.exe` cross-compilation.

---

## Releases & Packaging

- **GitHub Releases:** Prebuilt pure-Rust Linux/Windows (`nihility-linux-x86_64`, `nihility-windows-x86_64.exe`) and opt-in H.264 (`nihility-linux-x86_64-h264`, `nihility-windows-x86_64-h264.exe`) binaries plus `SHA256SUMS.txt` are published via [GitHub Releases](https://github.com/xyanncat/Nihility/releases) on version tags (`v*`) by [`.github/workflows/release.yml`](.github/workflows/release.yml).
- **Crate Package:** Configured in [`Cargo.toml`](Cargo.toml) (`nihility v2.0.0`, `MIT` license).

---

## Security & Vulnerability Policy

See [`SECURITY.md`](SECURITY.md) for supported versions (`2.0.x`), threat boundaries, and private vulnerability reporting via GitHub Security Advisories.

---

## Current Scope & Codec Policy

- **Default Pure-Rust Engine:** Includes HTML5/CSS (`--*` vars, `@media`, Flexbox, Grid, Tables, `position: static/relative/absolute/fixed/sticky`, `@font-face` WOFF/WOFF2/TTF, `@keyframes`, `z-index`, `border-radius`, `opacity`, `overflow` clip, sandboxed `<iframe>`), `wgpu` surface presenter + WebGL & 2D `<canvas>`, animated GIF/WebP & SVG, sandboxed JS + ES Modules + WASM + async `fetch()` + `WebSocket` (`wss://`) + `CacheStorage` + same-origin `ServiceWorker` + `RTCPeerConnection` WebRTC + prompt-gated `getUserMedia` + `Blob`/`DOMParser`/`indexedDB`/`IntersectionObserver`, Element Picker + Console REPL DevTools, opt-in `Argon2id`+`AES-256-GCM` vault persistence, and bounded progressive / HLS `.m3u8` + MPEG-TS `.ts` / fragmented `MP4` / AV1 + Opus playback.
- **Opt-In H.264 Feature:** Patent-free by default; pass `--features h264` (CI-verified via `cargo clippy --features h264` & `cargo test --features h264`) for OpenH264 MP4/MPEG-TS decoding.
- **Not Implemented (Proprietary Boundary):** DRM Content Decryption Modules (Widevine/PlayReady/FairPlay) and third-party browser extension stores.

---

## License

Released under the [MIT License](LICENSE).
