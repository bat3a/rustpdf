<div align="center">
  <img src="docs/images/rustpdf.png" alt="" width="76">
  <h1>RustPDF</h1>
  <p><strong>Offline PDF tools for Android, Windows and Linux.</strong> Built in Rust and released under the MIT license.</p>
  <p>
    <a href="https://github.com/badgujarkunal93-blip/rustpdf/releases/download/android-v0.5.4/RustPDF-0.5.4-universal.apk"><img alt="Download for Android" src="https://img.shields.io/badge/Android-v0.5.4-147c70?style=for-the-badge"></a>
    <a href="https://github.com/badgujarkunal93-blip/rustpdf/releases/download/v0.3.0/RustPDF-0.3.0-Setup-x64.exe"><img alt="Download for Windows x64" src="https://img.shields.io/badge/Download-Windows_x64-5146db?style=for-the-badge"></a>
    <a href="https://github.com/badgujarkunal93-blip/rustpdf/releases/tag/v0.3.0"><img alt="Release notes" src="https://img.shields.io/badge/Release_notes-v0.3.0-147c70?style=for-the-badge"></a>
  </p>
  <p><a href="https://badgujarkunal93-blip.github.io/rustpdf/">Website</a> · <a href="#download">Downloads</a> · <a href="#features">Tool directory</a> · <a href="#contributing">Contribute</a></p>
</div>

[![RustPDF v0.2.0 organizer showing original page 3 moved to position 2, a large preview, Zoom in, Save and Save as copy](docs/images/organize.png)](docs/images/organize.png)

Open a PDF, drag pages into order, then compress the result for email. RustPDF processes documents on your device. You can work offline without an account.

## Download

