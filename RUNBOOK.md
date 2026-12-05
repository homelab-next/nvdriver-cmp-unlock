# RUNBOOK — CMP 170HX unlock + NVIDIA 580 handoff

**This is the source of truth.** The homelab-infra register carries a stub at
RB-092 (`dev/runbooks.yml`) that points here; keep the two in sync and prefer
this file when they disagree, because this repo is where the code lives and the
behavior is set.

**Validated end to end:** 2026-12-05 on VM 149. One CMP 170HX card (serial
1322421042408) runs at 64 GiB CUDA, 3849 tok/s pp8192 / 126 tok/s tg1024,
60 s sustained at 250 W / peak 73 °C, zero Xids.

---

## What this does

Takes every CMP 170HX card passed through to an inference VM from its stock
8 GiB lock to the real 64 GiB, then hands the cards off to **NVIDIA 580
proprietary** so CUDA workloads see full VRAM.

Two kernel drivers are used, in sequence, on each boot:

1. **`nvidia_rs` (this fork)** — runs the SEC2 Booter unlock (patches 0001–0008
   in `patches/`). Writes `FBPA_CFG1=0x02779000` and `LMR=0x020B` through the
   opened FBPA PLM. No CUDA. **Unlock bootstrap only.**
2. **NVIDIA 580 proprietary (`nvidia`, `nvidia-uvm`, `nvidia-modeset`, …)** —
   attaches to the already-unlocked card, boots its own GSP, serves CUDA. **580
   is the minimum** — 570 does not support CMP SKUs (`RmInitAdapter failed
   0x61:0x56:1770`).

## Prerequisites

- Inference VM with CMP 170HX cards passed through via vfio-pci.
- `nvidia_rs.ko` from this repo's fork, built against the VM's kernel, in
  `/lib/modules/$(uname -r)/kernel/drivers/misc/`.
- NVIDIA 580 modules (`nvidia.ko`, `nvidia-uvm.ko`, `nvidia-modeset.ko`,
  `nvidia-peermem.ko`, `nvidia-drm.ko`) in the same path, built from NVIDIA
  580+ `kernel-open` against the VM's kernel.
- `libnvidia-ml.so.580.*` + `libcuda.so.580.*` in `/usr/lib/x86_64-linux-gnu/`
  with the usual `.so.1` symlinks, and `nvidia-smi` in `/usr/bin/`.
- Root (`sudo -n`) in the VM.
- For the recovery ladder (rung 2), a scoped ssh key from the VM to the
  pm204-equivalent host with sudoers pinned to the exact `remove`/`rescan`
  commands — no general sudo grant.
- For rung 4, BMC credentials (default: `vault_bmc_88_admin_password` in
  `ansible/secrets/users.yml` on homelab-infra) and the `pm204-power` helper
  at `~/hnx-deploy/bin/pm204-power`.

## The 8 steps

Each step has a verify. Do not skip a verify.

### 1. Unload any auto-loaded NVIDIA modules

```
sudo -n modprobe -r nvidia_drm nvidia_modeset nvidia_uvm nvidia_peermem nvidia
```

**Verify:** `lsmod | grep -E 'nvidia_(drm|modeset|uvm|peermem)$|^nvidia '`
returns nothing.

### 2. Insmod `nvidia_rs` targeting every CMP card BDF

```
sudo -n insmod /lib/modules/$(uname -r)/kernel/drivers/misc/nvidia_rs.ko \
    pci_target="0000:01:00.0,0000:02:00.0,..." \
    bringup=9 runtime_engines=1 gsp_abi=580 \
    ga100_bar1_p2p=1 gsp_vmm_ipc=1 uvm_pt_vidmem=1 force_p2p=0x11 \
    unpriv_profiling=0 \
    NVreg_RegistryDwords="RmForceEnableGen2=1;RMPcieLinkSpeed=0x5"
```

`runtime_engines=1` is **required** — the unlock loop runs in bringup, which
only fires on open of `/dev/nvidia-rs-rmapi-gpuN`, which only exists when
runtime engines are enabled.

**Verify:** `ls /dev/nvidia-rs-rmapi-gpu*` lists one node per CMP card
targeted; `lsmod | grep nvidia_rs` shows the module loaded.

### 3. Trigger the in-driver unlock on every slot

For each `i` in `0..N-1` where `N` is the count of targeted cards:

```
sudo -n python3 -c "import os; os.close(os.open('/dev/nvidia-rs-rmapi-gpu${i}', os.O_RDWR))"
```

Wait up to 30 s per card for the bringup chain (SEC2 Booter exploit + 12 PLM
passes) to complete.

**Verify:** `sudo -n dmesg | grep '0c8a0000 00000001'` has one line **per card**
(`NOTE_CMP_UNLOCK_OK` = 1 fires at the end of the loop iff the readback of
`FBPA_CFG1` after the 12 passes confirms the target value).

### 4. (Optional) Confirm the raw registers

