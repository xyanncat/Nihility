import { useState } from 'react';
import { IconLock, IconShield, IconTerminal } from './Icons';

type BrowserTabId = 'shield' | 'network' | 'extensions' | 'media' | 'devtools' | 'sync';

interface BrowserTabView {
  id: BrowserTabId;
  tabLabel: string;
  address: string;
  badge: string;
  headline: string;
  copy: string;
  metrics: Array<{ label: string; value: string }>;
  footerPill: string;
}

const BROWSER_TABS: BrowserTabView[] = [
  {
    id: 'shield',
    tabLabel: 'about:shield',
    address: 'about:shield',
    badge: 'PRE-DIAL FILTERING',
    headline: 'EasyList & uBlock FilterEngine in RAM',
    copy: 'Blocks trackers, ads, cryptominers, and SSRF targets (64:ff9b::/96 NAT64, 169.254/16, .local) before opening a socket and re-validates every HTTP redirect.',
    metrics: [
      { label: 'Disk History / Cache', value: '0 Bytes' },
      { label: 'Filter Rules', value: 'FilterEngine' },
      { label: 'Transport Mode', value: 'Strict HTTPS' },
      { label: 'Wipe Command', value: 'clear-session' },
    ],
    footerPill: 'Shield Active · Zero Referer Headers',
  },
  {
    id: 'network',
    tabLabel: 'HTTP/3 & Tor',
    address: 'nihility://network-policy',
    badge: 'ENCRYPTED TRANSPORT',
    headline: 'HTTP/3, HTTP/2, DoH & Tor SOCKS5h',
    copy: 'Pure-Rust quinn/h3 and h2 stack over rustls ring with bootstrap IP pinning for Quad9 (DoH/H2), Cloudflare, and Mullvad — plus one-click Tor socks5h:// routing.',
    metrics: [
      { label: 'QUIC / HTTP/3', value: 'quinn + h3' },
      { label: 'TLS Engine', value: 'rustls (ring)' },
      { label: 'Encrypted DNS', value: 'Quad9 / Cloudflare / Mullvad' },
      { label: 'Proxy Tunnel', value: 'socks5h://127.0.0.1:9050' },
    ],
    footerPill: '0-RTT Disabled · PinningDohResolver Armed',
  },
  {
    id: 'extensions',
    tabLabel: 'Extensions',
    address: 'about:extensions',
    badge: 'SANDBOXED ISOLATION',
    headline: 'MV2/MV3 WebExtensions & *.user.js',
    copy: 'Loads unpacked folders, .zip, .xpi, and CRX2/CRX3 packages strictly in RAM. Non-configurable capability membranes and isolated ExtensionDnrScope stop Shield bypass.',
    metrics: [
      { label: 'Packages', value: '.zip · .xpi · .crx' },
      { label: 'Userscripts', value: '*.user.js Runner' },
      { label: 'Rule Scope', value: 'Isolated DNR' },
      { label: 'Popup Origin', value: 'Sanitized Offline' },
    ],
    footerPill: 'Isolated World Capability Boundary',
  },
  {
    id: 'media',
    tabLabel: 'Media & GPU',
    address: 'https://stream.nihility.local/watch',
    badge: 'STREAMING PIPELINE',
    headline: 'AV1 / VP9 / Opus / HLS + wgpu & str0m',
    copy: 'Bounded 24 MiB Range ring buffer decodes AV1, VP9, Opus, fragmented MP4, and HLS streams (+ opt-in --features h264), alongside wgpu+naga GPU shaders and str0m WebRTC.',
    metrics: [
      { label: 'Video & Audio', value: 'AV1 · VP9 · Opus · HLS' },
      { label: 'Opt-In Build', value: '--features h264' },
      { label: 'GPU Validator', value: 'wgpu + naga' },
      { label: 'Realtime P2P', value: 'str0m WebRTC + STUN/TURN' },
    ],
    footerPill: 'Hardware Pipeline Bounded in RAM',
  },
  {
    id: 'devtools',
    tabLabel: 'F12 DevTools',
    address: 'devtools://inspector',
    badge: 'ENGINE INSPECTOR',
    headline: 'Element Picker, Network & JS Console REPL',
    copy: 'Inspect live html5ever DOM nodes, taffy Flexbox/Grid boxes, network filter pills, fuel-metered wasmi execution, Shadow DOM <slot> trees, and evaluate live boa_engine expressions.',
    metrics: [
      { label: 'Toggle', value: 'F12 / Ctrl+Shift+I' },
      { label: 'JS Runtime', value: 'boa_engine ES Modules' },
      { label: 'WASM', value: 'Fuel-Metered wasmi' },
      { label: 'Modes', value: 'Auto Dark · Reader' },
    ],
    footerPill: 'Print-to-PDF 1.4 (Ctrl+P) Ready',
  },
  {
    id: 'sync',
    tabLabel: 'about:vault',
    address: 'about:vault',
    badge: 'ZERO-ACCOUNT E2EE',
    headline: 'Argon2id + AES-256-GCM LAN & WebDAV Sync',
    copy: 'Import Chrome, Brave, Edge, Bitwarden, or KeePassXC data strictly into RAM, or sync encrypted NIHVLT01 blobs over local LAN or your own HTTPS WebDAV with zero cloud accounts.',
    metrics: [
      { label: 'Key Derivation', value: 'Argon2id' },
      { label: 'AEAD Cipher', value: 'AES-256-GCM' },
      { label: 'LAN Pairing', value: '128-bit Token + CT Compare' },
      { label: 'Remote Target', value: 'BYO HTTPS WebDAV' },
    ],
    footerPill: 'RAM Zeroized on Vault Lock',
  },
];

