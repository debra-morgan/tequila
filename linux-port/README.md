# tequila as a Linux program

Rule: tequila's DirectX 12 code and its shaders stay as upstream has them; vkd3d-proton, built for Linux, runs them.
What does not fit is solved outside of them: in the loader, in vkd3d-proton's build, or with a switch tequila already has.

- `vkd3d-ms-abi.patch`: vkd3d-proton's interface with the Windows calling convention, which tequila's code uses.
- `tequila_launch/`: the launcher, `tequila-linux`. Maps the made game program and `tequila_native.dll`, and answers their Windows functions.
- `yeet_*`, `bcpack_ffi`, `larp/`: yeet's modules, copied at YEET_COMMIT; files, threads, sound, http, saves, window, gamepads.
- `missing-imports.txt`: what the loader named as missing at the first check.
- `d3d12-check/`: opens D3D12 without Wine and builds pipelines from finished shaders, unchanged.

Known, and to be solved outside:
- `list_bias.rs` closes a command list after its allocator is gone, which vkd3d-proton does not survive: start with `LARP_PC_EH_EXTRA=0`.
- Arch's dxc stops with an assert at `surface_mesh.hlsli`: build with Microsoft's own Linux release (1.10.2611 works), named in `DXC`.
- `libc++.dll` needs 45 more functions of the C runtime: link it into `tequila_native.dll` instead.
- vkd3d-proton off Windows takes other event handles than Windows' own: to be looked at before the first frame.

Stages (`tequila-linux --check|--until-entry|...`, no Wine): `--check` passes, with the game program's imports all answered.