| Download | Choose this for |
| --- | --- |
| [**Android v0.5.4 universal APK**](https://github.com/badgujarkunal93-blip/rustpdf/releases/download/android-v0.5.4/RustPDF-0.5.4-universal.apk) | Android 8.0 or newer. Open the signed APK and confirm installation. [Release notes and checksum](https://github.com/badgujarkunal93-blip/rustpdf/releases/tag/android-v0.5.4) |
| [**Windows installer**](https://github.com/badgujarkunal93-blip/rustpdf/releases/download/v0.3.0/RustPDF-0.3.0-Setup-x64.exe) | Start Menu shortcuts and optional PDF integration |
| [Portable ZIP](https://github.com/badgujarkunal93-blip/rustpdf/releases/download/v0.3.0/RustPDF-windows-x64-portable.zip) | A folder with the app, documentation and licenses |
| [Standalone EXE](https://github.com/badgujarkunal93-blip/rustpdf/releases/download/v0.3.0/RustPDF-0.3.0-Standalone-x64.exe) | Running the app directly without installing |
| [Linux archive](https://github.com/badgujarkunal93-blip/rustpdf/releases/download/v0.2.0/RustPDF-linux-x64.tar.gz) | Ubuntu 24.04 x64. Install `poppler-utils` and `libxkbcommon-x11-0`, extract the archive and run `./rustpdf`. |

The desktop binaries are unsigned. Windows may show a publisher warning. [Check Windows SHA-256 hashes](https://github.com/badgujarkunal93-blip/rustpdf/releases/download/v0.3.0/SHA256SUMS.txt), [check Linux SHA-256 hashes](https://github.com/badgujarkunal93-blip/rustpdf/releases/download/v0.2.0/SHA256SUMS.txt) or [view the latest release](https://github.com/badgujarkunal93-blip/rustpdf/releases/tag/v0.3.0).

## What's new in Windows v0.3.0

RustPDF checks GitHub for new Windows releases at startup, at most once a day after a successful check. Disable checks in Settings under Privacy & About. PDF files stay on your device. Choose **I already gave a star** to hide the startup reminder permanently, or **Remind me later** to see it next launch.

## Inside RustPDF v0.2.0

The organizer above shows **Blue ridge** moved from page 3 to page 2. Zoom in to check the text, then choose **Save** to confirm replacing the original or **Save as copy** to keep both versions.

| View PDF | PDF to Images |
| --- | --- |
| [![Alpine Trails in the PDF viewer](docs/images/view.png)](docs/images/view.png) | [![Page preview and PNG, JPG and DPI controls](docs/images/export.png)](docs/images/export.png) |
| Browse the document and jump between sections. | Export pages as PNG or JPG on Windows and Linux. |

| Home | Compress PDF |
| --- | --- |
| [![Home with search and quick actions](docs/images/home.png)](docs/images/home.png) | [![PDF preview and compression controls](docs/images/compress.png)](docs/images/compress.png) |
| Open a PDF or find a tool. | Choose a compression level or set a target size. |

Press **Ctrl + K** to search tools. Hover over a tool and click the star to keep it in Favorites.

## Features

<details>
<summary><strong>Explore all 30 tools and batch processing</strong></summary>

### Organize & split

- **View PDF** - Read-only viewer for the active PDF with a table-of-contents and thumbnail sidebar, zoom, fit to width/page, view-only rotation, continuous scrolling, and full screen. Shortcuts: `+`/`-` zoom, `0` fit width, `F` toggle fit width/page, `F11` full screen, `Home`/`End` first/last page.
- **Organize PDFs** — Open a PDF from Home to preview it beside draggable thumbnails. Zoom in to compare text, rotate or delete pages, and undo or redo edits. **Save** (Ctrl+S) asks before replacing the original. **Save as copy** keeps the original unchanged.
- **Merge PDF** — Combine files, reorder them, and enter page ranges for individual files.
- **Split PDF** — Split by page ranges, every page, fixed page counts, approximate file size, or bookmarks.
- **Extract PDF Pages** — Save selected page ranges to a new PDF.
- **Remove PDF Pages** — Remove selected ranges with a guard against saving an empty document.
- **Sort PDF Pages** — Reverse pages or sort odd and even pages.
- **Rotate PDF Pages** — Rotate all pages or selected pages.
- **Pages per Sheet** — Arrange two or four source pages on each sheet.

### Convert & create

- **Images to PDF** — Create PDFs from PNG, JPG, or WebP images with page-size and margin options.
- **Extract PDF Images** — Export embedded raster images.
- **PDF to Images** — Render pages as PNG or JPG with configurable DPI.
- **PDF to Text** — Export extracted text to `.txt` files.
- **Add Watermark** — Apply text or image watermarks with color, opacity, position, tiling, angle, and page-range options.
- **Add Page Numbers** — Choose from six positions and three formats, with start number, size, margin, and page-range controls.
- **PDF Overlay** — Place another PDF over a document’s pages.

### Security & sign

- **Sign PDF** — Place a signature image on a page.
- **Protect PDF** — Encrypt with AES-256 and configure print, copy, and edit permissions.
- **Unlock PDF** — Decrypt password-protected PDFs when you provide the password.
- **Redact PDF** — Mark content on the preview for removal.
- **Flatten PDF** — Remove interactive form and annotation behavior.
- **Remove Metadata** — Clear document info, XMP metadata, and `PieceInfo` entries.

### Optimize & advanced

- **Compress PDF** — Choose a compression level, adjust image quality and downsampling, and optionally set a target size.
- **Web Optimize PDF** — Compress streams for web viewing.
- **Crop PDF** — Trim page margins.
- **Repair PDF** — Rebuild and clean up damaged PDFs where possible.
- **Compare PDFs** — Compare page counts, file sizes, PDF versions, and content streams.
- **Edit Metadata** — Change title, author, subject, keywords, creator, and producer fields.
- **Edit Bookmarks** — Add or replace PDF outline bookmarks.
- **Change Page Size** — Scale pages to A4 or Letter.

### Batch tools

Batch mode is available for supported operations, including compression, rotation, unlocking, metadata removal, and watermarking.

</details>

## Build from source

For Windows x64, install [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the **Desktop development with C++** workload and a Windows SDK. Install [Rust via rustup](https://rustup.rs/) using the default MSVC toolchain. Then run these commands in PowerShell.

```powershell
git clone https://github.com/badgujarkunal93-blip/rustpdf.git
cd rustpdf
cargo test --locked
cargo build --release --locked
.\target\release\rustpdf.exe
```

If the executable has no icon, check the build warnings. `build.rs` looks for the Windows SDK resource compiler (`rc.exe`) first, then MinGW-w64's `windres.exe`. If neither is available, the build skips the icon and version information.

<details>
<summary>Package a Windows build</summary>

To match the portable ZIP, place `target\release\rustpdf.exe`, `assets\rustpdf.ico` `README.md`, `LICENSE` and `assets/lucide-LICENSE.txt` together at the root of the archive.

For an installer, install [Inno Setup 6](https://jrsoftware.org/isinfo.php) and run the following from the repository root after the release build. The installer is written to `dist\`.

```powershell
& "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" installer\rustpdf.iss
```

</details>

**Linux** builds and tests run in CI with `cargo build --locked` and `cargo test --locked`. Install Poppler's `pdftoppm` for offline previews, the PDF viewer and PNG/JPEG export and the X11 keyboard library for desktop startup. On Ubuntu or Debian, run `sudo apt install poppler-utils libxkbcommon-x11-0 libgl1-mesa-dri libegl1 libgl1`. Windows uses its built-in renderer and needs no additional packages.

## Contributing

Bug reports, documentation fixes and focused pull requests are welcome. Include steps to reproduce issues and run `cargo test --locked` before submitting changes.

The [website](docs/index.html) uses plain HTML, CSS and JavaScript. The desktop app bundles a [Lucide icon subset](assets/lucide-LICENSE.txt).

## Paid promotion & sponsorship

Interested in a **paid advertisement, sponsored demo, or promotional collaboration**? [Open a paid-promotion inquiry](https://github.com/badgujarkunal93-blip/rustpdf/issues/new?title=Paid%20promotion%20inquiry) and include the proposed format, timing, and budget.

Please don’t post private payment details or personal information in a public issue. Arrange those details privately with the maintainer after initial contact.
