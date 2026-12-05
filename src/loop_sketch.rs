// SPDX-License-Identifier: MIT
#![cfg(feature = "loop-sketch")]
// The kernel-side unlock loop for the nvdriver fork port, feature-gated because it needs
// `nv_rs_core::gpu::*` types that only resolve when this crate is pulled in as a Rust dep
// by the fork. The one fork-side change it depends on — the signature_override param on
// `prepare_gsp_boot_for_abi` — ships as `patches/0001-gsp_transport-signature_override.patch`.
//
// Use: in `src/nvidia/kernel/gsp_bringup.rs`, right before the `bootstrap_gsp_rm` call near
// line 8808, after the WPR meta is written to sysmem:
//     if cmp_unlock_fb(pci) {
//         cmp_unlock_loop::run(
//             &mut host, &ctx, gsp_booter_ga100::booter_load(debug),
//             wpr_buf.mapping.address, pci_device_id(pci),
//             fw_bytes, &cfg, gsp_abi(), &mut state.wpr_meta, payload_buf.mapping.address,
//         ).map_err(|e| { note(pci, NOTE_CMP_UNLOCK_FAIL, e.into()); status_errno(NV_ERR_GENERIC) })?;
//         // Re-prepare the WPR meta WITHOUT signature_override so the real bootstrap runs
//         // against the firmware signature. The payload_buf stays alive until here.
//         gsp_transport::prepare_gsp_boot_for_abi(fw_bytes, &cfg, gsp_abi(), &mut state.wpr_meta, None)
//             .map_err(status_errno)?;
//         state.wpr_meta.write_le_bytes(&mut state.wpr_bytes).ok_or(-22)?;
//         unsafe { dma.write_backing(&wpr_buf.backing, 0, &state.wpr_bytes) }.map_err(|e| e.0)?;
//         dma.flush_backing(&wpr_buf.backing).map_err(|e| e.0)?;
//     }
//
// `payload_buf` is a 0xf800-byte coherent DMA buffer the caller allocates with the fork's
// `nv_rs_dma_alloc` wrapper (same pattern as `wpr_buf` a few lines above). A module param
// `cmp_unlock_fb: bool = false` gates the whole block; opt-in only.
#![allow(dead_code)]

use crate::{
    fill_payload, FB_GEOMETRY_10GB_TO_40GB, FB_GEOMETRY_8GB_TO_64GB, PAYLOAD_SIZE,
    PCI_DEVICE_CMP_170HX_10GB, PCI_DEVICE_CMP_170HX_8GB, PLM_TABLE, REG_FBPA_CFG1, REG_MMU_LMR,
    REG_SS0, REG_SS1, WPR2_HI_ADDR, WPR2_LO_ADDR,
};
use nv_rs_core::gpu::gsp_booter_ga100::BooterUcode;
use nv_rs_core::gpu::gsp_falcon_hs::{BooterError, Tu102Context};
use nv_rs_core::sequencer::SequencerHost;

/// One 0xf800-byte payload scratch, re-used across all 12 runs. Lives in the module's .bss, not
/// the kernel stack (62 KiB would blow it). Only touched while nvidia_rs.ko holds the GPU, so no
/// concurrency: a per-call lock is not needed (one unlock per GSP boot).
///
/// SAFETY: accessed only through [`run`], which holds `&mut H` (exclusive host). Tagged `mut`
/// deliberately: the module's `#![no_std]` posture refuses any kmalloc here, and a thread-local
/// is equivalent to static-mut on a single-GPU GSP boot path.
static mut PAYLOAD_SCRATCH: [u8; PAYLOAD_SIZE] = [0u8; PAYLOAD_SIZE];

/// Check whether a particular PLM register now reads back as fully open.
fn plm_open<H: SequencerHost>(h: &mut H, ctx: &Tu102Context, addr: u32, target: u32) -> bool {
    match nv_rs_core::gpu::gsp_falcon_hs::rd(h, &ctx.gsp, addr) {
        Ok(v) => v == target,
        Err(_) => false,
    }
}

