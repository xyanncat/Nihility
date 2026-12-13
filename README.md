# Nihility

A lightweight, pure-Rust desktop web browser inspired by [Servo](https://github.com/servo/servo)'s modular pipeline architecture, with a custom Nihility UI chrome, CSS cascade, block/inline box layout engine, and software rasterizer.

## Architecture (Servo-Inspired)

| Module | Inspiration | Role |
|---|---|---|
| `src/net.rs` | `components/net` | `about:`, `file://`, and `http(s)://` fetching (`ureq`), redirect tracking, stylesheet loading |
| `src/dom.rs` | `components/script` (DOM) | Arena-backed DOM (`NodeId`) via `html5ever::interface::TreeSink` |
| `src/style.rs` | `components/style` | User-Agent CSS, forgiving CSS parser, specificity cascade, inheritance |
| `src/layout.rs` | `components/layout` | Block & anonymous inline boxes, word wrapping, `max-width`/`margin: auto`, link hitboxes |
| `src/paint.rs` | `components/compositing` | `fontdb` + `fontdue` text rasterizer and clipped `softbuffer` pixel canvas |
| `src/browser.rs` | `components/constellation` | History stack, async fetch worker thread, `EventLoopProxy` wakeups |
| `src/ui.rs` & `src/main.rs` | `ports/servoshell/desktop` | Custom Nihility dark toolbar, pill URL bar, scrollbar, link preview pill, `winit` loop |

## Controls

- `Ctrl + L` — Focus and select URL bar (`Enter` to navigate)
- `Alt + Left` / `Alt + Right` — Back / Forward
- `F5` / `Ctrl + R` — Reload
- Mouse Wheel / `PageUp` / `PageDown` / `Home` / `End` — Scroll

## Build & Verify

```bash
cargo test
cargo run -- --headless-check about:nihility
cargo run
```

To build and test on Google Colab compute, open [`notebooks/nihility_colab_build.ipynb`](notebooks/nihility_colab_build.ipynb) in Google Colab.
