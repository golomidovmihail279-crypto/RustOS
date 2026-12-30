# RustOS applications

All first-party applications are planned as Rust programs. They will use RustOS system APIs and will not depend on Linux, Wine, Chromium, WebKit, or LibreOffice.

## Browser

Implemented foundation: a no_std Rust HTML tokenizer, lightweight DOM, simple CSS selector/style parser, and an initial block/inline layout pass in apps/browser-core. The layout pass handles basic block stacking, text wrapping, pixel width/height, uniform margin/padding, and display:none. It is not yet a standards-complete parser or renderer and cannot fetch or display websites.

The browser is a major project of its own. Its planned Rust components are:

- HTTP and HTTPS networking, certificate validation, cookies, and cache.
- HTML parsing and DOM.
- Expand CSS parser, style cascade, and layout beyond the current limited subset.
- Software page renderer for old graphics hardware.
- JavaScript execution through a Rust engine such as Boa, after process isolation exists.
- Tabs, history, downloads, bookmarks, and settings.

The first useful release will display local HTML and simple text pages. Full modern website compatibility is not a realistic first milestone. Complex sites depend on extensive JavaScript, CSS, fonts, media, storage, and browser APIs.

## Storage

The `rustos-fat32-core` crate provides read-only FAT32 volume mounting, 8.3 short-name lookup, nested directory traversal, cluster-chain validation, and bounded file reads through a `BlockDevice` trait. The `rustos-ata-pio` crate supplies legacy IDE PIO LBA28 sector reads and plugs into that interface. AHCI/LBA48, DMA, long-file-name (LFN) support, writes, partition-table discovery, and caching are not implemented yet.

## Office suite

Implemented foundations:
- A no_std Rust document model with a versioned native RUSTDOC binary format.
- An initial Writer page-layout core with Unicode-safe line wrapping, heading metrics, margins, and page breaks using approximate character metrics.
- A no_std spreadsheet workbook model with bounded cell storage and CSV import/export.

The word processor currently has a document model and approximate page-layout core, but no visual editor, text shaping, printing, or ODT/DOCX support. The spreadsheet core evaluates arithmetic, A1 cell references, ranges, and SUM, AVERAGE, COUNT, MIN, and MAX, including circular-reference detection. XLSX support is not implemented.

The document core is a no_std Rust model in apps/office-core, with paragraph/heading blocks and safe UTF-8 text insertion/removal operations. It has unit tests, but no visual editor or file-format support yet.

The suite will be developed as separate Rust applications sharing a document model and UI toolkit:

- **Rust Writer:** text documents, paragraphs, headings, lists, tables, page layout, printing/export.
- **Rust Sheets:** cells, formulas, multiple sheets, CSV import/export, charts.
- **Rust Slides:** slide layouts, text, shapes, images, and presentation mode.
- **Rust PDF viewer:** viewing and basic navigation, then annotation.

The first deliverable is a lightweight text/document editor. ODT/ODS/ODP and DOCX/XLSX/PPTX import/export will be added in stages. Exact compatibility with every Microsoft Office feature is not promised.

## Raster — Windows compatibility

Raster is a planned Rust-native runtime for selected Windows user-mode applications and games. It follows the broad goal of Proton, but it is not based on Proton or Wine and does not require Linux. It will load supported Windows PE programs and implement the Windows APIs they need on top of RustOS services.

Raster will start with small x86_64 console applications, then basic Win32 GUI programs. Older games and multimedia APIs are later milestones. Its first graphics path will use software rendering because the target laptop's graphics hardware is old and not yet identified.

Raster does not exist yet. It depends on RustOS user-mode processes, virtual memory, filesystem permissions, a window service, input, and eventually audio and networking. Windows kernel drivers, kernel anti-cheat drivers, and universal modern-game compatibility are explicitly out of scope.

See [RASTER.md](RASTER.md) for the architecture, stages, and support limits.

## Development order

1. Kernel boot and reliable framebuffer output.
2. Memory management, interrupts, keyboard, and timer.
3. Storage and filesystem.
4. User-mode process and application API.
5. Desktop shell and basic text editor.
6. Networking and browser.
7. Spreadsheet and presentation applications.
8. Raster PE loader, Windows API subset, and application compatibility.
