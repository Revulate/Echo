# GPUI fork

Echo builds against a reproducible local fork of standalone
[`zed-industries/gpui`](https://github.com/zed-industries/gpui) (crate `0.3.0`)
instead of the plain pinned upstream revision. The crate layout follows
standalone GPUI (`gpui_platform_windows`, `gpui_platform_linux`,
`gpui_platform_apple`, `gpui_platform_web`, `gpui_renderer_d3d11`,
`gpui_renderer_metal`, `gpui_renderer_wgpu`).

- Default fork location: sibling directory `../zed-gpui-fork` (override with
  `-ForkPath` for the PowerShell script or the first argument of the shell
  script)
- Branch: `echo-paint-fork`
- Base revision: `b3503fcd910f715554969a4750b737d0d81e1654`, the `rev` that the
  root `Cargo.toml` pins for `gpui` and `gpui_platform` in
  `[workspace.dependencies]`; every workspace member inherits both dependencies
  from there. Standalone `zed-industries/gpui` does not ship `reqwest_client`,
  so Echo provides its own `EchoGpuiHttpClient`.
- Patch series and expected source tree: `scripts/gpui-fork-patches.txt` lists
  the patch files in `patches/` (29 files, 30 commits) in application order and
  records the `fork-tree` the series must produce
  (`8508b276f142ea968a9c7919eb71ef50433fccad`). The patch files are the source
  of record, so the fork is reconstructible from this repository plus the pinned
  upstream revision. The sections below describe each patch.
- Wiring: the `[patch."https://github.com/zed-industries/gpui"]` section at the
  bottom of `Cargo.toml` redirects `gpui` and `gpui_platform` to relative path
  dependencies inside that sibling checkout. The setup script verifies the
  patched source tree rather than silently accepting a stale branch. It does not
  require a particular commit hash because `git am` legitimately assigns a new
  committer timestamp when reconstructing the same patch series. Tracked
  working-tree changes are rejected; unrelated untracked files do not alter Cargo
  inputs.

## Why a fork

Exact 7TV name-paint rendering needs `background-clip: text` semantics:
continuous gradient and image fills clipped to the username glyphs, plus
gaussian-blurred glyph-shaped drop shadows. That requires the grayscale coverage
mask of a shaped line's glyphs, and GPUI keeps glyph rasterization internals
(`WindowTextSystem::raster_bounds`, `rasterize_glyph`, `RenderGlyphParams`)
`pub(crate)`, so the mask extraction has to live inside GPUI. The other patches
are bounded fixes and diagnostics that Echo needs from the same framework.

Patching cargo's git checkout in place does not survive cargo re-fetching it. A
fork plus a `[patch]` section is durable: cargo treats the fork as an ordinary
path dependency, and every fork commit is version-controlled here as a patch
file.

## Rebuilding the fork

```sh
./scripts/setup-gpui-fork.sh
```

```pwsh
pwsh -NoProfile -File scripts/setup-gpui-fork.ps1
```

The script clones `zed-industries/gpui` (blob-filtered) into `../zed-gpui-fork`,
checks out the pinned revision, creates `echo-paint-fork`, applies the ordered
patch series declared in `scripts/gpui-fork-patches.txt` with `git am`, and
verifies the resulting tree.
Existing forks are accepted only when their checked-out source tree exactly matches
the expected patch-series tree.

## What the fork adds

### Glyph coverage masks (`gpui-paint-fork.patch`, commit 1)

```rust
pub struct ShapedLineRasterMask {
    pub coverage: Vec<u8>,            // one coverage byte per device pixel, row-major
    pub size: Size<DevicePixels>,
    pub origin_offset: Point<Pixels>, // line origin -> mask top-left, logical px
    pub scale_factor: f32,
}

impl Window {
    pub fn rasterize_shaped_line_mask(
        &mut self,
        line: &ShapedLine,
        line_height: Pixels,
        byte_range: Option<std::ops::Range<usize>>,
    ) -> Result<Option<ShapedLineRasterMask>>;
}
```

Glyph origins are quantized to whole device pixels (no subpixel variants), so the
mask is position-independent and cacheable. `byte_range` restricts the mask to the
username inside a larger shaped line (Echo shapes `username: ` as one segment).

All fill generation (exact CSS linear/radial/repeating gradients, image textures),
gaussian shadow blurring, layer compositing, and caching live in Echo
(`src/components/chat/canvas_renderer/seventv_paint.rs`), keeping the GPUI surface
minimal so rebases stay cheap.

### Present statistics (`gpui-paint-fork.patch`, commit 2)

```rust
pub struct PresentStatistics {
    pub present_count: u32,        // DXGI PresentCount
    pub present_latency_ms: f64,  // age of the last scanned-out frame (now QPC - SyncQPCTime)
}

impl Window {
    pub fn present_statistics(&self) -> Option<PresentStatistics>;
}
```

Backs the in-app metrics overlay's real present (vsync) latency. The Windows
DirectX backend maps `IDXGISwapChain::GetFrameStatistics` (the swap chain is
flip-model, `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`) plus `QueryPerformanceCounter`
into the struct; other platforms (and the `PlatformWindow` trait default) return
`None`. Returns `None` whenever statistics are unavailable, DXGI reports them
transiently disjoint (`DXGI_ERROR_FRAME_STATISTICS_DISJOINT`), or before the first
vsync-aligned present, never a fabricated value. Plumbing:
`DirectXRenderer::present_statistics` (`crates/gpui_renderer_d3d11/src/directx_renderer.rs`)
-> `PlatformWindow::present_statistics` (default `None`) -> `Window`.

### Narrow image codec features (`gpui-image-features.patch`)

Disables the `image` crate's default format bundle for the GPUI workspace and enables
only the formats referenced by GPUI's image/clipboard code: BMP, GIF, ICO, JPEG, PNG,
PNM, TIFF, and WebP. This removes unused AVIF encoding, DDS, EXR, HDR, QOI, TGA, and
Rayon code from Echo's release graph without changing a format GPUI can dispatch in
the compiled paths. Echo's own provider negotiation is separately limited to secure,
portable decode formats in the root manifest.

### Non-blocking GPU frame timestamps (`gpui-gpu-timestamps.patch`)

```rust
pub struct GpuFrameStatistics {
    pub gpu_frame_time_ms: f64,
    pub sample_count: u64,
}

impl Window {
    pub fn set_gpu_timing_enabled(&self, enabled: bool);
    pub fn gpu_frame_statistics(&self) -> Option<GpuFrameStatistics>;
}
```

The Windows Direct3D 11 backend brackets the complete GPUI frame (including the
render-target clear) with `D3D11_QUERY_TIMESTAMP` queries inside a
`D3D11_QUERY_TIMESTAMP_DISJOINT` interval. Four query triplets form a bounded ring.
Completed results are polled on later frames with
`D3D11_ASYNC_GETDATA_DONOTFLUSH`: GPUI never spins, flushes, or waits on the render
thread, and skips the current sample if all ring slots are still pending. Disjoint
or invalid results are discarded rather than fabricated.

Linux windows use the trait defaults, so timing is a no-op there and the statistics
are `None`.

Timestamp collection is diagnostic-only. Echo enables it while the performance
profiler/dashboard is active; disabling diagnostics releases the query objects.
Device-loss recovery drops queries tied to the old device and recreates the ring.

### Bounded image URI loading (`gpui-image-transport-retry.patch`, `gpui-image-decode-bounds.patch`, `gpui-svg-rendered-bounds.patch`)

GPUI's URI image loader retries request and successful-response body transport
failures up to three total attempts with exponential backoff and URI-jitter. This
prevents one broken pooled HTTP/2 connection from permanently failing a cluster of
emote and badge assets. HTTP status failures, size-limit rejections, and
image/SVG decode failures remain terminal, so missing or corrupt assets do not
generate retry traffic.

Standalone upstream `zed-industries/gpui` already enforces the response-body
bounds (`MAX_REMOTE_IMAGE_BYTES = 32 MiB`, `MAX_ERROR_BODY_BYTES = 1 KiB`,
`REMOTE_IMAGE_TIMEOUT = 60 s`) in `crates/gpui/src/assets/image_loader.rs`.
Echo configures its own `EchoGpuiHttpClient` (replacing Zed's
`reqwest_client`). On top of upstream's transport limits,
`gpui-image-decode-bounds.patch` (combining the earlier decode-bounds and
decode-budget patches) extends `ImageDecodeLimits` with `max_dimension`,
`max_decoded_bytes`, and `max_frames` and applies `ImageDecodeLimits::remote_uri()`
(8192 px max axis, 64 MiB per frame and cumulative across all frames, 1,024 max
frames) only for `Resource::Uri` loads; local files, embedded resources, and
clipboard images keep `ImageDecodeLimits::default()`. Echo's owned
animated-media decoder remains stricter and is still preferred for chat/provider
animation. Remote SVG rasterization receives the same 64 MiB rendered-RGBA budget
before `Pixmap::new`; filesystem and bundled SVG call paths do not receive this
remote-input policy. No long-lived streaming provider uses this GPUI image client.

Echo also replaces GPUI's retain-all per-root URI cache with one app-owned,
shared cache at every Echo native window root. This is an Echo-layer lifecycle
policy rather than a fork patch: completed URI images share the existing
decoded-media Static budget and can consume at most one quarter of its resolved
ceiling (a 16-64 MiB hard range), alongside a 512-entry cap, 2 in-flight cap,
and 64 bounded failure records with a 30-second retry TTL.
It accounts for every decoded `RenderImage` frame, keeps the current and
previous visible generation for every live window pinned, wakes all requesting
views after a completion or slot release, and calls `App::drop_image` when an
unreferenced LRU entry is evicted. Direct `ImageAssetLoader` use intentionally
does not call `App::remove_asset`: this path bypasses `App::loading_assets`.
The Twitch stream preview keeps a 180-second cache bucket for live freshness;
old buckets participate in the same bounded residency policy.

### Asset error source diagnostics (`gpui-asset-source-diagnostics.patch`)

Includes the asset source in load-failure logs so production diagnostics identify
the failing resource without changing successful asset loading.

### Platform-backed bidi text geometry (`gpui-bidi-text-geometry.patch`, `gpui-export-bidi-geometry.patch`)

```rust
impl ShapedLine {
    pub fn visual_spans_for_range(
        &self,
        byte_range: std::ops::Range<usize>,
    ) -> SmallVec<[std::ops::Range<Pixels>; 4]>;
}
```

This additive API converts a logical UTF-8 byte range into sorted, disjoint visual
spans. On Windows, `LineLayout` stores interaction geometry independently from
glyph ink: normalized `VisualCell`s and leading/trailing `Caret` positions at each
editable DirectWrite cluster boundary. The ranges originate from DirectWrite's
cluster map and the returned `HitTestTextRange` `textPosition`/`length`, not an
enumeration of Rust scalar boundaries. Production intersects those shaper-owned
boundaries with Unicode extended-grapheme boundaries: fallback-font splits therefore
cannot expose the interior of a combining sequence, ZWJ emoji, or variation selector,
while a ligature remains grouped when DirectWrite makes it one cluster. DirectWrite
supplies cells through `IDWriteTextLayout::HitTestTextRange` and carets through
`HitTestTextPosition`; selection, pointer hit testing, and caret lookup therefore do
not infer rectangles from glyph origins. The Windows shaper also honors
`baselineOriginX`, `bidiLevel`, advances, and offsets when placing RTL glyphs, and
uses `widthIncludingTrailingWhitespace` as the line width.

`ShapedLine` clamps out-of-bounds or non-boundary offsets to enclosing UTF-8
character boundaries. `visual_spans_for_range` intersects the platform cells,
ignores zero-width cells for paint, sorts in physical order, and coalesces only
touching or overlapping spans. `x_for_index_with_affinity_checked` exposes a physical
caret side as `Option<Pixels>`; `caret_for_x` returns the logical boundary together
with its physical affinity so pointer input can round-trip the same side. A degraded
bidi line returns no spans or checked caret coordinate. The legacy scalar
`x_for_index_with_affinity` returns its explicit `Pixels::ZERO` fail-closed sentinel
in that case, never a logical-glyph coordinate; exact input and selection code must
use the checked API or `bidi_geometry_complete`. macOS and wgpu retain the
glyph-based fallback until their platform shapers expose equivalent hit-test
geometry.

Every shaped glyph also carries a monotonic source-order advance independent from
its physical ink origin. Splits (including `ShapedLineCursor`) preserve the physical
bidi glyph order and extend a fragment's physical paint extent when necessary,
rather than substituting logical positions for RTL ink. They do not claim fresh
Unicode bidi re-resolution. Wrapping is explicitly refused for any line that
contains a DirectWrite bidi run, including a geometry-degraded line: the platform
contract is exact unwrapped text, and an already-shaped paragraph must be reshaped
per chosen row before wrapped bidi can be claimed. A refused bidi wrapped layout
reports the full unwrapped physical extent, not the requested wrap width, so it
cannot understate or clip retained RTL ink. Ordinary LTR wrapping keeps its
existing path.

`LineLayout::split_at` splits in logical order and normalizes each half's physical
glyph origins to start at x=0 only when the line has bidi runs or glyphs out of byte
order. Every other line splits as upstream does: the prefix keeps its positions and
the suffix shifts by the boundary glyph's physical and logical x. These are exactly
the lines that `ShapedLineCursor` advances incrementally, so the cursor and
successive `split_at` calls produce the same fragments.

DirectWrite's per-cluster range and caret queries run only after the shaper reports
an odd-bidi-level run. Ordinary LTR chat therefore keeps the glyph path without
extra COM hit-test calls. UTF-16 cluster positions map through one precomputed
table rather than rescanning the string for each cluster. Range and caret queries
recover independently per cluster: two endpoint carets synthesize a missing range,
while the full direction-aware union of range cells synthesizes a missing caret
pair. A range failure with only one endpoint is not exact geometry and does not
fabricate a zero-width selection cell or opposite caret; it degrades the line just
as both-source failure does. The layout then exposes
`bidi_geometry_complete == false`, emits one bounded diagnostic warning, and the
platform geometry APIs fail closed rather than presenting partial or logical-glyph
fallback as exact bidi geometry. DirectWrite draws tabs as zero-glyph runs; the
fork emits one invisible space glyph per tab at the tab's hit-test position with
its native width, so tab runs keep glyph and caret mapping.

`crates/gpui/examples/platform_text_geometry.rs` is a Windows non-test diagnostic
using the real platform text system. It checks mixed LTR/RTL, pure LTR and RTL,
long trailing whitespace, ligature-prone text, combining marks, astral text,
variation selectors, ZWJ emoji and tabs; validates cluster/grapheme-safe
reverse-hit boundaries and affinity-preserving caret round trips; requires
descending RTL ink origins; and requires a logical mixed-direction range to produce
multiple positive visual spans. Its deterministic failure seam validates
range-only, caret-only, range-plus-single-endpoint, and both-source
recovery/degradation, including multi-cell caret recovery and checked-API failure
closure. It also asserts that bidi wrapping is refused, has the full unwrapped
width, and retains physical ink order. `visual_range_spans.rs` remains the
platform-independent fallback diagnostic. `gpui-export-bidi-geometry.patch`
re-exports `Caret`, `CaretAffinity`, and `VisualCell` from the `gpui` crate root,
makes `window::frame_records` `pub(crate)`, and removes the unused
`OPEN_WINDOWS` counter superseded by the rebase.

### GPU device-lost recovery retry (`gpui-windows-device-lost-retry.patch`)

A lost Direct3D device (driver reset or TDR) is recovered with a 0.5-5 s backoff
for up to 60 s before GPUI panics, and draws are skipped while devices or resources
are missing. A window whose renderer fails to recover counts as a failed attempt
and gets the same backoff even when the shared device recovery succeeded. An
episode ends only after a successful present. Each renderer keeps the
DirectComposition choice it made at creation, so a retry cannot rebuild a plain
HWND swap chain on a `WS_EX_NOREDIRECTIONBITMAP` window.

### Hardware adapter preference (`gpui-windows-hardware-adapter-preference.patch`)

Hardware adapters are tried first; an adapter flagged
`DXGI_ADAPTER_FLAG_SOFTWARE` (WARP, Microsoft Basic Render Driver) is only a
fallback and logs a warning that rendering is software-emulated. Without this,
device-lost recovery during a driver reset could land on WARP and stay there. The
chosen adapter is logged once at info after the device exists:
`Using GPU: <name> (vendor 0x...., device 0x...., software: <bool>)`.

While the shared device is on a software adapter, the VSync thread checks about
once per second whether the DXGI adapter enumeration changed
(`IDXGIFactory1::IsCurrent`) and whether a hardware adapter is enumerable. When one
is, it sets `invalidate_devices`, so the device-lost recovery path recreates devices
on it. A return attempt that still lands on a software adapter backs off 1-60 s
until the enumeration changes. The probe runs only outside a recovery episode, so
the recovery backoff and 60 s cap are unchanged.

### Transparent glyphs skipped (`gpui-skip-transparent-glyphs.patch`)

`Window::paint_glyph` returns early when the glyph color has alpha 0, instead of
rasterizing the glyph into the atlas and emitting a sprite that draws nothing.
Echo paints username runs covered by a 7TV name paint this way. Hit testing and
layout do not depend on glyph sprites. `paint_emoji` takes no color and is
unchanged.

### Animated image patching (`gpui-animated-image-patching.patch`)

Animated content that changes only its frame does not need a window redraw.

- `Window::paint_animated_image` paints an image as a keyed slot and returns
  whether it recorded one (a fully clipped image paints nothing).
- Slots live in the scene, the way upstream tracks timed sprite animations
  (`SpriteAnimationId`). `Scene::insert_animated_image` records the slot in the
  scene's slot table and stores `index + 1` in the primitive: the
  `PolychromeSprite`'s unused `pad`, or `PaintedText::slot` (0 means no slot;
  renderers ignore both). Upstream assigns draw orders late (a primitive inside
  a layer gets its order when the outermost layer closes), so after sorting,
  `Scene::finish` walks the sorted sprites and painted texts once and records
  where each slot's primitive landed. `Scene::replay` re-inserts the slots of a
  reused cached view into the new scene. The window maps each key to its slot
  and marks a key painted twice as ambiguous.
