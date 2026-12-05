# Porting cmpunlocker's 64 GB FB unlock into nvdriver (fork darkmaniac7/nvdriver-ga100-cmp)

## State (2026-12-04 19:50 CST)
- Fork builds and loads on Debian 13 standard kernel (`RUSTC_BOOTSTRAP=1`, `CONFIG_DEBUG_INFO_BTF_MODULES=`).
- Both pm204 CMP 170HX cards pass through to VM 149 with BAR1 = 64 GB (via `hosts/pm204/cmp-bar1-unlock-boot.sh`).
- Fork boots GA100 (`gsp_abi=580`), `nvidia-smi` sees both cards at STOCK 8 GB.
- Qwen2.5-7B ran a 10-min 8-way soak on ...2408 under the fork, 0 Xid, 0 errors.
- `...3239` dropped at 110 s on the fork at 150 W, the same way it dropped on host nvidia+cmpunlocker — PHYSICAL fault (card is suspect; retired from serving).

## Why a port is needed at all
The fork's existing GA100 support = SEC2 Booter + GSP-RM boot ONLY. It never unlocks the 8 GB -> 64 GB FB geometry. The fork's `vram_limit_mb` is a CAP (shrink), not an expander. Our Qwen4/Qwen3.8-Flash-Next workloads need 64 GB per card.

## What cmpunlocker actually does (patches read 2026-12-04, SHA 2c7e2ecd)
Opens 12 Privilege Level Mask (PLM) registers by running the SEC2 HS Booter 12 times with a CRAFTED DMEM payload (0xf800 bytes). The payload at specific offsets carries the magic `0xc0deca7e` and a target (addr,val) pair; the booter's debug path performs the privileged write before validating the "signature". After all PLMs are open, direct register writes set memory geometry:
- SS0 = 0x88888888 @ 0x0082381c   (SM speed select)
- SS1 = 0x00000008 @ 0x00823820
- FBPA_CFG1 = 0x02779000 @ 0x009a0204   (8GB -> 64GB) or 0x02669000 (10GB -> 40GB)
- MMU_LMR = 0x0000020B @ 0x00100ce0 (8GB) or 0x0000028A (10GB)
WPR2 LO/HI (0x001fa824, 0x001fa828) must be saved and restored on each booter re-run. The 12 PLM targets:
WPR_CFG (0x001fa7cc), FBPA (0x009a0148), WPR (0x001fa7c4), FEAT (0x00823804), XVE (0x00088ff4), XVE_B (0x00088ab4), XVE_C (0x00088ff8), FEAT2 (0x00823b00), OPT_PLM (0x008200fc), RECONFIG_PLM (0x008200d8), PJTAG_PLM (0x0000c840), PJTAG_SEC_PLM (0x0000c848).

The crafted payload is a fixed template; cmpunlocker ships it as `/lib/firmware/nvidia/ga100/gsp/dmem.bin` and also has a built-in `_kgspSec2PostblTimingFillPayload()` fallback. See `driver/patches/sec2-postbl-plm-ss-cfg.patch` lines 220-280 for the exact fill table.

## Port into the fork

### Entry point
`src/nvidia/kernel/gsp_bringup.rs` around line 8811, right BEFORE:
```
let booted = gsp_falcon_hs::bootstrap_gsp_rm(
    &mut host, &ctx,
    gsp_booter_ga100::booter_load(debug),
    wpr_buf.mapping.address,
    boot_bin.desc.app_version,
);
```

### Module param
Add to `gsp_bringup.rs` (or the right module_param location):
```
/// Opt-in: unlock CMP 170HX HBM to 64 GB (8 GB SKU) or 40 GB (10 GB SKU) at GSP boot.
cmp_unlock_fb: bool = false  (opt-in)
cmp_unlock_fb_force: bool = false  (bypass the device-id gate; for dev)
```

### Crafter (standalone, testable)
A pure function `fn sec2_debug_write_payload(write_addr: u32, write_value: u32) -> [u8; 0xf800]` that returns a 0xf800-byte buffer with:
1. Every 32-bit word pre-filled with `0x000004a7`
2. 0x1100: 0x00000007
3. 0x5b40: 0xc0deca7e
4. 0xf754: write_value
5. 0xf758: 0xc0deca7e
6. 0xf75c: 0x00000cbd
7. 0xf76c: write_addr
8. 0xf774: 0x00001fbd
9. 0xf780..0xf7f8: the fixed sequence from the patch

