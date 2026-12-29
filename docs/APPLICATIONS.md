# RustOS applications

All first-party applications are planned as Rust programs. They will use RustOS system APIs and will not depend on Linux, Wine, Chromium, WebKit, or LibreOffice.

## Browser

Implemented foundation: a no_std Rust HTML tokenizer in apps/browser-core, with tests for tags, text, comments, doctypes, attributes, void elements, and UTF-8 text. It is not yet a standards-complete parser and cannot fetch or display websites.

The browser is a major project of its own. Its planned Rust components are:

- HTTP and HTTPS networking, certificate validation, cookies, and cache.
- HTML parsing and DOM.
- CSS parser, style cascade, and layout.
- Software page renderer for old graphics hardware.
- JavaScript execution through a Rust engine such as Boa, after process isolation exists.
- Tabs, history, downloads, bookmarks, and settings.

The first useful release will display local HTML and simple text pages. Full modern website compatibility is not a realistic first milestone. Complex sites depend on extensive JavaScript, CSS, fonts, media, storage, and browser APIs.

## Office suite

Implemented foundations:
- A no_std Rust document model with a versioned native RUSTDOC binary format.
- A no_std spreadsheet workbook model with bounded cell storage and CSV import/export.

The word processor currently has a core library only. The spreadsheet core evaluates arithmetic, A1 cell references, ranges, and SUM, AVERAGE, COUNT, MIN, and MAX, including circular-reference detection. There is no visual editor or XLSX/ODT support yet.

The document core is a no_std Rust model in apps/office-core, with paragraph/heading blocks and safe UTF-8 text insertion/removal operations. It has unit tests, but no visual editor or file-format support yet.

The suite will be developed as separate Rust applications sharing a document model and UI toolkit:

- **Rust Writer:** text documents, paragraphs, headings, lists, tables, page layout, printing/export.
- **Rust Sheets:** cells, formulas, multiple sheets, CSV import/export, charts.
- **Rust Slides:** slide layouts, text, shapes, images, and presentation mode.
- **Rust PDF viewer:** viewing and basic navigation, then annotation.

The first deliverable is a lightweight text/document editor. ODT/ODS/ODP and DOCX/XLSX/PPTX import/export will be added in stages. Exact compatibility with every Microsoft Office feature is not promised.

## Development order

1. Kernel boot and reliable framebuffer output.
2. Memory management, interrupts, keyboard, and timer.
3. Storage and filesystem.
4. User-mode process and application API.
5. Desktop shell and basic text editor.
6. Networking and browser.
7. Spreadsheet and presentation applications.
