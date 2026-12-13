<div align="center">

<img src="assets/nihility_logo.jpg" alt="Nihility Logo" width="160" />

# Nihility

**A lightweight, zero-log, pure-Rust web browser inspired by Servo's architecture.**

[![Rust](https://img.shields.io/badge/Rust-2021_Edition-7c5cff?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![Release](https://img.shields.io/github/v/release/xyanncat/Nihility?style=for-the-badge&color=9f8cff)](https://github.com/xyanncat/Nihility/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-10b981?style=for-the-badge)](LICENSE)
[![Security Policy](https://img.shields.io/badge/Security-Policy-8b5cf6?style=for-the-badge)](SECURITY.md)
[![Open In Colab](https://img.shields.io/badge/Colab-Build_%26_Test-f9ab00?style=for-the-badge&logo=googlecolab&logoColor=white)](https://colab.research.google.com/github/xyanncat/Nihility/blob/main/notebooks/nihility_colab_build.ipynb)

</div>

---

## Why Nihility?

Nihility is built from the ground up in pure Rust to stay **minimal, transparent, and private**:

- **Zero Disk Logs & Zero Telemetry** — Browsing history, blocked-domain counters, imported bookmarks, and imported logins stay strictly in RAM and vanish on exit.
- **Built-In Privacy Shield** — Pre-dial and post-redirect blocking of known ad, tracker, and malware/cryptojacking domains, paired with strict HTTPS-only navigation by default.
- **Reduced Attack Surface** — Pure-Rust HTML5 + CSS rendering with zero JavaScript execution, no persistent cookie jar, and no `Referer` header leakage.
- **Chrome & Brave Import** — One-click RAM import for Chromium `Bookmarks` JSON and RFC-4180 exported `Passwords.csv` vaults.
- **Custom Dark Interface** — Minimal obsidian-and-violet desktop shell built with `winit` and `softbuffer`, free of heavyweight browser chrome bloat.

---

## Architecture

Nihility follows the modular pipeline layout of [`servo/servo`](https://github.com/servo/servo):

```mermaid
flowchart LR
    UI["ui.rs / main.rs\nNihility Chrome & Input"] --> Browser["browser.rs\nConstellation & RAM State"]
    Browser --> Shield["shield.rs\nAd / Malware / HTTPS Gate"]
    Shield --> Net["net.rs\nureq TLS + about: + file://"]
    Net --> DOM["dom.rs\nhtml5ever Arena DOM"]
    DOM --> Style["style.rs\nUA + Author CSS Cascade"]
    Style --> Layout["layout.rs\nBlock & Inline Boxes"]
    Layout --> Paint["paint.rs\nfontdb + fontdue Canvas"]
    Paint --> UI
    Import["importer.rs\nChrome / Brave Import"] --> Browser
```

| Module | Servo Reference | Responsibility |
|---|---|---|
| [`src/net.rs`](src/net.rs) | `components/net` | `about:`, `file://`, and `http(s)://` fetching (`ureq` with SChannel on Windows / `rustls` on Linux), redirect checks, external CSS loading |
| [`src/shield.rs`](src/shield.rs) | — | Pre-dial & post-redirect domain blocklist (ads, trackers, malware), HTTPS-only enforcement (loopback allowed), blocked landing page |
| [`src/dom.rs`](src/dom.rs) | `components/script` (DOM) | Flat arena DOM (`NodeId`) via `html5ever::interface::TreeSink`, extracting `<title>`, `<style>`, and `<link rel="stylesheet">` |
| [`src/style.rs`](src/style.rs) | `components/style` | Built-in UA stylesheet, forgiving CSS parser, selector specificity, inline `style="..."` cascade, property inheritance |
| [`src/layout.rs`](src/layout.rs) | `components/layout` | Block & anonymous inline boxes, word-wrapping text layout, `max-width` + `margin: auto` centering, clickable `<a>` hitboxes |
| [`src/paint.rs`](src/paint.rs) | `components/compositing` | `fontdb` + `fontdue` glyph rasterizer with cache, embedded JPEG logo sprite decoder, clipped `softbuffer` pixel `Canvas` |
| [`src/importer.rs`](src/importer.rs) | — | Pure-Rust Chrome & Brave `Bookmarks` JSON auto-discovery/parser and RFC-4180 `Passwords.csv` importer |
| [`src/browser.rs`](src/browser.rs) | `components/constellation` | In-memory history stack, async worker thread + `EventLoopProxy`, `about:bookmarks` / `about:vault` / `about:shield` pages |
| [`src/ui.rs`](src/ui.rs) & [`src/main.rs`](src/main.rs) | `ports/servoshell/desktop` | Custom dark toolbar, embedded window icon, pill URL bar, scrollbar, link preview pill, CLI flags, and `winit` event loop |

---

## Privacy & Security Guarantees

1. **No Disk Persistence (`RAM-only`)** — Nihility writes zero history files, zero cache directories, zero cookies, and zero crash/analytics logs to disk. Clicking **Clear All Session Data** (`nihility://clear-session`) immediately wipes in-memory history, bookmarks, vault entries, and block counters.
2. **Pre-Dial & Post-Redirect Filtering** — Every document and external `<link rel="stylesheet">` URL is checked against the ad/tracker and malware/cryptojacking blocklists both before opening a socket and after HTTP redirects resolve.
3. **HTTPS-Only by Default** — Plaintext `http://` connections are blocked (with a one-click HTTPS upgrade link) except for local loopback hosts (`localhost`, `127.0.0.1`, `[::1]`).
4. **No `Referer` & No `javascript:` Bookmarks** — Outgoing requests omit `Referer` headers and use no cookie store; imported bookmarks ignore `javascript:` URIs.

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
Open [`notebooks/nihility_colab_build.ipynb`](notebooks/nihility_colab_build.ipynb) in [Google Colab](https://colab.research.google.com/github/xyanncat/Nihility/blob/main/notebooks/nihility_colab_build.ipynb) to run `cargo clippy`, `cargo test` (`17/17` passing), headless rendering & shield checks, Xvfb window launch verification, Linux `release` builds, and Windows `x86_64-pc-windows-gnu` `.exe` cross-compilation.

---

## Releases & Packaging

- **GitHub Releases:** Prebuilt Linux (`nihility-linux-x86_64`) and Windows (`nihility-windows-x86_64.exe`) binaries plus `SHA256SUMS.txt` are published via [GitHub Releases](https://github.com/xyanncat/Nihility/releases) on version tags (`v*`) by [`.github/workflows/release.yml`](.github/workflows/release.yml).
- **Crate Package:** Configured in [`Cargo.toml`](Cargo.toml) (`nihility v0.1.0`, `MIT` license).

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