- `Window::patch_animated_image` swaps the sprite's atlas tile in the
  presented scene and in the paint operation cached views replay, records the
  sprite bounds as damage and requests a present-only frame. It refuses when
  the key was not painted, was painted twice, the sprite was not found, the
  frame data or atlas tile is unavailable, or a draw is running.
- A patch-only frame is presented without redrawing its views, and by default
  it is presented whole. `Window::set_patch_present_damage(true)` passes the
  patched regions to the platform instead (`PlatformWindow::set_present_damage`);
  the Direct3D 11 renderer then presents with `IDXGISwapChain1::Present1` dirty
  rectangles, and other backends ignore the damage. Every frame still redraws
  the whole back buffer, so the rectangles are only a compositor hint. A
  present is always full after a resize, a device recovery or a failed draw or
  present, and while the scene runs upstream's timed scene animations, which
  move sprites outside the patched regions. Echo turns the rectangles on only
  with `ECHO_PRESENT_DIRTY_RECTS=1`, for diagnosis.
- Why whole presents are the default. One dist binary was measured on one
  Windows machine, switching only by environment variable, in ABBA order, on
  isolated warmed profiles. Arm a is dirty rectangles, arm b whole presents and
  arm c `ECHO_ANIMATION_PATCH=0`. Each arm had 4 runs, except c in the focused
  case (2). Figures are medians, with the range in brackets.
  - Busy: the perf rig, three splits at about 50 presents per second, 75 s.
    | | a | b | c |
    | --- | --- | --- | --- |
    | Process CPU, % of one core | 10.6 (9.2-15.2) | 6.4 (6.0-8.3) | 9.9 (6.3-10.9) |
    | Main thread, % of one core | 7.6 | 4.1 | 6.9 |
    | Present call, ms | 1.47 | 0.55 | 0.42 |
    | GPU 3D busy | 1.33 % | 0.17 % | 0.17 % |

    Patches had no rejections in any arm. a and b drew 140 frames per run and c
    about 3,720.
  - One animated emote, process cycles per minute over 60 s:
    | | a | b | c |
    | --- | --- | --- | --- |
    | 600x480 window, unfocused | 15.7 G (8.9-16.6) | 8.8 G (8.7-15.9) | 11.2 G (11.1-18.2) |
    | 1200x960 window, focused | 14.9 G (14.6-15.0) | 15.3 G (15.0-15.3) | 18.8 G (18.7-19.0) |
  - Idle: one animated emote, window unfocused, 240 s. Process cycles per
    minute were a 10.9 G (9.1-17.0), b 9.8 G (8.9-14.5) and c 14.6 G
    (12.7-19.2).
