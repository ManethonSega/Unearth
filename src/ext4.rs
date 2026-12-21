//! Filesystem-aware recovery for ext2/ext3/ext4 volumes.
//!
//! ext is the trickiest filesystem to undelete. When a file is removed, ext4
//! clears the inode's link count, stamps a deletion time, and frees it; the
//! directory entry is unlinked by folding its space into the previous entry.
//! The bytes of the removed directory entry — its **name and inode number** —
//! usually remain in the directory block's *slack space*, and the inode (with
//! its **extent tree** or block pointers) often survives until reused.
//!
//! This backend therefore walks the live directory tree, scans the slack inside
//! each directory block for stale entries (the classic `extundelete` /
//! `ext3grep` technique), and for any whose inode is now deleted but still has a
//! readable block map, extracts candidate bytes with the original name and path.
//!
//! ## Journal (jbd2) recovery
//!
//! ext4 usually *zeroes* the inode's extent tree on deletion, leaving the live
//! inode present but unusable. The filesystem journal (inode 8) often still
//! holds an **older copy of that inode-table block** from before the delete,
//! with the extents intact. This backend scans the jbd2 journal, collects the
//! journaled copies of inode-table blocks, and when a deleted file's live inode
//! has no usable block map it uses a journaled inode from the same generation.
//! A checksummed directory leaf in a committed transaction can supply a name
//! erased from the live directory, when that transaction also retains the
//! matching allocated inode identity.
//!
//! ## What this cannot do
//!
//! If neither the live inode nor any journaled copy has an intact block map (the
//! journal wrapped around, or the inode was reused), the contents cannot be
//! found from metadata alone — fall back to `scan` (carving).
//! An ext4 extent map can still refer to overwritten free blocks. The digest of
//! the extracted bytes identifies the candidate and cannot verify the original.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::hash::HashingWriter;
use crate::recover::{RecoverOptions, RecoverStats};
use crate::source::Source;

mod journal_names;

const SUPERBLOCK_OFFSET: u64 = 1024;
const EXT_MAGIC: u16 = 0xEF53;
const INCOMPAT_FILETYPE: u32 = 0x0002;
const INCOMPAT_64BIT: u32 = 0x0080;
const INCOMPAT_CSUM_SEED: u32 = 0x2000;
const RO_COMPAT_BIGALLOC: u32 = 0x0200;
const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;
const BG_BLOCK_UNINIT: u16 = 0x0002;

// Feature-flag masks used to tell ext2 / ext3 / ext4 apart, mirroring how
// libblkid (util-linux) classifies a volume.
/// `s_feature_compat` bit: an ext3+ journal is present (`HAS_JOURNAL`).
const COMPAT_HAS_JOURNAL: u32 = 0x0004;
/// `s_feature_incompat` bits understood by plain ext2: `FILETYPE` | `META_BG`.
const EXT2_INCOMPAT_SUPP: u32 = INCOMPAT_FILETYPE | 0x0010;
/// ext3 additionally understands the journal `RECOVER` incompat bit.
const EXT3_INCOMPAT_SUPP: u32 = EXT2_INCOMPAT_SUPP | 0x0004;
/// `s_feature_ro_compat` bits that do not by themselves imply ext4 (the same set
/// libblkid treats as supported for ext2/ext3): `SPARSE_SUPER` | `LARGE_FILE` |
/// `HUGE_FILE` | `BTREE_DIR` | `GDT_CSUM` | `DIR_NLINK` | `EXTRA_ISIZE` |
/// `METADATA_CSUM`.
const EXT2_RO_COMPAT_SUPP: u32 =
    0x0001 | 0x0002 | 0x0008 | 0x0004 | 0x0010 | 0x0020 | 0x0040 | 0x0400;
const FLAG_EXTENTS: u32 = 0x0008_0000;
const EXTENT_MAGIC: u16 = 0xF30A;
const MODE_FMT: u16 = 0xF000;
const MODE_DIR: u16 = 0x4000;
const MODE_REG: u16 = 0x8000;
const ROOT_INODE: u32 = 2;
const DEFAULT_JOURNAL_INODE: u32 = 8;
const MAX_DIR_DEPTH: usize = 64;
const MAX_EXTENT_DEPTH: usize = 6;

// jbd2 journal constants (all on-disk journal fields are big-endian).
const JBD2_MAGIC: u32 = 0xC03B_3998;
const JBD2_DESCRIPTOR_BLOCK: u32 = 1;
const JBD2_FLAG_SAME_UUID: u32 = 0x02;
const JBD2_FLAG_LAST_TAG: u32 = 0x08;
const JBD2_INCOMPAT_64BIT: u32 = 0x02;
const JBD2_INCOMPAT_CSUM_V3: u32 = 0x10;
/// Cap on journal blocks scanned, to bound work on a corrupt journal.
const MAX_JOURNAL_BLOCKS: u64 = 1 << 21;

/// A parsed ext2/3/4 volume.
pub struct Volume {
    /// Byte offset of the volume within the source.
    pub offset: u64,
    block_size: u64,
    inode_size: u64,
    inodes_per_group: u32,
    filetype_dirents: bool,
    directory_checksum_seed: Option<u32>,
    total_blocks: u64,
    /// Inode number of the journal (`s_journal_inum`, usually 8).
    journal_inum: u32,
    /// Block number of each group's inode table.
    inode_tables: Vec<u64>,
    /// Block number of each group's block bitmap.
    block_bitmaps: Vec<u64>,
    /// Groups whose bitmap contents are initialized.
    initialized_block_bitmaps: Vec<bool>,
    bigalloc: bool,
    /// Blocks per group (`s_blocks_per_group`).
    blocks_per_group: u32,
    /// First data block (`s_first_data_block`: 1 for 1 KiB blocks, else 0).
    first_data_block: u64,
    /// Volume label (`s_volume_name`), empty when unset.
    label: String,
    /// Path the volume was last mounted on (`s_last_mounted`), empty when unset.
    last_mounted: String,
    /// Filesystem UUID (`s_uuid`), `None` when unset.
    uuid: Option<String>,
    /// Whether the filesystem was cleanly unmounted (`s_state` bit 0).
    clean: bool,
    /// The detected ext variant ("ext2", "ext3", or "ext4") from the feature
    /// flags.
    version: &'static str,
    /// Filesystem creation time (`s_mkfs_time`), Unix seconds; `None` when the
    /// field is unset (older ext2 images do not record it).
    created: Option<u64>,
    /// Last write time (`s_wtime`), Unix seconds; `None` when unset.
    written: Option<u64>,
    /// Total inode count (`s_inodes_count`).
    inodes_count: u64,
    /// Free inode count (`s_free_inodes_count`).
    free_inodes: u64,
}

/// Classify an ext volume as `"ext2"`, `"ext3"`, or `"ext4"` from its feature
/// flags, the way libblkid does: it is ext2 when it has no journal and only
/// ext2-level features, ext3 when it has a journal and only ext3-level features,
/// and ext4 otherwise (any ext4-only incompat/ro_compat feature, e.g. extents or
/// 64-bit).
fn classify_version(compat: u32, incompat: u32, ro_compat: u32) -> &'static str {
    let has_journal = compat & COMPAT_HAS_JOURNAL != 0;
    let ro_compat_ok = ro_compat & !EXT2_RO_COMPAT_SUPP == 0;
    if !has_journal && incompat & !EXT2_INCOMPAT_SUPP == 0 && ro_compat_ok {
        "ext2"
    } else if has_journal && incompat & !EXT3_INCOMPAT_SUPP == 0 && ro_compat_ok {
        "ext3"
    } else {
        "ext4"
    }
}

