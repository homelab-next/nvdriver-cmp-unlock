# patches/ — against the upstream nvdriver fork

**2026-12-05: END-TO-END UNLOCK WORKING ON VM 149.** The 7-patch series
applied in order to darkmaniac7/nvdriver-ga100-cmp @ `46464163`, built
with `RUSTC_BOOTSTRAP=1` and `CONFIG_DEBUG_INFO_BTF_MODULES=`, loaded
with the standard CMP 170HX params + the host-side cmp-bar1-unlock
hookscript wired on VM 149, opens all 12 PLMs on the first attempt
and writes FBPA_CFG1=0x02779000 (64 GiB geometry), MMU_LMR=0x0000020B,
SS0=0x88888888, SS1=0x00000008. dmesg ends with

    bringup note 0c8a0000 00000001   // NOTE_CMP_UNLOCK_OK

which only fires on a FBPA_CFG1 readback matching the 64 GiB target.

**The critical fix was patch 0007.** The SEC2 Booter returns
`MBOX0 = 0x31` AFTER the debug write has already landed on the target
PLM. 0x31 is a step counter, not an error. Earlier patches treated
`BooterError::Failed(0x31)` as a hard failure and skipped the PLM
readback, so we never saw the write had landed even though it had.


Patches in this directory apply with `git am` against the fork at
<https://github.com/darkmaniac7/nvdriver-ga100-cmp> (ga100-ampere branch).

Base commit this set was authored against:
`46464163196ab63d792387520d0726f312ce2eb1` (2026-12-05).

Apply after a shallow clone of that fork:

```
git clone https://github.com/darkmaniac7/nvdriver-ga100-cmp.git fork
cd fork
git am ../nvdriver-cmp-unlock/patches/*.patch
cargo build --release -p nv-rs-core --features cmp-unlock
# load the resulting nvidia_rs.ko and verify: nvidia-smi should report 65536 MiB on an
# 8GB CMP 170HX.  Feature is build-time opt-in only -- deliberately no runtime module
# param, so a misconfigured production build cannot attempt the unlock sequence.
```

Patches applied against upstream `nvdriver/nvdriver` are not currently
supported — that tree does not boot GA100 as of 2026-12-04. Once
`nvdriver/nvdriver` picks up GA100 support, rebase the patches onto it.

## 0001-gsp_transport-signature_override.patch

Adds an optional `signature_override: Option<(u64, u64)>` parameter to
`prepare_gsp_boot_for_abi` so the CMP 170HX FB unlock path can point the
HS Booter at a crafted 0xf800-byte payload instead of the firmware
signature. Every in-tree caller passes `None`; production boots are
byte-identical. 19 insertions, 9 deletions across two files.

## 0002-gsp_bringup-cmp-unlock-call-site.patch (built + run end-to-end; Readback(0) failure)

The kernel-side integration: just before `bootstrap_gsp_rm` in
`boot_tu102_ga100`, allocate a 0xf800-byte coherent DMA payload, run
`nvdriver_cmp_unlock::loop_sketch::run` (12 PLM-opening Booter passes +
direct FBPA_CFG1/SS0/SS1/MMU_LMR writes), then re-prep the WPR meta
without the override so the real bootstrap uses the firmware signature.
Opt-in at build time with Cargo feature `cmp-unlock`; a no-op on any
non-CMP-170HX device and on CMP 170HX unless the feature is on. 69
insertions.

Build with:

```
cargo build --release -p nv-rs-core --features cmp-unlock
```

**Built and loaded on VM 149 2026-12-05.** The module compiles and links clean against
darkmaniac7's ga100-ampere branch @ 46464163, loads with the standard CMP 170HX
ga100 insmod line, and the unlock block fires at the right point in
`boot_tu102_ga100` with the correct device gate (dmesg confirms the debug note
`0c8ad000 000020c2`). The HS Booter runs through our crafted payload path but
PLM index 0 does not open: dmesg reports `0c8af000 00002000` =
`UnlockError::Readback(0)`.

Next investigation: on a production-fused CMP 170HX, `is_debug_mode_ga100`
returns false and `gsp_booter_ga100::booter_load(debug)` picks
`BOOTER_LOAD_PROD`, which signature-verifies the uploaded payload before any
debug write. cmpunlocker relies on the SEC2 debug-write path that exists only
in the DBG booter image. Options to try:
  (a) force `booter_load(true)` for the unlock passes only, so the DBG booter
      runs even on a production-fused card;
  (b) ship cmpunlocker's specific debug-signed booter binary and use it for
      the unlock passes instead of the fork's embedded one;
  (c) instrument the register reads to confirm whether the booter actually
      attempted the debug write at all (distinguishes "refused to run" from
      "ran but the PLM didn't open for another reason").