- The slow state.
  - Present calls of 1.5-2 ms appeared in every arm. With one emote, b reached
    it in 1 of 4 unfocused runs, against 3 of 4 for a and 1 of 4 for c; in the
    busy rig only a reached it, in all 4 runs. With the window focused, every
    arm sat at about 1.5 ms. Whole presents therefore do not avoid the state,
    but they reach it less often, and a whole present costs less in either
    state.
  - The one case where b cost more was the focused single emote: 2.4 % more
    cycles than a, with 17 % less GPU time.
- Unit tests in `crates/gpui/src/window.rs` (`animated_image_patch_tests`) paint
  slots inside nested layers and in a replayed cached view and assert that they
  resolve and patch, and that a duplicated key is refused. They also check that
  patched frames are presented whole by default without a redraw, are partial
  only with dirty rectangles on, and are always whole while scene animations
  run.
- `Window::frame_stage_statistics` returns cumulative CPU time per frame
  stage, view render/reuse counts, presents, patch-only presents
  (`patch_presents`, sent whole or as dirty rectangles), partial presents (the
  subset sent as dirty rectangles), patches and refusals. The Direct3D 11
  renderer adds upload, encode and present-call time
  (`PlatformWindow::renderer_cpu_statistics`). Echo logs them as the "GPUI
  frame stages" line (`gpui_presents`, `gpui_patch_presents`,
  `gpui_partial_presents`, `gpui_frames` for drawn frames, ...), so a patched
  frame presented whole counts in `gpui_patch_presents` and not in
  `gpui_frames`.

