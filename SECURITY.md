# Security Policy

## Supported Versions

| Version | Supported |
|---|---|
| `0.5.x` | Yes |

## Reporting a Vulnerability

Please do **not** open public GitHub issues for unpatched security vulnerabilities.

Report vulnerabilities privately through GitHub Security Advisories on [`xyanncat/Nihility`](https://github.com/xyanncat/Nihility/security/advisories/new) with:
- Affected commit hash or release tag
- Minimal HTML, CSS, CSV, JSON, or HTTP reproduction steps
- Expected vs. observed behavior

## Security Architecture & Invariants

Nihility enforces the following defaults to minimize attack surface and keep sessions private:

- **Zero Disk Logs & Zero Telemetry**: Browsing history, blocked-domain counters, imported bookmarks, and imported logins stay strictly in RAM and clear on exit (or immediately via `nihility://clear-session`), with secret zeroization on drop.
- **Sandboxed Script & Media Caps**: JS (`boa_engine`) and WebAssembly (`wasmi`) run per-tab with loop iteration, stack depth, and fuel caps; JS `fetch()` routes through Shield; decoded images and video/audio buffers enforce strict byte and dimension caps (`autoplay` off by default).
- **HTTPS-Only Navigation**: Plaintext `http://` requests are blocked by default (loopback `localhost`, `127.0.0.1`, `[::1]` excepted; remote sites cannot redirect into loopback).
- **Pre-Dial & Post-Redirect Shield**: Document URLs, up to 5 manual redirect hops, and external CSS `<link>` targets are checked against built-in ad/tracker and malware/cryptojacking domain lists (with trailing-dot normalization) before dialing.
- **Origin Scheme Isolation**: Viewport links on `http://` and `https://` pages cannot navigate to `nihility://`, `import-logins:`, `import-bookmarks:`, `about:`, or `file://`, and remote pages cannot load `file://` stylesheets.
- **Resource & Parser Caps**: `MAX_DOM_DEPTH = 256` across DOM/style/layout traversal, `2 MiB` document/CSS limit, `4096` CSS rules limit, `8 MiB` import file limit, finite CSS number clamping, and max `4` concurrent fetch threads.
- **Safe Import Boundary**: Chrome/Brave login import accepts RFC-4180 `Passwords.csv` exports only and explicitly rejects encrypted Chromium `Login Data` SQLite databases rather than bypassing OS protections.
