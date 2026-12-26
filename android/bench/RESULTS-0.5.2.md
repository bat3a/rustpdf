# RustPDF 0.5.2 Android performance checks

Signed universal APK on Android 15 x86-64, 2 vCPUs, 1.93 GiB guest RAM, 720 × 1280, SwiftShader software graphics. Both releases ran on this emulator. No change to PDF raster resolution or zoom limits.

Each block uses six swipes from swipe.ps1. For each file the first two blocks start from a fresh app launch and an eight-second wait. The sustained test continues the scan for nine more blocks (54 swipes). Frame counts come from Android gfxinfo. Jank counts frames missing the deadline, not an exact count of discarded frames. P95 ranges cover individual blocks. Combined app and isolated preview PSS was sampled two seconds after each block. Values are MiB, not peak allocation.

| Workload | Janky frames | P95 range | Last PSS | Highest sampled PSS |
| --- | --- | --- | --- | --- |
| 2,500 pages · 0.5.1 | 15/374 (4.01%) | 22–23 ms | 69.9 | 69.9 |
| 2,500 pages · 0.5.2 | 36/367 (9.81%) | 25–32 ms | 67.2 | 67.2 |
| 113 MB scan · 0.5.1 | 12/371 (3.23%) | 17–18 ms | 76.7 | 76.7 |
| 113 MB scan · 0.5.2 | 11/375 (2.93%) | 17–25 ms | 75.8 | 75.8 |
| Sustained scan · 0.5.1 | 55/1688 (3.26%) | 17–32 ms | 111.9 | 111.9 |
| Sustained scan · 0.5.2 | 35/1714 (2.04%) | 17–24 ms | 74.7 | 76.2 |
| Repeat text · 0.5.2 | 22/749 (2.94%) | 17–24 ms | 65.7 | 68.2 |
| Additional scan run · 0.5.2 | 88/1645 (5.35%) | 17–53 ms | 73.4 | 73.4 |

The original preview process retained native memory as it decoded new scans. The update periodically closes the renderer based on average document bytes per page, retaining the normal bitmap cache. The reader also avoids an extra full-screen background draw and serves cached pages without waiting for unrelated rendering.

The text repeat used four blocks following another cold launch. The additional scan run began after a partial warm-up. Its worst block had 47 janky frames out of 139 with 39 slow draw-command submissions. Host load and software graphics can affect timing. The full repeat used the original warm-up. Incomplete gesture blocks caused by Windows line endings were excluded and the benchmark now uses explicit command separators.

The signed APK passed certificate and 16 KiB alignment checks. Android lint found no issues in debug or release. All 33 existing emulator tests passed. The launcher tour, practice slider, reminder, suppression, taps and sliding were checked separately. Android controls default app selection. Physical ARM testing, actual thermal throttling, and longer endurance testing remain open.
