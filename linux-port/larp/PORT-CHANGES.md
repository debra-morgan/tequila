# rust/larp: larp's code in port.dll

larp-formats is copied from larp (`git archive` of `crates/`) at the commit in LARP_COMMIT, under
GPL-3.0-or-later (LICENSE). Not one line of larp's code is changed. larp-game-sgd5 (sgd5.rs, which
rust/yeet_spirv's examples include) is larp's at LARP_COMMIT too.

One data file differs: larp-formats/src/bcpack-tables.bin is empty here. The BCPack tables stay
out of the repo and port.dll (notes/files.md "BCPack decoder"; rust/bcpack_ffi reads them at run
time). larp-formats' `Tables::builtin()` then returns an error; nothing in port.dll calls it.

## larp-gpu's view and sampler rules (rust/yeet_larp/src/larp)

Until notes/vulkan.md "D3D12 removal" (11), rust/larp also held larp-gpu, larp-pipeline,
larp-shader, larp-core and larp-tracy, unchanged but for a bridge module (`larp_gpu::port`) that
rust/yeet_larp called. The Vulkan backend reaches only that bridge, so the bridge and the larp-gpu
items it reaches were copied into rust/yeet_larp/src/larp at LARP_COMMIT and the five crates (and
larp-core's catalogs, rust/locales) were removed. Each copied function is larp's text as is; what
differs is listed here and at the top of each file, marked `PORT`.

| File | From larp at LARP_COMMIT | Changed |
|---|---|---|
| larp/mod.rs | larp-gpu src/port.rs (the bridge the port had added) | without `sampler_larp`, `element`, `pc_format`, `constant_bytes`, `in_texture` (nothing in port.dll calls them); `Null` is views.rs's |
| larp/views.rs | larp-gpu src/descriptor.rs `View`; src/descriptor/host.rs `view_stride_word` .. `twin_uav`, `buffer_view_ok`, `buffer_null`, `refusal`, the null descriptions, `VIEW_SLACK`; then the bridge src/descriptor/host/port.rs | `View` has the three forms the bridge makes; `buffer_view_ok` and `buffer_format_support` take the device's format support as a callback (larp: `host().format_support`); `buffer_null` without the two `diagnostics` reasons; larp-shader's `VIEW_INTEGER` / `VIEW_SIGNED` defined here |
| larp/resource.rs | larp-gpu src/resource.rs `element`, `pc_format`, `family`, `depth16_as_32_for`, `depth_view_cast_for` | `depth16_as_32` reads `LARP_INTEL_DEPTH16_AS_32` with no Battlemage default (larp sets that from its own device, never made in port.dll: false before the copy too) |
| larp/sampler.rs | larp-gpu src/sampler.rs `Fields`, `host_with_upscale`, its helpers; larp-shader src/emit/sampler.rs `lod_bias` and the bias limits; the bridge src/sampler/port.rs | none |
| larp/host.rs | larp-gpu src/host.rs `is_all_subresources`, `twin_copy_indices`; src/barriers.rs `WHOLE`; larp-core src/wine.rs `on_wine`, `is_wine` | none |

What the bridge leaves out of larp's `buffer_srv_on` / `buffer_uav`, because it needs larp's own
state (larp's device is `host()`, which makes a D3D12 device):

- `Shadow::on_element`: larp makes a typed shader view that is not on an element of its buffer on
  a copy of the bytes on the element's grid. The port has no such copy: the view is null
  (`OFF_ELEMENT`).
- `byteviews::srv`: on a device without byte-offset buffer views, larp makes a view that ends past
  4 GiB null. Not mirrored.
- `host().format_support`: the caller passes the device's D3D12_FORMAT_SUPPORT1.

The check that the copy gives what larp-gpu gave: rust/yeet_larp/src/golden.rs runs the eight
exports port.dll calls over 36,262 fixed inputs; its digest was taken with yeet_larp calling
larp-gpu, and the copy gives the same lines byte for byte. yeet_larp is a staticlib only; its
tests are unit tests (src/tests.rs, src/golden.rs), run under Wine.

## larp-hle's xg_xs.dll module (rust/yeet_xg, A209)

rust/yeet_xg/src/modules/xg.rs is larp's crates/larp-hle/src/modules/xg.rs at the commit in
LARP_COMMIT, GPL-3.0-or-later, with two changes: `pub mod port;` at the end, marked
`PORT (added, rust/larp/PORT-CHANGES.md)`, and `extern "win64"` for `extern "system"`, which is the same
on Windows and lets the title call it in a Linux process. It is the PC target of the imports
xg_xs.dll!XGCreateTextureComputer and XGSuggestSwizzleMode (src/port/imports.tsv).

| File | Added | What it does |
|---|---|---|
| yeet_xg/src/lib.rs | new | the glue xg.rs names from larp-hle, and nothing else: `HleModule`, `HleExport`, `hle_export!`, `xasync::{E_NOTIMPL, E_INVALIDARG}`, `xgameruntime::{HRESULT, S_OK}` (larp's values) |
| yeet_xg/src/modules/xg/port.rs | new | the exports: `yeet_xg_create_texture_computer` and `yeet_xg_suggest_swizzle_mode` call xg.rs's `XGCreateTextureComputer` / `XGSuggestSwizzleMode`; the C callers' ABI (src/textures/yeet_xg.h) over larp_formats::texture: `yeet_xg_texture_init` (xg.rs's own `texture`, so the Layout word and description rules are larp's), `yeet_xg_bytes_from`, `yeet_xg_detile`. `catch_unwind` at the C ABI |
| yeet_xg/src/tests.rs | new | the C ABI against larp_formats::texture, and the title's slot 0x50 call (1403441f0) |

xg.rs's own three tests run in yeet (`cargo test -p yeet_xg`).

## larp-game's button prompts (rust/yeet_prompts, A250)

rust/yeet_prompts is larp's crates/larp-game/src/prompts.rs with prompts/{hook,mouse_icons,nintendo,playstation}.rs and
crates/larp-core/src/pad.rs, at the commit in LARP_COMMIT, and PengVIn's crates/rico/src/prompts/font_native.rs (at
rust/pengvin/PENGVIN_COMMIT), all GPL-3.0-or-later. The keys and the device used last come from
rust/yeet_win32/src/input/prompts.rs. How it works: notes/input.md "Button prompts".

| File | Changed |
|---|---|
| all | `larp_core::pad` is `crate::pad`; `tracing` lines are `crate::log` (a callback); no `cfg(windows)`; `extern "win64"` for `extern "system"` |
| prompts.rs | without prompts/actions.rs, larp's opt-in direct actions, which the port doesn't have: no icons 1024 and up, no minigame and gym live classes, no `parameter_label`. Without `HookOffsets`. `resolve_slot` shows an icon of several directions with the arrow keys where those are bound. `length` in place of `f64::hypot`, an import nothing answers on Linux |
| prompts/hook.rs | `install` takes the title's functions and patches nothing: src/ui/141a30040_sf_url_build.c and 1458f2b90_larp_ApplicationDomain_getDefinition.c, which replace them, call `movie_address` and `class_lookup`. Without the input resolver's hook (direct actions). A panic while drawing leaves the title's movie |
| prompts/playstation.rs | without the log line per icon |
| prompts/font.rs | PengVIn's, in place of larp's GDI one, which a Linux process can't use. Changed: the folders searched (Windows' and Wine's too), the order of the faces, and `drawn_sign` for fonts without arrows, Enter or Backspace |

Not copied: PengVIn's art_data.rs (key pictures of unclear origin) and gamefont.rs (the title's own font).

## EngineHook's shader repairs (rust/yeet_spirv/src/repairs.rs, A256)

After EngineHook (GPL-3.0-or-later) at commit dfd0ad8, crates/enginehook-shader-tuning
src/corrections. It edits its decompiler's form of a program; repairs.rs has the same change as
console instructions, so none of its lines are copied, only what is wrong and what to do instead.

| Repair | From (dfd0ad8) | Change |
|---|---|---|
| shadow tile edges (559d9f0184e15fe3) | tile_edges.rs | the two group memory reads are made only by lanes whose neighbour is in the tile; the others hold infinity (EngineHook selects after the read) |
| untraced rays (34992f2b65a789a5) | untraced_rays.rs | asks for bit 29 alone, which a ray of all ones has too (EngineHook asks for both). Its ten other programs are not repaired |

## Hand-written compute programs (rust/yeet_spirv/own, own.rs)

From larp (GPL-3.0) at commit b90e62399, shaders/replace. The exact form (without LARP_FAST_REPLACE); the arithmetic is
unchanged. Off unless SCARLETT_VK_OWN_SHADERS names them.

| Ours | From | Changed |
|---|---|---|
| own/8bbcbda6008eaa37.hlsl | 8bbcbda6008eaa37.compute.hlsl | buffers by their V# (larp.hlsli) in place of heap views and the shift table; images and samplers by our set 0; groups of 32x1x1; no base group of a split dispatch |
| own/2dc364df5d3278b8.hlsl | 2dc364df5d3278b8.compute.hlsl | the same; packed outputs also to views of whole numbers; WaveReadLaneFirst of values that are the group's own left out |

## tequila's ray bin offsets (rust/yeet_spirv/own/2809db6c31de483d.hlsl, A267)

After shaders/replace/ray_bin_offsets.hlsli and 2809db6c31de483d.compute.hlsl of tequila (a larp fork, GPL-3.0-or-later)
at commit 207a096. Kept: 1,024 threads a group, the three steps before the list, the search for a thread's first bin.

| Changed | |
|---|---|
| buffers | by the title's V#s through own/title.hlsli, 32-bit elements; past the end a read is 0 and a write is dropped |
| group | 32 x 32 for 1024 x 1; no early return before the barriers, so every thread meets all three |
| counter | no write where the address has no memory |
| 9d1d228b02e56a96 | not taken |

## tequila's haze apply (rust/yeet_spirv/own/combined_deferred.hlsli, A286)

After tequila shaders/replace/577248728544d74b.compute.hlsl (207a096, GPL-3.0), for 577248728544d74b and e9f044cc2135ac16.
Kept: the pass there once instead of twice. Changed: buffers and pictures as own/larp.hlsli reads them; the arithmetic in the
console's order; a pixel that the haze does not reach neither reads nor writes the picture.

## The final gather and the probes' spatial filter (rust/yeet_spirv/own, A271 and A278)

| Ours | After | Changed |
|---|---|---|
| own/final_gather.hlsli (2dc364df5d3278b8, 940c2635dc1312f4) | larp shaders/replace/ of both names (b90e62399); the one loop for the two specular pictures after tequila (207a096) | one source for both programs; one decoder of the probe light; wider reads; an infinity is asked for only where one can be |
| own/8cb27ccf2d50c606.hlsl | the arithmetic of tequila's program of that name (207a096) | each neighbour probe made ready once a group; sums and products `precise` |

## tequila's anti-aliasing (rust/yeet_spirv/own/df11dcd012cd7382.hlsl, A290)

After shaders/replace/df11dcd012cd7382.compute.hlsl of tequila (a larp fork, GPL-3.0-or-later) at commit 207a096. Kept: one
barrier, the order of work, the edge test without a division.

| Changed | |
|---|---|
| buffers, images, samplers | by the title's tables and V#s through own/title.hlsli and larp.hlsli; the table's places looked up once |
| constants | read in whole rows of 16 bytes; 0 past the end |
| sums | in the console's order and `precise`, with the console's own arctangent for the lightness, so the bits are the same |
| products | 0 times infinity is 0, where the console's are |
| group | 32 x 2 for 64 threads, waves of 32 |

## tequila's light pyramid (rust/yeet_spirv/own/2da4beb386509b77.hlsl, A290)

After shaders/replace/2da4beb386509b77.compute.hlsl of tequila v1.0.0 (a larp fork, GPL-3.0-or-later) at commit 4d901129.
Kept: the Morton order of a group's threads, the values of threads past the edge.

| Changed | |
|---|---|
| buffers, images, samplers | by the title's tables and V#s through own/title.hlsli and larp.hlsli |
| barriers | one for three: the small levels are made inside a wave, only the tiles go through shared memory |
| levels | worked out only by the threads whose result is used |
| group | 32 x 8, waves of 32 |

## tequila's sun shadow in tiles (rust/yeet_spirv/own/ab5455fc6abb804f.hlsl, A290)

After shaders/native/ab5455fc6abb804f.compute.hlsl of tequila v1.0.0 (a larp fork, GPL-3.0-or-later) at commit 4d901129. Kept:
its arithmetic and its order of work.

| Changed | |
|---|---|
| buffers, images, samplers | by the title's tables and V#s through own/title.hlsli and larp.hlsli |
| the shadow's edge | the console's one angle and its one search, for tequila's mean of several angles |
| colour through the shadow | the console's vote over a wave of 64 and its six places |
| rounding | in each place of the search the product the console leaves unrounded, and its order of the last sums |
| sine | by the steps of `turns` in PengVIn's translator (GPL-3.0-or-later; rust/pengvin/PENGVIN_COMMIT), as the console's program has it in the port |
| group | 32 x 8, waves of 32; votes of the two halves of a console wave through shared memory |

## tequila v1.1.0 shaders (12-31)

`rust/yeet_spirv/tequila/native/` is `shaders/native/*.hlsl, *.hlsli` of https://github.com/recompdev/tequila, tag v1.1.0,
commit 156812b6, GPL-3.0, unchanged. `rust/yeet_spirv/tequila/adapt.py` makes the ones of `on.txt` ours while building.