/// Does the superblock at `vol_offset + 1024` carry the ext magic?
pub fn is_ext_volume(src: &Source, vol_offset: u64) -> bool {
    let mut magic = [0u8; 2];
    if src
        .read_at(vol_offset + SUPERBLOCK_OFFSET + 0x38, &mut magic)
        .unwrap_or(0)
        < 2
    {
        return false;
    }
    u16::from_le_bytes(magic) == EXT_MAGIC
}

impl Volume {
    /// Parse and validate the ext superblock at `offset`.
    pub fn parse(src: &Source, offset: u64) -> Result<Volume> {
        let mut sb = [0u8; 1024];
        if src.read_at(offset + SUPERBLOCK_OFFSET, &mut sb)? < 1024 {
            bail!("could not read ext superblock at offset {offset}");
        }
        if u16::from_le_bytes([sb[0x38], sb[0x39]]) != EXT_MAGIC {
            bail!("not an ext2/3/4 volume at offset {offset}");
        }

        let inodes_count = u32::from_le_bytes([sb[0], sb[1], sb[2], sb[3]]);
        let blocks_count_lo = u32::from_le_bytes([sb[4], sb[5], sb[6], sb[7]]) as u64;
        let log_block_size = u32::from_le_bytes([sb[0x18], sb[0x19], sb[0x1A], sb[0x1B]]);
        // ext block size is 1024 << log_block_size; cap it so a corrupt value
        // cannot overflow the shift or trigger huge allocations (max 64 KiB).
        if log_block_size > 6 {
            bail!("implausible ext block size shift {log_block_size}");
        }
        let block_size = 1024u64 << log_block_size;
        let first_data_block = u32::from_le_bytes([sb[0x14], sb[0x15], sb[0x16], sb[0x17]]) as u64;
        let blocks_per_group = u32::from_le_bytes([sb[0x20], sb[0x21], sb[0x22], sb[0x23]]);
        let inodes_per_group = u32::from_le_bytes([sb[0x28], sb[0x29], sb[0x2A], sb[0x2B]]);
        let inode_size = {
            let s = u16::from_le_bytes([sb[0x58], sb[0x59]]) as u64;
            if s == 0 {
                128
            } else {
                s
            }
        };
        // Inode helpers read fields up to offset 0x70 and the inode must fit in
        // a block; reject sizes outside the spec range.
        if inode_size < 128 || inode_size > block_size {
            bail!("implausible ext inode size {inode_size}");
        }
        let feature_compat = u32::from_le_bytes([sb[0x5C], sb[0x5D], sb[0x5E], sb[0x5F]]);
        let feature_incompat = u32::from_le_bytes([sb[0x60], sb[0x61], sb[0x62], sb[0x63]]);
        let feature_ro_compat = u32::from_le_bytes([sb[0x64], sb[0x65], sb[0x66], sb[0x67]]);
        let version = classify_version(feature_compat, feature_incompat, feature_ro_compat);
        let directory_checksum_seed = (version == "ext4"
            && feature_compat & COMPAT_HAS_JOURNAL != 0
            && feature_incompat & INCOMPAT_FILETYPE != 0
            && feature_ro_compat & RO_COMPAT_METADATA_CSUM != 0
            && sb[0x175] == 1)
            .then(|| {
                if feature_incompat & INCOMPAT_CSUM_SEED != 0 {
                    u32::from_le_bytes([sb[0x270], sb[0x271], sb[0x272], sb[0x273]])
                } else {
                    journal_names::crc32c(u32::MAX, &sb[0x68..0x78])
                }
            });
        let is_64bit = feature_incompat & INCOMPAT_64BIT != 0;
        let desc_size = if is_64bit {
            let d = u16::from_le_bytes([sb[0xFE], sb[0xFF]]) as u64;
            if d < 32 {
                32
            } else {
                d
            }
        } else {
            32
        };
        let blocks_count_hi = if is_64bit {
            u32::from_le_bytes([sb[0x150], sb[0x151], sb[0x152], sb[0x153]]) as u64
        } else {
            0
        };
        let total_blocks = blocks_count_lo | (blocks_count_hi << 32);

        if block_size == 0 || inodes_per_group == 0 || blocks_per_group == 0 {
            bail!("invalid ext superblock geometry");
        }

        let journal_inum = {
            let n = u32::from_le_bytes([sb[0xE0], sb[0xE1], sb[0xE2], sb[0xE3]]);
            if n == 0 {
                DEFAULT_JOURNAL_INODE
            } else {
                n
            }
        };

        let group_count = inodes_count.div_ceil(inodes_per_group) as u64;
        // The group descriptor table follows the superblock block.
        let gdt_block = first_data_block + 1;
        let gdt_start = offset + gdt_block * block_size;

        // Reserve conservatively; the loop stops early once reads run past the
        // source, so a corrupt `group_count` can't drive a huge reservation.
        let mut inode_tables = Vec::with_capacity((group_count as usize).min(4096));
        let mut block_bitmaps = Vec::with_capacity((group_count as usize).min(4096));
        let mut initialized_block_bitmaps = Vec::with_capacity(block_bitmaps.capacity());
        for g in 0..group_count {
            let desc_off = gdt_start + g * desc_size;
            let mut d = vec![0u8; desc_size as usize];
            if src.read_at(desc_off, &mut d)? < desc_size as usize {
                break;
            }
            let lo = u32::from_le_bytes([d[8], d[9], d[10], d[11]]) as u64;
            let hi = if desc_size >= 64 && is_64bit {
                u32::from_le_bytes([d[0x28], d[0x29], d[0x2A], d[0x2B]]) as u64
            } else {
                0
            };
            inode_tables.push(lo | (hi << 32));

            // Block bitmap: bg_block_bitmap_lo at offset 0, _hi at 0x20 (64-bit).
            let bb_lo = u32::from_le_bytes([d[0], d[1], d[2], d[3]]) as u64;
            let bb_hi = if desc_size >= 64 && is_64bit {
                u32::from_le_bytes([d[0x20], d[0x21], d[0x22], d[0x23]]) as u64
            } else {
                0
            };
            block_bitmaps.push(bb_lo | (bb_hi << 32));
            let group_flags = u16::from_le_bytes([d[0x12], d[0x13]]);
            initialized_block_bitmaps.push(group_flags & BG_BLOCK_UNINIT == 0);
        }
        if inode_tables.is_empty() {
            bail!("ext volume has no block groups");
        }

        // s_volume_name: 16 bytes at superblock offset 0x78, NUL-padded.
        let raw = &sb[0x78..0x88];
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let label = String::from_utf8_lossy(&raw[..end]).into_owned();
        // s_last_mounted: 64-byte NUL-padded path the volume was last mounted on.
        let raw = &sb[0x88..0xC8];
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let last_mounted = String::from_utf8_lossy(&raw[..end]).into_owned();
        // s_uuid: 16 bytes at superblock offset 0x68.
        let uuid = crate::recover::format_uuid(&sb[0x68..0x78]);
        // s_state (u16 at 0x3A): bit 0 (EXT2_VALID_FS) set => cleanly unmounted.
        let clean = u16::from_le_bytes([sb[0x3A], sb[0x3B]]) & 0x0001 != 0;
        // s_wtime (last write) at 0x30, s_mkfs_time (creation) at 0x108 — both
        // little-endian u32 Unix seconds. A zero value means the field is unset.
        let non_zero = |t: u32| if t == 0 { None } else { Some(t as u64) };
        let written = non_zero(u32::from_le_bytes([sb[0x30], sb[0x31], sb[0x32], sb[0x33]]));
        let created = non_zero(u32::from_le_bytes([
            sb[0x108], sb[0x109], sb[0x10A], sb[0x10B],
        ]));
        // s_free_inodes_count: u32 at 0x10. With s_inodes_count this gives how
        // many inodes (files + directories) the volume holds.
        let free_inodes = u32::from_le_bytes([sb[0x10], sb[0x11], sb[0x12], sb[0x13]]) as u64;

        Ok(Volume {
            offset,
            block_size,
            inode_size,
            inodes_per_group,
            filetype_dirents: feature_incompat & INCOMPAT_FILETYPE != 0,
            directory_checksum_seed,
            total_blocks,
            journal_inum,
            inode_tables,
            block_bitmaps,
            initialized_block_bitmaps,
            bigalloc: feature_ro_compat & RO_COMPAT_BIGALLOC != 0,
            blocks_per_group,
            first_data_block,
            label,
            last_mounted,
            uuid,
            clean,
            version,
            created,
            written,
            inodes_count: inodes_count as u64,
            free_inodes,
        })
    }