### Minimize recovery fix (`gpui-windows-minimize-vsync-recovery-fixes.patch`)

A second `SIZE_MINIMIZED` before restore (a DPI change or `SetWindowPos` on a
minimized window) keeps the parked frame callback instead of replacing it with
`None`, which left the restored window unable to draw. The earlier DWM
refresh-rate and device-loss recovery-lock fixes are no longer carried in this
patch after the rebase to standalone `zed-industries/gpui`.

### Inline decoration runs (`gpui-shaped-line-inline-decorations.patch`)

`ShapedLine` keeps 8 `DecorationRun`s inline instead of 32 (about 3 KB per shaped
line); more spill to the heap with the same behavior.

### Releasable images and painted text (`gpui-releasable-images-painted-text.patch`)

- `RenderImage::new_releasable(width, height, delay, pixels, source)`: a
  single-frame image whose CPU pixels are dropped once a window has uploaded
  them to its sprite atlas, while only one window is open (`OPEN_WINDOWS`).
  `paint_image` and `patch_animated_image` share `image_atlas_tile`, which
  borrows the resident pixels for the upload or calls `source` to rebuild them
  on a later miss (a window opened afterwards, a lost device), and skips the
  sprite when they cannot be rebuilt. `as_bytes` is `None` for these images;
  `with_pixels` and `byte_len` work for every image.
