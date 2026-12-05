# nvdriver-cmp-unlock

Port of [amoghmunikote/cmpunlocker](https://github.com/amoghmunikote/cmpunlocker)'s 64 GB HBM
unlock into the [nvdriver/nvdriver](https://github.com/nvdriver/nvdriver) Rust NVIDIA kernel driver
family (including the [darkmaniac7/nvdriver-ga100-cmp](https://github.com/darkmaniac7/nvdriver-ga100-cmp)
GA100 fork that already boots CMP 170HX GPUs under GSP-RM 580/615).

**Status 2026-12-04:** payload crafter + PLM table + geometry constants are standalone Rust
(`#![no_std]`, no `alloc`, no `unsafe`, 4/4 unit tests pass). The kernel integration SKETCH
(src/loop_sketch.rs) depends on nvdriver-internal traits and documents the one 15-line parameter
addition (`signature_override`) that unblocks the full port in nvdriver's `prepare_gsp_boot_for_abi`.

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

## License

MIT. Upstream `cmpunlocker` is Apache-2.0; nvdriver and its forks are MIT. The ported data
(register addresses, geometry constants, PLM table, payload bytes) is factual; the Rust
implementation here is clean-room.
