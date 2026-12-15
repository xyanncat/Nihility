# Security Policy

## Supported Versions

| Version | Supported |
|---|---|
| `3.0.x` | Yes |
| `< 3.0.0` | Upgrade to `3.0.0` |

## Reporting a Vulnerability

Please do **not** open public GitHub issues for unpatched security vulnerabilities.

Report vulnerabilities privately through GitHub Security Advisories on [`xyanncat/Nihility`](https://github.com/xyanncat/Nihility/security/advisories/new) with:
- Affected commit hash or release tag
- Minimal HTML, CSS, CSV, JSON, or HTTP reproduction steps
- Expected vs. observed behavior

## Security Architecture & Invariants

Nihility enforces the following defaults to minimize attack surface and keep sessions private:

- **Zero Disk Logs & Zero Telemetry**: Browsing history, blocked-domain counters, `localStorage`, RAM cookies, imported bookmarks, and imported logins stay strictly in RAM and clear on exit (or immediately via `nihility://clear-session`), with secret zeroization on drop.
- **Sandboxed Script, Network & Media Caps**: JS (`boa_engine`), bounded Web `Worker`s (same-origin, `<= 4` per tab, `4 MiB` stacks), and WebAssembly (`wasmi` `StoreLimitsBuilder` `16 MiB` memory / `1024` table elements / `4` instances + per-call fuel refresh) run per-tab; async JS `fetch()` validates HTTP methods/safe headers, streams bounded `64 KiB` chunks via `ReadableStream`, enforces pre-dial DoH/pinning Shield/SSRF checks, strict single-header CORS matching, and empty cross-origin cookie jars; shielded `WebSocket` (`ws.rs`) and HTTP clients support `Direct` DoH (`Quad9`/`Cloudflare`/`Mullvad` with bootstrap IP pinning) and `socks5h://`/Tor routing without local DNS leaks, block `.local`/`.internal`/`.home.arpa`/NAT64/multicast targets, and fail closed on DNS failures; WebRTC (`str0m`) enforces STUN SSRF & pre-`send_to` validation and hard-disables UDP under Tor/proxy mode; streaming media ring buffers (`24 MiB` window, `24` decoded video frames) enforce strict `Content-Range` offsets/lengths; WebGL (`wgpu`/`naga`) validates GLSL shaders statically before GPU dispatch and tracks cross-origin texture tainting.
- **Safe Import & OS Driver Boundaries**: Chrome/Brave/Edge/Bitwarden/KeePassXC importers accept unencrypted CSV/JSON (`http(s)://` login URLs only), reject encrypted Bitwarden JSON & SQLite `Login Data`, persist encrypted `vault.nih` only on explicit `POST` unlock/save opt-in, mask OS paths in `<input type="file">` (`C:\fakepath\...`) picked via `rfd`, and support pure-Rust offline Print-to-PDF 1.4 (`Ctrl+P`).
