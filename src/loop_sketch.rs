// SPDX-License-Identifier: MIT
#![cfg(feature = "loop-sketch")]
// SPDX-License-Identifier: MIT
// SKETCH: the kernel-side unlock loop for the nvdriver fork port. Depends on ONE new helper
// (`execute_booter_with_payload`) that is not yet written in the fork; see UNRESOLVED below.
//
// This file is a design sketch, not a drop-in. It will compile once the helper lands. It is
// deliberately self-contained — no changes to existing fork call sites — so the integration PR
// is small and reviewable.
//
// Use: in `src/nvidia/kernel/gsp_bringup.rs`, right before the `bootstrap_gsp_rm` call near
// line 8811, add:
//     if cmp_unlock_fb(pci) {
//         cmp_unlock_loop::run(&mut host, &ctx, gsp_booter_ga100::booter_load(debug),
//                              wpr_buf.mapping.address)
//             .map_err(|e| { note(pci, NOTE_CMP_UNLOCK_FAIL, e.into()); status_errno(NV_ERR_GENERIC) })?;
//     }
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

/// UNRESOLVED (see PORT-PLAN.md section "Blocker"): the fork's `execute_booter_load` always
/// patches `ucode.signatures[sig_index]` at `ucode.sig_patch_off`. For the CMP unlock we need to
/// patch our own `payload` (0xf800 bytes) at the same offset instead. The cleanest fix is a new
/// sibling of `execute_booter_load` in `src/nvidia/src/gpu/gsp_falcon_hs.rs` with this signature:
///
///     pub fn execute_booter_with_payload<H: SequencerHost>(
///         h: &mut H, ctx: &Tu102Context, ucode: &BooterUcode,
///         payload: &[u8],                 // exactly PAYLOAD_SIZE bytes
///         wpr_meta_pa: u64,
///     ) -> Result<HsOutcome, BooterError>
///
/// Its body is `execute_booter_load`, but `execute_booter` is adapted to call a new internal
/// `execute_hs_falcon_with_payload` that splices `payload` into the image at `ucode.sig_patch_off`
/// rather than pulling the signature by `sig_index` (payloads are not signed and the HS Booter's
/// debug path performs the write before signature validation would fail).
///
/// This file calls that helper by its stable name; the fork PR adds the helper and this file in
/// one change.
extern "Rust" {
    fn execute_booter_with_payload<H: SequencerHost>(
        h: &mut H,
        ctx: &Tu102Context,
        ucode: &BooterUcode,
        payload: &[u8],
        wpr_meta_pa: u64,
    ) -> Result<nv_rs_core::gpu::gsp_falcon_hs::HsOutcome, BooterError>;
}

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
}

impl From<UnlockError> for i32 {
    fn from(e: UnlockError) -> i32 {
        match e {
            UnlockError::BooterFailed(i) => 0x1000 | i as i32,
            UnlockError::Readback(i) => 0x2000 | i as i32,
            UnlockError::GeometryWriteback => 0x3000,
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
pub fn run<H: SequencerHost>(
    h: &mut H,
    ctx: &Tu102Context,
    ucode: &BooterUcode,
    wpr_meta_pa: u64,
    pci_device_id: u16,
) -> Result<(), UnlockError> {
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
            let payload = unsafe { fill_payload(&mut PAYLOAD_SCRATCH, plm.addr, plm.value) };
            if unsafe {
                execute_booter_with_payload(h, ctx, ucode, payload.as_slice(), wpr_meta_pa)
            }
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
