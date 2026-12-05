// SPDX-License-Identifier: MIT
// Prep: CMP 170HX HBM unlock payload crafter + PLM table for nvdriver fork.
// Pure Rust, #![no_std], no allocation, no unsafe. Testable in isolation.
// Ported from amoghmunikote/cmpunlocker SHA 2c7e2ecd (driver/patches/sec2-postbl-plm-ss-cfg.patch,
// common/constants.yaml). See hnx-deploy/plans/nvdriver-vm/sec2-unlock-port-plan.md.
//
// The payload is uploaded as the SEC2 HS Booter "signature" memdesc (0xf800 bytes). On CMP 170HX
// (PCI device 0x20c2 or 0x2082), the HS Booter's debug path reads the magic 0xc0deca7e tokens at
// specific DMEM offsets and performs the (write_addr, write_value) pair before verifying the
// signature. The driver runs the booter 12 times, once per Privilege Level Mask register, then
// writes the memory-geometry registers directly through the now-open PLMs.
//
// This file only provides the pure-data layer. The kernel-integration (hooking into
// gsp_falcon_hs::bootstrap_gsp_rm, direct register writes via `host`) is NOT in this file; see
// run_cmp_unlock() in a separate module.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]


/// SEC2 debug payload size uploaded as the "signature" memdesc.
pub const PAYLOAD_SIZE: usize = 0xf800;

/// Every 32-bit word is pre-filled with this before the specific offsets are stamped.
const FILL_DWORD: u32 = 0x000004a7;

/// Magic token the HS Booter's debug path looks for in a few fixed slots. "codeca7e" after a
/// bit-rotation joke; the booter treats a word of this value as an "execute debug op" marker.
const MAGIC: u32 = 0xc0deca7e;

/// PCI device IDs of the two CMP 170HX SKUs this unlock targets.
pub const PCI_DEVICE_CMP_170HX_8GB: u16 = 0x20c2;
pub const PCI_DEVICE_CMP_170HX_10GB: u16 = 0x2082;

/// One Privilege Level Mask register to be opened at boot. Opened in the order here.
#[derive(Copy, Clone, Debug)]
pub struct PlmEntry {
    pub addr: u32,
    pub value: u32,
    pub name: &'static str,
}

/// The 12 PLMs cmpunlocker opens before writing the memory-geometry registers. Order matches the
/// upstream patch's own table (plmTable[]) so a divergence shows up in a diff.
pub const PLM_TABLE: [PlmEntry; 12] = [
    PlmEntry {
        addr: 0x001fa7cc,
        value: 0xfffff0ff,
        name: "WPR_CFG",
    },
    PlmEntry {
        addr: 0x009a0148,
        value: 0xffffffff,
        name: "FBPA",
    },
    PlmEntry {
        addr: 0x001fa7c4,
        value: 0xffffffff,
        name: "WPR",
    },
    PlmEntry {
        addr: 0x00823804,
        value: 0xffffffff,
        name: "FEAT",
    },
    PlmEntry {
        addr: 0x00088ff4,
        value: 0xffffffff,
        name: "XVE",
    },
    PlmEntry {
        addr: 0x00088ab4,
        value: 0xffffffff,
        name: "XVE_B",
    },
    PlmEntry {
        addr: 0x00088ff8,
        value: 0xffffffff,
        name: "XVE_C",
    },
    PlmEntry {
        addr: 0x00823b00,
        value: 0xffffffff,
        name: "FEAT2",
    },
    PlmEntry {
        addr: 0x008200fc,
        value: 0xffffffff,
        name: "OPT_PLM",
    },
    PlmEntry {
        addr: 0x008200d8,
        value: 0xffffffff,
        name: "RECONFIG_PLM",
    },
    PlmEntry {
        addr: 0x0000c840,
        value: 0xffffffff,
        name: "PJTAG_PLM",
    },
    PlmEntry {
        addr: 0x0000c848,
        value: 0xffffffff,
        name: "PJTAG_SEC_PLM",
    },
];

/// WPR2 LO/HI register addresses - saved before each booter run and restored before the next,
/// because the booter clears them on a failed verification path.
pub const WPR2_LO_ADDR: u32 = 0x001fa824;
pub const WPR2_HI_ADDR: u32 = 0x001fa828;

