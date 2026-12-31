// Writes the APU heap table tests/data/apu_heap_c.txt (notes/rust-port.md "RAM allocators"):
// the calls of audio_pc.h's APU heap, with their inputs and results, over a fixed script and
// 6000 pseudo-random allocs and frees. Built with llvm-mingw and run under Wine, once against
// the C the step replaced (-DOLD_C, with src/audio/apu_heap_pc.c of commit d6e7db9 on the
// include path) and once linked with the Rust staticlib; the two outputs must be identical, and
// tests/apu_heap.rs replays every line on the Rust on the host. Commands: tests/c/README.
//
// Pointers are written as offsets from the region's first byte ("+1f0", "-1"), or "null" /
// "foreign" (a static of this file): the region's address differs between runs.
//
// With the argument "wrap", writes tests/data/apu_heap_wrap_c.txt instead: the one input where
// the C's u32 rounding wrapped (a cached size over 0xffff0000) and what the C did with it. The
// Rust refuses it (E_INVALIDARG), so that table is not expected to match; tests/apu_heap.rs
// checks the refusal.
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#ifdef OLD_C
#include "apu_heap_pc.c"
#else
#include "audio_pc.h"
#endif

static uint8_t foreign[64];
static uint8_t *base;   // the region's first byte, once made
static uint64_t region; // its length

static uint64_t rng = 0x5eed;
static uint32_t rnd(void)
{
    rng = rng * 6364136223846793005ull + 1442695040888963407ull;
    return (uint32_t)(rng >> 33);
}

static void ptr_text(const void *p, char *out)
{
    const uint8_t *b = (const uint8_t *)p;
    if (p == NULL)
        strcpy(out, "null");
    else if (b == foreign)
        strcpy(out, "foreign");
    else if (base != NULL && b >= base)
        sprintf(out, "+%" PRIx64, (uint64_t)(b - base));
    else if (base != NULL)
        sprintf(out, "-%" PRIx64, (uint64_t)(base - b));
    else
        strcpy(out, "?");
}

static void create(uint32_t c, uint32_t n)
{
    HRESULT hr = apu_pc_create_heap(c, n);
    printf("create %x %x %08x\n", c, n, (uint32_t)hr);
}

// The zero check and the fill: `size` bytes, when at most 16 MiB.
#define FILL_MAX 0x1000000u

static uint8_t *alloc(uint32_t size, uint32_t align, uint32_t flags, int32_t out_null,
                      int32_t apu_null)
{
    void *p = (void *)foreign; // must stay unwritten on failure
    DWORD apu = 0xdeadbeef;
    HRESULT hr = apu_pc_alloc(out_null ? NULL : &p, apu_null ? NULL : &apu, size, align, flags);
    char pt[32], at[16], z[4];
    if (hr == S_OK) {
        ptr_text(p, pt);
        if (apu_null) strcpy(at, "-");
        else sprintf(at, "%x", (uint32_t)apu);
        if (size <= FILL_MAX) {
            uint32_t zero = 1;
            for (uint32_t i = 0; i < size; i++)
                if (((uint8_t *)p)[i] != 0) zero = 0;
            memset(p, 0xa5, size);
            sprintf(z, "%u", zero);
        } else {
            strcpy(z, "-");
        }
    } else {
        // Unwritten outputs on failure.
        strcpy(pt, out_null ? "-" : (p == (void *)foreign ? "kept" : "WRITTEN"));
        strcpy(at, apu_null ? "-" : (apu == 0xdeadbeef ? "kept" : "WRITTEN"));
        strcpy(z, "-");
    }
    printf("alloc %x %x %x %d %d %08x %s %s %s\n", size, align, flags, out_null, apu_null,
           (uint32_t)hr, pt, at, z);
    return hr == S_OK ? (uint8_t *)p : NULL;
}

static void fr(const void *p)
{
    char pt[32];
    ptr_text(p, pt);
    apu_pc_free((void *)p);
    printf("free %s\n", pt);
}

static void mapv(const void *p)
{
    char pt[32];
    ptr_text(p, pt);
    printf("mapv %s %x\n", pt, (uint32_t)apu_pc_map_virtual(p));
}

static void mapa(uint32_t apu)
{
    char pt[32];
    ptr_text(apu_pc_map_apu(apu), pt);
    printf("mapa %x %s\n", apu, pt);
}

static void span(uint32_t apu, uint64_t len)
{
    char pt[32];
    ptr_text(apu_pc_span(apu, (size_t)len), pt);
    printf("span %x %" PRIx64 " %s\n", apu, len, pt);
}

static void valid(const void *p, uint32_t align)
{
    char pt[32];
    ptr_text(p, pt);
    printf("valid %s %x %d\n", pt, align, (int32_t)apu_pc_is_valid(p, align));
}

#define LIVE_MAX 256

typedef struct live {
    uint8_t *p;
    uint32_t size;
} live;

// fr(p), and p leaves the live list if it was a live block's start.
static uint32_t fr_live(uint8_t *p, live *lv, uint32_t n)
{
    fr(p);
    for (uint32_t i = 0; i < n; i++) {
        if (lv[i].p == p) {
            lv[i] = lv[--n];
            break;
        }
    }
    return n;
}

