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
# -> build the kernel module as usual (`make modules`), load with cmp_unlock_fb=1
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