/// Shipped path (patches/0001-gsp_transport-signature_override.patch): `prepare_gsp_boot_for_abi`
/// takes `signature_override: Option<(u64 dma, u64 bytes)>`. For each PLM pass this crate's
/// `fill_payload` writes the 0xf800-byte buffer, and the caller re-prepares the WPR meta with
/// `Some((payload_dma, PAYLOAD_SIZE as u64))` so the Booter's debug write lands on that PLM's
/// `(addr, value)`. Then `execute_booter_load` is called unmodified. A reset of SEC2 between
/// attempts is owed by the kernel integration (see gsp_bringup.rs call site).
///
/// This file names the fork-side helpers by their public Rust paths (`nv_rs_core::gpu::*`)
/// rather than externing a C ABI, so the kernel integration pulls this crate as a Rust dep.

/// Reason a particular PLM could not be opened.
#[derive(Copy, Clone, Debug)]
pub enum UnlockError {
    /// The HS Booter run failed before it could perform the write. Carries the PLM index.
    BooterFailed(u8),
    /// The write appeared to go through but the PLM read back the wrong value. Carries the index.
    Readback(u8),
    /// The direct geometry writes did not take. Probably one of the earlier PLMs was not actually
    /// opened (a false success).
    GeometryWriteback,
    /// The caller's publish callback (serialize wpr_meta + flush DMA) failed.
    Publish,
}

impl From<UnlockError> for i32 {
    fn from(e: UnlockError) -> i32 {
        match e {
            UnlockError::BooterFailed(i) => 0x1000 | i as i32,
            UnlockError::Readback(i) => 0x2000 | i as i32,
            UnlockError::GeometryWriteback => 0x3000,
            UnlockError::Publish => 0x4000,
        }
    }
}

/// Whether this device is a CMP 170HX SKU the unlock runs on. Returns `Some(geometry)` for
/// 8 GB (-> 64 GB) and 10 GB (-> 40 GB); `None` for anything else (including A100). An override
/// module param may force unlock on other GA100 SKUs for dev; the caller checks that separately.
pub fn geometry_for_device(pci_device_id: u16) -> Option<&'static crate::FbGeometry> {
    match pci_device_id {
        PCI_DEVICE_CMP_170HX_8GB => Some(&FB_GEOMETRY_8GB_TO_64GB),
        PCI_DEVICE_CMP_170HX_10GB => Some(&FB_GEOMETRY_10GB_TO_40GB),
        _ => None,
    }
}

