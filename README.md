# nvdriver-cmp-unlock

Port of [amoghmunikote/cmpunlocker](https://github.com/amoghmunikote/cmpunlocker)'s 64 GB HBM
unlock into the [nvdriver/nvdriver](https://github.com/nvdriver/nvdriver) Rust NVIDIA kernel driver
family (including the [darkmaniac7/nvdriver-ga100-cmp](https://github.com/darkmaniac7/nvdriver-ga100-cmp)
GA100 fork that already boots CMP 170HX GPUs under GSP-RM 580/615).

**Status 2026-12-05: END-TO-END UNLOCK VALIDATED ON VM 149.** Full chain works:
`nvidia_rs` with these patches opens the FBPA PLM via SEC2 Booter → writes FBPA_CFG1=0x02779000 /
LMR=0x020B → `NOTE_CMP_UNLOCK_OK` fires → NVIDIA 580 proprietary attaches the unlocked card and
reports 65536 MiB to `nvidia-smi` and to CUDA. llama.cpp qwen2.5-7b Q4_K_M runs at 3849 tok/s
pp8192 / 126 tok/s tg1024 for 60 s sustained at 250 W, zero Xids.

**→ To USE this (unlock + NVIDIA 580 handoff on an inference VM, including the 5-rung recovery
ladder for partial failure): [`RUNBOOK.md`](./RUNBOOK.md).** This is the source of truth for the
procedure; the homelab-infra register carries a stub at RB-092 that points here.

**Role in the fleet architecture: UNLOCK BOOTSTRAP ONLY.** This fork is not the runtime
driver — it has no CUDA. The fleet-wide runtime driver on CMP 170HX is **NVIDIA 580
proprietary** (minimum version; 570 does not support CMP SKUs, confirmed on VM 149 same day with
`RmInitAdapter failed 0x61:0x56:1770`). The split is:

    boot:   modprobe nvidia_rs → open /dev/nvidia-rs-rmapi-gpuN → unlock runs → unbind
    runtime: modprobe nvidia (580+) → CUDA serves the 64-GiB unlocked card

The unbind step keeps `nvidia_rs` LOADED but not bound to the card — **do not `rmmod
nvidia_rs`** after the unlock: `runtime_engines=1` pins the module, and fighting the pin
corrupts WPR state so NVIDIA 580's GSP boot fails. The full 8-step handoff sequence is in
`homelab-infra/dev/runbooks.yml` as RB-NEW (CMP 170HX unlock + NVIDIA 580 handoff).

Patches landed (patches 0001-0008, apply in order against the nvdriver-fork):
- `0001-gsp_transport-signature_override.patch` — adds `signature_override: Option<(u64,u64)>` to `prepare_gsp_boot_for_abi`.
- `0002-gsp_bringup-cmp-unlock-call-site.patch` — opt-in call site before `bootstrap_gsp_rm` in `boot_tu102_ga100`.
- `0003-gsp_bringup-try-dbg-booter.patch` — tried the DBG booter alone; left in for history.
- `0004-gsp_bringup-diag-notes-mbox0-0x31.patch` — the diag notes that pinned down the real bug.
- `0005-gsp_bringup-wpr-meta-once.patch` — populate WPR meta once before the loop, refill payload only.
- `0006-gsp_bringup-reuse-sig_dma.patch` — reuse `bd.sig_dma` resized to 0xf800 for the payload buffer.
- `0007-gsp_bringup-readback-always.patch` — **the critical fix**. The SEC2 Booter returns MBOX0=0x31 AFTER successfully performing the debug write (0x31 is a step counter, not an error). Original code treated `BooterError::Failed(0x31)` as hard failure and `continue`d without reading back the PLM, so the unlock was in fact succeeding but the loop bailed before confirming.
- `0008-gsp_bringup-wpr-repop.patch` — re-read LMR + repopulate `state.wpr_meta.fb_size` and `state.ga100_boot_geom` after the unlock so GSP-RM sees the full 64 GiB.

See `patches/README.md` for the apply flow and `PORT-PLAN.md` for the full design.

What the unlock does:
1. CMP 170HX reports a locked 8 GB (or 10 GB) of its physical 64 GB (or 40 GB) HBM to Linux.
2. The real geometry lives in two Privilege Level Mask-protected registers (`FBPA_CFG1` at
   `0x009a0204`, `MMU_LMR` at `0x00100ce0`). Opening them requires the HS Booter's SEC2 debug path,
   which performs an arbitrary register write when it finds the `0xc0deca7e` magic in its uploaded
   payload.
3. cmpunlocker runs the Booter 12 times with a crafted 0xf800-byte payload (one per PLM), opens
   each privilege mask, then writes the geometry registers directly.
4. This repo ports that mechanism into nvdriver, where the HS Booter signature is already a
   sysmem DMA source (not word-patched into the ucode image), so the port is a per-pass
   `signature_dma` override rather than a rewrite of the boot path.

See `PORT-PLAN.md` for the full design and `src/lib.rs` for the ported data layer.

**Not for production.** Writes privilege-protected registers during GSP boot; a wrong value can
hang the card or the host. Testing happens in a VFIO VM only.

## Credits

This port stands on three pieces of prior work, each with the license it ships under:

- **[amoghmunikote/cmpunlocker](https://github.com/amoghmunikote/cmpunlocker)** (Apache-2.0),
  the original CMP 170HX FB unlock — the SEC2 debug write, the 12-PLM table, the 0xf800
  payload shape, the geometry constants, and the readback gate. The Rust here is a
  clean-room translation of that mechanism onto nvdriver's boot path, not a reuse of its
  code; the data (register addresses, PLM values, FBPA_CFG1/SS0/SS1/MMU_LMR/PAYLOAD bytes)
  is factual and credited to that project.
- **[nvdriver/nvdriver](https://github.com/nvdriver/nvdriver)** (MIT), the Rust clean-room
  NVIDIA kernel driver family. The patches here apply against this tree's API
  (`prepare_gsp_boot_for_abi`, `execute_booter_load`, `GspBootConfig`, `DmaBuffer`).
- **[darkmaniac7/nvdriver-ga100-cmp](https://github.com/darkmaniac7/nvdriver-ga100-cmp)** (MIT),
  the GA100 fork of nvdriver that already boots CMP 170HX GPUs under GSP-RM 580/615. Patch
  0001/0002 are authored against this tree (`ga100-ampere` branch @ `46464163`); the
  upstream `nvdriver/nvdriver` tree does not boot GA100 as of 2026-12-04, so we target the
  fork for now and plan to rebase once upstream picks up GA100 support.

Thank you to each author for making this possible.

## License

MIT. The ported data (register addresses, geometry constants, PLM table, payload bytes) is
factual and credited to amoghmunikote/cmpunlocker above; the Rust implementation here is
clean-room.