- `PaintedText` (scene primitive, 916 bytes including the `slot` field,
  `#[repr(C)]` matching the HLSL struct) draws a 7TV-style name paint: stroke rings and a solid, linear,
  radial or image fill through a glyph mask, then drop shadows from
  precomputed weights. `PaintMask` is its 8-bit mask tile
  (`AtlasKey::PaintMask`), stacking the coverage and one block per shadow.
  `Window::paint_painted_text` paints it, optionally as an animated slot whose
  fill frame `patch_animated_image` swaps; `App::drop_paint_mask` /
  `Window::drop_paint_mask` retire masks; `PlatformWindow::supports_painted_text`
  is true only for the Direct3D 11 renderer, which draws it with the
  `painted_text` shader (mask `t0`, instances `t1`, fill `t4`; upstream's
  path renderer keeps its curve and paint buffers at `t2` and `t3` for the
  whole frame). The vertex shader clips the quad to the content mask with
  upstream's `clip_to_mask`, and the fragment shader derives canvas pixels from
  `SV_Position`, so clipping does not move them. The draw uses the shared
  depth-stencil state, so opaque quads painted later still occlude it. A
  painted text never shares a draw order with a painted text it overlaps,
  because painted texts batch by texture rather than in paint order. The wgpu
  and Metal renderers skip the batch, and Echo falls back to CPU-composited
  name paints there.

### Pointer leave dispatches `MouseExited` on Windows (`gpui-windows-mouse-leave-exit.patch`)

A `WM_MOUSELEAVE`/`WM_NCMOUSELEAVE` that is not a move into the window's own
non-client area (`owns_cursor`) dispatches `MouseExited` with a position outside
the window, and `Window::dispatch_event` stores that position for later hit tests.
Clearing only the hovered flag left `on_hover(false)` listeners unrun, so tooltips
and hover states stayed latched after the pointer left the window or moved onto an
overlapping popout.

### IME window at the selection's active end (`gpui-windows-ime-caret-active-end.patch`)

`retrieve_caret_position` requests the collapsed caret at the selection's active
end (the start of a reversed selection, otherwise its end) instead of the bounds of
the whole selection, whose origin is its left edge, so the candidate window opens
on the correct side.

### Synchronous window open (`gpui-open-window-sync.patch`)

Changes `App::open_window_sync` from `pub(crate)` to `pub` so Echo's single
`open_native_window` boundary preserves non-`'static` builders and synchronous
handle returns.

### Window activation with a handed-over token (`gpui-linux-activation-token.patch`)

Echo's Linux single-instance lock (`src/linux_activation.rs`) forwards a second
launch's `XDG_ACTIVATION_TOKEN` to the running Echo. `Window::activate_window` can
only request a fresh token from the window's own last input serial, which KWin
refuses for a background window and answers with a taskbar attention hint.
`Window::activate_window_with_token` and `PlatformWindow::activate_with_token` hand
the forwarded token to `xdg_activation_v1.activate` on Wayland, so the compositor
raises the window for the user's launch. X11, Windows, macOS, and compositors
without `xdg_activation_v1` fall back to `activate`.

### Frames on demand on Windows (`gpui-windows-frame-demand.patch`, `gpui-windows-frame-demand-tests.patch`, `gpui-windows-single-invalidation.patch`, `gpui-windows-cloaked-vsync-park.patch`, `gpui-windows-failed-draw-retry.patch`)

Upstream's Windows backend invalidated every window on every vsync, so each
window got a `WM_PAINT` and ran GPUI's frame callback at the display rate even
when nothing was dirty: an idle, unfocused Echo kept the VSyncProvider thread
and the main thread awake at the refresh rate all day.

Design:

- GPUI already reports frame demand for macOS and the web: the frame waker
  (`WindowInvalidator::platform_waker`) fires when a window first becomes
  dirty, and `PlatformWindow::schedule_frame` is called for next-frame
  callbacks, patched frames waiting to be presented, running scene animations
  and, at the end of every effect flush, for each window that still has
  demand (the patch adds running scene animations to that flush condition).
  The Windows backend now implements both: they set a per-window
  `FrameDemand` (`crates/gpui_platform_windows/src/vsync_worker.rs`), and the vsync thread
  invalidates a window only when it has demand that is due, consuming it.
- A frame that GPUI's frame-rate throttle defers (inactive-window cap, low
  power, thermal, a scene animation's interval) is handed to the platform with
  its deadline (`PlatformWindow::schedule_frame_after`, false by default so
  other platforms keep retrying). Windows holds it until then instead of
  re-requesting every vsync. The deadline replaces the demand GPUI just
  deferred; later demand (a notify, activation, the start of high-rate input,
  which lifts the cap) makes the frame due at once.
- The backend adds demand where it needs a frame itself: a draw deferred by
  re-entrancy (and GPUI's own re-entrant deferral, which now wakes the frame
  source), `WM_SIZE` (resize, restore, DPI), `WM_SHOWWINDOW`, activation, a
  renderer resize failure and device-loss recovery. A successful draw requests
  nothing: upstream follows every draw with one more frame to sustain presents
  after high-rate input, which the fork does on Apple platforms only, so here it
  paired every present with an empty paint.
  Direct Manipulation (touchpad) only advances a gesture when it is updated
  from a draw, so `draw_window` requests the next frame while a gesture or its
  inertia runs. It does so after GPUI's frame callback, so a frame deferred by
  throttling cannot hold the gesture back.