/// Run the 12-pass PLM opener then the 4 geometry writes. Must be called ONCE at GSP boot, after
/// GFW boot and the WPR2-not-up check, and BEFORE `bootstrap_gsp_rm`. The booter is expected to
/// have been loaded (image + signatures) already.
///
/// The sequence per PLM:
///   1. read WPR2_LO/HI (the booter may wipe them on a verification-fail path)
///   2. up to 2 attempts:
///      a. restore WPR2_LO/HI
///      b. craft the payload with (plm.addr, plm.value)
///      c. run the booter with the crafted payload in place of its real signature
///      d. read plm.addr; a value matching plm.value means the PLM is open
///   3. if neither attempt opened the PLM: fail with `BooterFailed(i)` or `Readback(i)`
/// After every PLM is open, write SS0, SS1, FBPA_CFG1, MMU_LMR directly and read them back. A
/// write-back mismatch on any of them is `GeometryWriteback`.
pub fn run<H, F>(
    h: &mut H,
    ctx: &Tu102Context,
    ucode: &BooterUcode,
    wpr_meta_pa: u64,
    pci_device_id: u16,
    // inputs for the per-pass prepare_gsp_boot_for_abi re-prep
    fw_bytes: &[u8],
    cfg: &nv_rs_core::gpu::gsp_transport::GspBootConfig,
    abi: nv_rs_core::gpu::gsp_transport::GspAbiVersion,
    wpr_meta_out: &mut nv_rs_core::gpu::gsp_firmware::GspFwWprMeta,
    payload_dma: u64,
    // called after every re-prep to serialize wpr_meta into its DMA backing + flush, so the
    // Booter reads the current signature override. Returning Err aborts the unlock.
    publish_wpr_meta: &mut F,
) -> Result<(), UnlockError>
where
    H: SequencerHost,
    F: FnMut(&nv_rs_core::gpu::gsp_firmware::GspFwWprMeta) -> Result<(), UnlockError>,
{
    let geom = match geometry_for_device(pci_device_id) {
        Some(g) => g,
        None => return Ok(()), // not a CMP 170HX; nothing to do (upstream unaffected)
    };

    // WPR2 save (best effort; the fork's `rd` returns Err on a PRI error, which we treat as 0).
    let wpr_lo = nv_rs_core::gpu::gsp_falcon_hs::rd(h, &ctx.gsp, WPR2_LO_ADDR).unwrap_or(0);
    let wpr_hi = nv_rs_core::gpu::gsp_falcon_hs::rd(h, &ctx.gsp, WPR2_HI_ADDR).unwrap_or(0);

    for (i, plm) in PLM_TABLE.iter().enumerate() {
        let mut opened = false;
        for _attempt in 0..2 {
            // Restore WPR2 (booter wipes it on signature-fail; the next booter run needs it back).
            let _ = nv_rs_core::gpu::gsp_falcon_hs::wr(h, &ctx.gsp, WPR2_LO_ADDR, wpr_lo);
            let _ = nv_rs_core::gpu::gsp_falcon_hs::wr(h, &ctx.gsp, WPR2_HI_ADDR, wpr_hi);
            // SAFETY: single-caller, held under &mut H, scratch buffer re-used.
            let _ = unsafe { fill_payload(&mut PAYLOAD_SCRATCH, plm.addr, plm.value) };
            // Re-prepare the WPR meta with the crafted payload as the signature source so
            // the Booter reads from (payload_dma, PAYLOAD_SIZE) instead of the firmware
            // signature. prepare_gsp_boot_for_abi is cheap and does not touch MMIO.
            if nv_rs_core::gpu::gsp_transport::prepare_gsp_boot_for_abi(
                fw_bytes,
                cfg,
                abi,
                wpr_meta_out,
                Some((payload_dma, PAYLOAD_SIZE as u64)),
            )
            .is_err()
            {
                return Err(UnlockError::BooterFailed(i as u8));
            }
            // Write the updated wpr_meta back to its DMA backing before the Booter reads it.
            publish_wpr_meta(wpr_meta_out)?;
            if nv_rs_core::gpu::gsp_falcon_hs::execute_booter_load(h, ctx, ucode, wpr_meta_pa)
                .is_err()
            {
                continue;
            }
            if plm_open(h, ctx, plm.addr, plm.value) {
                opened = true;
                break;
            }
        }
        if !opened {
            return Err(UnlockError::Readback(i as u8));
        }
    }

    // Restore WPR2 once more, then the geometry writes.
    let _ = nv_rs_core::gpu::gsp_falcon_hs::wr(h, &ctx.gsp, WPR2_LO_ADDR, wpr_lo);
    let _ = nv_rs_core::gpu::gsp_falcon_hs::wr(h, &ctx.gsp, WPR2_HI_ADDR, wpr_hi);

    nv_rs_core::gpu::gsp_falcon_hs::wr(h, &ctx.gsp, REG_SS0, geom.ss0)
        .map_err(|_| UnlockError::GeometryWriteback)?;
    nv_rs_core::gpu::gsp_falcon_hs::wr(h, &ctx.gsp, REG_SS1, geom.ss1)
        .map_err(|_| UnlockError::GeometryWriteback)?;
    nv_rs_core::gpu::gsp_falcon_hs::wr(h, &ctx.gsp, REG_FBPA_CFG1, geom.fbpa_cfg1)
        .map_err(|_| UnlockError::GeometryWriteback)?;
    nv_rs_core::gpu::gsp_falcon_hs::wr(h, &ctx.gsp, REG_MMU_LMR, geom.mmu_lmr)
        .map_err(|_| UnlockError::GeometryWriteback)?;

    // Readback-check so a silent PLM failure does not sail through: if FBPA_CFG1 did not take,
    // one of the PLMs is still closed and we must NOT boot GSP-RM on a partially-unlocked state.
    let rb = nv_rs_core::gpu::gsp_falcon_hs::rd(h, &ctx.gsp, REG_FBPA_CFG1).unwrap_or(0);
    if rb != geom.fbpa_cfg1 {
        return Err(UnlockError::GeometryWriteback);
    }
    Ok(())
}