/// SM speed-select / FBPA memory-geometry writes done AFTER all PLMs open. Per cmpunlocker
/// common/constants.yaml.
pub struct FbGeometry {
    pub ss0: u32,       // 0x0082381c
    pub ss1: u32,       // 0x00823820
    pub fbpa_cfg1: u32, // 0x009a0204
    pub mmu_lmr: u32,   // 0x00100ce0
}
pub const FB_GEOMETRY_8GB_TO_64GB: FbGeometry = FbGeometry {
    ss0: 0x88888888,
    ss1: 0x00000008,
    fbpa_cfg1: 0x02779000,
    mmu_lmr: 0x0000020B,
};
pub const FB_GEOMETRY_10GB_TO_40GB: FbGeometry = FbGeometry {
    ss0: 0x88888888,
    ss1: 0x00000008,
    fbpa_cfg1: 0x02669000,
    mmu_lmr: 0x0000028A,
};
pub const REG_SS0: u32 = 0x0082381c;
pub const REG_SS1: u32 = 0x00823820;
pub const REG_FBPA_CFG1: u32 = 0x009a0204;
pub const REG_MMU_LMR: u32 = 0x00100ce0;

#[inline(always)]
fn put32(buf: &mut [u8], off: usize, val: u32) {
    let bytes = val.to_le_bytes();
    buf[off..off + 4].copy_from_slice(&bytes);
}

/// Build one SEC2 debug-write payload. `buf` must be exactly `PAYLOAD_SIZE` bytes. Returns the
/// same buffer for ergonomics.
///
/// This fills the entire buffer with FILL_DWORD, then stamps the specific offsets the HS Booter's
/// debug path reads. The write it performs is: *(u32 *)write_addr = write_value, before validating
/// the (invalid) signature and bailing out. Running the booter again with different (addr,value)
/// opens the next PLM; see PLM_TABLE above.
pub fn fill_payload(
    buf: &mut [u8; PAYLOAD_SIZE],
    write_addr: u32,
    write_value: u32,
) -> &mut [u8; PAYLOAD_SIZE] {
    // Pre-fill every DWORD with FILL_DWORD (0x000004a7). The HS Booter rejects any word it does
    // not know; this value is a benign noise pattern the debug path ignores.
    let mut i = 0;
    while i + 4 <= PAYLOAD_SIZE {
        put32(buf, i, FILL_DWORD);
        i += 4;
    }
    // Fixed slots the booter's debug handler reads. These are reverse-engineered from stock
    // GA100 Booter ucode; do NOT change without re-reading the handler.
    put32(buf, 0x1100, 0x00000007);
    put32(buf, 0x5b40, MAGIC);
    put32(buf, 0xf754, write_value);
    put32(buf, 0xf758, MAGIC);
    put32(buf, 0xf75c, 0x00000cbd);
    put32(buf, 0xf76c, write_addr);
    put32(buf, 0xf774, 0x00001fbd);
    put32(buf, 0xf780, 0x00000000);
    put32(buf, 0xf788, 0x000010aa);
    put32(buf, 0xf78c, 0x0000815a);
    put32(buf, 0xf790, 0x00008e18);
    put32(buf, 0xf794, MAGIC);
    put32(buf, 0xf798, 0x0000815a);
    put32(buf, 0xf79c, 0x00000000);
    put32(buf, 0xf7a0, MAGIC);
    put32(buf, 0xf7a4, 0x00001fbd);
    put32(buf, 0xf7b0, 0x0000ffbc);
    put32(buf, 0xf7b8, 0x0000582d);
    put32(buf, 0xf7c4, MAGIC);
    put32(buf, 0xf7c8, 0x00000cbd);
    put32(buf, 0xf7d8, 0x00000003);
    put32(buf, 0xf7e0, 0x00001fbd);
    put32(buf, 0xf7f4, 0x00000ccb);
    put32(buf, 0xf7f8, 0x00007f2f);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plm_table_matches_upstream_order_and_values() {
        // Spot-check the first and last entries. Any divergence here is a port defect, since the
        // table must match cmpunlocker's exact order so a future rebase against upstream reads
        // clean.
        assert_eq!(PLM_TABLE[0].addr, 0x001fa7cc);
        assert_eq!(PLM_TABLE[0].value, 0xfffff0ff);
        assert_eq!(PLM_TABLE[0].name, "WPR_CFG");
        assert_eq!(PLM_TABLE[11].addr, 0x0000c848);
        assert_eq!(PLM_TABLE[11].value, 0xffffffff);
        assert_eq!(PLM_TABLE[11].name, "PJTAG_SEC_PLM");
        for (i, e) in PLM_TABLE.iter().enumerate() {
            if i == 0 {
                continue;
            }
            assert_eq!(e.value, 0xffffffff, "{} must open with 0xffffffff", e.name);
        }
    }

    #[test]
    fn fill_payload_writes_target_pair() {
        let mut buf = [0u8; PAYLOAD_SIZE];
        fill_payload(&mut buf, 0x001fa7cc, 0xfffff0ff);
        // write_value at 0xf754, write_addr at 0xf76c, both little-endian.
        assert_eq!(
            u32::from_le_bytes([buf[0xf754], buf[0xf755], buf[0xf756], buf[0xf757]]),
            0xfffff0ff
        );
        assert_eq!(
            u32::from_le_bytes([buf[0xf76c], buf[0xf76d], buf[0xf76e], buf[0xf76f]]),
            0x001fa7cc
        );
        // Magic token at the fixed slots.
        assert_eq!(
            u32::from_le_bytes([buf[0xf758], buf[0xf759], buf[0xf75a], buf[0xf75b]]),
            MAGIC
        );
        assert_eq!(
            u32::from_le_bytes([buf[0x5b40], buf[0x5b41], buf[0x5b42], buf[0x5b43]]),
            MAGIC
        );
        // Noise fill present where no stamp was placed (0x100 is not in the fixed slots).
        assert_eq!(
            u32::from_le_bytes([buf[0x100], buf[0x101], buf[0x102], buf[0x103]]),
            FILL_DWORD
        );
    }

    #[test]
    fn fill_payload_overwrites_prior_contents() {
        let mut buf = [0xbau8; PAYLOAD_SIZE];
        fill_payload(&mut buf, 0, 0);
        // Noise bytes must be gone: every DWORD in the fill is FILL_DWORD.
        assert_ne!(buf[0x7c00], 0xba);
    }

    #[test]
    fn geometry_constants_match_upstream() {
        assert_eq!(FB_GEOMETRY_8GB_TO_64GB.fbpa_cfg1, 0x02779000);
        assert_eq!(FB_GEOMETRY_8GB_TO_64GB.mmu_lmr, 0x0000020B);
        assert_eq!(FB_GEOMETRY_10GB_TO_40GB.fbpa_cfg1, 0x02669000);
        assert_eq!(FB_GEOMETRY_10GB_TO_40GB.mmu_lmr, 0x0000028A);
    }
}