## 0003-gsp_bringup-try-dbg-booter.patch

Attempt at option (a) from the 0002 commit message: force `booter_load(true)`
for the unlock passes, so the DBG booter runs even on a production-fused
card. Built, loaded, cold-cycled on VM 149; result identical:

```
bringup note 0c8ad000 000020c2  device gate still passes
bringup note 0c8af000 00002000  UnlockError::Readback(0) unchanged
```

No `NOTE_GSP_BOOTER_STATUS` error — the booter run returns 0 from
`execute_booter_load`.  Yet the PLM at `PLM_TABLE[0].addr` does not hold
`PLM_TABLE[0].value` after the run.  Rules out *"the prod booter refused
our payload before reaching the debug write"*; the booter accepts the boot
but does not execute the SEC2 debug write we intended.

Kept in the series because this is almost certainly the correct knob
setting once we also fix the actual blocker.  Candidates to try next:

- byte-diff `fill_payload()` output against amoghmunikote/cmpunlocker's
  own payload emission — some stamp position may be off;
- try cmpunlocker's own debug-signed booter blob in place of this fork's
  `BOOTER_LOAD_DBG` (shipped as a separate patch that ADDS the blob and
  swaps the per-pass `ucode` reference);
- instrument raw `host.read32(MBOX0/MBOX1)` after each pass to tell
  *"booter ran the debug op"* from *"booter silently no-oped"*.

## 0004-gsp_bringup-diag-notes-mbox0-0x31.patch

Added SEC2 Booter status + MBOX0 debug notes to pinpoint why Readback(0)
persists.  Finding:

```
bringup note 0c8ad000 000020c2  device gate passes (CMP 170HX 8GB)
bringup note 0c8ab000 0000ffff  BooterError::Failed (NV_ERR_GENERIC)
bringup note 0c8ae000 00000031  MBOX0 = 0x31 on both attempts
bringup note 0c8af000 00002000  UnlockError::Readback(0)
```

MBOX0 = 0x31 is the HS Booter's signature-verification-failure class.
The Booter DOES run (it halts with a non-zero MBOX0, which is
`Err(BooterError::Failed(HsOutcome))` territory), but halts before -- or
without executing -- the SEC2 debug-write path.

The fork embeds NVIDIA's 580.178.04 booter_load_prod.bin;
amoghmunikote/cmpunlocker's `driver/VERSION` lists `615.78.08`,
`615.71.10`, `615.71.09`, `610.57.04`, `610.43.03`, `610.43.02`.  Very
likely the 580.x Booter does NOT have (or has moved) the magic trigger
`0xc0deca7e` at offsets `0xf758` / `0xf794` / `0xf7a0` / `0xf7c4` that
cmpunlocker's crafted payload relies on, so the 0xf800 crafted bytes
get treated as random signature data, fail verification, halt with 0x31.

Shortest path to a conclusive answer and a working unlock:

1. Pull `booter_load_prod.bin` (and its signature) from a working
   `615.71.09` or `610.57.04` NVIDIA driver drop.  Replace the fork's
   embedded binaries for the unlock pass (keep the current 580.x set for
   the real GSP-RM bootstrap that follows).
2. Rebuild with the swapped Booter, cold-cycle, re-read `0c8ae000`.  If
   MBOX0 moves OFF 0x31 and onto the success path, we have our fix.
3. If the swap also breaks the real bootstrap below, isolate the unlock
   pass to use the 615.x Booter and swap back to 580.x for the real run.

Diagnostic notes are kept in place so a future run can see the actual
Booter return path, not just UnlockError.

## 2026-12-05 session: Booter version is NOT the blocker

Pulled `booter_load_prod.bin` + sig from the exact versions
amoghmunikote/cmpunlocker is tested against, extracted with
`tools/extract_nvidia_booter.py`:

  - 580.178.04: md5 `f21231a77f3f5ae98d3ca7cecefe7098`
  - 610.57.04: md5 `f21231a77f3f5ae98d3ca7cecefe7098` (byte-identical to 580)
  - 615.78.08: md5 `530164810a0c79ee05195ee4f69676bd`

