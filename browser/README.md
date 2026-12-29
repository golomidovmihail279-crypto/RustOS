# RustOS Browser

The browser is a planned user-space application written in Rust. It is not implemented yet.

The browser will be developed separately from the kernel so that networking, document parsing, layout, rendering, and JavaScript execution do not become kernel responsibilities.

Planned components:

- **Network:** HTTP and HTTPS client integrated with the RustOS network API.
- **HTML:** document tokenizer and parser.
- **CSS:** stylesheet parser, cascade, and layout.
- **Rendering:** page renderer using the RustOS graphics API.
- **JavaScript:** an embedded Rust-compatible JavaScript engine, evaluated after the basic page pipeline works.
- **Security:** process isolation and origin-aware permissions before browsing untrusted sites.

The first browser milestone will be a small HTML viewer for local documents. Modern website compatibility is a much later milestone; it requires broad standards support, TLS, fonts, media, storage, and a mature JavaScript engine.