While the cards are still owned by `nvidia_rs`, BAR0 is not mmappable from
userspace. Direct register verification is deferred to step 7's `nvidia-smi`
read — if a card reports 65536 MiB in step 7, the registers were right.

### 5. Unbind every card from `nvidia_rs` — do **NOT** `rmmod`

```
for bdf in 0000:01:00.0 0000:02:00.0 ...; do
    echo $bdf | sudo -n tee /sys/bus/pci/drivers/nvidia_rs/unbind >/dev/null
done
```

**Do not run `rmmod nvidia_rs` here.** `runtime_engines=1` keeps per-GPU
kthreads (`nvidia_rs_rt0/rt1`, `irq/*-nvidia_rs`, `kworker/R-nvidia_rs_*`) alive
as long as the module is loaded, so `rmmod` returns "Module is in use." Every
force-attempt path (writing WPR scratch registers manually, writing PLM
registers manually, etc.) corrupts WPR state so NVIDIA 580's GSP boot then
fails with `_kgspBootGspRm: unexpected WPR2 already up` or
`s_executeBooterUcode_TU102: Booter failed`. The only known recovery once
that happens is a VM reboot.

The module stays loaded; it just owns no cards. That is correct.

**Verify:** `readlink /sys/bus/pci/devices/<bdf>/driver` is empty for every
BDF; `lsmod | grep nvidia_rs` still shows the module loaded (expected).

### 6. Restore `PCI_COMMAND` bus master

Unbinding from `nvidia_rs` leaves `PCI_COMMAND` at `0x0002` (MEM only — BUS
MASTER and IO disabled). NVIDIA 580's `osInitNvMapping` requires bus master
on and does not re-enable it on attach:

```
for bdf in 0000:01:00.0 0000:02:00.0 ...; do
    sudo -n setpci -s $bdf COMMAND=0x0007
done
```

**Verify:** `sudo -n lspci -s <bdf> -xxx | head -2` shows `07 00` at byte
offsets 04–05 for every BDF.

### 7. Load NVIDIA 580

```
sudo -n modprobe nvidia NVreg_RegistryDwords="RmForceEnableGen2=1;RMPcieLinkSpeed=0x5"
```

**Verify:** `lsmod | grep '^nvidia '` shows the module loaded;
`sudo -n dmesg | tail -5 | grep 'loading NVIDIA UNIX Open Kernel Module'`
shows version 580.x.x (not 570, not 575 — 570 does not support CMP).

### 8. Verify every card reports 65536 MiB with the correct serial

```
sudo -n nvidia-smi --query-gpu=index,memory.total,memory.free,serial --format=csv,noheader
```

**Verify:** every CMP card shows `65536 MiB`; no
`NVRM: RmInitAdapter failed` lines in the last 50 lines of dmesg.

### Quick CUDA sanity (recommended)

```
python3 -c "
import ctypes
cuda = ctypes.CDLL('libcuda.so.1')
cuda.cuInit(0)
dev = ctypes.c_int(); cuda.cuDeviceGet(ctypes.byref(dev), 0)
ctx = ctypes.c_void_p(); cuda.cuCtxCreate_v2(ctypes.byref(ctx), 0, dev)
cuda.cuMemGetInfo_v2.argtypes = [ctypes.POINTER(ctypes.c_size_t), ctypes.POINTER(ctypes.c_size_t)]
f = ctypes.c_size_t(); t = ctypes.c_size_t()
cuda.cuMemGetInfo_v2(ctypes.byref(f), ctypes.byref(t))
print(f'total={t.value/1024**3:.2f} GiB free={f.value/1024**3:.2f} GiB')
"
```

Expect `total=63.37 GiB free=63.08 GiB` on an unlocked CMP 170HX (3 GiB is
reserved for GSP firmware + driver state).

---

## When a card fails step 8 — the recovery ladder

