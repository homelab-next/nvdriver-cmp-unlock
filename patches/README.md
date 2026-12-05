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

## 0002-gsp_bringup-cmp-unlock-call-site.patch (DRAFT)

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

**NOT YET BUILD-TESTED.** The publish closure may need lifetime
adjustments the borrow checker will flag — plan one round of fixes after
the first `cargo build` attempt, then a boot+unlock test on VM 149.
