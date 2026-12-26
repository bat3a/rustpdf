# RustPDF 0.5.0 Android release checks

The signed universal APK ran on an Android 15 x86_64 emulator with two cores, roughly 2 GiB RAM and a 192 MiB heap. Release lint reported no issues. All 33 debug instrumentation tests passed, including pinch enlargement. Both release APKs passed signature and 16 KiB zip alignment checks.

One six-swipe run per file using swipe.ps1. Frame times come from gfxinfo. Memory is combined app and preview process PSS sampled after swiping, not peak usage.

| PDF | Median | P95 | Janky frames | Memory |
| --- | --- | --- | --- | --- |
| 2,500 text pages | 9 ms | 22 ms | 3/188 | 67.5 MiB |
| 120 synthetic scan pages, 113 MB | 12 ms | 29 ms | 11/186 | 67.0 MiB |

Jumping to page 2,500 succeeded. The 60 MB [National Archives scan](https://www.archives.gov/founding-docs/downloads) rendered after the timeout fix. The 720 by 1280 reader viewport measured 1088 pixels high with controls and 1280 without.

These short runs depend on host load. Pinch responsiveness, sustained memory use and thermal behavior still need measurement on physical low-end ARM phones.
