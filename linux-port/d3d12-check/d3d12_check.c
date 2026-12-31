// Opens D3D12 on Linux through vkd3d-proton's own library (no Wine) and builds compute pipelines from finished
// D3D12 shaders (DXIL), unchanged. Nothing is submitted to the card.
// Usage: d3d12_check FILE.dxil ...
#define VK_NO_PROTOTYPES
#define COBJMACROS
#define INITGUID
#include "vkd3d_windows.h"
#include "vkd3d_d3d12.h"
#include <limits.h>
#include <stdio.h>
#include <time.h>

HRESULT WINAPI D3D12CreateDevice(IUnknown *, D3D_FEATURE_LEVEL, REFIID, void **);
HRESULT WINAPI D3D12SerializeVersionedRootSignature(const D3D12_VERSIONED_ROOT_SIGNATURE_DESC *, ID3DBlob **, ID3DBlob **);

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }

// One table for each kind of view and register space: whatever a shader names is there.
static ID3D12RootSignature *layout(ID3D12Device *device)
{
    enum { SPACES = 8 };
    static D3D12_DESCRIPTOR_RANGE1 ranges[SPACES * 4];
    static D3D12_ROOT_PARAMETER1 parameters[SPACES * 4];
    D3D12_VERSIONED_ROOT_SIGNATURE_DESC desc = { .Version = D3D_ROOT_SIGNATURE_VERSION_1_1 };
    ID3DBlob *blob = NULL, *error = NULL;
    ID3D12RootSignature *made = NULL;
    unsigned n = 0;
    for (unsigned kind = 0; kind < 4; kind++)
        for (unsigned space = 0; space < SPACES; space++, n++) {
            ranges[n] = (D3D12_DESCRIPTOR_RANGE1){ .RangeType = kind, .NumDescriptors = UINT_MAX, .RegisterSpace = space,
                .Flags = D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE };
            parameters[n].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
            parameters[n].DescriptorTable.NumDescriptorRanges = 1;
            parameters[n].DescriptorTable.pDescriptorRanges = &ranges[n];
        }
    desc.Desc_1_1.NumParameters = n;
    desc.Desc_1_1.pParameters = parameters;
    desc.Desc_1_1.Flags = D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;
    if (FAILED(D3D12SerializeVersionedRootSignature(&desc, &blob, &error)))
        return NULL;
    ID3D12Device_CreateRootSignature(device, 0, ID3D10Blob_GetBufferPointer(blob), ID3D10Blob_GetBufferSize(blob), &IID_ID3D12RootSignature, (void **)&made);
    return made;
}

int main(int count, char **files)
{
    setvbuf(stdout, NULL, _IOLBF, 0);
    setvbuf(stdout, NULL, _IOLBF, 0);
    ID3D12Device *device = NULL;
    HRESULT hr = D3D12CreateDevice(NULL, D3D_FEATURE_LEVEL_12_1, &IID_ID3D12Device, (void **)&device);
    if (FAILED(hr)) { printf("no device: %#x\n", (unsigned)hr); return 1; }
    D3D12_FEATURE_DATA_D3D12_OPTIONS5 rays = {0};
    D3D12_FEATURE_DATA_D3D12_OPTIONS7 mesh = {0};
    D3D12_FEATURE_DATA_SHADER_MODEL model = { D3D_SHADER_MODEL_6_8 };
    ID3D12Device_CheckFeatureSupport(device, D3D12_FEATURE_D3D12_OPTIONS5, &rays, sizeof(rays));
    ID3D12Device_CheckFeatureSupport(device, D3D12_FEATURE_D3D12_OPTIONS7, &mesh, sizeof(mesh));
    ID3D12Device_CheckFeatureSupport(device, D3D12_FEATURE_SHADER_MODEL, &model, sizeof(model));
    printf("device: shader model %x, ray tracing tier %d, mesh shader tier %d\n", model.HighestShaderModel, rays.RaytracingTier, mesh.MeshShaderTier);

    ID3D12RootSignature *root = layout(device);
    if (!root) { printf("no root signature\n"); return 1; }
    int good = 0;
    double start = now();
    for (int i = 1; i < count; i++) {
        FILE *f = fopen(files[i], "rb");
        if (!f) { printf("cannot open %s\n", files[i]); continue; }
        fseek(f, 0, SEEK_END); long size = ftell(f); rewind(f);
        void *code = malloc(size);
        size_t got = fread(code, 1, size, f);
        fclose(f);
        D3D12_COMPUTE_PIPELINE_STATE_DESC desc = { .pRootSignature = root, .CS = { code, got } };
        ID3D12PipelineState *made = NULL;
        hr = ID3D12Device_CreateComputePipelineState(device, &desc, &IID_ID3D12PipelineState, (void **)&made);
        if (SUCCEEDED(hr) && made) { good++; ID3D12PipelineState_Release(made); }
        else printf("refused %#x %s\n", (unsigned)hr, files[i]);
        free(code);
    }
    printf("%d of %d shaders became pipelines in %.0f ms\n", good, count - 1, now() - start);
    ID3D12RootSignature_Release(root);
    ID3D12Device_Release(device);
    return good != count - 1;
}