    /// Inode usage as `(used, total)` — roughly how many files and directories
    /// the volume holds out of its inode table capacity.
    pub fn inode_usage(&self) -> (u64, u64) {
        (
            self.inodes_count.saturating_sub(self.free_inodes),
            self.inodes_count,
        )
    }

    /// The detected ext variant: `"ext2"`, `"ext3"`, or `"ext4"`.
    pub fn version(&self) -> &'static str {
        self.version
    }

    /// The path the volume was last mounted on (`s_last_mounted`), or `None` when
    /// the superblock does not record one.
    pub fn last_mounted(&self) -> Option<&str> {
        if self.last_mounted.is_empty() {
            None
        } else {
            Some(&self.last_mounted)
        }
    }

    /// Filesystem creation time (`s_mkfs_time`) as Unix seconds, or `None` when
    /// the superblock does not record it.
    pub fn created_time(&self) -> Option<u64> {
        self.created
    }

    /// Last write time (`s_wtime`) as Unix seconds, or `None` when unset.
    pub fn written_time(&self) -> Option<u64> {
        self.written
    }

    /// The volume label (`s_volume_name`), empty when unset.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The filesystem UUID (`s_uuid`), or `None` when unset.
    pub fn uuid(&self) -> Option<String> {
        self.uuid.clone()
    }

    /// Whether the filesystem was cleanly unmounted (`s_state` bit 0).
    pub fn is_clean(&self) -> bool {
        self.clean
    }

    fn read_block(&self, src: &Source, block: u64) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        self.read_block_into(src, block, &mut buf)?;
        Ok(buf)
    }

    /// Read one block into a reusable buffer (sized to the block, truncated to
    /// the bytes actually read). Avoids a fresh allocation per call.
    fn read_block_into(&self, src: &Source, block: u64, buf: &mut Vec<u8>) -> Result<()> {
        if block >= self.total_blocks {
            bail!("ext block outside the volume");
        }
        buf.resize(self.block_size as usize, 0);
        let at = self
            .offset
            .saturating_add(block.saturating_mul(self.block_size));
        let n = src.read_at(at, buf)?;
        buf.truncate(n);
        Ok(())
    }

    /// Read a raw inode by 1-based number.
    fn read_inode(&self, src: &Source, ino: u32) -> Result<Option<Vec<u8>>> {
        if ino == 0 {
            return Ok(None);
        }
        let group = ((ino - 1) / self.inodes_per_group) as usize;
        let index = ((ino - 1) % self.inodes_per_group) as u64;
        let table = match self.inode_tables.get(group) {
            Some(&t) => t,
            None => return Ok(None),
        };
        let off = self
            .offset
            .saturating_add(table.saturating_mul(self.block_size))
            .saturating_add(index.saturating_mul(self.inode_size));
        let mut buf = vec![0u8; self.inode_size as usize];
        if src.read_at(off, &mut buf)? < self.inode_size as usize {
            return Ok(None);
        }
        Ok(Some(buf))
    }

    /// Total size of the volume in bytes.
    pub fn size(&self) -> u64 {
        self.total_blocks.saturating_mul(self.block_size)
    }

    /// The block (allocation unit) size in bytes.
    pub fn block_size(&self) -> u64 {
        self.block_size
    }

    /// Absolute byte ranges of the volume's **free** blocks, merged where
    /// contiguous, from each block group's block bitmap (a clear bit means the
    /// block is free). Carving these recovers deleted data without re-finding
    /// blocks still allocated to live files.
    pub fn free_extents(&self, src: &Source) -> Result<Vec<(u64, u64)>> {
        if self.blocks_per_group == 0 {
            return Ok(Vec::new());
        }
        let mut out: Vec<(u64, u64)> = Vec::new();
        let mut cur_group = u64::MAX;
        let mut bitmap: Vec<u8> = Vec::new();
        let mut block = self.first_data_block;
        while block < self.total_blocks {
            let rel = block - self.first_data_block;
            let group = rel / self.blocks_per_group as u64;
            if group != cur_group {
                let bmp_block = match self.block_bitmaps.get(group as usize) {
                    Some(&b) => b,
                    None => break,
                };
                bitmap = self.read_block(src, bmp_block)?;
                cur_group = group;
            }
            let bit = (rel % self.blocks_per_group as u64) as usize;
            // A bit past the bitmap we read is treated as allocated (safe).
            let allocated = bitmap
                .get(bit / 8)
                .map(|b| b & (1 << (bit % 8)) != 0)
                .unwrap_or(true);
            if !allocated {
                let start = self.offset + block * self.block_size;
                match out.last_mut() {
                    Some(last) if last.0 + last.1 == start => last.1 += self.block_size,
                    _ => out.push((start, self.block_size)),
                }
            }
            block += 1;
        }
        Ok(out)
    }

    /// Recover all deleted files into `out_dir`.
    pub fn recover_deleted(
        &self,
        src: &Source,
        out_dir: &Path,
        opts: &RecoverOptions,
    ) -> Result<RecoverStats> {
        self.recover_deleted_inner(src, out_dir, opts, false)
    }

    /// An explicitly requested heuristic, never metadata recovery.
    pub fn recover_deleted_correlated(
        &self,
        src: &Source,
        out_dir: &Path,
        opts: &RecoverOptions,
    ) -> Result<RecoverStats> {
        self.recover_deleted_inner(src, out_dir, opts, true)
    }

    fn recover_deleted_inner(
        &self,
        src: &Source,
        out_dir: &Path,
        opts: &RecoverOptions,
        correlate: bool,
    ) -> Result<RecoverStats> {
        let mut found = BTreeMap::new();
        let mut directories = journal_names::DirectoryBlocks::default();
        self.walk(src, &mut found, &mut directories)?;

        let historical = journal_names::find(self, src, &directories).unwrap_or_default();
        for ino in historical.keys() {
            found.remove(ino);
        }

        // Journaled copies of inode-table blocks let us recover files whose live
        // inode had its extent tree zeroed on deletion. Best effort: an empty
        // map just means we rely on the live inode.
        let journal = if found.is_empty() {
            HashMap::new()
        } else {
            self.build_journal_map(src).unwrap_or_default()
        };
        let candidates = found
            .into_iter()
            .map(|(ino, path)| (path, self.choose_inode(src, &journal, ino)))
            .chain(historical.into_values().flatten());

        let mut stats = RecoverStats::default();
        let mut missing = Vec::new();
        let volume_bytes = self.total_blocks.saturating_mul(self.block_size);
        for (rel, inode) in candidates {
            let inode = match inode {
                Some(i) => i,
                None => {
                    // Report the name even when its extent map is missing.
                    if correlate && self.version == "ext4" {
                        missing.push(rel);
                    } else {
                        stats.record_skipped(rel, 0);
                    }
                    continue;
                }
            };
            let size = reg_size(&inode);
            if !opts.size_ok(size) {
                continue;
            }
            if !opts.time_ok(crate::times::from_unix(inode_mtime(&inode))) {
                continue;
            }
            if !opts.name_ok(crate::recover::file_name_of(&rel)) {
                continue;
            }
            if size == 0 || size > volume_bytes || size > src.size {
                stats.record_skipped(rel, size);
                continue;
            }
            let is_ext4 = self.version == "ext4";
            let blocks = match self.map_blocks(src, &inode, size.div_ceil(self.block_size)) {
                Ok(blocks) => blocks,
                Err(_) => {
                    stats.record_skipped(rel, size);
                    continue;
                }
            };
            if is_ext4
                && !blocks.entirely_unwritten
                && !self.candidate_blocks_are_free(src, &blocks.physical)
            {
                stats.record_skipped(rel, size);
                continue;
            }
            if opts.dry_run {
                if is_ext4 {
                    stats.record_unverified(rel, size, None);
                } else {
                    stats.record_recovered(rel, size, None);
                }
                continue;
            }
            match self.write_file(src, out_dir, &rel, &inode, size, &blocks.physical) {
                Ok((path, digest)) if is_ext4 => stats.record_unverified(path, size, Some(digest)),
                Ok((path, digest)) => stats.record_recovered(path, size, Some(digest)),
                _ => stats.record_skipped(rel, size),
            }
        }
        if !missing.is_empty() {
            self.correlate_missing_text(src, out_dir, opts, missing, &mut stats)?;
        }
        Ok(stats)
    }

    /// Search only small, clean, non-bigalloc volumes and only a bounded set
    /// of missing names. A free single block with repeated exact basename and
    /// zero padding provides a content candidate, NOT a historical extent,
    /// original filename, or known original length. Duplicate hits are refused.
    fn correlate_missing_text(
        &self,
        src: &Source,
        out_dir: &Path,
        opts: &RecoverOptions,
        missing: Vec<PathBuf>,
        stats: &mut RecoverStats,
    ) -> Result<()> {
        const MAX_VOLUME: u64 = 512 * 1024 * 1024;
        const MAX_NAMES: usize = 16;
        let mut hits: Vec<Option<Vec<u8>>> = vec![None; missing.len()];
        let mut ambiguous = vec![false; missing.len()];
        let mut seen = vec![false; missing.len()];
        let names: Vec<_> = missing
            .iter()
            .map(|p| crate::recover::file_name_of(p).as_bytes())
            .collect();
        if self.clean
            && !self.bigalloc
            && self.size() <= MAX_VOLUME
            && missing.len() <= MAX_NAMES
            && opts.time_ok(None)
        {
            for (start, length) in self.free_extents(src)? {
                let mut pos = start;
                let end = start
                    .checked_add(length)
                    .ok_or_else(|| anyhow::anyhow!("free extent overflow"))?;
                while pos < end {
                    let n = (end - pos).min(1024 * 1024) as usize;
                    let mut data = vec![0; n];
                    if src.read_at(pos, &mut data)? != n {
                        bail!("short read during missing-text correlation");
                    }
                    for (i, block) in data.chunks_exact(self.block_size as usize).enumerate() {
                        let Some(text) = padded_text(block) else {
                            continue;
                        };
                        let matches: Vec<_> = names
                            .iter()
                            .enumerate()
                            .filter_map(|(j, name)| {
                                name_in_text(text, name).then_some((j, text.len()))
                            })
                            .collect();
                        if matches.is_empty() {
                            continue;
                        }
                        let physical = (pos - self.offset) / self.block_size + i as u64;
                        if !self.candidate_blocks_are_free(src, &[physical]) {
                            continue;
                        }
                        for (j, size) in matches.iter().copied() {
                            if matches.len() != 1
                                || names.iter().filter(|n| **n == names[j]).count() != 1
                                || seen[j]
                            {
                                ambiguous[j] = true;
                            } else if opts.size_ok(size as u64) {
                                hits[j] = Some(block[..size].to_vec());
                            }
                            seen[j] = true;
                        }
                    }
                    pos += n as u64;
                }
            }
        }
        for (i, path) in missing.into_iter().enumerate() {
            if !opts.name_ok(crate::recover::file_name_of(&path)) {
                continue;
            }
            let Some(data) = hits[i].take().filter(|_| !ambiguous[i]) else {
                stats.record_skipped(path, 0);
                continue;
            };
            let size = data.len() as u64;
            if opts.dry_run {
                stats.record_correlated(path, size, None);
                continue;
            }
            // Existing exclusive publisher, with unknown times and explicit
            // candidate method. No claim that stripping padding is exact.
            let target = unique_path(out_dir, &path);
            let parent = target
                .parent()
                .ok_or_else(|| anyhow::anyhow!("missing output directory"))?;
            fs::create_dir_all(parent)?;
            let mut out = HashingWriter::new(tempfile::NamedTempFile::new_in(parent)?);
            out.write_all(&data)?;
            let (path, digest) =
                crate::recover::publish_file(out, size, out_dir, &target, (None, None))?;
            stats.record_correlated(path, size, Some(digest));
        }
        Ok(())
    }

    /// Pick the inode bytes to recover from: the live inode if it still has a
    /// usable block map, otherwise a journaled copy that does.
    fn choose_inode(
        &self,
        src: &Source,
        journal: &HashMap<u64, Vec<Vec<u8>>>,
        ino: u32,
    ) -> Option<Vec<u8>> {
        let live = self.read_inode(src, ino).ok()??;
        if inode_has_blockmap(&live) {
            return Some(live);
        }
        self.journaled_inode(journal, ino, inode_generation(&live))
    }

    /// Look up a journaled copy of inode `ino` whose block map survived.
    fn journaled_inode(
        &self,
        journal: &HashMap<u64, Vec<Vec<u8>>>,
        ino: u32,
        generation: u32,
    ) -> Option<Vec<u8>> {
        let (fs_block, within) = self.inode_block(ino)?;
        let copies = journal.get(&fs_block)?;
        for copy in copies {
            if within + self.inode_size as usize <= copy.len() {
                let inode = copy[within..within + self.inode_size as usize].to_vec();
                if inode_generation(&inode) == generation
                    && inode_mode(&inode) & MODE_FMT == MODE_REG
                    && inode_links(&inode) > 0
                    && inode_dtime(&inode) == 0
                    && inode_has_blockmap(&inode)
                {
                    return Some(inode);
                }
            }
        }
        None
    }

    fn inode_block(&self, ino: u32) -> Option<(u64, usize)> {
        if ino == 0 || u64::from(ino) > self.inodes_count {
            return None;
        }
        let group = ((ino - 1) / self.inodes_per_group) as usize;
        let index = ((ino - 1) % self.inodes_per_group) as u64;
        let table = *self.inode_tables.get(group)?;
        let byte = table
            .saturating_mul(self.block_size)
            .saturating_add(index.saturating_mul(self.inode_size));
        Some((byte / self.block_size, (byte % self.block_size) as usize))
    }

    fn journal_blocks(&self, src: &Source) -> Result<Vec<u64>> {
        let Some(inode) = self.read_inode(src, self.journal_inum)? else {
            return Ok(Vec::new());
        };
        let count = reg_size(&inode)
            .div_ceil(self.block_size)
            .min(MAX_JOURNAL_BLOCKS);
        if count == 0 || !inode_has_blockmap(&inode) {
            return Ok(Vec::new());
        }
        Ok(self.map_blocks(src, &inode, count)?.physical)
    }

    /// Block ranges (start, count) covering every group's inode table.
    fn inode_table_ranges(&self) -> Vec<(u64, u64)> {
        let blocks_per_table =
            (self.inodes_per_group as u64 * self.inode_size).div_ceil(self.block_size);
        self.inode_tables
            .iter()
            .map(|&start| (start, blocks_per_table))
            .collect()
    }

    /// Scan the jbd2 journal and collect journaled copies of inode-table blocks,
    /// keyed by filesystem block number (a block may have several copies).
    fn build_journal_map(&self, src: &Source) -> Result<HashMap<u64, Vec<Vec<u8>>>> {
        let mut map: HashMap<u64, Vec<Vec<u8>>> = HashMap::new();

        let jblocks = self.journal_blocks(src)?;
        if jblocks.is_empty() {
            return Ok(map);
        }

        // Journal superblock (first journal block), all fields big-endian.
        let sb = self.read_block(src, jblocks[0])?;
        if sb.len() < 0x2C || be32(&sb, 0) != JBD2_MAGIC {
            return Ok(map); // not a jbd2 journal
        }
        let feature_incompat = be32(&sb, 0x28);
        let csum_v3 = feature_incompat & JBD2_INCOMPAT_CSUM_V3 != 0;
        let is_64bit = feature_incompat & JBD2_INCOMPAT_64BIT != 0;
        let maxlen = (be32(&sb, 0x10) as u64).min(jblocks.len() as u64);
        let first = be32(&sb, 0x14) as u64;

        let ranges = self.inode_table_ranges();
        let interesting = |blk: u64| ranges.iter().any(|&(s, c)| blk >= s && blk < s + c);

        let mut ji = first.max(1);
        let mut steps = 0u64;
        // Reused across the scan; only the descriptor-named data blocks (kept in
        // the map) are allocated fresh.
        let mut block = Vec::new();
        while ji < maxlen && (ji as usize) < jblocks.len() && steps < MAX_JOURNAL_BLOCKS {
            steps += 1;
            self.read_block_into(src, jblocks[ji as usize], &mut block)?;
            if block.len() < 12 || be32(&block, 0) != JBD2_MAGIC {
                ji += 1;
                continue;
            }
            if be32(&block, 4) != JBD2_DESCRIPTOR_BLOCK {
                ji += 1; // commit / revoke / superblock
                continue;
            }
            // Tags name the filesystem blocks of the data blocks that follow.
            let tags = parse_journal_tags(&block, csum_v3, is_64bit);
            for (k, &blocknr) in tags.iter().enumerate() {
                let data_ji = ji + 1 + k as u64;
                if (data_ji as usize) >= jblocks.len() {
                    break;
                }
                if interesting(blocknr) {
                    let content = self.read_block(src, jblocks[data_ji as usize])?;
                    map.entry(blocknr).or_default().push(content);
                }
            }
            ji += 1 + tags.len() as u64;
        }
        Ok(map)
    }

    /// Walk live directories from root, collecting deleted regular files keyed
    /// by inode (so multiple stale links don't duplicate).
    fn walk(
        &self,
        src: &Source,
        found: &mut BTreeMap<u32, PathBuf>,
        directories: &mut journal_names::DirectoryBlocks,
    ) -> Result<()> {
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<(u32, PathBuf, usize)> = vec![(ROOT_INODE, PathBuf::new(), 0)];

        while let Some((dir_ino, path, depth)) = stack.pop() {
            if !visited.insert(dir_ino) {
                continue;
            }
            let inode = match self.read_inode(src, dir_ino) {
                Ok(Some(i)) => i,
                _ => continue,
            };
            if inode_mode(&inode) & MODE_FMT != MODE_DIR {
                continue;
            }
            // The directory is live, so its block map is intact.
            let size = dir_size(&inode).min(src.size);
            if size == 0 || size > self.size() {
                continue;
            }
            let blocks = match self.map_blocks(src, &inode, size.div_ceil(self.block_size)) {
                Ok(blocks) => blocks,
                Err(_) => continue,
            };
            let data = match self.read_mapped_data(src, size, &blocks.physical) {
                Ok(d) => d,
                Err(_) => continue,
            };
            if let Some(seed) = self.directory_checksum_seed {
                let seed = journal_names::crc32c(seed, &dir_ino.to_le_bytes());
                let seed = journal_names::crc32c(seed, &inode_generation(&inode).to_le_bytes());
                directories.insert_leaves(
                    &path,
                    seed,
                    &blocks.physical,
                    &data,
                    self.block_size as usize,
                );
            }

            for entry in self.parse_dir_block(&data) {
                if entry.name == "." || entry.name == ".." || entry.ino == 0 {
                    continue;
                }
                let child = match self.read_inode(src, entry.ino) {
                    Ok(Some(i)) => i,
                    _ => continue,
                };
                let mode = inode_mode(&child);
                let deleted = inode_links(&child) == 0 || inode_dtime(&child) != 0;

                if entry.live && mode & MODE_FMT == MODE_DIR && !deleted {
                    if depth < MAX_DIR_DEPTH {
                        stack.push((
                            entry.ino,
                            path.join(sanitize_component(&entry.name)),
                            depth + 1,
                        ));
                    }
                } else if mode & MODE_FMT == MODE_REG && deleted {
                    found
                        .entry(entry.ino)
                        .or_insert_with(|| path.join(sanitize_component(&entry.name)));
                }
            }
        }
        Ok(())
    }

    /// Parse directory entries from a directory's data, including stale entries
    /// hidden in each record's slack space.
    fn parse_dir_block(&self, data: &[u8]) -> Vec<DirEntry> {
        let mut entries = Vec::new();
        // Walk record by record across all directory blocks.
        let block_size = self.block_size as usize;
        let mut base = 0;
        while base < data.len() {
            let block_end = (base + block_size).min(data.len());
            let mut off = base;
            while off + 8 <= block_end {
                let rec_len = u16::from_le_bytes([data[off + 4], data[off + 5]]) as usize;
                if rec_len < 8 || off + rec_len > block_end {
                    break;
                }
                // Live entry at `off`, then scan its slack for stale entries.
                self.read_dirent(data, off, off + rec_len, &mut entries);
                off += rec_len;
            }
            base = block_end;
        }
        entries
    }

    /// Read the entry at `off` and any stale entries packed into [off, limit).
    fn read_dirent(&self, data: &[u8], off: usize, limit: usize, out: &mut Vec<DirEntry>) {
        let mut pos = off;
        let mut first = true;
        while pos + 8 <= limit {
            let ino = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
            let name_len = if self.filetype_dirents {
                data[pos + 6] as usize
            } else {
                u16::from_le_bytes([data[pos + 6], data[pos + 7]]) as usize
            };
            let rec_len = u16::from_le_bytes([data[pos + 4], data[pos + 5]]) as usize;

            if ino != 0 && name_len > 0 && pos + 8 + name_len <= limit {
                let name = String::from_utf8_lossy(&data[pos + 8..pos + 8 + name_len]).to_string();
                out.push(DirEntry {
                    ino,
                    name,
                    live: first,
                });
            }

            // Minimum ext directory record sizes are aligned to four bytes.
            let real = round4(8 + name_len);
            let step = if first {
                real.min(rec_len.max(8))
            } else {
                real
            };
            first = false;
            if step == 0 {
                break;
            }
            pos += step;
        }
    }

    fn read_mapped_data(&self, src: &Source, size: u64, blocks: &[u64]) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(size as usize);
        for &b in blocks {
            let done = out.len() as u64;
            if done >= size {
                break;
            }
            let take = (size - done).min(self.block_size) as usize;
            let base = out.len();
            // Read straight into the output (sparse holes stay zero-filled).
            out.resize(base + take, 0);
            if b != 0 {
                if b >= self.total_blocks {
                    bail!("ext data block outside the volume");
                }
                let at = self
                    .offset
                    .saturating_add(b.saturating_mul(self.block_size));
                let n = src.read_at(at, &mut out[base..])?;
                if n < take {
                    out.truncate(base + n); // short read at end of source
                    break;
                }
            }
        }
        out.truncate(size as usize);
        Ok(out)
    }

    /// Reject ext4 candidates that use allocated data or unknown bitmap entries.
    /// A free block can still have changed since deletion.
    fn candidate_blocks_are_free(&self, src: &Source, blocks: &[u64]) -> bool {
        if self.bigalloc {
            return false; // These bitmaps describe clusters, not blocks.
        }
        let mut group = usize::MAX;
        let mut bitmap = Vec::new();
        for &block in blocks.iter().filter(|&&b| b != 0) {
            if block < self.first_data_block || block >= self.total_blocks {
                return false;
            }
            let relative = block - self.first_data_block;
            let new_group = (relative / self.blocks_per_group as u64) as usize;
            if group != new_group {
                let Some(&bitmap_block) = self.block_bitmaps.get(new_group) else {
                    return false;
                };
                if bitmap_block == 0
                    || self.initialized_block_bitmaps.get(new_group) != Some(&true)
                    || self
                        .read_block_into(src, bitmap_block, &mut bitmap)
                        .is_err()
                    || bitmap.len() != self.block_size as usize
                {
                    return false;
                }
                group = new_group;
            }
            let bit = (relative % self.blocks_per_group as u64) as usize;
            if !bitmap
                .get(bit / 8)
                .is_some_and(|byte| byte & (1 << (bit % 8)) == 0)
            {
                return false;
            }
        }
        group != usize::MAX
    }

    /// Map logical blocks 0..num_blocks to physical block numbers (0 = hole).
    fn map_blocks(&self, src: &Source, inode: &[u8], num_blocks: u64) -> Result<BlockMap> {
        let flags = inode_flags(inode);
        let i_block = &inode[0x28..0x28 + 60];

        if flags & FLAG_EXTENTS != 0 {
            let mut map = BTreeMap::new();
            self.collect_extents(src, i_block, &mut map, 0)?;
            let mut physical = vec![0u64; num_blocks as usize];
            let mut cursor = 0;
            let mut entirely_unwritten = true;
            for (logical, (block, len, unwritten)) in map {
                let logical = u64::from(logical);
                let end = (logical + u64::from(len)).min(num_blocks);
                if logical >= end {
                    continue;
                }
                if logical < cursor {
                    bail!("overlapping ext4 extents");
                }
                entirely_unwritten &= unwritten && logical == cursor;
                cursor = end;
                if !unwritten {
                    for index in logical..end {
                        physical[index as usize] = block + index - logical;
                    }
                }
            }
            Ok(BlockMap {
                physical,
                entirely_unwritten: entirely_unwritten && cursor == num_blocks,
            })
        } else {
            Ok(BlockMap {
                physical: self.map_indirect(src, i_block, num_blocks)?,
                entirely_unwritten: false,
            })
        }
    }

    /// Recursively gather extents into `map` (logical block -> (physical, len)).
    fn collect_extents(
        &self,
        src: &Source,
        node: &[u8],
        map: &mut BTreeMap<u32, (u64, u32, bool)>,
        depth_guard: usize,
    ) -> Result<()> {
        if node.len() < 12 || depth_guard > MAX_EXTENT_DEPTH {
            return Ok(());
        }
        if u16::from_le_bytes([node[0], node[1]]) != EXTENT_MAGIC {
            return Ok(());
        }
        let entries = u16::from_le_bytes([node[2], node[3]]) as usize;
        let depth = u16::from_le_bytes([node[6], node[7]]);

        for i in 0..entries {
            let e = match node.get(12 + i * 12..12 + i * 12 + 12) {
                Some(s) => s,
                None => break,
            };
            if depth == 0 {
                let logical = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
                let raw_len = u16::from_le_bytes([e[4], e[5]]);
                let unwritten = raw_len > 32768;
                let len = if unwritten { raw_len - 32768 } else { raw_len };
                let start_hi = u16::from_le_bytes([e[6], e[7]]) as u64;
                let start_lo = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as u64;
                if len == 0
                    || map
                        .insert(
                            logical,
                            ((start_hi << 32) | start_lo, len as u32, unwritten),
                        )
                        .is_some()
                {
                    bail!("invalid ext4 extent length or duplicate logical block");
                }
            } else {
                let leaf_lo = u32::from_le_bytes([e[4], e[5], e[6], e[7]]) as u64;
                let leaf_hi = u16::from_le_bytes([e[8], e[9]]) as u64;
                let child = (leaf_hi << 32) | leaf_lo;
                let block = self.read_block(src, child)?;
                self.collect_extents(src, &block, map, depth_guard + 1)?;
            }
        }
        Ok(())
    }

    /// Map blocks via the classic ext2/3 direct + indirect pointers.
    fn map_indirect(&self, src: &Source, i_block: &[u8], num_blocks: u64) -> Result<Vec<u64>> {
        let mut out = Vec::with_capacity(num_blocks as usize);
        let ptrs_per_block = self.block_size / 4;

        // 12 direct pointers.
        for i in 0..12usize {
            if out.len() as u64 >= num_blocks {
                return Ok(out);
            }
            out.push(u32::from_le_bytes([
                i_block[i * 4],
                i_block[i * 4 + 1],
                i_block[i * 4 + 2],
                i_block[i * 4 + 3],
            ]) as u64);
        }

        let single =
            u32::from_le_bytes([i_block[48], i_block[49], i_block[50], i_block[51]]) as u64;
        let double =
            u32::from_le_bytes([i_block[52], i_block[53], i_block[54], i_block[55]]) as u64;
        let triple =
            u32::from_le_bytes([i_block[56], i_block[57], i_block[58], i_block[59]]) as u64;

        self.read_indirect(src, single, 1, num_blocks, &mut out)?;
        self.read_indirect(src, double, 2, num_blocks, &mut out)?;
        self.read_indirect(src, triple, 3, num_blocks, &mut out)?;
        let _ = ptrs_per_block;
        Ok(out)
    }

    fn read_indirect(
        &self,
        src: &Source,
        block: u64,
        level: u8,
        num_blocks: u64,
        out: &mut Vec<u64>,
    ) -> Result<()> {
        if block == 0 || out.len() as u64 >= num_blocks {
            return Ok(());
        }
        let data = self.read_block(src, block)?;
        let count = data.len() / 4;
        for i in 0..count {
            if out.len() as u64 >= num_blocks {
                break;
            }
            let ptr = u32::from_le_bytes([
                data[i * 4],
                data[i * 4 + 1],
                data[i * 4 + 2],
                data[i * 4 + 3],
            ]) as u64;
            if level == 1 {
                out.push(ptr);
            } else {
                self.read_indirect(src, ptr, level - 1, num_blocks, out)?;
            }
        }
        Ok(())
    }

    fn write_file(
        &self,
        src: &Source,
        out_dir: &Path,
        rel: &Path,
        inode: &[u8],
        size: u64,
        blocks: &[u64],
    ) -> Result<(PathBuf, [u8; 32])> {
        let data = self.read_mapped_data(src, size, blocks)?;
        if data.len() as u64 != size {
            bail!("short read of deleted ext file");
        }
        let target = unique_path(out_dir, rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let parent = target
            .parent()
            .ok_or_else(|| anyhow::anyhow!("missing output directory"))?;
        let mut out = HashingWriter::new(tempfile::NamedTempFile::new_in(parent)?);
        out.write_all(&data)?;
        let mtime = crate::times::from_unix(inode_mtime(inode));
        let atime = crate::times::from_unix(inode_atime(inode));
        crate::recover::publish_file(out, size, out_dir, &target, (mtime, atime))
    }
}