- A draw or present that fails is reported to GPUI as `DrawOutcome::Deferred`, so
  the built scene and its damage stay pending and are presented again at the next
  refresh without a re-render. After three failed retries in a row the scene is
  given up until the window next changes, with one more frame requested, because
  a scene that can never be encoded (over the instance buffer limit) would
  otherwise be retried and logged at every refresh. Upstream drops the scene on
  the first failure.
- `draw_window` validates the window's update region before it draws, so an
  invalidation the vsync thread issues during the draw (for demand the frame
  itself re-armed) produces another `WM_PAINT` instead of being erased.
- Hidden and minimized windows keep their demand without being invalidated;
  showing or restoring requests a frame.
- The vsync thread parks after a scan in which no window needed a vsync, until
  a request, the next deferred frame, the next safety frame or 500 ms pass.
  Woken by a request, it invalidates at once rather than first waiting on
  `DwmFlush`.
- A window that DWM cloaks, usually because it is on another virtual desktop, is
  shown but not presentable, and uncloaking sends it no message. Upstream keeps
  the vsync thread at the refresh rate for as long as such a window exists. Here
  the thread does so for one second, which covers a window cloaked only while it
  opens or during a desktop switch, then parks and checks every 100 ms. DWM shows
  the last composed frame meanwhile, so new content appears up to 100 ms late
  after switching back. The thread's wake rate on another desktop has not been
  measured.
- `schedule_frame` keeps the deadline of a deferred frame; a wake
  (`WindowInvalidator::wake_platform`) overrides it. Anything that must reach
  the screen without waiting for a throttled frame therefore needs the wake.
- Demand that arrives on the UI thread when the window has not painted for a
  refresh period is painted at once (the frame waker and `schedule_frame` call
  `InvalidateRect` themselves), as with a request on every vsync, where a
  `WM_PAINT` was nearly always pending. Otherwise the vsync thread paces the
  window, so it still draws at most about once per refresh period.
- Until such a `WM_PAINT` runs, it serves every later request from the UI thread
  too. `FrameDemand` remembers that it is outstanding, so a tick that patches N
  animated images makes one round of visibility queries and one `RedrawWindow`
  instead of 2N. A request in that state still clears a deferred deadline.
  `draw_window` drops the flag before any early return, because each of them
  consumes the paint, and hiding or minimizing the window drops it as well. A
  draw deferred by re-entrancy always leaves its retry to the vsync thread.

Safety frame: every second each visible window is invalidated anyway. A demand
source that bypasses the paths above therefore shows up as an update in
one-second steps rather than a frozen window, and the same deadline bounds how
late a parked thread notices a lost device or runs the hardware-adapter probe.
It costs one `WM_PAINT` per visible window per second.

Opt-out: `Window::set_frame_demand_gating(false)` restores a request on every
vsync for that window and keeps the thread ticking while such a window exists.
Echo calls it for every native window from `ECHO_FRAME_DEMAND_GATING`
(`src/components/ui/native_window_root.rs`); `0` restores per-vsync frames.

The measurements below are from the series on the Zed monorepo (Echo 1.2.0 and
earlier), before upstream's own vsync worker replaced part of this patch.

Measured in the fork with debug builds of its examples on one machine (143 Hz
display), per-thread context switches from `NtQuerySystemInformation`, ABBA:

- `hello_world`, idle, visible and unfocused, 60 s: main thread 369 and 156
  switches/s and VSyncProvider 204 and 169/s before; 1.2 and 1.2/s and 2.6 and
  2.6/s after.
- `frame_demand --animate`, unfocused (33 ms inactive cap), 30 s: main 188 and
  183/s without the deadline, 97 and 97/s with it. VSyncProvider stays at about
  175/s while frames keep coming (the 250 ms wait).
- Timer notify to render (`frame_demand --fps N --report 20`, focused, mean
  ms per run): at 2 Hz, where the thread parks between frames, 6.8 and 6.5 with
  the first version of the patch, 3.9 and 4.1 with per-vsync frames, 0.15 and
  0.16 now; at 20 Hz 5.2 and 4.8, 4.4 and 3.7, and 4.2 and 3.9.

Measured in Echo, one dist binary, `ECHO_FRAME_DEMAND_GATING` unset (on) against
`0` (off), isolated profiles, ABBA, 240 s per run after 35 s of settling, the
window visible and unfocused unless stated; per run, main-thread and
VSyncProvider context switches per second and process cycles per minute:

| Scenario | on | off |
| --- | --- | --- |
| Idle, one quiet split, nothing animating | main 6.6 / 6.5, vsync 2.8 / 2.9, 1.18 / 1.20 G | main 162.6 / 162.7, vsync 218.8 / 218.7, 2.72 / 2.69 G |
| One animated emote visible | main 99.7 / 96.5, vsync 201.9 / 204.5, 12.6 / 12.7 G | main 217.8 / 217.0, vsync 207.1 / 210.3, 14.9 / 15.2 G |
| Hidden (SW_HIDE, as the tray does), three busy splits at 10 messages/s | main 49.6 / 51.4, vsync 2.8 / 2.2, 2.17 / 2.50 G | main 51.5 / 54.4, vsync 175.8 / 154.6, 2.99 / 2.85 G |

The reconnect logo pulse (a scene animation at 25 fps), unfocused, 30 s:
main 73 and 88/s on against 183/s off, with the logo still changing about 26
times a second. Keystroke in the focused composer to its pixels changing on
screen, 90 keys after 1.5-2.5 s of idle and 180 keys at 110 ms intervals per
setting over three ABBA runs: median 13.4 ms and p95 19.4 ms on against 14.0
and 20.3 ms off after idle, 12.5 and 16.3 ms against 15.1 and 23.0 ms while
typing. Without the immediate paint above, the first keystroke after idle was
slower than off (median 15.6 against 14.6 ms, p95 24.9 against 20.1 ms).
Animated emotes, hover states, tooltips, caret blink, smooth scroll, divider
drag, resize, minimize and restore (also twice), and the settings, channel
popup, user card and emote picker windows were checked on the same binary
with screen captures; none showed one-second steps, and animation patches had
no rejections.

