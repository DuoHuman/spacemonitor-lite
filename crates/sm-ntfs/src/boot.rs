//! NTFS boot sector (first sector of the volume).

use crate::error::ParseError;
use crate::le::{i64_at, slice, u16_at, u64_at, u8_at};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootSector {
    pub bytes_per_sector: u32,
    pub bytes_per_cluster: u32,
    pub total_sectors: u64,
    pub mft_lcn: u64,
    pub mft_mirror_lcn: u64,
    /// Size of one MFT FILE record, usually 1024 (4096 on 4Kn disks).
    pub record_size: u32,
    pub serial: u64,
}

impl BootSector {
    pub fn parse(b: &[u8]) -> Result<Self, ParseError> {
        if slice(b, 3, 8, "boot sector")? != b"NTFS    " {
            return Err(ParseError::BadSignature);
        }
        let bytes_per_sector = u16_at(b, 0x0B, "bytes per sector")? as u32;
        let spc_raw = u8_at(b, 0x0D, "sectors per cluster")?;
        // Values above 0x80 encode 2^(256 - v) (clusters larger than 64 KB).
        let sectors_per_cluster: u32 = if spc_raw > 0x80 { 1u32 << (256 - spc_raw as u32) } else { spc_raw as u32 };
        if !bytes_per_sector.is_power_of_two() || bytes_per_sector < 256 || sectors_per_cluster == 0 {
            return Err(ParseError::Unsupported("boot sector geometry"));
        }
        let bytes_per_cluster = bytes_per_sector * sectors_per_cluster;
        let rec_raw = u8_at(b, 0x40, "clusters per record")? as i8;
        // Negative: record size is 2^(-v) bytes; positive: number of clusters.
        let record_size = if rec_raw < 0 { 1u32 << (-(rec_raw as i32)) } else { rec_raw as u32 * bytes_per_cluster };
        if !(256..=65536).contains(&record_size) {
            return Err(ParseError::Unsupported("MFT record size"));
        }
        Ok(Self {
            bytes_per_sector,
            bytes_per_cluster,
            total_sectors: u64_at(b, 0x28, "total sectors")?,
            mft_lcn: u64_at(b, 0x30, "MFT LCN")?,
            mft_mirror_lcn: u64_at(b, 0x38, "MFT mirror LCN")?,
            record_size,
            serial: i64_at(b, 0x48, "serial")? as u64,
        })
    }

    pub fn volume_bytes(&self) -> u64 {
        self.total_sectors * self.bytes_per_sector as u64
    }

    pub fn mft_offset(&self) -> u64 {
        self.mft_lcn * self.bytes_per_cluster as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sector(spc: u8, rec: u8) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        b[0x0D] = spc;
        b[0x28..0x30].copy_from_slice(&1_000_000u64.to_le_bytes());
        b[0x30..0x38].copy_from_slice(&786_432u64.to_le_bytes());
        b[0x38..0x40].copy_from_slice(&2u64.to_le_bytes());
        b[0x40] = rec;
        b[0x48..0x50].copy_from_slice(&0xDEAD_BEEFu64.to_le_bytes());
        b
    }

    #[test]
    fn typical_4k_clusters_1k_records() {
        let bs = BootSector::parse(&sector(8, 0xF6)).unwrap();
        assert_eq!(bs.bytes_per_cluster, 4096);
        assert_eq!(bs.record_size, 1024, "0xF6 = -10 => 2^10");
        assert_eq!(bs.mft_offset(), 786_432 * 4096);
        assert_eq!(bs.volume_bytes(), 512_000_000);
        assert_eq!(bs.serial, 0xDEAD_BEEF);
    }

    #[test]
    fn large_cluster_encoding() {
        // 0xF8 => 2^(256-248) = 256 sectors per cluster = 128 KB clusters.
        let bs = BootSector::parse(&sector(0xF8, 0xF6)).unwrap();
        assert_eq!(bs.bytes_per_cluster, 128 * 1024);
    }

    #[test]
    fn positive_record_size_is_clusters() {
        let bs = BootSector::parse(&sector(2, 1)).unwrap();
        assert_eq!(bs.record_size, 1024);
    }

    #[test]
    fn rejects_non_ntfs() {
        let mut b = sector(8, 0xF6);
        b[3..11].copy_from_slice(b"EXFAT   ");
        assert_eq!(BootSector::parse(&b), Err(ParseError::BadSignature));
        assert!(matches!(BootSector::parse(&b[..8]), Err(ParseError::Truncated { .. })));
    }
}