/// Conservative block-local candidate classifier. Embedded NUL separators
/// are allowed but only trailing NUL padding is stripped; the length is inferred.
fn padded_text(block: &[u8]) -> Option<&[u8]> {
    let size = block.iter().rposition(|b| *b != 0)? + 1;
    if size < 10 || block.len() - size < 16 {
        return None;
    }
    let data = &block[..size];
    if data
        .iter()
        .any(|b| !matches!(*b, 0 | 9 | 10 | 13 | 32..=126))
        || data.iter().filter(|&&b| b == 0).count() > size / 16
    {
        return None;
    }
    Some(data)
}

fn name_in_text(data: &[u8], name: &[u8]) -> bool {
    if name.len() < 5
        || name.len() > 128
        || !name.ends_with(b".txt")
        || !name
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
        || data.len() < 2 * name.len()
    {
        return false;
    }
    let token = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
    let mut positions = data
        .windows(name.len())
        .enumerate()
        .filter(|&(i, w)| {
            w == name
                && (i == 0 || !token(data[i - 1]))
                && (i + name.len() == data.len() || !token(data[i + name.len()]))
        })
        .map(|(i, _)| i);
    positions.next().is_some_and(|first| first < 256) && positions.next().is_some()
}

struct BlockMap {
    physical: Vec<u64>,
    entirely_unwritten: bool,
}

