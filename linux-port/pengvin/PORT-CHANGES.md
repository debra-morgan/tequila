# PengVIn code in this port

`pengvin-shader/` is a copy of PengVIn's `crates/pengvin-shader` at the commit in `PENGVIN_COMMIT`
(PengVIn 0.3.3 hotfix), GPL-3.0-or-later like this workspace (`LICENSE` is PengVIn's). Copied by the
user's decision of 2026-12-28 (option C: PengVIn's console-shader translator on our own memory model,
through our own Vulkan layer, with no driver changes).

Every change made to the copy is listed here, file by file, with the reason. A file not listed is
byte-for-byte PengVIn's.

| File | Change | Why |
|---|---|---|
| pengvin-shader/src/spirv/target.rs | New `Addresses::Paged` (last variant); `indexed_nvidia` takes it like Rebased; `unported()` refuses Paged with Raw descriptors, lane_ir, texel_windows or nir | V2: title addresses through the port's page table (notes/vulkan.md V2) |
| pengvin-shader/src/spirv/addresses.rs | Page-table constants; `paged()` (two-level lookup, miss page); `arena_plus`, `arena_plus_backed`, `and_backed`, `arena_at`, `arena_end`; Paged in `title_va*`, `arena_and_size`, `rebased_checked_bytes` | The one place a title address becomes ours; Rebased emits the same SPIR-V as before |
| pengvin-shader/src/spirv/mod.rs | Re-exports `PAGE_BYTES`, `PAGE_CHUNK`, `PAGE_CHUNKS`, `PAGED_SPACE` | The layout for tests and the host side |
| pengvin-shader/src/spirv/salu.rs | `arena_scalar_words`: base via `arena_plus_backed`, a miss selects 0 | Scalar loads through the table |
| pengvin-shader/src/spirv/mem.rs | Three `arena + offset` sums now `arena_plus` | Vector/flat accesses through the table |
| pengvin-shader/src/spirv/lower.rs | Table CBV slot and the nvidia_shapes CBV loads through `paged()` / `arena_end()` | Constant buffers through the table |
| pengvin-shader/src/spirv/lower/waterfall.rs, roots.rs | `Rebased` matches also take `Paged` | Same arena-style paths |
| pengvin-shader/src/spirv/tests.rs | `mod paged;` | Registers the new tests |
| pengvin-shader/src/spirv/tests/paged.rs | New (port's own) | Paged: reads, misses, page crossing, stores, pointer provenance, cache key, reused lookups against one lookup per access |
| pengvin-shader/src/spirv/tests/memory_forms.rs | `Memory::Paged` and the buffer-load test run on it; again under `without_paged_reuse` | Paged loads checked against the interpreter, with and without lookup reuse |
| pengvin-shader/src/ir/builder.rs | New `is_hoisted`, `load_invariant` (a load of read-only memory made once per block, or in the prelude for a hoisted address), `paged_reuse`; test-only `without_paged_reuse` | V2 reuse: one page lookup per address and block, entry-block lookups (notes/vulkan.md "V2 reuse") |
| pengvin-shader/src/spirv/cfg.rs | New `Cfg::unwritten_sgprs` (per block, the SGPRs no write reaches) | Which user SGPRs still hold their input value |
| pengvin-shader/src/spirv/lower.rs (V2 reuse) | `fixed_sgprs`, `unwritten_in`, `unwritten_here`; user SGPR init records the prelude value under Paged; `read_sgpr` returns it in a block no write reaches; `write_sgpr` drops it; `lower_block_with_active_lanes` split into it and `lower_block_unwritten` to scope it to the block's own code | Addresses from user SGPRs, and their lookups, hoisted |
| pengvin-shader/src/spirv/target.rs (V2 reuse) | `PAGED_VERSION`, written by `hash_seams` for Paged | A changed Paged translation is a new cache key |
| pengvin-shader/src/spirv/addresses.rs (V2 reuse) | `paged()` reads the table through `load_invariant` | The reuse itself |
| pengvin-shader/src/spirv/mod.rs, wave64.rs, lower.rs (local waterfalls) | `ShaderOptions::local_waterfalls` (off; hashed only when set); `try_key_waterfall`, `KeyWaterfall`, `waterfall_blocks`; the one-word loop also when it ends in `s_cbranch_execnz` | Each half of a paired wave goes through its own lanes' samplers alone: no meeting of the halves in those loops (yeet_spirv waterfalls.rs) |
| pengvin-shader/src/spirv/tests/wave64.rs (local waterfalls) | `a_half_goes_through_its_own_keys_alone_...` | Those loops against the interpreter, with and without the option, and the loops it must refuse |
| pengvin-shader/src/lane/mod.rs | `OWN_FORMATS` (tuning bit 30), `own_formats`; `TUNING_BITS`, the table of all tuning bits, and its test | Mesh and vertex programs by lane against our descriptors (yeet_spirv lanes.rs) |
| pengvin-shader/src/lane/mem.rs, build.rs | With it: `format_rows`, `decoded`, `decoded_number`; every float result exact | Typed buffers without texel buffers; the driver fuses nothing |
| pengvin-shader/src/lane/alu.rs | With it: `picked` (`v_movrels`), `summed` (`mad`/`mac` round twice), `clamps` is false | The console's results bit for bit; `med3` is no clamp when b > c |
| pengvin-shader/src/lane/mesh.rs | `behind`, `is_index`, `first_wave_alone`, `Leader::either`, `Leader::trail`; test `a_count_only_the_counts_read_keeps_its_value` | Counts read by nothing else keep their value; more groups pass by lane |
| pengvin-shader/src/lane/pass.rs | `settle_slots`: a sampler built by the program is found by its mark word | Phis of samplers |

## rust/yeet_vkdesc (V5, notes/vulkan.md)

Copied from PengVIn 868b0c8 `crates/pengvin-gpu` and `crates/pengvin-vk`, file by file as each
file's header says. `src/lib.rs` includes `pengvin-shader/src/spirv/indexed_abi.rs` unchanged
(`#[path]`), so the host and the shaders share one ABI.

| File | Change | Why |
|---|---|---|
| all | `tracing::warn!/info!` become `crate::log` (a C callback) | port.dll logs through the C side; no tracing subscriber |
| all | Paths: `crate::vk::ffi` / `crate::vk::SamplerDesc` become `crate::vk` / `VkSamplerDesc`; `pub(crate)` becomes `pub` | one small crate, called from C and the tests |
| vk.rs | Only the types, constants and structs used here; no `VkContext`, no loader | Rust does not load Vulkan; C passes handles and function pointers |
| sampler.rs | `world_bias`: no external upscaler; the world offset is set by `set_world_offset` | the port has no PengVIn frame state |
| buffers.rs | Title space bounds from `set_title_space` (PengVIn: `um::SPACE`, `TITLE_SPACE`); the card-buffer, card-window and cell branches of `encode_buffer_view` are removed; `encode_cbv` added from views.rs `create_cbv` | our memory model: V4's span allocator gives the title's GPU address space; those PengVIn modes are off on NVIDIA |
| formats.rs | `FormatSupport::probe(ctx)` becomes `from_probed(features...)`; `view_usage(ctx, ...)` removed (callers pass the format features to `view_usage_for_features`); the `WIDE_4BIT_TARGETS` switch removed; `ResourceDesc`, `element` and `native_image_desc` from pengvin-gpu; `compute_create_params` without the alias and narrowed-RT inputs | no Vulkan context in Rust; one image per resource, as V4 makes them |
| views.rs | `make_view` split: `view_params` returns the view's parameters, C (or set 0) makes the view; an attachment when the key asks for COLOR/DEPTH_STENCIL_ATTACHMENT usage (PengVIn passes `attachment` from `resolve_rtv_dsv`); `TEXTURE_3D` public | the VkImageView is made where the device is; RTV/DSV views share the view cache |
| handles.rs | `is_image_handle`: the number and joined words must be 0; handle words take slots, not views (`sampled_words`, `storage_words`, `sampled_array`, `storage_arrays`) | plain mode: no numbers, no joined images; slots are given by the caller |
| slots.rs | Retirement by submission value: `release(view, last_use)` queues the slots and `retire(done)` frees them (PengVIn: a `Retiring` dropped by its sync); `Room` reduced to `most`; `unsupported` takes a plain `Limits` | V3's submission timeline; plain mode |
| literals.rs | Own header (`PCVLIT01`, a caller key, a nonce) before PengVIn's 17-byte records; no backup copy (records are appended and synced one by one, a torn last record is cut); `epoch()` added; no `std::os::unix` FileExt, no tempfile; the "beside the title" and wanted-file paths removed | the shader cache keys on the epoch, so a changed translator or layout never reuses stale slots; port.dll is a Windows target |
| set0.rs | From indexed.rs, views.rs, descriptors/mod.rs and pengvin-vk descriptors.rs (header lists the functions). Slot 0 of each image array is a null descriptor (robustness2 `nullDescriptor`, required by V3), not PengVIn's 8 dummy images; a released image's slots are rewritten to null and its views destroyed in `retired(done)` once the GPU is past `last_use`, not repointed at the dummy at release; the RTV/DSV record holds the VkImage, not the resource pointer, and the image's ResourceDesc stays in set 0's live-image map; no joined/cell/small sets, set 1 or descriptor buffers; the device is a table of C function pointers (`device.rs`) | no dummy images to make and clear (a null read gives zero colour as the 0-cleared dummies do; whether its alpha is 0 or 1 is not checked against PengVIn's 0); a slot used by a pending submission is never updated (UPDATE_UNUSED_WHILE_PENDING allows only unused ones); our resources are V4's stand-ins |
| ffi.rs, device.rs | PC: the C ABI (vkdesc_pc.h) with catch_unwind on every export; Vulkan structs and the function table | Rust does not load Vulkan |
| heap.rs, heap_object.rs | PC code, not copied: the descriptor heap word store and the ID3D12DescriptorHeap stand-in, with PengVIn heap.rs's increments (32/16/64/64) and its heap object's role; a RAM copy plus a GPU_UPLOAD span below 4 GiB, written through; copies read the RAM copy | our memory model (V4 spans, title addresses); PengVIn's shaders take table addresses as 32 bits |
| view_slots.rs | PC code: the device's Create*View slots over ffi.rs's view calls (PengVIn's views.rs words) and the heap store; buffers by V4's title address, textures null until V4's image lookup | our resources are V4's stand-ins |
| literal_file.rs | PC code: the default literal sampler file (`shader-objects\literals-<translator>.bin`), where PengVIn keeps its file beside the title | next to V6's shader cache, keyed by its translator id |
| set0.rs (null check) | No change: the "alpha not checked" note above is answered from the robustness2 spec (notes/vulkan.md V5 "Null, not dummy"): sampled reads match PengVIn's dummies (0,0,0,0); R32 storage reads differ in alpha (null 0, dummy 1), stores are discarded, size queries are unspecified | recorded, no fix needed |
| cells.rs (words 4 to 7 of typed buffers for lanes) | pengvin-gpu indexed/cells.rs, numbers.rs | Texel buffers are in a set 1 of their own (bindings 0 read, 1 stored, 65,536 slots each), not bindings 64 and 65 of set 0: set 0's layout, which every kept binary was made against, stays. One view per buffer object and format from its first byte (PengVIn: one arena), given back when the buffer goes. Only with SCARLETT_VK_LANE_COMPUTE=1; else no set 1 and the words are 0 |
| set0.rs, handles.rs (words 5 and 6 of images for lanes) | pengvin-gpu indexed.rs `joined_images`, numbers.rs | No joined arrays: an integer view takes a second slot in the float array of its shape (atomics: the R32_UINT array), so the bindings and their sizes stay. A B5G5R5A1 storage image has none. Only with the lane switches |

## PengVIn code copied into yeet_spirv

rust/yeet_spirv copies a few functions from PengVIn crates that are not copied whole. Each file
names its source in a header comment; the changes are only at the edges:

| yeet_spirv file | From (868b0c8) | Change | Why |
|---|---|---|---|
| src/target.rs | pengvin-vk vk/host.rs `nvidia_target`, `card_target`, `ShaderFacts`, `TargetCaps`, `F32Denormals`; vk/host/driver/nvidia.rs `RULES.shader`; vk/context.rs `Subgroups` | The driver is fixed (one `NVIDIA_SHADER_RULES` const for `driver::rules(id)`); `card_target` returns None instead of indexing `[0]`; `nvidia_target()` then sets `Addresses::Paged` | No Vulkan context in a pure crate; V2's paged addresses |
| src/target.rs (`nvidia_target_with`) | vk/host.rs `shader_facts.partial_hw_f32_flush = probe_partial_hw_f32_flush(ctx)` before `card_target` | The probe's answer is an argument | Restores PengVIn's behaviour on NVIDIA: the port's copy had dropped the probe and always flushed every f32 denormal in software (A214: about a third of the instructions; 2.4-3.8x NVIDIA compile time on compute) |
| src/ftz.rs | vk/ftz_probe.rs `probe_partial_hw_f32_flush`, `run_probe`; the gate in vk/host.rs (`probes_f32_flush && !flush_to_zero && !preserve`, driver/nvidia.rs `probes_f32_flush: true`) | VkContext's helpers written out with ash on the device vk_pc.c hands over (`pc_spirv_ftz_probe`, at device creation); the answer goes to `nvidia()`, not `ShaderFacts`; logs through C, not tracing; a probe that has not finished at the hang cap leaks its objects | Same as PengVIn: full software flush when the probe fails or differs |
| src/programs.rs | pengvin-gpu d3d12x/pipeline.rs `container_programs`, `pick`, `slot_prefs`, `compute_options`, `views_read` | No once-per-kind log of refused containers; `views_read` takes the target as an argument; compute is slot 6 | No tracing in port.dll; no global backend target |

## rust/yeet_vkres (V4, notes/vulkan.md)

Only `src/footprint.rs` is PengVIn's: from 868b0c8 `crates/pengvin-gpu/src/resource.rs`
(`element`, `mip_count`, `subresource`, `copyable_footprints`, and the test
`upload_footprints_follow_the_pc_rules`). privdata.rs follows PengVIn's object.rs and
resource.rs builds its objects with yeet_com (both below). The rest of the crate is the port's
own.

| File | Change | Why |
|---|---|---|
| footprint.rs | `copyable_footprints` becomes `footprints(desc, first, count, base, each)`, returning the total; slots.rs writes D3D12's outputs; `first + i` is checked; no `tracing::warn!` (slots.rs logs through C); the test is rewritten against `footprints`, with its asserts unchanged; the buffer, depth-stencil plane, array-slice and NULL-desc tests are new | C ABI device slot 38 of the port's stand-in device; no tracing subscriber |

## rust/yeet_vkcompose (V7 present composite, notes/vulkan.md)

From 868b0c8 `crates/pengvin-vk/src/vk/compose.rs` and `compose/`. lib.rs, ffi.rs, vk.rs,
shaders.rs and the tests are the port's own.

| File | From (868b0c8) | Change | Why |
|---|---|---|---|
| shaders/quad.vert, plane.frag, pq.glsl, colour.glsl | vk/compose/ | A 2-line header only | — |
| build.rs | pengvin-shader glsl.rs `compile`; pengvin-vk build.rs variants "quad", "plane{-1..5}" | Only those modules, glslangValidator run directly | The composite's modules alone, no pengvin-shader build |
| src/place.rs | compose.rs `Space`, `Shape`, `Placed`, `scene_load_op`, `canvas`, `content`, `spot_on`, `spots`, `place_keeping`, `Filter`, `FILTERS`, `TEXEL_SLOT`, `FILTER_SLOTS`, `plane_filters`, `aligned_taps`, `CRISP_MAX`, `crisp_reduction`, `reduction`, `plane_filter`, `filter` | `Space` derives `Hash`; `plane_filter` takes (width, height, VkFormat) instead of a `NativeImage`; `Filter::shader` returns the module name; items for the HDR10 output (`plane_filters`, `FILTER_SLOTS`, `Texel`, `Stack`, `Shape::covers`, `crisp_reduction`) kept but unused; `place`, `grid` and `keep_shapes` not copied | Pipeline keys; no PengVIn image type; SDR only for now |
| src/vk.rs | — | PengVIn's `VkFormat`, `VkExtent2D`, `VkViewport` and load-op names over ash | place.rs compiles as copied |
| src/composer.rs | compose.rs `Push`, `scene_first`, `plane_pipeline`, `Composer::create` / `sampler`, `record_into`'s direct path, `draw_plane`; graphics.rs `Pass::Screen` | Direct path only (no intermediate grid, HDR10 output, grade, overlays or STACK binding 1); descriptor sets from a pool, one per frame slot and plane, not push descriptors; pipelines made on first use; `scene_first` over (plane, held) pairs; UI white 200 (present_pc.c paper_white) not 203; `keep = false` in `place_keeping`; a plane in another DXGI colour space is drawn as sRGB, not left out; the source rect and placement are checked against the image first; a plane is a texture stand-in through `pc_vk_image_of`, viewed at mip 0 / layer 0 in GENERAL and AddRef'd until its frame slot's next record | VK_KHR_push_descriptor optional here; the DXGI path's white and plane rules; the port's memory model |

## rust/yeet_vkdev (the Vulkan core, notes/vulkan.md V3)

rust/yeet_vkdev replaces src/graphics/vk/vk_pc.c and present_vk.c (A216). vk_pc.h and
present_vk.h are unchanged. A few functions are copied from PengVIn 868b0c8
(GPL-3.0-or-later, `crates/pengvin-vk/src/vk`), and each file names them in its header. The
rest is the port's C, moved to Rust as is: the same required features, the same optional
extensions and feature bits, the same queues, submission, swap chain and log lines.

| yeet_vkdev file | From (868b0c8) | Change | Why |
|---|---|---|---|
| src/device.rs `enumerate` | mod.rs `VkError::enumerate` | Returns the VkResult instead of a VkError | No VkError in the port |
| src/device.rs `missing_feature` | context.rs `missing_feature` | The port's longer required list, plus robustness2 `nullDescriptor` | V5 relies on null descriptors; notes/vulkan.md lists the required features |
| src/device.rs `local_vram_mib`, `preference` | host.rs `Host::local_vram_mib`, `Host::preference` | Only a discrete GPU is taken unless SCARLETT_VK_DEVICE names one. The "MiB local" log and the pick use the largest device-local heap; vk_pc.c summed the heaps | The integrated GPU is never used by default |
| src/present.rs `present_mode_for`, `present_mode_name` | swapchain.rs, the same names | As is, with ash's mode type in place of u32. SCARLETT_VSYNC=0 now takes MAILBOX, then IMMEDIATE; present_vk.c took IMMEDIATE first | PengVIn's order; FIFO stays the default |
| src/present.rs (extent, alpha) | swapchain.rs: the extent clamp when the surface follows the swap chain; composite alpha (OPAQUE, else the lowest bit offered) | None | |
| src/submit.rs, src/fns.rs, src/log.rs, src/lib.rs | none: the port's own | | PengVIn submits from one thread to one queue; it loads libvulkan on Linux (port.dll loads vulkan-1.dll and has a Win32 surface); it has no page-table prologue or device-lost report |

The yeet_vkdev code has no unified-memory, RADV or NVK paths.

`pc_vk_log` stays C (src/graphics/vk/vk_log.c). It is printf-style, and stable Rust cannot
define a C-variadic function.

## rust/yeet_vkshader (V6 shader objects and their caches; formerly src/graphics/vk/shader_vk.c)

From 868b0c8 `crates/pengvin-gpu/src/d3d12x/objects.rs` (`Link`, `links`, `object_key`) and
`object_store.rs` (`entry_header`, `check_entry`, `tmp_beside`, `write_tmp`, `rename_tmp`,
`put`). The rest (the port's translation key, translator and folder ids, the record, the make
steps over a `Backend`, the tests, `c-keys/`) is the port's own, carried over from shader_vk.c
byte for byte: no kept `.sobj` or `.spv` is made again.

| File | Change | Why |
|---|---|---|
| lib.rs (`links`, `object_key`) | `pub` instead of `pub(crate)`; the stage constants are ash's, as `u32` | One small crate; no PengVIn backend module |
| store.rs (`entry_header`, `check_entry`) | The magic is a parameter: `PCSHOBJ\0` / `PCSPIRV\0`, format 2 (PengVIn: `PVSHOBJ\0`, 1) | The port's files on disk stay as shader_vk.c wrote them |
| store.rs (`tmp_beside`, `write_tmp`, `rename_tmp`, `put`) | Free functions; the temp name is the final path plus `.<pid>.<seq>.tmp` (PengVIn replaces the extension); `put` takes the payload in parts; `make_tmp`'s retry inlined; no shard directory is made and no timing instrument | The port's folders are flat and made at start; record and code are written without a copy |

## rust/yeet_com (COM for the stand-ins; yeet_vkqueue d3d.rs, formerly d3d_vk.c; yeet_vkres resource.rs, formerly resource_vk.c)

From 868b0c8 `crates/pengvin-win32/src/com.rs`: `Guid`, the HRESULT constants, `QueryFn` /
`AddRefFn` / `ReleaseFn`, `Interface`, `query`, `com_addref`, `com_release` and `interface!`.
First yeet_vkqueue's com.rs, now its own rlib crate so yeet_vkres builds the resource and heap
objects with it too. yeet_vkqueue's d3d.rs (the three objects' slots over yeet_vkqueue's fences
and console queues, the V4-V6 hooks, `pc_vk_feature_facts`) and yeet_vkres's resource.rs (the
resource and heap slots, the constructors, the tile mappings over yeet_vkmem's spans) are the
port's own, carried over from d3d_vk.c and resource_vk.c slot for slot.

| Item | Change | Why |
|---|---|---|
| HRESULTs, IIDs | `S_FALSE`, `CLASS_E_NOAGGREGATION`, `REGDB_E_CLASSNOTREG` left out; `E_FAIL`, `E_OUTOFMEMORY`, `DXGI_ERROR_NOT_FOUND`, `DXGI_ERROR_DEVICE_REMOVED` and the D3D12 IIDs (d3d12.h) added | What the stand-ins answer |
| `query_logged` | New: `query`, and an IID the object does not have logged once per IID (64 kept) | d3d_vk.c's `pc_vk_d3d_say_iid` line, unchanged |
| `Interface` | `# Safety` docs and SAFETY comments added | Port rule: every `unsafe` says why |
| `Retained`, `stub_notimpl`, class factories, `ActivateAudioInterfaceAsync` | Not copied | No user here |
| `interface!` | Used through its `@table` arm (the device keeps its own AddRef/Release: static, never freed; QueryInterface is `query_logged`) | d3d_vk.c's behaviour |
| `query_logged` | Takes the log function (`yeet_vkqueue`'s `sys::log`) | An rlib with no log of its own |
| `interface!` | `#[macro_export]`, paths through `$crate::` | Used from two crates |
| IIDs, HRESULTs | `IID_ID3D12Resource`/`1`/`2`, `IID_ID3D12Heap`/`1`, `DXGI_ERROR_MORE_DATA` added | resource.rs, privdata.rs |

## rust/yeet_vkres privdata.rs (ID3D12Object Get/SetPrivateData[Interface] of resources and heaps)

After 868b0c8 `crates/pengvin-vk/src/object.rs` `get_private_data` / `set_private_data`: the
same answers (an unknown GUID sets the size to 0 and answers DXGI_ERROR_NOT_FOUND, a NULL buffer
asks the size, a short one gets DXGI_ERROR_MORE_DATA and the size).

| Item | Change | Why |
|---|---|---|
| The store | One `Mutex<Vec>` per object instead of PengVIn's global `BTreeMap<(object, GUID), bytes>` | The entries go with the object (resource_vk.c's `rv_privs`) |
| SetPrivateDataInterface | Added: the object is held with a reference while stored, Get hands out another (8 bytes, the pointer); a replaced or removed one is released after the lock | D3D12's contract, as resource_vk.c kept it |
| Set with size 0 or NULL data | Removes the entry (PengVIn removes only on NULL data) | resource_vk.c's behaviour |

## rust/yeet_spirv prepare, rust/yeet_vkshader facts.rs (per-PSO shader options, A219)

After 868b0c8 `crates/pengvin-gpu/src/d3d12x/pipeline.rs` (GPL, PengVIn authors):
`container_stages` (4352-4452), `build_graphics_pso` (4310-4345), `Staging::new` (3450-3500),
`FixedState::pixel_outputs` / `dual_source` / `writes_depth_early` (1638-1740), `link` (4007),
`Linked::link_outputs` / `fill_rect` (3160-3181), `rect_corners` (3388), `outputs_of` (3977),
`written_slots` (3131), and `backend.rs` `vk_format_class` (3038). The option values are
PengVIn's NVIDIA path's; the inputs come through `pc_spirv_links` (`Links::pixel`, `Links::facts`)
instead of PengVIn's `Recipe`, and each stage translates on its own (no linked pair object).

| Item | Change | Why |
|---|---|---|
| `Staging::new`'s fixed-state half | yeet_vkshader `facts::of` derives the variant's facts (target classes, dual source, alpha to coverage, masked, rect list) from `Fixed` + `Targets`; yeet_spirv applies them (`stage_pixel`) | The facts enter the translation key (`pso-options-v1`), so a kept module matches its options; no code is parsed on the draw thread |
| `vk_format_class` | `facts::dxgi_class` over the DXGI format (tested against yeet_vkdesc's DXGI-to-Vulkan table) | Targets hold DXGI formats here |
| `link`'s producer reads | The pixel program staged again inside the producer's translation (`produce`) | Stages translate one at a time; the key holds the pixel container's hash |
| `rect_corners` | `vs_pos_format` 0 accepted as well as 4 | PengVIn sets it only on register-built pipelines, so as is it never fills rects for container programs; the clamp touches position export 0 only |
| `rect_corners`, failed | Not copied: no rect GS (`Rects::Ours`); the variant still draws with VK_NV_fill_rectangle | vk_list pso.rs's rect path |
| `graphics_user_layout` shared MS+PS, `pixel_offsets`, `mesh_offset` | Not copied | The port's root layout gives the pixel stage words 32-63 always |
| Mesh batching (`mesh_statistics`, `mesh_rows`, `mesh_table`, `mesh_draws`, `row_param`), `select_pair` native modules, `pair_recodes`, `nvidia_tuning`, `ps_normalized` / `ps_unused_channels`, by-compute, title patches | Not copied | Batching, native modules and title patches are PengVIn's own; the rest is NVK / lane IR / RADV only |
| Without facts | Every option as before (old keys and translations unchanged) | Compute, and callers that give no PSO state |

## Copied outside this folder: texture memory

| File | From | Change |
|---|---|---|
| ../yeet_vkmem/src/ranges.rs | crates/pengvin-vk/src/vk/texture_heap/ranges.rs | None |
| ../yeet_vkmem/src/texmem.rs | Follows crates/pengvin-vk/src/vk/texture_heap.rs (`allocate`, the expansion lock) | The port's own; no spilling, moving or budget checks |

## The program's own table, when the analysis gives up

| File | Change |
|---|---|
| pengvin-shader/src/spirv/pcrel.rs, salu.rs, lower.rs | `CodeReads::mixed`: a program whose code addresses `track` cannot follow is no longer refused (PengVIn refuses it). `s_getpc_b64` gives `CODE_VA` + offset, and each `s_load`, `global_load` and `flat_load` picks the embedded table or title memory by its address at run time. Not for programs with extra roots, calls or register jumps. 45 programs, all refused before; translate_all's rows show every other module unchanged, so yeet_spirv `SAME_MODULES` keeps the cache |
| pengvin-shader/src/spirv/pcrel.rs | A table of more than 4 KB (`LARGE_TABLE`; 64 KiB in the row below) holds only what follows the last instruction. NVIDIA's compiler takes RAM and time with a local table's size: 10 GB and 38 s for the 34 KB of a CS_GatherRaymarchedLocalLights, 0.3 GB and 3 s without its instructions; the pool ran eight at once and the machine ran out of memory (r392-r395). 97 of 25,905 programs changed. |
| pengvin-shader/src/spirv/pcrel.rs | A table past 64 KiB (an index nothing bounds puts its start at the program's) holds only what follows the last instruction. The driver puts a larger one in per-thread memory: 488,960 bytes in CS_ScreenProbes_ActivateProbes, past the 4 GiB all threads share, and then every shader that uses such memory faults (Xid 13, runs 388-391). Two programs changed. yeet_spirv scratch.rs refuses any module that would do it again |

## rust/yeet_spirv/src/rays.rs (ray queries, A220)

After 868b0c8 `crates/pengvin-gpu/src` (GPL, PengVIn authors): `d3d12x/backend.rs`
`shader_target` / `options_for`, `host_rt/mod.rs` `ray_nodes_now` / `ray_lanes_now` /
`ray_triangles_now`, `d3d12x/rq_null_tlas.rs`; the device's extensions and feature bits after
`crates/pengvin-vk/src/vk/context.rs` (`want_as` ... `en_rt_cull`, 1030-1670). No pengvin-shader
source is changed.

| Item | Change | Why |
|---|---|---|
| `RayNodes::Structures` | Per program (a compute program with a BVH instruction), not for the whole target | Other programs keep their options, modules and cache keys |
| A program the lift refuses | Translated again with `Lowered` | Four of the title's; PengVIn fails them |
| `living_tops` | On with `Addresses::Paged` (PengVIn: only `Rebased`) | A title address is not a device address here either |
| `COUNTER` | The page holds only the living list; rays without a structure are not counted | Every ray misses until structures are built, and the count is an atomic add per ray |
| The page | A device-local, host-visible buffer in the page table (`mapped_at`); `Some(0)` (every ray misses, no memory read) when it cannot be made, where PengVIn panics | No shared address space |
| `rq_part_off`, `rq_force_opaque`, `rq_tmax_cap` | Not copied | The menu's switches and fast lighting (off by default) are not in the port |

## Rays that are not finite (pengvin-shader, A259)

After qfv (GPL-3.0) at commit 0e01e12, crates/victory-shader/src/emit_spirv/rayquery.rs `guard`.

| File | Change | Why |
|---|---|---|
| spirv/mod.rs | `ShaderOptions::rq_finite_rays`, in the options' hash only when set | A program made without it keeps its module |
| spirv/rayquery/emit.rs, lane/rays.rs | With it, the six words of a ray's origin and direction are compared with infinity as magnitudes, and the answers join `bounds_fit` | Vulkan has no meaning for a ray that is not finite, and a driver may do anything with one. The console's walk of it meets no box |
| spirv/rayquery/guard_check.rs, tests.rs | New, tests only: which words a module compares before it begins a query | |

Not taken from qfv: a harmless ray and mask 0 in place of a bad one. PengVIn's query is begun behind a branch on
`bounds_fit`, so a rejected ray gives the driver nothing; the lane counts as one whose ray missed. A direction
of three zeros is finite and still goes to the driver.
yeet_spirv rays.rs sets it (SCARLETT_VK_FINITE_RAYS, on by default) for the programs of ray_programs.txt and adds 4
to their part of the key.

## Loop cap and reconvergence (yeet_spirv loopcap.rs, reconverge.rs)

- PengVIn's `loop_cap` (pengvin-gpu d3d12x/loop_cap.rs) is on for mesh and compute programs; its
  record's page and log are rust/yeet_spirv/src/loopcap.rs. Pixel and other stages do not have it yet.
- The 1,311 mesh programs whose loops the cap changes (loopcap_mesh.txt) are also translated with
  PengVIn's NVIDIA defaults `half_by_bit` and `lane_flow` (backend.rs `shader_target`), and
  reconverge.rs adds MaximallyReconverges to their finished SPIR-V. The translator's sources are
  unchanged.
- PengVIn has these on for every program on NVIDIA; the port does not yet, since each new key is a
  driver compile. Programs changed, of 26,099 (translate_all --with NAME): `half_by_bit` 9,588,
  `lane_flow` 23,595, `short_stores` 1,711, `early_depth` 1,033.

## rust/yeet_vkrt (real acceleration structures, A220)

`src/host_rt/` is 868b0c8 `crates/pengvin-gpu/src/host_rt/` (GPL, PengVIn authors). Only the two
format constants are renamed (`STUDIO_MESHLET_IFMT`, `STUDIO_QUANT24_VFMT`); all else is
unchanged, both kernels too. The rest of the crate stands in for what those files import:

| File | From | Change | Why |
|---|---|---|---|
| src/vk/ffi.rs | crates/pengvin-vk/src/vk/ffi.rs | The 184 items host_rt needs, text unchanged | The rest is not used |
| src/vk/{context,compute}.rs | crates/pengvin-vk/src/vk/ | Device functions, buffers, layouts, compute pipelines over the port's device (`Setup`). No pipeline cache, no profiler. PengVIn's driver extensions are off | The device is yeet_vkdev's; the driver is not touched |
| src/vk/context.rs `submit_one_shot` | same | Always refuses | The port has no queue of its own to block on; rehydrates are recorded in the title's list (`hle_rehydrate_batched2`'s way) |
| src/um.rs | crates/pengvin-vk/src/um.rs | A title address becomes a buffer and a device address through `port::Host::place` (the page table); an input no span holds whole refuses its build | No shared address space |
| src/mem.rs, object.rs, console_side.rs, settings.rs, diagnostics.rs, switch.rs | pengvin-vk, pengvin-core | Only what host_rt calls | |
| src/d3d12x/sync.rs | crates/pengvin-gpu/src/d3d12x/sync.rs | Each lane counts its own points; `submitted` ties a point to the timeline value | PengVIn claims the value before it sends, the port knows it after |
| src/d3d12x/list.rs | crates/pengvin-gpu/src/d3d12x/list.rs | `join_builds` records at once; PengVIn holds builds back until the list's next other call | Would need a check in every list call; costs only batching |
| src/d3d12x/rq_null_tlas.rs | same name | The page is yeet_spirv's (`port::Host::ray_page`); `report` is `pub` | Step 1 made it; vk_list calls it once a present |
| src/title.rs | ours | The title's bottom level addresses, its geometries' CPU transforms copied to memory the card reads, and a rehydrate's description as a build | No shared address space |

## rust/vk_list/src/cmd/twins.rs (depth twins)

After 868b0c8 `crates/pengvin-gpu/src/d3d12x/list.rs` `sync_twin` and `textures.rs` `twin_desc_for`
(GPL, PengVIn authors): one image copy a plane between a depth texture and its colour twins
(VK_KHR_maintenance8), R32_SFLOAT the depth plane's twin where D16_UNORM_S8_UINT is missing. The
port makes the twins in C (src/graphics/depth_twin_pc.c) and finds the barriers in rust/yeet_vkbarrier
(larp's rules, no PengVIn code).

## pengvin-shader/src/spirv/reduce.rs (DPP8 reductions under the saved exec)

PengVIn's `plan` takes the DPP8 spelling of a wave reduction only under a mask derived from the
saved exec. The title's pixel light loops have it under the saved exec itself, so their steps stayed
raw shuffles, which read undefined values from lanes the wave does not have. The port takes either
spelling under the saved exec. 345 of 25,904 containers change (rust/yeet_spirv/src/reduce_dpp8.txt).

The lane translator had the same gap: `permute` (lane/alu.rs) knew a DPP8 step only as `k ^ 1`, `k ^ 2`, `k ^ 4`, so in the
spelling `[2,2,0,0,6,6,4,4]`, `[4,4,4,4,0,0,0,0]` it read lane by lane, also from lanes that had left. By lane those hold
nothing: `6697dff15287e544` lost the light of its lamps. The port takes both spellings. 870 of 2,681 compute programs change
by lane (rust/yeet_vkshader/src/lane_dpp8.txt), none by the wave.

## pengvin-shader/src/spirv/lower.rs (constant buffers in `mixed` programs)

The port's `CodeReads::mixed` marks every plain load as one that may be of the program's own table,
and `store_table_cbv` keeps nothing under that mark, so 13 programs (rust/yeet_spirv/src/mixed_cbv.txt:
the fog reconstructs, the average luminance, irradiance, water clipping) read zeros from their
constant buffers. A descriptor load traced to a user table no longer gets the mark. PengVIn has no
`mixed`, so it does not have the fault.

## pengvin-shader/src/lane (the page table)

`Emit::in_ours` (lane/emit.rs) turns a title address into ours for every read, write, atomic and ray
query of the lane translator: PengVIn adds the arena's base, the port with `Addresses::Paged` walks
the page table as spirv/addresses.rs `paged` does. lane/title.rs checks addresses against 2^47
instead of 2^37 then, and target.rs `unported` no longer refuses the pair. rust/yeet_spirv/src/lanes.rs
uses it for mesh and vertex programs, as PengVIn does on NVIDIA by default (dev.gpu.lane_geometry).

`ODD_FLOATS` (lane/mod.rs, a tuning bit of the port's; lane/alu.rs `fraction`, `in_order`): the fraction of a NaN or an infinity
is a NaN, and v_med3 is a clamp only where the bounds are known to be in order. Set for the programs of yeet_spirv
lane_real32.txt alone.

`exact_halves` (lane/alu.rs) holds for mesh and vertex programs with `OWN_FORMATS` too: a value sent through half precision
is rounded. PengVIn rounds there for its own driver only.

## One graphics queue on NVIDIA (no code copied)

rust/yeet_vkdev/src/device.rs follows driver/nvidia.rs `compute_queues`, and rust/yeet_vkqueue holds
a batch behind a Wait not signalled yet as d3d12x/queue.rs does with `Pending`; both written for the port.

## Merged ES-GS stages (notes/vulkan.md "The merged ES-GS stage")

PengVIn does not translate geometry programs. All of this is the port's own:

- native.rs: `StageIo::Es` (`ExportIo`), `StageIo::Gs` (`GeometryIo`), the stage data they are read
  from, and `copy_exports`, which reads the Gs's copy program. lib.rs exports the types.
- spirv/handover.rs (new): what the two parts do with shared memory, proven before the lowering.
- spirv/mod.rs: `Handover` in the options; hashed only for these programs, so no other key changes.
- spirv/task.rs, lower.rs, mem.rs, salu.rs: the item as inputs and outputs, the EMIT as exports.
  The parameter export is now a function (`export_param`); it emits what it did.
- linkage.rs: the attribute fetch of an Es, and a pixel program after a Gs.
- spirv/tests/merged_geometry.rs (new), tests/simt.rs: the evaluator takes and keeps a graphics
  stage's inputs and outputs (`run_stage`).

## Windows calls (rust/yeet_win32)

From crates/pengvin-win32/src/stubs.rs, commit 868b0c8. Every function keeps its Windows name in Rust
and is exported as `pw32_<name>`; src/port/imports.tsv points the title's imports there.

- crypto.rs: `BCryptGenRandom`, `BCryptOpenAlgorithmProvider`, `BCryptCloseAlgorithmProvider`. Only the
  RNG algorithm (SHA256 has no user here); no write-watch opening.
- com.rs: `CoCreateGuid`, `StringFromGUID2`, `PropVariantClear`. Memory is freed by Wine's
  `CoTaskMemFree`, and BSTRs and SAFEARRAYs by Wine's `PropVariantClear`, while other
  COM objects come from Wine. Fixed: `CoCreateGuid` put the version nibble in byte 6, the low
  byte of `data3`; it is byte 7. The other core COM functions are the port's forwards to Wine.
  com/linux.rs (Linux only) is the port's: PengVIn has no apartments and answers every `CoInitializeEx` with
  S_OK; its `CoCreateInstance` asks a table of classes, and none is registered here.
- http.rs: the session part and `WinHttpCrackUrl`. Left out: the local achievements server, so no
  connect or request handle exists and calls taking one answer for a wrong handle. The callback
  worker is a plain Rust thread and only tells of closed sessions.
- time.rs (from time.rs): counters, file and system times, `GetDateFormatEx`, `GetTimeFormatEx`. Times
  come from Wine's clocks, which the port's C and the runtime DLLs read too, and from the kernel's
  without Wine. Changed: the two format calls follow the caller's picture, which PengVIn ignores (the
  title asks for more than one). Left out: sleeps (threads), file time zone calls (files), the paced
  counter, and what the title does not import.
- sysinfo.rs (from thread.rs): `GlobalMemoryStatusEx`, `GetLogicalProcessorInformation`; its `Ex` form is written anew. Wine answers;
  PengVIn's reading of /proc and /sys is the build without Wine's.
- media.rs (from media.rs): Media Foundation, all refused, as PengVIn has it. Left out: the count of
  refused calls and the by-name lookup.
- winsock.rs (from winsock.rs): sockets, always refused as PengVIn refuses them outside a loopback-only
  network (WSAENETDOWN). So the calls that take a socket answer WSAENOTSOCK, and their Linux code is left
  out; it is there for the build without Wine. Names, addresses and `WSAStartup` are unchanged.
- psm.rs (from psm.rs): the four app state and constrained notifications, constrain before suspend, the
  close on its own threads. Changed: one worker thread runs every notification, so the port's constrain
  on minimize keeps its order; unregistering waits for a call on another thread; the routines have 1 s
  (PengVIn 4 s) and are called before the first frame too (PengVIn: only once the title has drawn); the
  port's exit hooks run after them; Windows ends the process. Left out, for the build without Wine:
  `end_on_signals` (SIGTERM and SIGINT close the title, a second one kills it), the instance lock,
  relaunch by exec and restart through the launcher, `defer_exit` (a save still being written holds the
  exit), `drawn`, `after_suspend`, and the last resort that ends the process 15 s after the deadline.
- bink.rs, bink/planes.rs (from crates/pengvin-hle/src/modules/bink.rs and bink/planes.rs): skipping
  the title's Bink movies, and black planes for a skipped one. Changed: the mode comes from
  SCARLETT_SKIP_INTRO / SCARLETT_SKIP_BINK, off by default; the intro is only skipped as the first movie;
  a skipped loop's `BinkWait` is paced; the exe's import slots are rewritten, as the port has no import
  resolver; paths are not logged. Left out: playing every movie of a new playthrough until its first
  save (the port has no hook for either), and telling images of decoded planes: the port decodes into
  RAM of its own and copies each new set into the textures (its former src/bink/bink_pc.c).
- gamesave.rs (from crates/pengvin-hle/src/modules/xgamesave.rs): game saves, exported under the port's
  `PC_XGameSave*` names. Kept from the port's C: the `blobs` count file, the folder-name check, one retry
  budget per operation, linking before the room check, seeding, the port's first layout, the `[save]`
  log, and a failed scan as an error, not as no saves. Left out: playthroughs and pages, mods, script
  hooks, exit deferral.
- online/user.rs, online/store.rs, online/ui.rs (from crates/pengvin-hle/src/modules/xuser.rs,
  xstore.rs, xgameui.rs; helpers from xgameruntime.rs): the user, the store and the game UI, exported
  under the port's `online_pc_*` names. Kept from the port's C: the gamertag (SCARLETT_GAMERTAG, else the
  Windows account), no token for any address, a game licence without a SKU, no add-on or package licence
  ever valid, no package for any store id, results through XAsyncGetResult, completion from the block's
  queue. Left out: the object model and vtables, devices, achievements, invites, add-on settings,
  PengVIn's own text entry. online/ui/dialog.rs is the port's.
- xtask.rs, xasync.rs (from crates/pengvin-hle/src/modules/xasync.rs): XTaskQueue and XAsync, exported
  under their GDK names. PengVIn's: queues by id, the lifecycle of a queue, ports, the timer, calls by
  id, XAsyncRun. Where the two differed the port's C was followed, since the title has run with it:
  - Pool callbacks go to the Win32 default pool with `CallbackMayRunLong`, not to threads of PengVIn's;
    a Serialized port is drained by one pool callback, not by a thread that waits 1 s for more.
  - The provider gets a block of the runtime's own, which names the process queue when the title's names none (the
    call holds a handle to it); `Pending` completes a call from another thread.
  - A wait in XAsyncGetStatus ends after the completion routine has returned.
  - A completion takes the size only on success, and a canceled DoWork tells the provider to cancel.
  - The order of XAsyncGetResult's errors; a size of 0 once the result is taken; XAsyncBegin refuses a
    block whose call is not delivered.
  - Terminate: its callbacks run in order on the thread that ends the last callback; a waiting one runs
    the Manual ports itself; delayed callbacks are due at once, on the timer's thread; a composite ends
    only itself; the last CloseHandle terminates.
  - Monitors are told before the callback is queued.
  Left out: ending a thread inside a callback (ExitThread), pinning.
- xnetworking.rs (Linux only, not in port.dll; from crates/pengvin-hle/src/modules/xnetworking.rs). Changed: a
  connectivity callback is called once with the hint, on its queue, and an unregister can wait for it; the
  security information fails with the port's code; only the interface id the title's DLLs use.
- linux.rs (Linux only, not in port.dll): `Event*` and `Cert*` are from crates/pengvin-win32/src/stubs.rs. Changed:
  each event provider has its own handle, and an unknown one is refused; a closed store is forgotten. The
  registry is the port's: nothing below the root keys, as PengVIn's `RegGetValueW` answers. http.rs,
  xgameruntime.rs, xtask.rs and xasync.rs are the same code as in the game.
- xgameruntime.rs (from crates/pengvin-hle/src/modules/xgameruntime.rs, the vtable from xasync.rs): the
  runtime's start, QueryApiImpl, XErrorReport. Changed: a miss clears the out pointer, as the port's C
  did; the waiter and time-sensitivity slots answer. Kept from the port's C: XThread, XSystem, the title
  id, the launcher (now `std::process::Command`), features, events. Left out: the other areas' objects,
  whose thunks call the port directly.
- sys.rs: the port's, standing in for pengvin-linux and thread.rs `set_last_error`.
- input/gameinput.rs (from crates/pengvin-hle/src/modules/gameinput.rs): the IGameInput object model:
  hub, devices, readings, vtables, callbacks, reading history, rumble. Changed: one merged pad and one
  keyboard, both always connected, polled through a `Source` when the title asks; 16 readings of
  history; `UnregisterCallback` returns at once, as callbacks run only inside registration. Left out:
  the polling thread, four pads, asynchronous enumeration, `GetTemporalReading`, unread presses kept
  over focus changes, benchmark, mods, menus and overlay, results screens, phone and radio wheel,
  steering, the script by keys, X11 and evdev.
- input/xinput.rs (types from crates/pengvin-win32/src/xinput.rs): Wine's XInput is called.
- input/ keys, look, mouse, stick, pad, map, script, settings, window, host: the port's, from its C
  (src/input/input_pc.c); gameinput/mouse.rs and mouse/native.rs were read, not taken, as the port's
  behaviour differs.
- audio/xma.rs, audio/xma/tables.rs (crates/pengvin-formats/src/xma.rs, xma/tables.rs): the XMA packet
  reader and frame decoder. Unchanged but for the visibility of two test helpers and the notices.
- audio/dsp/convolve.rs (crates/pengvin-hle/src/modules/dsp/convolve.rs): the convolver. Changed: a
  response without its end block is taken too.
- audio/dsp.rs (from modules/dsp.rs): connections, streams, status blocks. Changed: the level stays the
  port's (2/N, PengVIn 1/N); a stream it does not convolve is silent (PengVIn passes it on, louder).
  Left out: the worker thread, the count of late blocks, pcm taps.
- audio/apu.rs (from modules/apu.rs): the Opus queue, on the same kodecs-opus version. Changed: a
  command runs when queued, on the title's thread. Left out: decoder threads, conversion kinds, census.
- audio/acp.rs (from modules/audio.rs): contexts, overlap mark, loops, commands. Changed: a context
  decodes when enabled, when advanced and when the title is about to read (`acp_pc_xma_pump`); an input
  refilled after the end goes on. Left out: the decoder thread, repeats.rs, the clip cache, messages.
- audio/out (Linux only; from modules/audio): the sound output. device.rs (from wasapi.rs), spatial.rs (from
  wasapi/spatial.rs), sink.rs (from sink.rs), pipewire.rs (from sink/pw_native.rs), speakers.rs, rtkit.rs.
  Kept: the static objects, their positions and gains, the reserve, the held silent pass, the pacing, the
  PipeWire format and callbacks, the default output's channel map, RealtimeKit. Changed: the spatial stream
  sits on the queue itself, without an IAudioClient under it; objects share the mixer, not the stream; one
  PipeWire stream for each sink, without a hub that mixes several; one thread of rust/yeet_kernel32's paces
  the event, connects, and drops the sound in real time while PipeWire does not play; the library is
  recognized by a function and not its version. Left out: the PulseAudio and ALSA outputs, playing through
  IAudioClient (render client, clock, volume), the property store, ActivateAudioInterfaceAsync, xaudio2.rs
  (the title never calls Bink's function that wants it), settings, mute, capture, census, thread slices, the
  Sleep hook.
- audio/host.rs: the port's (its APU heap, Windows events, stand-ins for the tests).
- dstorage.rs, dstorage/lanes.rs, work.rs, decode.rs (from modules/dstorage.rs): queues, order numbers,
  status completion, class and lane clocks, the gate on overlapping writes, close, the panic guard.
  Changed: destinations are the port's (hooks to the pager; CPU and GPU memory apart); 4 classes; staging
  counts every source; a full queue submits itself at once; reads are overlapped on a completion port,
  within what the device takes; zlib-rs for libdeflate, and a short stream passes; one failure kept per
  stretch between statuses. Left out: store.rs, the RAM cache, read-ahead, mod overrides and watchers,
  the hold on decoding while the title draws, landings checked again. dstorage/host.rs is the port's.
- files.rs (from crates/pengvin-win32/src/fs.rs `parse_win_path`, `drive_letter`, `narrow_text`): the drive
  prefixes, narrow text as UTF-8 or else a character for each byte, and `ERROR_PATH_NOT_FOUND` for a drive
  that is not there. Changed: units on the stack, not a `String`; the drives and `..` are storage_pc.c's,
  and a path that climbs out of a drive is refused, not stopped at the root. The calls go to Windows'
  functions under the port's `PC_*` names, so the rest of fs.rs (handles, sharing, overlapped reads,
  pipes), file_hooks.rs, file_overlay.rs and nt.rs is left out.

- crt/ (from crt.rs, ucrt.rs, stdio.rs, printf.rs; notes/crt.md): the C runtime's functions without shared
  state. The title's present runtime is Wine's, so the results are Wine's, bit for bit, where PengVIn uses
  Rust's std, the host's libm or its own rules: math.rs, printf.rs, scanf.rs and convert.rs follow Wine
  (LGPL-2.1-or-later; its math is musl's, MIT) and the `libm` crate where that is identical.
  `long` is 32 bits, `wchar_t` 16, and the arguments of a format are 8 bytes each. Memory copies, `strlen`
  and the searches are SSE2 instead of byte loops. errno and the invalid-parameter handler are
  ucrtbase's; on Linux they are rust/yeet_ucrt's. linux.rs and the functions built for Linux alone are the
  port's. Left out: the heap, streams, locale, exit functions, exceptions, time zone.

## rust/yeet_loader (the native loader, notes/native-loader.md)

From crates/pengvin-loader, with what it needs of pengvin-pe, pengvin-linux and pengvin-win32, commit
868b0c8. Linux only; not part of port.dll.

- seh/ (mod, dispatch, unwind, table, frames, vectored, fault, tests): the exception structures, dispatch,
  `RtlUnwindEx`, function tables and assembly frames are unchanged. Left out: the walks a stack dump makes
  (stacks.rs, offline.rs, `function_read`), the host's own exception handlers, the recovery of guarded reads
  (title_read), waiting for a page another thread is mapping, console-instruction patching.
- seh/report.rs: the text of an unhandled exception goes to standard error. Left out: watchdog, crash files,
  naming an access from its decoded instruction (iced-x86), the program's extra lines.
- teb_peb.rs: unchanged but for its memory, which is always a private mapping. Left out: the process without
  a title, `tls_summary`, `swap_teb_stack`, telling the program of each TEB.
- native_loader.rs: mapping, binding, protection, `load_late` and the loader lock are kept. Changed: a
  relocation outside the image is an error (PengVIn writes it); the first image mapped is the main module even
  if it is a DLL. Left out: console-instruction patching, counter pacing, huge pages, file versions, the exe's
  default stack size, `load_late_as`. Added: `image_path`, `is_module`, a handle for every
  `api-ms-win-core-*` name, DLLs from several folders (`map_native_title_from`); `load_late` reads no file for a DLL
  that `serve_module` named.
- iat_resolver.rs: the fallback behind the caller's resolver is `own_export`, the loader's own functions,
  instead of every table of pengvin-win32; an unanswered import is reported to standard error only, or to
  the program (`on_unresolved`). Left out: probes, the call trace.
- resolve.rs: `Provenance` has `Host` and `Title`.
- pe/ (from pengvin-pe: lib.rs, image.rs, layout.rs): changed: import names and tables may be in other sections than the
  descriptors, as tools/patch.py leaves them. Left out: import libraries.
- linux/fault.rs (from pengvin-linux): the signal router, alternate stacks and the guarded read. Two consumers,
  guarded reads and the title. Left out: guarded writes, sparse and row copies, write watches.
- linux/mod.rs: `stack` from pengvin-linux sys.rs. linux/mem.rs is the port's.
- thread.rs (from pengvin-win32 thread.rs): last error, `enter` and `leave`, `spawn_title_thread`, `clear_gs`. The
  rest of the file is in rust/yeet_kernel32.
- modules.rs (from pengvin-win32 loader.rs): `GetModuleHandleExW` and `GetModuleHandleExA`.
- SAFETY comments added where PengVIn had none.

## rust/yeet_kernel32 (kernel32 on Linux, notes/native-loader.md)

From crates/pengvin-win32, with what it needs of pengvin-linux, commit 868b0c8. Linux only; not part of
port.dll.

- sync.rs: the locks and waits are unchanged. Left out: `resolve_event`,
  probes, the table of standing waits and the hand-off of a wake to a waiting thread.
- thread.rs: `CreateThread`, `ExitThread`, Tls and Fls are unchanged but for how a thread is started (std) and
  that its TEB comes from yeet_loader. Changed: a suspended start is a counter in the thread's object. Left out:
  names, stack guarantee, fibers, contexts, toolhelp,
  `CreateRemoteThreadEx`, `ExitProcess`.
- schedule.rs (from thread.rs and pengvin-linux thread.rs): priorities, affinity, `SuspendThread`. Changed: only
  Windows' own priority levels are taken; the lowest ones are nice 5 where that can be undone, and a new
  thread doesn't inherit it; a processor that isn't there is refused, not left out; `SuspendThread` stops
  only the caller or a stopped thread. Left out: stopping a running thread by signal, background mode, time
  slices. environment.rs, paths.rs, console.rs and machine.rs are the port's.
- waitable_timer.rs (from sync.rs): Left out: completion routines, which are refused.
- nt.rs (from nt.rs): the table of errors is unchanged. Left out: routines and completion ports.
- pool.rs (from thread.rs): changed: `WaitForThreadpoolTimerCallbacks` and `WaitForThreadpoolWaitCallbacks` wait
  for callbacks that are queued or run, not for a timer or wait that is only armed; PengVIn's never returned
  for a periodic timer. Left out: `QueueUserWorkItem`.
- time.rs: clocks, `Sleep`, `SleepEx`. Left out: `NtDelayExecution`, pacing, the message pump.
- apc.rs: `QueueUserAPC` only. Left out: APCs of timers and of overlapped reads.
- process.rs (from stubs.rs, thread.rs and pengvin-hle modules/kernel.rs): encoded pointers, processor features,
  `DisableThreadLibraryCalls`, `GetStartupInfoW`, `GetNativeSystemInfo`, `OutputDebugString*`,
  `TerminateProcess`. Changed: `DisableThreadLibraryCalls` fails for what is no mapped image;
  `TerminateProcess` never turns a failure into exit code 0.
- heap.rs (from winmem.rs): Changed: `HeapFree` and `HeapReAlloc` refuse a block this heap did not give out. The sizes
  are in 1024 tables with a lock each, by the block's 64 KiB region. Left out:
  `HeapSize`, `HeapCreate`, `VirtualAlloc` and the rest of the file.
- files.rs (from fs.rs): Changed: what changes a file asks writes.rs (the port's) first; a found link to a file is given as the file;
  `..` can leave the current folder in a relative path. Left out: mods' files (`file_overlay`), the settings shadow, file watchers,
  looks at failed reads, standard handles, volumes, full paths, the current folder.
  Changed: appending can be combined with truncating; `SetNamedPipeHandleState` fails for a bad handle even
  without a mode.
- files/readers.rs is the port's.
- files/ports.rs and files/by_handle.rs (from fs.rs) and mapping.rs are written anew after its functions. Changed: a file
  stays with its first port; an event's low bit keeps a read off the port; `CopyFileExW` calls the progress routine.
- text.rs (from fs.rs): the text helpers, without `i8`.
- modules.rs (from pengvin-hle modules/kernel.rs): Changed: DLLs come from one folder that the host names
  (`set_library_folder`) and imports from its resolver; no list of refused or pseudo modules.
- locale.rs (from stubs.rs): the locale's values, character classes and case mapping are unchanged. Changed,
  where PengVIn's answers were not true: `MultiByteToWideChar` and `WideCharToMultiByte` follow the code page
  and the flags, and refuse a page without a table; strings compare by letter, accent and case instead of by
  code unit; `LocaleNameToLCID` refuses unknown names.
- message.rs (from stubs.rs and winmem.rs): `FormatMessage`, `LocalFree`, `GlobalFree`. Changed: inserts are
  printed by a small function here instead of the C runtime's printf; no floating point.
- calendar.rs (from time.rs): the conversions are unchanged. Changed: `GetDateFormatEx` and `GetTimeFormatEx`
  follow the picture, the flags and the locale (PengVIn's always print ISO form).
- linux/ (from pengvin-linux clock.rs, futex.rs, wait.rs, wait/handoff.rs): monotonic deadlines only. Left out:
  probes, names and kinds for traces, the hand-off.
- winerror.rs is the port's.
- Tests: sync.rs, linux/wait.rs, and the stack, Tls, rendezvous and the first three file tests are PengVIn's; the others are the port's.
- tests/native_cxx_throw.rs and tests/common/cxx_try.rs (from pengvin-loader): the title's folder comes from
  YEET_TITLE_DIR, and the C runtime from rust/yeet_ucrt and rust/yeet_win32. The other files there, and
  examples/imports.rs, are the port's.
- SAFETY comments added where PengVIn had none.

## rust/yeet_window (the window on Linux, notes/native-window.md)

From crates/pengvin-win32, commit 868b0c8. Linux only; not part of port.dll.

- wayland.rs: the loading of libwayland-client, the proxies, the dispatchers and the event pump are unchanged but
  for what follows. Changed: input and the window's state are events, not values to ask for; full screen,
  maximized and hidden follow the compositor's configure, and `configure_bounds` limits a normal window; a window
  that left full screen without a size from the compositor gets its earlier one back; relative motion comes
  without a lock too; the cursor is set at every entry; the window is made in `open`. Left out: the fixed output,
  the picture size and the chosen monitor of PengVIn's settings, confining the pointer, the cursor position hint,
  luminance (wayland/color.rs), probe surfaces (wayland/answer.rs), Steam.
- x11.rs: the atoms, the monitors, the work area and the blank cursor are PengVIn's. Changed: events are read
  through xcb only (PengVIn: Xlib, for Steam's overlay); size, place, state and motion come as events; relative
  motion from XInput 2 and a pointer grab for the lock (PengVIn warps); key repeats are told apart by XKB; a
  normal window is fitted with its frame; full screen without a window manager. Left out: the focus window for
  Steam, the full-screen monitor, the icon.
- window.rs: the choice of the server and `fit` are PengVIn's. The rest is new (Alt+Enter for both servers too): PengVIn's is user32 for the title
  and for mods.
- keys.rs: Left out: the held-key lists. Changed: the keypad's Enter has its own scan code.
- keyboard_layout.rs: Left out: single letters (`character`, `letter`).
- gamepads.rs (crates/pengvin-linux/src/input/evdev.rs, pad.rs): the button layouts, the choice of the axes, the
  sysfs questions, the ioctls and the rumble effect are PengVIn's. Changed: XInput's button bits; the state always
  comes from the events; a gamepad needs two sticks, told from sysfs before it is opened; the rumble thread is a
  channel. Left out: SDL's mappings, plain joysticks, Classic Controllers, Keychron keyboards, hidraw (Steam
  controllers, trigger effects, some 8BitDo pads' rumble), touchpads, sticks that rest off their middle, prompts.
- look.rs is not copied: rust/yeet_win32/src/input/look.rs does its work.
- event.rs, vulkan.rs, the tests and the example are the port's.
- SAFETY comments added where PengVIn had none.

## rust/yeet_ucrt (the C runtime's shared state on Linux, notes/native-loader.md)

From crates/pengvin-win32 (crt.rs, ucrt.rs, stdio.rs) and crates/pengvin-hle (modules/files_linux.rs), commit
868b0c8. Linux only; not part of port.dll.

- error.rs (crt.rs): errno's numbers and texts are unchanged.
- heap.rs (crt.rs, ucrt.rs): changed: a failed `malloc` sets errno and, in new mode, asks the new handler. Left out:
  recorded block sizes, `_recalloc`, `_msize`, aligned blocks.
- startup.rs (crt.rs): changed: a table in use is not cleared again; functions registered while a table runs are
  run too; `_cexit` writes the streams out and calls the thread exit callback, once; the command line is
  yeet_kernel32's (process.rs). Left out: `__p__acmdln`.
- stdio.rs (stdio.rs, files_linux.rs): a stream is the port's own struct around the host's `FILE`. Added: text mode,
  wide characters in binary streams, `_fmode` as the default, errors in errno; a folder does not open. Changed:
  `ccs=` is refused, `fclose` leaves the standard streams open. Left out: write watches.
- files.rs (stdio.rs, files_linux.rs): descriptors are unchanged, but for asking kernel32's writes.rs before a write. The calls by name use the host directly,
  on the path yeet_kernel32's `resolve_path` gives.
- locale.rs (ucrt.rs, crt.rs): `localeconv`'s table is unchanged. Changed: `_lock_locales` locks; a tab is not BLANK in
  the class table; `setlocale` refuses an unknown category.
- time.rs (ucrt.rs, crt.rs): the names, `_mktime64` and `_ftime64` are unchanged, but a time before 1970 is refused.
  Changed: `%#d` and its like, `%#c`, `%#x`; `%z` and `%Z` are the
  zone's; `_localtime64_s` refuses what Windows does.
- text.rs (crt.rs, ucrt.rs), thread.rs (ucrt.rs): changed: errno when a thread doesn't start or `ldexp` overflows.
- The tests are the port's. SAFETY comments added where PengVIn had none.

## rust/yeet_launch (starts the exe on Linux, notes/native-loader.md)

- stages.rs: the order of the calls on the title's main thread, and its stack size, are from apps/pengvin/src/title.rs
  (`play`), commit 868b0c8. Changed: it stops at the main function at the latest; a missing import ends the process with
  a line instead of an abort. Left out: everything of PengVIn's that is not start-up. The rest of the crate
  (answers, data, find_main, hook, log, main) is the port's.

## rust/yeet_rootsig

- bytes.rs, lib.rs (after pengvin-gpu root.rs and pengvin-vk root_signature.rs): written anew as arrays of words, the
  checksum as it was. Changed: descriptions come back as version 1.0 only; no text for the caller about an error, as
  with vkd3d-proton. Left out: the root signature object, the versioned deserializer.

## rust/yeet_title (the title's own functions in Rust)

- cull_area.rs (crates/pengvin-game/src/cull_area.rs, commit 868b0c8): the far corners of the full-detail area in f64.
  `widened`, `product`, `inverse`, `far_point` and the far-plane test are PengVIn's. Changed: PengVIn patches the eight
  calls of +0x55ca220 inside +0xa1c600; the port replaces +0xa1c600 itself, still calling the title's function for each
  corner, and then puts the exact far corner in its place. Added: SCARLETT_STEADY_DETAIL=0, the count of how far off
  the title's corners were, the test against the exe's own code.