**An 8-GiB fallback is not acceptable** (operator directive 2026-12-05 — 8-GiB
cards are useless for the fleet's models). On partial failure, walk the ladder
below for the failed BDF. Stop the moment the card reports 65536 MiB. Pass
through to the next rung only after the current one does not recover.

### Rung 1 — in-VM retry

Only reload nvdriver for the failed BDF, redo the handoff:

```
sudo -n modprobe -r nvidia_drm nvidia_modeset nvidia_uvm nvidia_peermem nvidia
for bdf in <failed BDFs>; do
    echo $bdf | sudo -n tee /sys/bus/pci/drivers/nvidia_rs/unbind >/dev/null
done
sudo -n rmmod nvidia_rs    # safe here — the ladder is invoked after a clean cycle
# re-run the full procedure starting at step 2, pci_target = failed BDFs only
```

**Catches:** transient Falcon-reset timing (symptom LL-650 saw today on card
serial 1322421043239 — `kflcnReset_HAL Call timed out` on first attempt).

### Rung 2 — host PCIe re-enumerate (no VM reboot)

From the inference VM, ssh to the host (`pm204` in the current deployment) via
a scoped ssh key with sudoers pinned to these commands:

```
# on pm204, for the host BDF corresponding to the failed guest BDF
# (guest 0000:02:00.0 → host 0000:81:00.0 for pm204's current slot map)
sudo echo 1 > /sys/bus/pci/devices/0000:81:00.0/remove
sudo echo 1 > /sys/bus/pci/rescan
# re-bind to vfio-pci (udev rule or driver_override)
# re-attach to the VM via qm monitor <vmid> device_add OR qm set
```

Then back in the VM, re-run the full procedure for just that BDF.

**Catches:** VM-side `type 7f class 0xffffff` (config space unresponsive — the
second symptom LL-650 saw today).

### Rung 3 — VM reboot

```
sudo -n systemd-run --no-block /sbin/reboot
```

The automation unit re-runs on the next boot; the ladder picks up where it
left off if the card is still not back.

**Catches:** VM-side VFIO state wedged below rung 2's reach.

### Rung 4 — pm204 host cold cycle via BMC

```
~/hnx-deploy/bin/pm204-power cycle
```

BMC at `192.168.20.88`; credentials from `vault_bmc_88_admin_password` in
homelab-infra's `ansible/secrets/users.yml`. Host comes back, VM auto-starts,
automation unit re-runs.

**Catches:** host-side PCIe root-complex state that only a cold boot clears.

### Rung 5 — operator ntfy + Claude-agent dispatch

Executed in parallel:

- ntfy to the `homelab-alerts` topic with: failed BDF, card serial, every
  rung attempted, dmesg excerpt, nvidia-smi output. The body names the
  physical action the operator should try: re-seat card in slot X, swap
  riser/cable, or move the card to a different slot for A/B isolation.
- Write a dispatch note into `/opt/hermes/vault/proposed/` with
  `type: incident-dispatch`, `requesting_agent: pm204-gpu-recovery`, the
  failed BDF and serial, and every ladder observation. A new Claude session
  reads this and continues software-reachable diagnosis (register recovery,
  secondary-bus reset experiments) without a human in the loop.

The operator is only woken here, after rungs 1–4 are exhausted.

---

## Gotchas

- **Do not `rmmod nvidia_rs` between step 5 and step 7** (see step 5). The
  module stays loaded but unbound; that is the correct state.
- **Do not skip `setpci COMMAND=0x0007`** (step 6). The unbind clears bus
  master; NVIDIA 580 will not attach the card without it and the error
  (`osInitNvMapping: Cannot attach gpu`) is misleading.
- **Unlock does not persist across a host-level PCIe cycle** (`qm stop` + host
  PCI rescan). The PLM bits reset on the card's next power-up. This procedure
  must run every VM boot.
- **NVIDIA 570 does not support CMP 170HX.** `RmInitAdapter failed
  0x61:0x56:1770`. Build modules from NVIDIA 580 or newer `kernel-open`.
- **Card serial 1322421043239** (BDF `0000:01:00.0` on pm204 host, note: BDF
  mapping clarified 2026-12-05 — was mis-recorded earlier) is a known-marginal
  card whose PCIe signal integrity on its current slot cannot tolerate NVIDIA
  GSP offload's DMA mailbox churn during the first `cuInit()` burst. Fix landed
  live on pm204 same day: `/etc/modprobe.d/nvd-nogsp.conf` with
  `options nvidia NVreg_EnableGpuFirmware=0`. HNX-patched driver's SEC2 Booter
  unlock still runs inline (GSP-independent) → card keeps full 64 GiB VRAM.
  See LL-650 (updated corrective_action) and LL-651 (new entry) in
  homelab-infra/dev/lessons.yml.

  If this card is used on another host or slot and starts falling off during
  CUDA init with `RmInitAdapter failed 0x22:0x56:*` (no Xid, no AER): install
  the modprobe conf above on that host. If the card has already fallen off
  (lspci shows `type 7f`, BAR0 reads 0xFFFFFFFF), remove+rescan WILL NOT
  recover it; only a BMC cold cycle (hard-off → on) brings it back onto the
  PCIe bus.

## Reference material

- Code: `patches/0001-*.patch` through `patches/0008-*.patch` apply in order
  against an `nvdriver` fork. Patch 0007 is the critical fix
  (SEC2 Booter MBOX0=0x31 is a step counter, not a failure).
- Design: `PORT-PLAN.md`.
- Field notes from today: homelab-infra `dev/lessons.yml` LL-647, LL-648,
  LL-649, LL-650; `dev/runbooks.yml` RB-092 (the stub pointing here);
  `hosts/pm204/README.md` 2026-12-05 block.
- Automation proposal:
  `/opt/hermes/vault/proposed/2026-12-05-claude-pm204-cmp-unlock-automation.md`
  (filed, not yet approved as of 2026-12-05).