struct DirEntry {
    ino: u32,
    name: String,
    live: bool,
}

fn inode_mode(inode: &[u8]) -> u16 {
    u16::from_le_bytes([inode[0], inode[1]])
}
fn inode_links(inode: &[u8]) -> u16 {
    u16::from_le_bytes([inode[0x1A], inode[0x1B]])
}
fn inode_dtime(inode: &[u8]) -> u32 {
    u32::from_le_bytes([inode[0x14], inode[0x15], inode[0x16], inode[0x17]])
}
fn inode_atime(inode: &[u8]) -> u32 {
    u32::from_le_bytes([inode[0x08], inode[0x09], inode[0x0A], inode[0x0B]])
}
fn inode_mtime(inode: &[u8]) -> u32 {
    u32::from_le_bytes([inode[0x10], inode[0x11], inode[0x12], inode[0x13]])
}
fn inode_flags(inode: &[u8]) -> u32 {
    u32::from_le_bytes([inode[0x20], inode[0x21], inode[0x22], inode[0x23]])
}
fn inode_generation(inode: &[u8]) -> u32 {
    u32::from_le_bytes([inode[0x64], inode[0x65], inode[0x66], inode[0x67]])
}
fn dir_size(inode: &[u8]) -> u64 {
    u32::from_le_bytes([inode[4], inode[5], inode[6], inode[7]]) as u64
}
/// Regular-file size combines the low and high 32-bit halves.
fn reg_size(inode: &[u8]) -> u64 {
    let lo = u32::from_le_bytes([inode[4], inode[5], inode[6], inode[7]]) as u64;
    let hi = u32::from_le_bytes([inode[0x6C], inode[0x6D], inode[0x6E], inode[0x6F]]) as u64;
    lo | (hi << 32)
}

