# nvdriver-cmp-unlock

Port of [amoghmunikote/cmpunlocker](https://github.com/amoghmunikote/cmpunlocker)'s 64 GB HBM
unlock into the [nvdriver/nvdriver](https://github.com/nvdriver/nvdriver) Rust NVIDIA kernel driver
family (including the [darkmaniac7/nvdriver-ga100-cmp](https://github.com/darkmaniac7/nvdriver-ga100-cmp)
GA100 fork that already boots CMP 170HX GPUs under GSP-RM 580/615).

**Status 2026-12-05:** payload crafter + PLM table + geometry constants are standalone Rust
(`#![no_std]`, no `alloc`, no `unsafe`, 4/4 unit tests pass). The kernel-side unlock loop is in
`src/loop_sketch.rs` (feature-gated, `loop-sketch`). Both fork-side changes needed to wire this
up are shipped as patch files in `patches/`:

- `0001-gsp_transport-signature_override.patch` — adds a `signature_override: Option<(u64,u64)>`
  parameter on `prepare_gsp_boot_for_abi`, defaulting to `None` (every production boot is
  byte-identical). +19/-9 across 2 files.
- `0002-gsp_bringup-cmp-unlock-call-site.patch` (DRAFT) — inserts the opt-in call site right
  before `bootstrap_gsp_rm` in `boot_tu102_ga100` and makes this crate an optional dep gated by
  the `cmp-unlock` Cargo feature. +69 across 2 files. Not yet built or smoke-tested; plan one
  borrow-check fix-up round after the first `cargo build` attempt on VM 149, then a
  boot+unlock test.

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