On the Zed monorepo, a window hidden with `ShowWindow(SW_HIDE)` and shown again
by another process kept its emote animations stopped. Upstream's vsync worker
now posts a message whenever a window becomes or stops being presentable, which
should close that gap; it has not been driven since.

Unit tests (`vsync_worker::tests`, `window::tests`,
`animated_image_patch_tests::a_patch_wakes_the_frame_source`) cover deferred
frames and which requests override them, immediate-paint pacing, ungated
windows, restores and requests racing with the thread parking, how long the
thread parks for a deferred frame and for a cloaked window, which windows a safety frame reaches, a failed
invalidation, and a present-only frame requesting no further one. They also cover
requests that share an outstanding paint, a draw deferred while serving one, and
the limit on retries of a failed draw. No failed Direct3D call has been injected.

Not verified on hardware: a precision touchpad (Direct Manipulation status
timing, tap cost, the transform reset), IME composition, OLE drag and drop,
monitors with different DPI or refresh rates, display and system sleep, a GPU
reset (TDR), and RDP.

### Presents after high-rate input on Apple platforms only (`gpui-high-rate-input-present-apple-only.patch`)

Upstream's `InputRateTracker` presents the unchanged frame on every frame
request for a second after high-rate input (six invalidating inputs within
100 ms). It exists for ProMotion displays, which lower their refresh rate when
an app stops presenting (zed#7305, #7347, #45369). With per-vsync frame
requests on Windows that meant a present every vsync for a second after the
pointer moved over hover-sensitive content. The presents are now limited to
macOS and iOS (which also turns them off for the web backend). High-rate input
still lifts the inactive-window frame cap everywhere. No effect on presentation
is expected with GPUI's default DirectComposition swap chain or on Linux;
untested are NVIDIA windowed G-SYNC with `GPUI_DISABLE_DIRECT_COMPOSITION`,
Windows 11 dynamic refresh rate, and fullscreen VRR on Linux. Not measured
separately.

### Dropped patches (rebased onto standalone `zed-industries/gpui` `b3503fcd`)

Nine patches from the Zed-monorepo series were dropped and one was folded:

- `gpui-image-response-bounds.patch` — upstream now enforces
  `MAX_REMOTE_IMAGE_BYTES` (32 MiB), `MAX_ERROR_BODY_BYTES` (1 KiB), and
  `REMOTE_IMAGE_TIMEOUT` (60 s) in `crates/gpui/src/assets/image_loader.rs`.
- `gpui-image-decode-budget.patch` — folded into
  `gpui-image-decode-bounds.patch` as a single commit covering axis, frame-count,
  per-frame byte, and cumulative resource byte limits.
- `gpui-reqwest-runtime-bound-body.patch` — standalone `zed-industries/gpui`
  does not ship `reqwest_client`; Echo uses `EchoGpuiHttpClient`.
- `gpui-http-client-tls-ring-only.patch` — same reason (`http_client_tls` and
  `reqwest_client` are not part of standalone `zed-industries/gpui`).
- `gpui-windows-window-teardown.patch` — upstream
  `crates/gpui_platform_windows/src/window/events.rs` now sets `destroyed` and
  calls `RevokeDragDrop(self.hwnd)` on teardown.
- `gpui-windows-cursor-stability.patch` — upstream replaced per-window cursor
  caching with centralized `WindowsPlatform::refresh_cursor`
  (`crates/gpui_platform_windows/src/platform.rs`) and
  `WindowsWindowInner::apply_cursor`
  (`crates/gpui_platform_windows/src/window.rs`, called from
  `handle_set_cursor` and `restore_cursor_after_hide` in `window/events.rs`).
  `scripts/check-gpui-cursor-state.ps1` now prints a notice and exits 0.
- `gpui-windows-atlas-retirement-stability.patch` and
  `gpui-atlas-drop-scoped-refresh.patch` — upstream's
  `ImageAtlasCache::request_drop` (`crates/gpui/src/window/image_atlas.rs`)
  defers atlas tile removal until images are no longer referenced by painted or
  cached frames.
- `gpui-text-wrap-measure-cache.patch` — upstream
  `crates/gpui/src/elements/text.rs` now checks
  `wrap_width == text_layout.wrap_width` before reusing a cached measure.
- `gpui-a11y-reuse-cached-view-nodes.patch` — upstream's
  `crates/gpui/src/window/replay.rs` keeps the accessibility tree complete by
  not reusing any cached view while `window.is_a11y_active()`. That is correct
  but turns view caching off, so `gpui-a11y-cached-view-replay.patch` now
  replaces it (see "Cached views with a screen reader attached").

### Bounded patched-image tracking (`gpui-patched-images-bound.patch`)

Replaces `push_painted_image_in` in `patch_animated_image` with a per-slot
`FrameRecords::patched_images: SparseMap<FxHashMap<u64, ImageTileKey>>` updated
only after a slot resolves and changes tile, so repeated animation patches
cannot grow `painted_images` unboundedly or pin superseded frames. Also
switches `WindowImageAtlasCache::{request_drop, reap_dropped_images,
prune_dead_live_images}` to set-based lookups (`O(N + M)` instead of
`O(N * M)`), and skips the prune when no image has died.

It raises upstream's limit on image tiles that the last frame did not show
from 64 to 256 MiB. Frames that a running animation is not showing count toward
it, so in a dense chat the lower limit evicted frames about to be shown again
and rebuilt them on the UI thread. Echo bounds decoded media itself and drops
what it evicts.

`patch_animated_image` calls both `schedule_frame` and `wake_platform`. The wake
is not redundant: without it a patch waits for the deadline of a frame deferred
by throttling, and the title-bar logo's 20 fps pulse, which runs while Echo is
disconnected or a mention is unread, holds every animated emote in the window to
about 20 fps. On Windows the second call finds the paint the
first one asked for outstanding and makes no system call.

### High-resolution short timers (`gpui-windows-high-resolution-timers.patch`)

`BackgroundExecutor::timer` delays of up to 100 ms wait on a
`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` timer through a thread-pool wait instead
of a thread-pool timer. Thread-pool timers expire on the ~15.6 ms system tick
even under `timeBeginPeriod(1)`, so Echo's 20 ms animation cadence arrived in
alternating 15.6 and 31.2 ms gaps. Longer delays, and any delay for which Windows
refuses the timer, keep the thread-pool timer. The unit test
`dispatcher::tests::short_timers_do_not_wait_for_the_system_tick` measures median
lateness: 7.9 ms with thread-pool timers, under its 4 ms limit with this patch.

### Cached views with a screen reader attached (`gpui-a11y-cached-view-replay.patch`)

Upstream reuses no cached view while accessibility is active, because a reused
view skips the prepaint and paint that add its nodes, focus registrations and
action listeners to the tree. On Windows one `WM_GETOBJECT` from any UI Automation
client activates accessibility, and nothing deactivates it again, so from then on
a message in one split rendered every split and both bars on every draw.

With this patch the views are reused:

- Every frame record (a cached view or a deferred draw) drawn while accessibility
  is active keeps an `A11yRecord`: the nodes its prepaint finished with their
  bounds, which of them became children of the surrounding node, its focusable
  nodes, its action listeners and its active-descendant claims. Listeners
  registered while painting are kept separately, with the record's other paint
  output. Records drawn while accessibility is inactive carry nothing.
- Reusing a record attaches its top nodes to the node that is current at that
  point and registers the rest again, nested records included. Focus is decided
  from the window's focus at that time, not copied. Action listeners are shared
  `Rc`s, so a record keeps its own when a frame or a prepaint pass is discarded.
- The nodes stay on their records. At the end of the frame they are copied into
  the `TreeUpdate`, which is still the complete tree, so AccessKit's state never
  depends on an earlier update having arrived.
- A record without an `A11yRecord` was drawn while accessibility was inactive. It
  is not reused in an active frame, so the first one renders every view.
- `Window::transact` rolls all of it back when a prepaint pass is retried.

What remains per draw is one node copy and a few map entries for each node in the
tree, AccessKit's own comparison of the two trees, and upstream's debug copy of
the update.

Measured with a throwaway test on GPUI's headless test platform, release build
without LTO, on one Windows machine that was also compiling: six cached views of
40 labelled rows each, accessibility active, one view notified before every draw.
Per draw, over 12 alternating runs of 300 draws each, the median was 0.68 ms
(0.57-0.82) with reuse and 3.7 ms (3.2-4.8) with upstream's rule. That is CPU time
in GPUI only: it includes no GPU work, real text shaping or AccessKit adapter, and
Echo itself has not been measured with a screen reader attached.

Unit tests in `window/a11y.rs` and `window.rs` cover re-attachment under another
parent, focus and active descendants, actions, deferred draws, a rolled-back
prepaint pass and a frame drawn between activation and the refresh it requests.
Two randomized tests (`accessible_cached_*_match_forced_refresh`) compare the
nodes, bounds, focus and listeners of a window that reuses its views with one that
renders everything on every frame.

### Upstream features Echo relies on

Echo uses upstream's `WindowOptions::inactive_frame_interval` for unfocused
windows. `open_native_window` sets it for every Echo window, popouts included:
a 16 ms interval for the ordinary 20 ms (50 fps) animation cadence, a ~33.3 ms interval with `ECHO_INACTIVE_THROTTLE=1`, and `None` with
`ECHO_INACTIVE_THROTTLE=0`. Without a cap, unfocused windows render at display
rate, so the bounded default is intentional. Echo also uses the window visibility
observer (`observe_window_visibility`) and the `on_system_sleep` hook.

Note (Linux follow-up): upstream Wayland now implements
`Window::request_attention` (`crates/gpui_platform_linux/src/linux/wayland/window.rs`).
Echo still uses `kwin::demand_main_window_attention` because
`flash_taskbar_for_attention` runs from Tokio IRC tasks without a `Window`
handle; migrating it is left for a Linux follow-up.

## Updating the pinned GPUI rev

1. Update the two `rev = ...` pins in the root `Cargo.toml`'s
   `[workspace.dependencies]` (`gpui`, `gpui_platform`).
2. In the fork, fetch the new revision and rebase the series onto it:
   `git fetch origin <new-rev>` and
   `git rebase --onto <new-rev> <old-rev> echo-paint-fork`. Resolve conflicts
   (`rasterize_shaped_line_mask` follows `paint_glyph`'s internals; compare against
   the upstream `paint_glyph` when it drifts). Build and test the fork's affected
   crates, including `cargo test -p gpui --lib`: `animated_image_patch_tests`
   fail if animation patching silently stops resolving its slots. Debug builds
   compile the HLSL at runtime, so also run `cargo check --release -p gpui_renderer_d3d11`,
   whose build script compiles the shaders with fxc.
3. Regenerate each patch file from its rebased commit with
   `git format-patch -1 <commit> --stdout > <echo>/patches/<name>.patch`
   (`gpui-paint-fork.patch` holds two commits:
   `git format-patch <new-rev>..<second-commit> --stdout`). `git format-patch`
   writes the fork commit's author into each `From:` header; the patch files are
   public, so set that header to the GitHub noreply identity before committing
   (the fork tree, which is all the setup scripts verify, does not depend on
   it). Update `scripts/gpui-fork-patches.txt` if the series layout changes.
4. Set `fork-tree` in `scripts/gpui-fork-patches.txt` to the rebased fork's
   `git rev-parse 'HEAD^{tree}'`, and update the `$PinnedRev` and
   `$ExpectedForkTree` literals in `scripts/setup-gpui-fork.ps1` (the release
   verification reads them; the script fails if they disagree with Cargo.toml
   or the manifest). Then confirm that both setup scripts reconstruct that tree
   from a clean checkout.