fn round4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

/// Read a big-endian u32 at `off` (journal fields are big-endian); 0 if short.
fn be32(buf: &[u8], off: usize) -> u32 {
    match buf.get(off..off + 4) {
        Some(b) => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        None => 0,
    }
}

/// Does this inode still have a usable block map (extent tree or block
/// pointers)? Deletion on ext4 zeroes the extent tree, leaving the inode
/// present but unusable — in which case a journaled copy may still be intact.
fn inode_has_blockmap(inode: &[u8]) -> bool {
    if inode.len() < 0x28 + 60 {
        return false;
    }
    let i_block = &inode[0x28..0x28 + 60];
    if inode_flags(inode) & FLAG_EXTENTS != 0 {
        u16::from_le_bytes([i_block[0], i_block[1]]) == EXTENT_MAGIC
            && u16::from_le_bytes([i_block[2], i_block[3]]) != 0
    } else {
        i_block.iter().any(|&b| b != 0)
    }
}

/// Parse a journal descriptor block's tags into the filesystem block numbers of
/// the data blocks that follow it.
fn parse_journal_tags(block: &[u8], csum_v3: bool, is_64bit: bool) -> Vec<u64> {
    let mut tags = Vec::new();
    let mut pos = 12; // after the 12-byte journal block header
    loop {
        if csum_v3 {
            // journal_block_tag3_t: blocknr, flags, blocknr_high, checksum (BE).
            if pos + 16 > block.len() {
                break;
            }
            let lo = be32(block, pos) as u64;
            let flags = be32(block, pos + 4);
            let hi = be32(block, pos + 8) as u64;
            pos += 16;
            tags.push((hi << 32) | lo);
            if flags & JBD2_FLAG_SAME_UUID == 0 {
                pos += 16; // UUID follows
            }
            if flags & JBD2_FLAG_LAST_TAG != 0 {
                break;
            }
        } else {
            // journal_block_tag_t: blocknr(4), checksum(2), flags(2), [hi(4)].
            if pos + 8 > block.len() {
                break;
            }
            let lo = be32(block, pos) as u64;
            let flags = u16::from_be_bytes([block[pos + 6], block[pos + 7]]) as u32;
            pos += 8;
            let mut blocknr = lo;
            if is_64bit {
                if pos + 4 > block.len() {
                    break;
                }
                blocknr |= (be32(block, pos) as u64) << 32;
                pos += 4;
            }
            tags.push(blocknr);
            if flags & JBD2_FLAG_SAME_UUID == 0 {
                pos += 16;
            }
            if flags & JBD2_FLAG_LAST_TAG != 0 {
                break;
            }
        }
        if pos >= block.len() || tags.len() > 100_000 {
            break;
        }
    }
    tags
}