/// Returns the geometry for a CMP 170HX SKU, or `None` for any other GPU.
///
/// Callers use this as the SKU gate: `None` means "do not run the unlock". The unlock must
/// NOT be attempted on any non-CMP-170HX device — a wrong write to FBPA_CFG1 can brick the
/// card.
pub fn geometry_for_device(pci_device_id: u16) -> Option<&'static FbGeometry> {
    match pci_device_id {
        PCI_DEVICE_CMP_170HX_8GB => Some(&FB_GEOMETRY_8GB_TO_64GB),
        PCI_DEVICE_CMP_170HX_10GB => Some(&FB_GEOMETRY_10GB_TO_40GB),
        _ => None,
    }
}

/// Error from a full unlock attempt — carries which pass/write failed. The lower bits are
/// chosen so a single i32 can be reported through the fork's `note()` channel.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnlockError {
    /// The HS Booter run failed on PLM index `u8` (0..12).
    BooterFailed(u8),
    /// The Booter wrote but the PLM read back the wrong value on PLM index `u8`.
    Readback(u8),
    /// Direct FBPA_CFG1/SS0/SS1/MMU_LMR writeback did not take -- one earlier PLM was still
    /// closed and the geometry write was silently refused.
    GeometryWriteback,
    /// The caller's publish callback (serialise WPR meta + flush DMA) failed between
    /// passes. The Booter would have read stale meta, so the loop aborts.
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

#[cfg(test)]
mod tests_geom {
    use super::*;
    #[test]
    fn geom_gate_matches_only_cmp_170hx() {
        assert!(geometry_for_device(PCI_DEVICE_CMP_170HX_8GB).is_some());
        assert!(geometry_for_device(PCI_DEVICE_CMP_170HX_10GB).is_some());
        assert!(geometry_for_device(0x2080).is_none()); // A100 PCIe
        assert!(geometry_for_device(0x2231).is_none()); // A100 SXM4
    }
    #[test]
    fn unlock_error_carries_index_in_low_bits() {
        assert_eq!(i32::from(UnlockError::BooterFailed(3)), 0x1003);
        assert_eq!(i32::from(UnlockError::Readback(11)), 0x200B);
        assert_eq!(i32::from(UnlockError::GeometryWriteback), 0x3000);
        assert_eq!(i32::from(UnlockError::Publish), 0x4000);
    }
}
