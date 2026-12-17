import { useEffect, useRef, useState } from 'react';
import Lenis from 'lenis';
import { gsap } from 'gsap';
import { ScrollTrigger } from 'gsap/ScrollTrigger';
import { MotiveFieldCanvas } from './components/MotiveFieldCanvas';
import { BrowserShowcase } from './components/BrowserShowcase';
import { IconArrowDown, IconCheck, IconCopy, IconDownload } from './components/Icons';

gsap.registerPlugin(ScrollTrigger);

const INSTALLER_BASE = 'https://github.com/xyanncat/Nihility/releases/download/v3.0.2';

type OsTarget = 'windows' | 'linux' | 'source';

const SECTIONS = [
  { id: 'hero', label: 'Overview' },
  { id: 'motive', label: 'Why' },
  { id: 'structure', label: 'Architecture' },
  { id: 'browser', label: 'Browser' },
  { id: 'creator', label: 'xyanncat' },
  { id: 'download', label: 'Download' },
];

const PIPELINE_STAGES = [
  {
    id: 'transport',
    title: '01 · Encrypted Transport & DNS',
    subtitle: 'Socket to verified TLS stream',
    summary:
      'Every connection dials through DoH (Quad9 / Cloudflare / Mullvad) with bootstrap IP pinning or routes seamlessly through local Tor socks5h:// with zero-RTT disabled.',
    crates: ['quinn', 'h3', 'h2', 'rustls (ring)', 'PinningDohResolver', 'Tor socks5h://'],
    invariant: 'Zero OS plaintext DNS leaks in Direct mode.',
  },
  {
    id: 'shield',
    title: '02 · Pre-Dial & Redirect Shield',
    subtitle: 'FilterEngine + SSRF barrier',
    summary:
      'EasyList and uBlock static & cosmetic rules block trackers, ads, and malware before opening a TCP/QUIC socket and re-check every HTTP redirect against NAT64/private IPs.',
    crates: ['FilterEngine', 'ExtensionDnrScope', 'SSRF NAT64 Gate', 'No Referer'],
    invariant: 'Blocks 169.254/16, 64:ff9b::/96, and tracker hosts pre-dial.',
  },
  {
    id: 'dom',
    title: '03 · Arena DOM & CSS Layout',
    subtitle: 'Standards parsing without Blink',
    summary:
      'Flat arena-allocated HTML5 DOM parsed by html5ever paired with taffy Flexbox, Grid, Table layout, Auto Dark Mode (Alt+D), and article Reader Mode (Alt+R).',
    crates: ['html5ever', 'taffy', 'fontdb + fontdue', 'resvg SVG', 'Print PDF 1.4'],
    invariant: 'Zero shared mutable C++ DOM pointers.',
  },
  {
    id: 'runtime',
    title: '04 · Sandboxed JS, WASM & GPU',
    subtitle: 'Memory-bounded execution',
    summary:
      'Isolated per-tab boa_engine realms with ES Module DAG loading, Shadow DOM <slot> projection, fuel-metered wasmi WebAssembly, and wgpu + naga WGSL shader validation.',
    crates: ['boa_engine', 'wasmi', 'wgpu', 'naga', 'MV2/MV3 (.zip/.xpi/.crx)', '*.user.js'],
    invariant: 'Extensions cannot forge capabilities or bypass Shield.',
  },
  {
    id: 'media',
    title: '05 · Streaming Media, RTC & Sync',
    subtitle: 'Daily-driver media & zero-account E2EE',
    summary:
      'Bounded 24 MiB progressive Range/HLS ring buffer for AV1/VP9/Opus (+ --features h264), live str0m WebRTC with STUN/TURN, and Argon2id + AES-256-GCM LAN/WebDAV sync.',
    crates: ['rav1d-safe (AV1)', 'vp9dec', 'opus-decoder', 'str0m', 'argon2', 'aes-gcm'],
    invariant: 'Zero disk caches, zero cloud sync accounts.',
  },
];

const MATRIX_ROWS = [
  { metric: 'Disk Browsing History', mainstream: 'Persisted in SQLite databases', nihility: '0 Bytes (Volatile RAM only)' },
  { metric: 'Engine Base', mainstream: 'Multi-GB C++ Chromium fork', nihility: 'Pure Rust (html5ever + taffy + boa_engine)' },
  { metric: 'DNS Privacy', mainstream: 'OS plaintext DNS by default', nihility: 'Quad9 / Cloudflare / Mullvad DoH + Tor' },
  { metric: 'Cloud Sync Account', mainstream: 'Account telemetry & servers', nihility: 'Argon2id + AES-256-GCM (LAN / BYO WebDAV)' },
];

