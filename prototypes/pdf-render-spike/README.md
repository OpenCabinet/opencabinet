<!--
SPDX-FileCopyrightText: 2026 OpenCabinet contributors
SPDX-License-Identifier: CC-BY-SA-4.0
-->

# PDF rendering spike (RFC-0004)

Throwaway. Deleted when RFC-0004 is accepted.

Questions from RFC-0004 §11:

1. Is **hayro** fast enough for drawings on modest computers (ADR-0014)?
2. Can **lopdf** save a markup as an incremental update that leaves the
   original bytes untouched, and does hayro draw it?

```sh
cargo run --release -- [sheets] [segments per sheet]   # default 30 40000
```

It writes a sheet set of its own (`out/sheets.pdf`): 36" × 24" sheets,
each with a border, 40,000 short wall-like lines and 400 text labels in
Helvetica, uncompressed. It is denser than a typical architectural sheet
on purpose. Pictures land in `out/`.

Then it writes and measures sheets closer to what CAD programs write,
all made here from scratch (`src/real.rs`):

- **CAD-like set** (`out/cad.pdf`): the same lines, a tenth of them
  dashed, plus 500 door-swing arcs, 150 gray hatched areas clipped to
  their outline, the labels in the bundled Noto Sans embedded as a
  TrueType font, a 1200 × 800 picture in the title block, and every
  stream compressed.
- **Scanned sheet** (`out/scan-200.pdf`, `out/scan-300.pdf`): one
  36" × 24" sheet as a gray JPEG at 200 and 300 dpi, paper grain and
  6,000 lines drawn into the picture.

To measure on two cores on Linux: `taskset -c 0,1 target/release/pdf-render-spike`.

## Results

On the founder's computer (12 threads), release build, 2026-11-21:

| Measure | Time |
| --- | --- |
| Write the 30-sheet set (43.9 MB) | 447 ms |
| Open it with hayro | 0.2 ms |
| First sheet fit to the 1366 × 768 screen | 47.6 ms, then 46.3 ms |
| A 512 × 512 tile at 400 % | median 10.5 ms, slowest 15.7 ms |
| Full sheet at 150 dpi (5400 × 3599) | 140 ms |
| 4 sheets fit to screen on 2 threads | 125 ms |
| Incremental save of one markup | 102 ms, 586 bytes appended |

- The original bytes are untouched after the save, as RFC-0004 §3 needs.
- hayro draws the saved markup from its appearance stream, and leaves it
  out when asked for the page alone (`RenderContent::PAGE`). The module
  can therefore draw the page once and keep live markups on top, without
  redrawing the page each time a markup moves.

### On two cores

A cloud computer (Intel Xeon at 2.1 GHz) limited to two cores with
`taskset`, release build, 2026-12-04. Two runs; the slower is shown.

| Measure | Plain set | CAD-like set | Scan, 200 dpi | Scan, 300 dpi |
| --- | --- | --- | --- | --- |
| File size | 43.9 MB | 20.4 MB | 4.4 MB | 9.0 MB |
| Open | 0.2 ms | 0.2 ms | 0.0 ms | 0.0 ms |
| First sheet fit to the screen | 74.6 ms | 102.9 ms | 114.4 ms | 228.4 ms |
| The same, again | 58.8 ms | 87.1 ms | 111.8 ms | 233.5 ms |
| A 512 × 512 tile at 400 %, median | 18.2 ms | 22.7 ms | 189.0 ms | 570.0 ms |
| A 512 × 512 tile at 400 %, slowest | 20.4 ms | 28.1 ms | 195.6 ms | 590.1 ms |
| Full sheet at 150 dpi | 211.0 ms | 294.2 ms | 271.3 ms | 398.6 ms |
| 4 sheets fit to screen on 2 threads | 139.6 ms | | | |

The embedded font, the arcs, the hatches and the picture draw correctly
(`out/cad-middle.png`, `out/cad-tile.png`).

## Findings

1. **Fast enough on two cores for drawn sheets.** The plain sheet takes
   1.2 to 1.7 times as long as on the founder's twelve threads (different
   computers, so a rough guide; a server core is still faster than the
   reference computer's, whose budgets the CI will watch). Compression, an embedded font,
   arcs, hatches and a picture cost about half again over the plain
   sheet, and a page still fits the screen in about 0.1 s.
2. **Scans are the slow case, and the cost is decoding the picture.**
   hayro decodes the whole JPEG on every drawing pass, so drawing the
   same scan again costs as much as the first time, and a small tile at
   400 % costs as much as the whole sheet (0.2 s at 200 dpi, 0.6 s at
   300 dpi). Review must keep a scanned page's decoded picture between
   passes, or draw it once to a bitmap and cut tiles from that, rather
   than call hayro again for each piece. This is work in Review, not a
   reason to change renderers: any renderer that does not keep decoded
   pictures pays the same.
3. **One renderer per thread.** `RenderCache` is not shared between
   threads; each background thread opens its own `Pdf` over the same bytes
   (shared, not copied) and keeps its own cache.
4. **Opening is instant**: hayro reads objects on demand, so a large set
   opens as fast as a small one.
5. **No reason to try PDFium.** Every sheet drew correctly, and the
   only slow case has a fix inside Review. Drawings from other CAD
   programs will still expose gaps (RFC-0004, Drawbacks); each is fixed
   or reported upstream as it appears.
