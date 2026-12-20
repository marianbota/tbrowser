# Rust as Tbrowser's host language

Tbrowser is written in Rust. Picked because `chromiumoxide` is the most
complete async CDP client (event-stream, every method, no half-implementations),
the terminal/raster crate ecosystem is solid (`image`, `sixel-rs`, `termimage`),
and a single static binary is the default distribution shape for a tool
intended to live in the user's shell loop.

## Considered options

- **Node** — `puppeteer` / `playwright` are mature and a prototype comes up
  fastest, but single-binary shipping is awkward and you'd be paying a JIT
  cost on the terminal side; rejected for v1 but the cheapest path to a v0.
- **Go** — `chromedp` is solid; the smaller terminal/image crate bench
  tipped the scales against it for a tool whose value is in how it talks
  to the terminal.
- **Python** — `pychrome` / `playwright-python` is fastest to iterate, but
  cold-start and bundling costs outweigh the prototype speedup for a
  tool meant to live in the user's shell loop.
- **C/C++** — only makes sense if CEF is also picked; since ADR-0001 picked
  CDP-driven Chromium instead, the dev cost of C/C++ is not justified.
