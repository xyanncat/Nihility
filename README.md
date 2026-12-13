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
- **Sandboxed Pure-Rust Web Engine** — Pure-Rust HTML5 (`html5ever`), CSS Flexbox & Grid (`taffy`), SVG/Web images (`resvg` + `image`), sandboxed JS/WebAssembly (`boa_engine` + `wasmi` with step/fuel limits), and AV1/audio playback (`rav1d-safe` + `symphonia` + `rodio`).
- **Developer Tools & Multi-Tab Shell** — Tabbed desktop shell (`winit` + `softbuffer`) with built-in Elements, Network/Shield, and Console DevTools (`F12`).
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
    DOM --> Script["script.rs\nboa_engine JS + wasmi WASM"]
    Script --> DOM
    DOM --> Media["media.rs\nrav1d-safe AV1 + symphonia + rodio"]
    DOM --> Style["style.rs\nUA + Author CSS Cascade"]
    Style --> Layout["layout.rs\ntaffy Flexbox/Grid + Text Wrap"]
    Media --> Paint["paint.rs\nGlyphs, Images/SVG & Video"]
    Layout --> Paint
    Paint --> UI
    Import["importer.rs\nChrome / Brave Import"] --> Browser
```

| Module | Responsibility |
|---|---|
| [`src/net.rs`](src/net.rs) | `about:`, `file://`, and `http(s)://` fetching (`ureq`), redirect checks, external CSS/JS/media subresources |
| [`src/shield.rs`](src/shield.rs) | Pre-dial & post-redirect domain blocklist (ads, trackers, malware), HTTPS-only enforcement, origin isolation |
| [`src/dom.rs`](src/dom.rs) | Flat arena DOM (`NodeId`) via `html5ever`, DOM mutation helpers, CSS/JS/media/image discovery |
| [`src/script.rs`](src/script.rs) | Per-tab sandboxed JS (`boa_engine`) & WebAssembly (`wasmi`) with step/fuel limits, RAM `localStorage`, and Shield-gated `fetch()` |
| [`src/media.rs`](src/media.rs) | Bounded pure-Rust media pipeline: `rav1d-safe` AV1 video, `matroska-demuxer`, `symphonia` audio decode, `rodio` playback, dark media controls |
| [`src/style.rs`](src/style.rs) | UA stylesheet, forgiving CSS parser, selector specificity, Flexbox/Grid rules, inheritance |
| [`src/layout.rs`](src/layout.rs) | `taffy` CSS Flexbox & Grid layout, word-wrapping text measurement, images/SVG, form & media hitboxes |
| [`src/image_cache.rs`](src/image_cache.rs) | Bounded RAM decoder/cache for PNG, JPEG, WebP, GIF, and pure-Rust SVG (`resvg`) |
| [`src/forms.rs`](src/forms.rs) & [`src/cookies.rs`](src/cookies.rs) | Interactive HTML form state, Vault autofill prompts, and RAM-only `SameSite`/`Secure` origin cookies |
| [`src/paint.rs`](src/paint.rs) | `fontdb` + `fontdue` glyph cache, embedded logo, image/video frame blitting, clipped `softbuffer` canvas |
| [`src/devtools.rs`](src/devtools.rs) & [`src/importer.rs`](src/importer.rs) | Live Elements/Network/Console inspector (`F12`) and Chrome/Brave `Bookmarks` + `Passwords.csv` RAM import |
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
Open [`notebooks/nihility_colab_build.ipynb`](notebooks/nihility_colab_build.ipynb) in [Google Colab](https://colab.research.google.com/github/xyanncat/Nihility/blob/main/notebooks/nihility_colab_build.ipynb) to run `cargo clippy`, `cargo test` (`29/29` passing), headless rendering & shield checks, Xvfb window launch verification, Linux `release` builds, and Windows `x86_64-pc-windows-gnu` `.exe` cross-compilation.

---

## Releases & Packaging

- **GitHub Releases:** Prebuilt Linux (`nihility-linux-x86_64`) and Windows (`nihility-windows-x86_64.exe`) binaries plus `SHA256SUMS.txt` are published via [GitHub Releases](https://github.com/xyanncat/Nihility/releases) on version tags (`v*`) by [`.github/workflows/release.yml`](.github/workflows/release.yml).
- **Crate Package:** Configured in [`Cargo.toml`](Cargo.toml) (`nihility v0.5.0`, `MIT` license).

---

## Security & Vulnerability Policy

See [`SECURITY.md`](SECURITY.md) for supported versions (`0.1.x`), threat boundaries, and private vulnerability reporting via GitHub Security Advisories.

---

## V1 Scope & Current Boundaries

Nihility v0.1 focuses on fast, inspectable HTML5 + CSS document rendering and privacy controls:
- **Included:** HTML5 parsing, CSS selectors/cascade/box model, word-wrapping inline layout, clickable links, dark custom toolbar, embedded logo/icon, ad/malware/HTTPS shield, resource/depth caps, and Chrome/Brave `Bookmarks` JSON + `Passwords.csv` RAM import.
- **Not yet in V1:** JavaScript execution, HTML `<form>`/`<input>` autofill, CSS Flexbox/Grid, and web `<img>` page image decoding.

---

## License

Released under the [MIT License](LICENSE).