fn sanitize_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "_recovered".to_string()
    } else {
        trimmed.to_string()
    }
}

fn unique_path(out_dir: &Path, rel: &Path) -> PathBuf {
    let candidate = out_dir.join(rel);
    if !candidate.exists() {
        return candidate;
    }
    let stem = rel
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let ext = rel.extension().map(|e| e.to_string_lossy().to_string());
    let parent = rel.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for n in 1.. {
        let name = match &ext {
            Some(e) => format!("{stem}_{n}.{e}"),
            None => format!("{stem}_{n}"),
        };
        let candidate = out_dir.join(&parent).join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    #[test]
    fn text_correlation_is_only_a_padded_repeated_name_candidate() {
        let candidate = |block: &[u8], name: &[u8]| {
            super::padded_text(block)
                .filter(|text| super::name_in_text(text, name))
                .map(|text| text.len())
        };
        let data = b"Report orchid.txt\nNotes on orchids.\nEnd orchid.txt\n";
        let mut block = vec![0; 1024];
        block[..data.len()].copy_from_slice(data);
        assert_eq!(candidate(&block, b"orchid.txt"), Some(data.len()));
        assert_eq!(candidate(&block, b"other.txt"), None);
        assert_eq!(candidate(&block, b"hid.txt"), None);
        assert_eq!(candidate(&block[..data.len()], b"orchid.txt"), None);
        block[0] = 0xff;
        assert_eq!(candidate(&block, b"orchid.txt"), None);
    }

    use super::*;

    fn be_u32(v: &mut Vec<u8>, n: u32) {
        v.extend_from_slice(&n.to_be_bytes());
    }
    fn be_u16(v: &mut Vec<u8>, n: u16) {
        v.extend_from_slice(&n.to_be_bytes());
    }

    #[test]
    fn classify_version_distinguishes_ext_variants() {
        // No journal, only ext2 features => ext2.
        assert_eq!(classify_version(0, 0, 0), "ext2");
        assert_eq!(classify_version(0, INCOMPAT_FILETYPE, 0x0001), "ext2");
        // Journal present, only ext3-level features => ext3.
        assert_eq!(
            classify_version(COMPAT_HAS_JOURNAL, INCOMPAT_FILETYPE, 0x0001),
            "ext3"
        );
        // RECOVER (replaying journal) is still ext3.
        assert_eq!(
            classify_version(COMPAT_HAS_JOURNAL, INCOMPAT_FILETYPE | 0x0004, 0),
            "ext3"
        );
        // Extents incompat feature => ext4, even with a journal.
        assert_eq!(
            classify_version(COMPAT_HAS_JOURNAL, INCOMPAT_FILETYPE | 0x0040, 0),
            "ext4"
        );
        // 64-bit incompat feature => ext4.
        assert_eq!(
            classify_version(COMPAT_HAS_JOURNAL, INCOMPAT_64BIT, 0),
            "ext4"
        );
        // An ext4-only ro_compat feature (BIGALLOC 0x200) => ext4.
        assert_eq!(classify_version(COMPAT_HAS_JOURNAL, 0, 0x0200), "ext4");
        // An ext2 image that happens to carry an ext4-only incompat bit is ext4.
        assert_eq!(classify_version(0, 0x0040, 0), "ext4");
    }

    #[test]
    fn round4_rounds_up() {
        assert_eq!(round4(0), 0);
        assert_eq!(round4(1), 4);
        assert_eq!(round4(8), 8);
        assert_eq!(round4(9), 12);
    }

    #[test]
    fn be32_reads_big_endian() {
        assert_eq!(be32(&[0x00, 0x00, 0x00, 0x06], 0), 6);
        assert_eq!(be32(&[0x12, 0x34], 0), 0); // too short -> 0
    }

    #[test]
    fn blockmap_detection() {
        let mut inode = vec![0u8; 128];
        // EXTENTS flag set but no extent magic => unusable.
        inode[0x20..0x24].copy_from_slice(&FLAG_EXTENTS.to_le_bytes());
        assert!(!inode_has_blockmap(&inode));
        // A deleted extent root can retain its magic while empty.
        inode[0x28..0x2A].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
        assert!(!inode_has_blockmap(&inode));
        inode[0x2A..0x2C].copy_from_slice(&1u16.to_le_bytes());
        assert!(inode_has_blockmap(&inode));

        // Indirect (no extents) with a non-zero block pointer => usable.
        let mut indirect = vec![0u8; 128];
        indirect[0x28] = 1;
        assert!(inode_has_blockmap(&indirect));

        // Fully zeroed => unusable.
        assert!(!inode_has_blockmap(&[0u8; 128]));
    }

    #[test]
    fn journal_tags_basic() {
        let mut b = vec![0u8; 12]; // journal block header
        be_u32(&mut b, 6); // t_blocknr
        be_u16(&mut b, 0); // t_checksum
        be_u16(&mut b, 0x0008); // t_flags = LAST_TAG
        b.extend_from_slice(&[0u8; 16]); // UUID (no SAME_UUID)
        assert_eq!(parse_journal_tags(&b, false, false), vec![6]);
    }

    #[test]
    fn journal_tags_64bit() {
        let mut b = vec![0u8; 12];
        be_u32(&mut b, 6); // blocknr low
        be_u16(&mut b, 0);
        be_u16(&mut b, 0x0008); // LAST_TAG
        be_u32(&mut b, 0); // blocknr high
        b.extend_from_slice(&[0u8; 16]);
        assert_eq!(parse_journal_tags(&b, false, true), vec![6]);
    }

    #[test]
    fn journal_tags_csum_v3() {
        let mut b = vec![0u8; 12];
        be_u32(&mut b, 6); // blocknr
        be_u32(&mut b, 0x0000_0008); // flags = LAST_TAG
        be_u32(&mut b, 0); // blocknr high
        be_u32(&mut b, 0); // checksum
        b.extend_from_slice(&[0u8; 16]); // UUID
        assert_eq!(parse_journal_tags(&b, true, false), vec![6]);
    }

    #[test]
    fn journal_tags_same_uuid_chain() {
        let mut b = vec![0u8; 12];
        // First tag: SAME_UUID set (no trailing UUID), not last.
        be_u32(&mut b, 6);
        be_u16(&mut b, 0);
        be_u16(&mut b, 0x0002); // SAME_UUID
                                // Second tag: LAST_TAG, no SAME_UUID => trailing UUID.
        be_u32(&mut b, 7);
        be_u16(&mut b, 0);
        be_u16(&mut b, 0x0008); // LAST_TAG
        b.extend_from_slice(&[0u8; 16]);
        assert_eq!(parse_journal_tags(&b, false, false), vec![6, 7]);
    }
}