export function App() {
  const rootRef = useRef<HTMLDivElement>(null);
  const progressRef = useRef<HTMLDivElement>(null);
  const lenisRef = useRef<Lenis | null>(null);

  const [activeNav, setActiveNav] = useState('hero');
  const [stageIdx, setStageIdx] = useState(0);
  const [os, setOs] = useState<OsTarget>('windows');
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    const reduceMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    const lenis = new Lenis({ duration: 1.05, smoothWheel: true });
    lenisRef.current = lenis;
    lenis.on('scroll', ScrollTrigger.update);
    const tick = (time: number) => lenis.raf(time * 1000);
    gsap.ticker.add(tick);
    gsap.ticker.lagSmoothing(0);

    const ctx = gsap.context(() => {
      SECTIONS.forEach(({ id }) => {
        const el = document.getElementById(id);
        if (!el) return;
        ScrollTrigger.create({
          trigger: el,
          start: 'top 50%',
          end: 'bottom 50%',
          onEnter: () => setActiveNav(id),
          onEnterBack: () => setActiveNav(id),
        });
      });

      if (reduceMotion) return;

      gsap.from('.hero-anim', {
        y: 26,
        opacity: 0,
        duration: 0.75,
        stagger: 0.08,
        ease: 'power3.out',
        clearProps: 'transform',
      });

      if (progressRef.current) {
        gsap.fromTo(
          progressRef.current,
          { scaleX: 0 },
          {
            scaleX: 1,
            ease: 'none',
            scrollTrigger: {
              trigger: document.body,
              start: 'top top',
              end: 'bottom bottom',
              scrub: true,
            },
          }
        );
      }

      gsap.to('.ticker-track', {
        xPercent: -50,
        repeat: -1,
        duration: 30,
        ease: 'none',
      });

      gsap.utils.toArray<HTMLElement>('.reveal-block').forEach((block) => {
        gsap.from(block, {
          y: 28,
          opacity: 0,
          duration: 0.7,
          ease: 'power3.out',
          clearProps: 'transform',
          scrollTrigger: {
            trigger: block,
            start: 'top 84%',
            once: true,
          },
        });
      });
    }, rootRef);

    return () => {
      ctx.revert();
      gsap.ticker.remove(tick);
      lenis.destroy();
      lenisRef.current = null;
    };
  }, []);

  const jumpTo = (id: string) => {
    const el = document.getElementById(id);
    if (!el) return;
    setActiveNav(id);
    if (lenisRef.current) lenisRef.current.scrollTo(el, { offset: -56 });
    else el.scrollIntoView({ behavior: 'smooth' });
  };

  const copyBuildCmd = async () => {
    try {
      await navigator.clipboard.writeText('cargo run --release');
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch {
      setCopied(false);
    }
  };

  const activeStage = PIPELINE_STAGES[stageIdx];

  return (
    <div ref={rootRef}>
      <MotiveFieldCanvas />
      <div ref={progressRef} className="progress-bar" aria-hidden="true" />

      <header className="topbar">
        <div className="topbar-inner">
          <button type="button" className="brand-btn" onClick={() => jumpTo('hero')}>
            <img src="/nihility_logo.jpg" alt="Nihility" className="brand-logo" />
            <span>Nihility</span>
          </button>

          <nav className="nav-links" aria-label="Page sections">
            {SECTIONS.map((s) => (
              <button
                key={s.id}
                type="button"
                className={`nav-link${activeNav === s.id ? ' is-active' : ''}`}
                onClick={() => jumpTo(s.id)}
              >
                {s.label}
              </button>
            ))}
          </nav>

          <button type="button" className="top-cta" onClick={() => jumpTo('download')}>
            <IconDownload />
            <span>Get v3.0.2</span>
          </button>
        </div>
      </header>

      <main className="layer-stack">
        <div className="shell">
          <section id="hero" className="hero">
            <div>
              <div className="tag-line hero-anim">
                <span className="pulse-dot" aria-hidden="true" />
                <span>Release v3.0.2 · Pure Rust · Zero Disk Logs</span>
              </div>

              <h1 className="hero-h1 hero-anim">
                The browser engineered to leave <em>zero trace.</em>
              </h1>

              <p className="hero-copy hero-anim">
                Built from scratch in Rust to replace telemetry-heavy Chromium browsers. Every tab,
                cookie, extension, and sync blob stays inside volatile RAM or client-side AES-256-GCM
                encryption.
              </p>

              <div className="cta-group hero-anim">
                <button type="button" className="btn btn-rust" onClick={() => jumpTo('download')}>
                  <IconDownload />
                  <span>Download v3.0.2</span>
                </button>
                <button type="button" className="btn btn-outline" onClick={() => jumpTo('browser')}>
                  <span>Inspect Live Browser</span>
                  <IconArrowDown />
                </button>
              </div>
            </div>

            <aside className="hero-spec-panel hero-anim" aria-label="Nihility Engine Specification">
              <div className="panel-bar">
                <span>nihility // build manifest</span>
                <span>v3.0.2</span>
              </div>
              <div className="spec-row">
                <span className="spec-k">Engine Core</span>
                <span className="spec-v">html5ever · taffy · boa_engine</span>
              </div>
              <div className="spec-row">
                <span className="spec-k">Network Stack</span>
                <span className="spec-v">HTTP/3 (quinn/h3) · H2 · Tor</span>
              </div>
              <div className="spec-row">
                <span className="spec-k">DNS Protection</span>
                <span className="spec-v">Quad9 / Cloudflare / Mullvad</span>
              </div>
              <div className="spec-row">
                <span className="spec-k">Graphics &amp; Media</span>
                <span className="spec-v">wgpu + naga · AV1 / VP9 / HLS</span>
              </div>
              <div className="spec-row">
                <span className="spec-k">Storage Guarantee</span>
                <span className="spec-v">0 Bytes Disk History</span>
              </div>
            </aside>
          </section>
        </div>

        <div className="ticker-band" aria-hidden="true">
          <div className="ticker-track">
            <span>HTTP/3 QUINN</span>
            <span>·</span>
            <span>RUSTLS RING</span>
            <span>·</span>
            <span>EASYLIST FILTERENGINE</span>
            <span>·</span>
            <span>SANDBOXED MV2/MV3</span>
            <span>·</span>
            <span>WGPU + NAGA WGSL</span>
            <span>·</span>
            <span>STR0M WEBRTC</span>
            <span>·</span>
            <span>ARGON2ID + AES-256-GCM</span>
            <span>·</span>
            <span>HTTP/3 QUINN</span>
            <span>·</span>
            <span>RUSTLS RING</span>
            <span>·</span>
            <span>EASYLIST FILTERENGINE</span>
            <span>·</span>
            <span>SANDBOXED MV2/MV3</span>
            <span>·</span>
            <span>WGPU + NAGA WGSL</span>
            <span>·</span>
            <span>STR0M WEBRTC</span>
            <span>·</span>
            <span>ARGON2ID + AES-256-GCM</span>
          </div>
        </div>

        {/* Warm Ivory Print Band for Genuine Contrast (non-AI-template editorial rhythm) */}
        <div className="band-ivory">
          <div className="shell">
            <section id="motive" className="section">
              <div className="section-header reveal-block">
                <span className="section-index">01 / MOTIVE</span>
                <div>
                  <h2 className="section-h2">
                    Privacy is <em>architecture,</em> not a toggle.
                  </h2>
                  <p className="section-sub">
                    Conventional browsers persist SQLite histories, background updater daemons, and
                    disk caches while claiming private modes. Nihility starts from an empty RAM
                    arena on every launch and wipes cleanly on exit or{' '}
                    <span className="mono">clear-session</span>.
                  </p>
                </div>
              </div>

              <div className="matrix reveal-block" role="region" aria-label="Architecture Comparison">
                <div className="matrix-head">
                  <div className="matrix-cell">Dimension</div>
                  <div className="matrix-cell">Conventional Browsers</div>
                  <div className="matrix-cell">Nihility v3.0.2</div>
                </div>
                {MATRIX_ROWS.map((r) => (
                  <div key={r.metric} className="matrix-row">
                    <div className="matrix-cell" style={{ fontWeight: 600 }}>
                      {r.metric}
                    </div>
                    <div className="matrix-cell matrix-bad">{r.mainstream}</div>
                    <div className="matrix-cell matrix-good">{r.nihility}</div>
                  </div>
                ))}
              </div>
            </section>
          </div>
        </div>

        <div className="shell">
          <section id="structure" className="section" style={{ borderBottom: '1px solid var(--border-subtle)' }}>
            <div className="section-header reveal-block">
              <span className="section-index">02 / STRUCTURE</span>
              <div>
                <h2 className="section-h2">
                  27 Rust crates. <em>Five isolated stages.</em>
                </h2>
                <p className="section-sub">
                  Select any pipeline stage to inspect the exact pure-Rust crates and security
                  invariants enforcing the execution boundary.
                </p>
              </div>
            </div>

            <div className="arch-split reveal-block">
              <div className="arch-stages" role="tablist" aria-label="Engine Pipeline Stages">
                {PIPELINE_STAGES.map((stage, i) => (
                  <button
                    key={stage.id}
                    type="button"
                    role="tab"
                    aria-selected={stageIdx === i}
                    className={`arch-stage-btn${stageIdx === i ? ' is-active' : ''}`}
                    onClick={() => setStageIdx(i)}
                  >
                    <div style={{ fontWeight: 600, fontSize: '0.95rem' }}>{stage.title}</div>
                    <div style={{ fontSize: '0.82rem', color: 'var(--text-muted)', marginTop: '0.2rem' }}>
                      {stage.subtitle}
                    </div>
                  </button>
                ))}
              </div>

              <div className="arch-detail" role="tabpanel">
                <div>
                  <span className="mono" style={{ fontSize: '0.78rem', color: 'var(--accent-glow)' }}>
                    STAGE {String(stageIdx + 1).padStart(2, '0')} SPECIFICATION
                  </span>
                  <h3 style={{ fontSize: '1.55rem', fontWeight: 600, margin: '0.5rem 0 0.85rem' }}>
                    {activeStage.title.replace(/^\d+ · /, '')}
                  </h3>
                  <p style={{ margin: 0, color: 'var(--text-muted)', lineHeight: 1.65 }}>
                    {activeStage.summary}
                  </p>
                </div>

                <div>
                  <div className="crate-chips">
                    {activeStage.crates.map((crate) => (
                      <span key={crate} className="crate-chip">
                        {crate}
                      </span>
                    ))}
                  </div>
                  <div
                    className="mono"
                    style={{
                      marginTop: '1.25rem',
                      paddingTop: '1rem',
                      borderTop: '1px solid var(--border-subtle)',
                      fontSize: '0.8rem',
                      color: 'var(--syntax-amber)',
                    }}
                  >
                    INVARIANT: {activeStage.invariant}
                  </div>
                </div>
              </div>
            </div>
          </section>
        </div>

        <div className="band-ivory">
          <div className="shell">
            <section id="browser" className="section">
              <div className="section-header reveal-block">
                <span className="section-index">03 / BROWSER</span>
                <div>
                  <h2 className="section-h2">
                    Built for daily browsing and <em>developer workflows.</em>
                  </h2>
                  <p className="section-sub">
                    Switch internal tabs below or toggle Auto Dark Mode and Reader Mode inside the
                    live Nihility browser shell.
                  </p>
                </div>
              </div>

              <div className="reveal-block">
                <BrowserShowcase />
              </div>
            </section>
          </div>
        </div>

        <div className="shell">
          <section id="creator" className="section" style={{ borderBottom: '1px solid var(--border-subtle)' }}>
            <div className="section-header reveal-block">
              <span className="section-index">04 / AUTHOR</span>
              <div>
                <h2 className="section-h2">
                  Engineered by <em>Dev cat (@xyanncat).</em>
                </h2>
                <p className="section-sub">
                  Independent privacy systems engineering without venture bloat, telemetry trackers,
                  or closed cloud sync traps.
                </p>
              </div>
            </div>

            <div className="creator-grid reveal-block">
              <div className="dossier-panel">
                <div className="creator-id">
                  <img
                    src="/xyanncat_avatar.png"
                    alt="Dev cat (@xyanncat)"
                    className="creator-avatar-img"
                    width={64}
                    height={64}
                  />
                  <div>
                    <h3 style={{ margin: '0 0 0.2rem', fontSize: '1.35rem', fontWeight: 600 }}>
                      Dev cat <span className="mono" style={{ fontSize: '0.95rem', color: 'var(--text-muted)', fontWeight: 400 }}>@xyanncat</span>
                    </h3>
                    <div style={{ color: 'var(--accent-glow)', fontSize: '0.9rem' }}>
                      Creator &amp; Systems Architect
                    </div>
                  </div>
                </div>
                <p style={{ margin: 0, color: 'var(--text-muted)', lineHeight: 1.65 }}>
                  Nihility began as a ground-up challenge to build a modern daily-driver web browser in
                  memory-safe Rust without inheriting Chromium&apos;s sprawling C++ attack surface or
                  background phone-home services.
                </p>
                <div className="creator-links">
                  <a
                    href="https://github.com/xyanncat"
                    target="_blank"
                    rel="noopener noreferrer"
                    className="creator-link"
                  >
                    github.com/xyanncat
                  </a>
                  <a
                    href="https://xyanncatportfolio.xyz/"
                    target="_blank"
                    rel="noopener noreferrer"
                    className="creator-link"
                  >
                    xyanncatportfolio.xyz
                  </a>
                </div>
              </div>

              <div className="dossier-panel" style={{ display: 'flex', flexDirection: 'column', justifyContent: 'space-between', gap: '1rem' }}>
                <div className="spec-row" style={{ padding: '0 0 0.85rem' }}>
                  <span className="spec-k">Version Shipped</span>
                  <span className="spec-v">v3.0.2</span>
                </div>
                <div className="spec-row" style={{ padding: '0 0 0.85rem' }}>
                  <span className="spec-k">GitHub Profile</span>
                  <span className="spec-v">@xyanncat · 12 Public Repos</span>
                </div>
                <div className="spec-row" style={{ padding: '0 0 0.85rem' }}>
                  <span className="spec-k">Test &amp; Audit Gate</span>
                  <span className="spec-v">92/92 Tests · AppSec Hardened</span>
                </div>
                <div className="spec-row" style={{ padding: 0 }}>
                  <span className="spec-k">License</span>
                  <span className="spec-v">MIT Open Source</span>
                </div>
              </div>
            </div>
          </section>

          <section id="download" className="section">
            <div className="download-panel">
              <span className="mono" style={{ fontSize: '0.78rem', color: 'var(--syntax-amber)', letterSpacing: '0.12em' }}>
                05 / NIHILITY INSTALLER
              </span>
              <h2 className="section-h2" style={{ marginTop: '0.6rem' }}>
                Install &amp; <em>auto-update</em> via Installer.
              </h2>
              <p className="section-sub">
                Download the Nihility Installer to verify SHA-256 checksums, install the browser,
                and keep it updated automatically.
              </p>

              <div className="os-switch" role="tablist" aria-label="Target Platform">
                {(['windows', 'linux', 'source'] as OsTarget[]).map((target) => (
                  <button
                    key={target}
                    type="button"
                    role="tab"
                    aria-selected={os === target}
                    className={`os-tab${os === target ? ' is-active' : ''}`}
                    onClick={() => setOs(target)}
                  >
                    {target === 'windows'
                      ? 'Windows x64'
                      : target === 'linux'
                        ? 'Linux x64'
                        : 'Build From Source'}
                  </button>
                ))}
              </div>

              {os === 'windows' && (
                <div className="cta-group">
                  <a
                    href={`${INSTALLER_BASE}/nihility-installer-windows-x86_64.exe`}
                    className="btn btn-rust"
                  >
                    <IconDownload />
                    <span>Download Installer (.exe)</span>
                  </a>
                </div>
              )}

              {os === 'linux' && (
                <div className="cta-group">
                  <a
                    href={`${INSTALLER_BASE}/nihility-installer-linux-x86_64.deb`}
                    className="btn btn-rust"
                  >
                    <IconDownload />
                    <span>Download Installer (.deb)</span>
                  </a>
                  <a
                    href={`${INSTALLER_BASE}/nihility-installer-linux-x86_64`}
                    className="btn btn-outline"
                  >
                    <span>Universal Linux Binary</span>
                  </a>
                </div>
              )}

              {os === 'source' && (
                <div className="cmd-box">
                  <span>cargo run --release</span>
                  <button type="button" className="copy-btn" onClick={copyBuildCmd}>
                    {copied ? <IconCheck /> : <IconCopy />}
                    <span>{copied ? 'Copied' : 'Copy'}</span>
                  </button>
                </div>
              )}

              <p style={{ marginTop: '1.5rem', fontSize: '0.82rem', color: 'var(--text-muted)' }}>
                Pure-Rust installer (~1 MB) · Verifies{' '}
                <a
                  href={`${INSTALLER_BASE}/SHA256SUMS.txt`}
                  target="_blank"
                  rel="noopener noreferrer"
                  style={{ textDecoration: 'underline', color: 'var(--syntax-amber)' }}
                >
                  SHA256SUMS.txt
                </a>{' '}
                &amp; enables daily auto-updates · Keep Windows Smart App Control ON (SignPath OSS
                Authenticode signing pipeline configured; or build cleanly via Cargo source above)
              </p>
            </div>
          </section>

          <footer className="footer">
            <span>Nihility v3.0.2 · Built by @xyanncat</span>
            <span>Zero Disk Logs · Pure Rust · MIT License</span>
          </footer>
        </div>
      </main>
    </div>
  );
}