static void main_table(void)
{
    // Before the heap.
    create(0, 0x1000);
    alloc(16, 4, 1, 0, 0);
    fr(NULL);
    fr(foreign);
    mapa(APU_PC_BASE);
    mapv(foreign);
    span(APU_PC_BASE, 0);
    valid(foreign, 0);
    create(0xffff0000u, 0x10000); // region + base over 2^32 (no wrap)
    create(0xfff00000u, 0xfffe0000u);

    // The title's non-cached size; 64 MiB cached (the title's is 455 MiB).
    create(0x4000000, 0x226e00);
    base = (uint8_t *)apu_pc_map_apu(APU_PC_BASE);
    region = 0x4000000 + 0x230000;
    create(0x4000000, 0x226e00);
    create(0, 1);
    create(0x10000, 0);

    // Argument refusals.
    alloc(16, 4, 1, 1, 0);
    alloc(0, 4, 1, 0, 0);
    static const uint32_t bad_align[] = {0, 1, 2, 3, 6, 12, 0x20000, 0x80000000u, 0x30000};
    for (uint32_t i = 0; i < sizeof bad_align / sizeof bad_align[0]; i++)
        alloc(16, bad_align[i], 1, 0, 0);
    alloc(0xfffffff1u, 4, 1, 0, 0); // the C's rounding wraps this size to 0
    alloc(0xffffffffu, 4, 2, 0, 0);
    alloc(0x4000001, 4, 1, 0, 0);    // over the zone
    alloc(0x230001, 4, 2, 0, 0);

    // The region's edges.
    mapv(base - 1);
    mapv(base);
    mapv(base + region - 1);
    mapv(base + region);
    static const uint32_t apus[] = {0, 1, 0xffff, 0x10000, 0x10001};
    for (uint32_t i = 0; i < sizeof apus / sizeof apus[0]; i++)
        mapa(apus[i]);
    mapa(APU_PC_BASE + (uint32_t)region - 1);
    mapa(APU_PC_BASE + (uint32_t)region);
    mapa(0xffffffffu);
    span(APU_PC_BASE + (uint32_t)region, 0);
    span(APU_PC_BASE + (uint32_t)region, 1);
    span(APU_PC_BASE + (uint32_t)region - 16, 16);
    span(APU_PC_BASE + (uint32_t)region - 16, 17);
    span(APU_PC_BASE, region);
    span(APU_PC_BASE, region + 1);
    span(APU_PC_BASE, (uint64_t)SIZE_MAX);
    span(0xffff, 0);
    span(0xffffffffu, 0);
    static const uint32_t aligns[] = {0, 1, 3, 0x40, 0x80, 0x800, 0x10000, 0x20000};
    for (uint32_t i = 0; i < sizeof aligns / sizeof aligns[0]; i++) {
        valid(base, aligns[i]);
        valid(base + 0x40, aligns[i]);
        valid(base + 0x30000, aligns[i]);
        valid(base + region, aligns[i]);
    }

    // Pseudo-random allocs and frees, and pointers the C side may get wrong.
    live lv[LIVE_MAX];
    uint8_t *dead[16];
    uint32_t n = 0, nd = 0;
    memset(dead, 0, sizeof dead);
    for (uint32_t step = 0; step < 6000; step++) {
        uint32_t r = rnd(), op = r % 16;
        if (op <= 6 && n < LIVE_MAX) {
            uint32_t k = rnd(), size;
            switch (k % 4) {
            case 0: size = 1 + rnd() % 64; break;
            case 1: size = 64 + rnd() % 4096; break;
            case 2: size = 4096 + rnd() % 0x40000; break;
            default: size = (rnd() % 8 == 0) ? 1 + rnd() % 0x800000 : 1 + rnd() % 0x10000; break;
            }
            uint32_t align = (k >> 4) % 3 == 0 ? 0x800 : 4u << ((k >> 8) % 15);
            uint32_t flags = (k >> 12) % 4;
            uint8_t *p = alloc(size, align, flags, 0, (k >> 16) % 5 == 0);
            if (p != NULL) {
                lv[n].p = p;
                lv[n].size = size;
                n++;
            }
        } else if (op <= 10 && n != 0) {
            uint32_t i = rnd() % n;
            fr(lv[i].p);
            dead[nd++ % 16] = lv[i].p;
            lv[i] = lv[--n];
        } else if (op == 11 && n != 0) {
            live *l = &lv[rnd() % n];
            n = fr_live(l->p + rnd() % l->size, lv, n); // inside a live block, its start at times
        } else if (op == 12 && nd != 0) {
            uint8_t *d = dead[rnd() % (nd < 16 ? nd : 16)];
            n = fr_live(d, lv, n); // a double free, unless the address was handed out again
            fr(d + 1);
        } else if (op == 13) {
            fr((r >> 4) % 2 ? foreign : NULL);
        } else if (op == 14 && n != 0) {
            live *l = &lv[rnd() % n];
            uint32_t into = rnd() % l->size;
            mapv(l->p + into);
            valid(l->p + into, 1u << (rnd() % 18));
        } else if (op == 15 && n != 0) {
            live *l = &lv[rnd() % n];
            uint32_t apu = (uint32_t)apu_pc_map_virtual(l->p);
            uint32_t d = rnd() % 0x2000;
            mapa(apu + d);
            span(apu + d, rnd() % 0x4000);
        }
    }

    // Everything back, then the whole zones in one block each: the frees joined every block.
    for (uint32_t i = 0; i < n; i++)
        fr(lv[i].p);
    alloc(0x4000000, 0x10000, 1, 0, 0);
    alloc(0x230000, 0x10000, 2, 0, 0);
    alloc(16, 4, 1, 0, 0);
    alloc(16, 4, 2, 0, 0);
}

static void wrap_table(void)
{
    create(0xffff0001u, 0x10000); // the C: cached rounds to 0, a heap with an empty zone
    base = (uint8_t *)apu_pc_map_apu(APU_PC_BASE);
    alloc(16, 4, 1, 0, 0);
    alloc(16, 4, 2, 0, 0);
    mapv(base);
}

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "wrap") == 0)
        wrap_table();
    else
        main_table();
    return 0;
}
