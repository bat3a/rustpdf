# RustPDF Android 0.5.4

Android 8 (API 26) and later. The universal APK supports ARM64, ARMv7, x86 and x86-64 and updates earlier signed releases. Debug builds use a separate application ID.

The first launcher visit offers a skippable tour. Tap a tab or slide the selector to switch sections. The default viewer prompt returns on a later cold launch unless RustPDF handles PDFs by default or you choose Don't show again. Android controls the final selection. Direct PDF opens skip setup.

<img src="screenshots/home.png" width="220" alt="Home"> <img src="screenshots/dark.png" width="220" alt="Dark theme"> <img src="screenshots/tools.png" width="220" alt="Search and categories">

## Reader

Tap the page once to hide or show the toolbar and system bars. Scroll continuously, pinch or double-tap to zoom, pan, or select Fit width from the overflow menu. Tap the filename or page counter to jump to a number. Use the thumbnail grid to browse pages. The four squares open the searchable tool catalog. The download arrow saves a PDF copy, extracts selected pages or converts to text or images. Back returns from a tool to the original page. Images to PDF needs image inputs. Additional documents or a signature image must be selected when needed.

Use **Home → Default PDF viewer** or **Reader → ⋯ → Set default PDF viewer**. Select a PDF and choose RustPDF and Always when prompted. If a different viewer already opens automatically, clear that app's defaults in Android Settings first. Android and the launching file manager control which choices appear. The activity accepts content URIs with the application/pdf MIME type.

<img src="screenshots/reader.png" width="220" alt="Reader"> <img src="screenshots/pages.png" width="220" alt="Page grid"> <img src="screenshots/actions.png" width="220" alt="Reader actions">

## Tools

Choose a tool or search by name. Star tools to save them in Favorites. Theme and favorites are stored locally. Short transitions respect the Android animator setting. The reader illustration and adaptive icon are native graphics. [Lucide icons](https://lucide.dev/license) are bundled as vector drawables with their license.

Use the system file picker. For offline work, select local storage. Internet access is used for GitHub release checks. PDF processing stays on-device. No broad storage permission is requested. A selected cloud provider can use its own network connection. Save edits as a new copy. Check the result before discarding originals. Editing a signed PDF can invalidate its signature.

- Hold a page in Organize to drag it. Tap to rotate, move or remove. Apply order updates the editable page list. For example, 3:90,1 keeps page 3 turned clockwise and then page 1. Omitted pages are dropped. Merge and Images to PDF accept multiple files with drag ordering and move-up controls.
- Split, Extract PDF images and PDF to images create ZIP files. Split by pages per part, approximate size or bookmarks. For a single range use Extract PDF pages. Image export caps each page at 4 megapixels and 4096 pixels per edge. PDF to text needs a text layer.
- Sign PDF places a visual signature. Select a page and add an image. In the preview, tap or drag to position it, pinch or move the slider to resize, then tap Use position. Reopen Place signature to adjust it. Crop PDF lets you drag the corners of the first page to set margins for all pages. Check the saved output, especially for rotated pages and images with orientation metadata.
- Protect PDF uses the shared AES-256 implementation. Reader permission settings depend on reader support. Unlock requires a valid password for locked files.
- For redaction, tap Mark and drag rectangles over content, checking each affected page. Tap Pan to scroll again. Undo removes the most recent mark. The output is a new image-only PDF with black pixels in the selected areas. It loses links, text selection, forms and original metadata. Check the saved output before sharing. Cropping or removing pages is unsuitable for confidential redaction.
- The complete 30-tool catalog and option definitions live in [Tool.java](src/main/java/dev/rustpdf/Tool.java). Some desktop workflows have simpler controls. There is no full undo history or separate batch queue.

## Architecture and limits

Android Views communicate with private worker processes via Messenger. An isolated preview service receives read-only descriptors and renders one page at a time for the recycling reader and thumbnail grid. The client bitmap cache uses at most 10% of the app heap, capped at 8 MiB on low-memory devices and 14 MiB elsewhere. Low-memory devices include phones with up to 2,200 MiB RAM, up to 160 MiB app memory class, or the Android low-RAM flag. The page dimension cache holds up to 256 entries. The reader scales the visible area during zoom and requests sharper pixels after the gesture ends. The processing worker uses Android PdfRenderer for raster export and redaction. The other 27 tools use the desktop [PDF engine](../src/pdf_engine.rs) compiled as a Rust cdylib via [JNI](native/src/lib.rs). RasterWriter streams a fresh JPEG page at a time into the redacted PDF.

Inputs are copied to private cache with a 64 KiB buffer. Leave space for inputs, intermediate files and output. The app stages results before saving. Jobs are serialized. Preview, redaction and image export use individual page bitmap limits of 2.4, 3 and 4 megapixels. On low-memory devices each reader page is limited to 1.5 megapixels and 1,280 pixels wide. Image inputs are limited to 24 megapixels each. These limits do not cap total memory. The Rust engine can hold entire PDF object graphs and decoded images in memory. Work is scoped to the activity and does not resume after process death. Cleanup runs on exit from the workspace and next launch. A provider failure during the final copy can leave partial output.

## Build on Windows

Install JDK 17 or 21, Android SDK 37.0 and Build Tools 37.0.0, NDK 28.2.13676358, Rust stable and PowerShell. Set ANDROID_HOME or use the default SDK directory under LOCALAPPDATA. From this directory run

~~~powershell
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
./gradlew.bat assembleDebug lintRelease
./gradlew.bat connectedDebugAndroidTest
~~~

Gradle runs build-native.ps1 for all four ABIs, generates dependency notices from locked sources and packages the libraries. Run connected tests with an emulator or test phone. The test runner installs a debug variant that cannot replace a release signed with a different key.

## Signing and updates

Run ./release.ps1 under the original Windows account. It uses the existing key in the user profile under .android/rustpdf-release and writes one signed universal APK to dist. The password is encrypted with Windows DPAPI. Do not commit the key, its password or any secrets. Securely back up the PKCS12 file and store its password separately in a password manager. A copy of the DPAPI file alone may be unusable on another account or machine. Use -Initialize only for a new signing identity. A different key cannot update this installation. Increase versionCode for future releases.

Certificate SHA-256 fingerprint

~~~
0c4a7bab5226eba8a7286e6b55618ec6e683fdce70284857a1ab91d4ad56feec
~~~

## Validation

Android 15 x86-64 emulator tests cover one generated fixture per tool, opening all tool screens, zoom gestures and placement controls. A signed build opened an external 120-page file. Dragging page 1 after page 2 and saving preserved all 120 pages in the requested order, verified with PyMuPDF. Tests do not cover every option or malformed file. Before public distribution, test actual ARM devices, Android 8 and recent Android versions, low memory, large scans, interruption, complex forms, signed inputs, multilingual text and independent redaction review.

## Android updates

Increment versionCode and versionName, then run ./release.ps1 using the same signing key. Publish a stable GitHub release tagged android-v0.5.5 for version 0.5.5 with RustPDF-0.5.5-universal.apk attached. Substitute the new version in both names. Standard v0.5.5 tags also work. Starting with 0.5.4 the launcher checks the 30 most recent releases daily. Users confirm installation in Android.
