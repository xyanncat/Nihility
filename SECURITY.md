# Security Policy

## Supported Versions

| Version | Supported |
|---|---|
| `0.11.x` | Yes |
| `< 0.11.0` | Upgrade to latest `0.11.x` |

## Reporting a Vulnerability

Please do **not** open public GitHub issues for unpatched security vulnerabilities.

Report vulnerabilities privately through GitHub Security Advisories on [`xyanncat/Nihility`](https://github.com/xyanncat/Nihility/security/advisories/new) with:
- Affected commit hash or release tag
- Minimal HTML, CSS, CSV, JSON, or HTTP reproduction steps
- Expected vs. observed behavior

## Security Architecture & Invariants

Nihility enforces the following defaults to minimize attack surface and keep sessions private:

- **Zero Disk Logs & Zero Telemetry**: Browsing history, blocked-domain counters, `localStorage`, RAM cookies, imported bookmarks, and imported logins stay strictly in RAM and clear on exit (or immediately via `nihility://clear-session`), with secret zeroization on drop.
- **Sandboxed Script, Network & Media Caps**: JS (`boa_engine`) and WebAssembly (`wasmi`) run per-tab with loop iteration, stack depth, and fuel caps; async JS `fetch()` validates HTTP methods/safe headers (blocking `Cookie`/`Host`/`Sec-*`/CRLF smuggling), enforces pre-dial Shield/SSRF checks, strict single-header CORS matching, and empty cross-origin cookie jars; shielded `WebSocket` (`ws.rs`) requires `wss://` outside loopback, validates resolved IPs against private/loopback ranges before connecting (DNS-rebinding defense), and caps tabs to 4 sockets / `1 MiB` frames; HTTP `Range` media streams strictly validate `Content-Range` offsets/lengths (`4 MiB` chunks, `<= 8` chunks, `32 MiB` RAM cap), pure-Rust ISO-BMFF `MP4` box parsing checks integer overflows & bounds, and decoded images/frames/audio enforce resolution and memory caps (`autoplay` off by default).
- **HTTPS-Only & IPv6-Mapped SSRF Defense**: Plaintext `http://` requests are blocked by default (loopback `localhost`, `127.0.0.1`, `[::1]` excepted; IPv4-mapped IPv6 `::ffff:127.0.0.0/8` / RFC1918 unwrapped before loopback/private checks, public origins cannot redirect into private/loopback hosts or non-HTTP schemes, and `history.pushState`/`replaceState` enforces strict same-origin bounds).
- **Pre-Dial & Post-Redirect Shield**: Document URLs, up to 5 manual redirect hops, CSS `<link>`, `<img>`, `<video>`/`<audio>`, `<iframe>`, and `fetch()` targets are checked against built-in ad/tracker and malware/cryptojacking domain lists (with trailing-dot normalization) before dialing.
- **Origin Scheme Isolation & Sandboxed Iframes**: Viewport links on `http://` and `https://` pages (including `<iframe>` depth-1 sublayouts) cannot navigate to `nihility://`, `import-logins:`, `import-bookmarks:`, `about:`, or `file://`, and remote pages cannot load `file://` subresources.
- **Resource & Parser Caps**: `MAX_DOM_DEPTH = 256` across DOM/style/layout traversal, `2 MiB` document/CSS limit, `4096` CSS rules limit, `8 MiB` import file limit, finite CSS number clamping, and max `4` concurrent fetch threads.
- **Safe Import Boundary**: Chrome/Brave login import accepts RFC-4180 `Passwords.csv` exports only and explicitly rejects encrypted Chromium `Login Data` SQLite databases rather than bypassing OS protections.