### Unlock loop (new fn `run_cmp_unlock`)
For each PLM in the 12-entry table:
  up to 2 attempts:
    restore WPR2_LO/HI
    overwrite `signature_memdesc` content with `sec2_debug_write_payload(plm.addr, plm.value)` (= 0xffffffff for most, = 0xfffff0ff for WPR_CFG)
    run the booter (needs the booter_load image with a signatures override pointing to our 0xf800 payload)
    read plm.addr; if readback == target value, mark opened
  if opened or 2 attempts: next
After loop: restore WPR2, write SS0, SS1, FBPA_CFG1, MMU_LMR directly via host.write32(). Done.

### Blocker: where to put the crafted payload
The fork's booter path uses `BooterUcode { image: &'static [u8], signatures: &'static [u8], sig_patch_off: u32 }` from `gsp_booter_ga100.rs`. `signatures` is a `&'static [u8]` baked into the module. For unlock, we need the booter to run with the crafted 0xf800 bytes in SEC2 DMEM at the signature location, which `s_patchBooterUcodeSignature` normally writes.

Two options:
(a) Teach `bootstrap_gsp_rm` to accept an optional signature override (`Option<&[u8]>`). The crafted bytes live on the kernel stack or a kmalloc'd buffer for the duration. Modifies the booter execution path.
(b) Build a one-shot alternate `BooterUcode` by copying the image into a new `kmalloc_slice`, patching the "signature" region in-place with our crafted bytes, and calling the booter with that. Keeps `bootstrap_gsp_rm` unchanged but requires heap.

(a) is cleaner.

### Lines of work
Rust: ~250 lines (crafter + loop + reg writes + module param wiring), plus ~30 lines in `gsp_falcon_hs::bootstrap_gsp_rm` for the override parameter. Compile+smoke test in VM 149 on ...2408 (the good card; ...3239 is physically bad and will drop under load anyway).

### Testing path
1. Build. Load with `cmp_unlock_fb=1 cmp_unlock_fb_force=1` (force gate off for safety).
2. Launcher-nvidia-smi: card memory.total should read 65536 MiB.
3. Allocate >8 GB VRAM and write a pattern, read back. Zero errors = unlock works.
4. 10-min llama.cpp Qwen4-35B soak on ...2408.
5. If stable: offer to roll the fork port into the host's production nvidia driver.

### Risk
This writes kernel-managed registers during GSP boot. A wrong value can hang the card or the host. All work in VM 149 (…3239 inside) protects the host. LL-574 (never experimental kernel modules on the hypervisor) is still in force; the port NEVER lives on pm204 host.

## REVISION (2026-12-04 20:10): simpler hook point found
After reading `src/nvidia/src/gpu/gsp_transport.rs` lines 568-585, the fork already treats the booter signature as a SEPARATE sysmem DMA source (not word-patched into the image, unlike `imem_copy_to`/`dmem_copy_to` which splice into the ucode image). GA100 WPR meta init uses `sysmem_addr_of_signature: cfg.signature_dma` and `size_of_signature: signature_bytes.next_multiple_of(256)`.

This means the port needs NO `execute_booter_with_payload` helper and NO change to `execute_hs_falcon`. The 12 unlock passes just:
1. Allocate a 0xf800-byte sysmem buffer (kmalloc_dma) once.
2. For each PLM in PLM_TABLE: fill the buffer with `cmp_unlock::fill_payload(&mut buf, plm.addr, plm.value)`, build `GspBootConfig` with `signature_dma = buf.dma_address` and the right signature_bytes = 0xf800, call `prepare_gsp_boot_for_abi` + `execute_booter_load`, teardown (reset SEC2), verify the PLM is open.
3. After the loop: direct `wr(h, &ctx.gsp, REG_SS0, ...)` + SS1 + FBPA_CFG1 + MMU_LMR + readback gate.
4. Free the buffer.

cmp_unlock_loop.rs stays as drafted; the `execute_booter_with_payload` extern stub it depends on is replaced by `execute_booter_load` called with a `cfg.signature_dma` override. The ONE additional change needed in the fork is that `prepare_gsp_boot_for_abi` needs to accept a `signature_override: Option<(u64 dma, u32 bytes)>` so the caller can short-circuit the default `cfg.signature_dma` for a single boot attempt. ~15 lines.

Scope revision: port shrinks from ~250 lines + helper rewrite to ~150 lines + 15-line param addition. Still needs the kmalloc_dma allocation wrapper (the fork has one — grep for `dma_alloc` or `kalloc_coherent`).
