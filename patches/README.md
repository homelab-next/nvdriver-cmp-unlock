# patches/ — against the upstream nvdriver fork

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