export function BrowserShowcase() {
  const [activeId, setActiveId] = useState<BrowserTabId>('shield');
  const [readerMode, setReaderMode] = useState(false);
  const [autoDark, setAutoDark] = useState(true);
  const active = BROWSER_TABS.find((t) => t.id === activeId) ?? BROWSER_TABS[0];

  return (
    <div
      className={`mockup-shell${!autoDark ? ' is-daylight' : ''}`}
      aria-label="Interactive Nihility Browser Preview"
    >
      <div className="mockup-titlebar">
        <div className="mockup-dots" aria-hidden="true">
          <span />
          <span />
          <span />
        </div>

        <div className="mockup-tabs" role="tablist" aria-label="Nihility Browser Subsystems">
          {BROWSER_TABS.map((t) => (
            <button
              key={t.id}
              type="button"
              role="tab"
              aria-selected={t.id === activeId}
              className={`mockup-tab${t.id === activeId ? ' is-active' : ''}`}
              onClick={() => setActiveId(t.id)}
            >
              {t.tabLabel}
            </button>
          ))}
        </div>
      </div>

      <div className="mockup-omnibox">
        <span className="omnibox-lock">
          <IconLock />
          <span>RAM-ONLY</span>
        </span>
        <span className="omnibox-url mono">{active.address}</span>
        <button
          type="button"
          className={`omnibox-toggle${autoDark ? ' is-on' : ''}`}
          onClick={() => setAutoDark((v) => !v)}
          aria-pressed={autoDark}
        >
          Auto Dark Mode
        </button>
        <button
          type="button"
          className={`omnibox-toggle${readerMode ? ' is-on' : ''}`}
          onClick={() => setReaderMode((v) => !v)}
          aria-pressed={readerMode}
        >
          Reader Mode
        </button>
        <span className="omnibox-pill">
          <IconShield />
          <span>Shield</span>
        </span>
        <span className="omnibox-pill">
          <IconTerminal />
          <span>F12</span>
        </span>
      </div>

      <div className={`mockup-viewport${readerMode ? ' is-reader' : ''}`} key={active.id}>
        <div className="mockup-main">
          <span className="mockup-badge mono">
            {readerMode ? 'READER DISTILLATION ACTIVE' : active.badge}
          </span>
          <h3 className="mockup-heading">{active.headline}</h3>
          <p className="mockup-copy">{active.copy}</p>
        </div>

        {!readerMode && (
          <div className="mockup-metrics">
            {active.metrics.map((m) => (
              <div key={m.label} className="mockup-metric-card">
                <span className="mockup-metric-label">{m.label}</span>
                <strong className="mockup-metric-value mono">{m.value}</strong>
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="mockup-statusbar mono">
        <span>{active.footerPill}</span>
        <span>Nihility/3.0 · Rust 2021</span>
      </div>
    </div>
  );
}
