# tequila as a Linux program

Rule: tequila's DirectX 12 code and its shaders stay as upstream has them; vkd3d-proton, built for Linux, runs them.
What does not fit is solved outside of them: in the loader, in vkd3d-proton's build, or with a switch tequila already has.

- `vkd3d-ms-abi.patch`: vkd3d-proton's interface with the Windows calling convention, which tequila's code uses.
- `d3d12-check/`: opens D3D12 without Wine and builds pipelines from finished shaders, unchanged.

Known, and to be solved outside:
- `list_bias.rs` closes a command list after its allocator is gone, which vkd3d-proton does not survive: start with `LARP_PC_EH_EXTRA=0`.
- Arch's dxc stops with an assert at `surface_mesh.hlsli` (45f081396c2c59ba, 63083c777948927a): another dxc build is needed.