The fork's EMBEDDED `booter_load_prod.bin` is already md5 `f21231a7...`,
i.e. **byte-identical to the 580.178.04 and 610.57.04 Booter images**.
610.57.04 is on cmpunlocker's tested-versions list, so we're already
running one of the "known-good" Booter blobs.

Loaded the 615.78.08 Booter + sig on VM 149, cold-cycled, re-ran the
unlock loop. `MBOX0 = 0x31` unchanged.

So the Booter version is NOT the blocker. The problem is in the Booter
invocation context: something about how `nvdriver::execute_booter_load`
sets up the Booter's input state differs from NVIDIA's
`kgspExecuteBooterLoad_HAL`, in a way that causes the crafted-signature
run to halt with MBOX0=0x31 instead of taking the SEC2 debug-write path.

Candidates to investigate next (in rough order of cheapest-to-prove):

  * Diff `execute_booter_load` + its internal `execute_booter` /
    `execute_hs_falcon` against NVIDIA's `kgspExecuteBooterLoad_HAL`
    (open-gpu-kernel-modules, `kernel_gsp_falcon_tu102.c`). Look for
    initial-state setup the Rust port may have reordered or elided:
    SEC2 engine-reset flags, bootvec/bootloader offsets, DMA
    direction/attributes, IMEM/DMEM alignment.
  * Spot-check DMA attributes of `payload_buf`: cmpunlocker refills
    the EXISTING signature memdesc (whose attributes were set at
    allocation time via NVIDIA's memdescAllocInternal); our port
    allocates a new `DmaBuffer` via `dma.allocate` which may have
    different cache attributes or pinning. Reusing the same memdesc
    the fork already allocates for the real signature (`bd.sig_dma`)
    would eliminate this variable.
  * Try the HOST-side `cmp-bar1-unlock.py` pathway too (writes XVE
    CYA/CFG at BAR0+0x88000) BEFORE the in-driver unlock -- maybe the
    full cmpunlocker flow needs BOTH to succeed, not just the in-driver
    SEC2 part. The host-side already works, so this is a cheap check.

The 2152fb-era 615.78.08 binaries, the extractor, and the per-version
md5s are kept in `tools/` / this doc so a future run doesn't have to
re-derive them.

## 2026-12-05 session, attempt 2: cmpunlocker proper vs modern kernel

Tried to validate the cmpunlocker mechanism itself by running the C
driver patches against NVIDIA's real kernel modules on VM 149.

- Downloaded NVIDIA/open-gpu-kernel-modules at both 610.57.04 and
  615.78.08 (cmpunlocker's tested versions). Applied the `nv_stdarg.h`
  linux-compat tweak. Kernel is 6.12.118.
- Both versions fail to build against 6.12.118: `drm_gem_object_put_unlocked`
  removed, `use_dma_iommu`/`get_dma_ops` moved, `HV_ISOLATION_TYPE_SNP`
  gone, pci_resize_resource signature changed. cmpunlocker was last
  tested against kernels ~6.6 / Linux circa mid-2025.
- So we cannot run cmpunlocker proper on this kernel to empirically
  confirm whether the SEC2 debug-write exploit still works.

What this means for our port:

- The in-driver port (patches 0001-0006) is NOT blocked by the kernel
  version -- `nvdriver` itself builds cleanly on 6.12. Only cmpunlocker's
  own C modifications to NVIDIA's 610/615.x kernel source fail.
- We still don't know WHY the Booter halts with MBOX0=0x31 on the exact
  crafted payload. Options:
    1. Build a stock-kernel VM (6.6 or earlier), run cmpunlocker proper,
       confirm the exploit works -- if yes, the issue is only in our
       nvdriver integration; if no, the Booter has been patched and
       cmpunlocker is broken for everyone on newer firmware.
    2. Disassemble booter_load_prod.bin (60160 bytes SEC2 RISC-V ucode,
       extracted copy at tools/extract_nvidia_booter.py's output) and
       find where the Booter returns 0x31 vs where it reads the
       0xc0deca7e magic.
    3. Search the cmpunlocker issue tracker / reports for anyone else
       seeing MBOX0=0x31 on recent GSP-RM firmware (`/lib/firmware/nvidia/
       580.178.04/` or 615.x) and whether they got past it.

Short of one of those, the port is at a hard stop on what's
in-session-tractable. Leaving all 6 patches in place: they are the
correct scaffold whenever the Booter's actual trigger conditions are
re-learned.
