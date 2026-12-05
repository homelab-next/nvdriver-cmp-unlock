# BUILD.md — end-to-end driver build + smoke test on VM 149

Target: an Ubuntu VM with a CMP 170HX passthrough (VFIO), kernel headers
installed, Rust toolchain matching `rust-toolchain.toml` (1.100.0).
Lab's VM 149 (on pm204) is the standard test environment.

## 1. Prepare the fork source

```
git clone https://github.com/darkmaniac7/nvdriver-ga100-cmp.git fork
cd fork
git am ../nvdriver-cmp-unlock/patches/*.patch
# Applies: 0001 signature_override (safe, every caller passes None).
#          0002 cmp-unlock call site (DRAFT, opt-in via Cargo feature).
```

## 2. Build with the unlock feature on

```
cargo build --release -p nv-rs-core --features cmp-unlock
```

Expected failure modes on first build and what they mean:

- `borrow of moved value` / `cannot borrow ... as mutable more than once`
  on the publish closure in `boot_tu102_ga100` — the closure captures
  `dma`, `state` and `wpr_buf.backing`. Rust may refuse the current
  shape. Fix: lift the publish to a helper struct that holds the three
  references with explicit lifetimes, or reorder the borrows so the
  closure takes only the fields it needs.
- `nvdriver_cmp_unlock` resolution error — confirm the Cargo.toml line
  points at `https://github.com/homelab-next/nvdriver-cmp-unlock.git`
  and that the clone is reachable (private repo; needs an org SSH key
  or an https token).

## 3. Load the module and verify the unlock

```
sudo insmod nvidia_rs.ko      # path depends on the build layout
dmesg | tail -40              # look for NOTE_CMP_UNLOCK_OK (0xC8A_0000)
nvidia-smi                    # 65536 MiB on an 8GB CMP 170HX = unlock succeeded
```

A `NOTE_CMP_UNLOCK_FAIL` (0xC8A_F000) carries the lower-byte error:
`0x10NN` BooterFailed on PLM N, `0x20NN` Readback mismatch on PLM N,
`0x3000` geometry writeback, `0x4000` publish closure failed.

## 4. Short soak

```
./scripts/soak.sh 2408   # by board serial; 10-min Qwen2.5-7B
```

Confirms the unlocked card holds a model run without Xid or FB errors.
`...3239` is excluded (physical fault, LL-601).

## Rollback

The unlock is in effect until the next GPU power cycle. Rebooting the VM
or unloading the module and loading nvidia_rs.ko built WITHOUT
`--features cmp-unlock` returns the card to its locked 8 GB view on the
next cold boot of the card (its PLMs re-close).
