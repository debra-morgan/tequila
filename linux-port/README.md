# tequila as a Linux program

Rule: tequila's DirectX 12 code and its shaders stay as upstream has them; vkd3d-proton, built for Linux, runs them.
What does not fit is solved outside of them: in the loader, in vkd3d-proton's build, or with a switch tequila already has.

- `vkd3d-ms-abi.patch`: vkd3d-proton's interface with the Windows calling convention, which tequila's code uses.
- `tequila_launch/`: the launcher, `tequila-linux`. Maps the made game program and `tequila_native.dll`, and answers their Windows functions.
- `yeet_*`, `bcpack_ffi`, `larp/`: yeet's modules, copied at YEET_COMMIT; files, threads, sound, http, saves, window, gamepads.
- `missing-imports.txt`: what the loader named as missing at the first check.
- `d3d12-check/`: opens D3D12 without Wine and builds pipelines from finished shaders, unchanged.

- `dxvk-ms-abi.patch`: the same for DXVK 3.2.1, of which only its DXGI is built; and Windows' 2-byte characters.

State, 2026-12-31: without Wine, tequila starts the game, opens its window and shows frames; before that, it builds its compute pipelines
(`--until-main` with `LARP_PC_RENDER_COMPILE=10`). Started with `--run --no-port`, `DXVK_WSI_DRIVER=Host`.

Set for it: `TEQUILA_VKD3D` (the folder with the three libraries), `DXVK_WSI_DRIVER`, `DXVK_CONFIG="dxgi.hideNvidiaGpu = False"`,
`VKD3D_CONFIG=pipeline_library_app_cache,no_descriptor_heap`, `LARP_PC_EH_EXTRA=0`, `LARP_GAME_DIR`, `LARP_DATA_DIR`, `LARP_CACHE_DIR`.

Known, and to be solved outside of tequila:
- `list_bias.rs` closes a command list after its allocator is gone, which vkd3d-proton does not survive: `LARP_PC_EH_EXTRA=0`.
- Arch's dxc stops with an assert at `surface_mesh.hlsli`: build with Microsoft's own Linux release (1.10.2611 works), named in `DXC`.
- `tequila_native.dll` is built with `CXXSTDLIB_STATIC=1`, so that it needs no `libc++.dll`.
- vkd3d-proton off Windows takes other event handles than Windows' own: before the first frame.
- The window: yeet's, or DXVK's own X11/Wayland way; and the text of tequila's menu (gdi32).
