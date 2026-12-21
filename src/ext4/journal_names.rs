//! Discover ext4 names from committed, checksummed JBD2 directory leaf blocks.

use super::{
    be32, inode_dtime, inode_generation, inode_has_blockmap, inode_links, inode_mode,
    sanitize_component, Source, Volume, JBD2_DESCRIPTOR_BLOCK, JBD2_FLAG_LAST_TAG,
    JBD2_FLAG_SAME_UUID, JBD2_INCOMPAT_64BIT, JBD2_INCOMPAT_CSUM_V3, JBD2_MAGIC, MODE_FMT,
    MODE_REG,
};
use anyhow::{bail, Result};
use std::collections::{btree_map::Entry, BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const COMMIT_BLOCK: u32 = 2;
const SUPERBLOCK_V2: u32 = 4;
const REVOKE_BLOCK: u32 = 5;
const FLAG_ESCAPE: u32 = 1;
const INCOMPAT_REVOKE: u32 = 1;
const INCOMPAT_ASYNC_COMMIT: u32 = 4;

#[derive(Default)]
pub(super) struct DirectoryBlocks(HashMap<u64, DirectoryBlock>);

struct DirectoryBlock {
    path: Rc<Path>,
    checksum_seed: u32,
}

impl DirectoryBlocks {
    pub(super) fn insert_leaves(
        &mut self,
        path: &Path,
        checksum_seed: u32,
        blocks: &[u64],
        bytes: &[u8],
        block_size: usize,
    ) {
        let path: Rc<Path> = Rc::from(path);
        for (&block, data) in blocks.iter().zip(bytes.chunks_exact(block_size)) {
            if block != 0 && directory_leaf(data, checksum_seed).is_some() {
                self.0.entry(block).or_insert_with(|| DirectoryBlock {
                    path: Rc::clone(&path),
                    checksum_seed,
                });
            }
        }
    }
}

struct Journal<'a> {
    volume: &'a Volume,
    source: &'a Source,
    blocks: Vec<u64>,
    first: usize,
    end: usize,
    uuid: [u8; 16],
    seed: u32,
    is_64bit: bool,
}

struct Tag {
    index: usize,
    checksum: u32,
    escaped: bool,
}

struct Transaction {
    sequence: u32,
    tags: HashMap<u64, Tag>,
    revoked: HashSet<u64>,
}

impl<'a> Journal<'a> {
    fn open(volume: &'a Volume, source: &'a Source) -> Result<Option<Self>> {
        let blocks = volume.journal_blocks(source)?;
        let Some(&superblock) = blocks.first().filter(|&&block| block != 0) else {
            return Ok(None);
        };
        let data = volume.read_block(source, superblock)?;
        let Some(header) = data.get(..1024) else {
            return Ok(None);
        };
        let first = be32(header, 0x14) as usize;
        let end = be32(header, 0x10) as usize;
        let features = be32(header, 0x28);
        let supported =
            JBD2_INCOMPAT_CSUM_V3 | JBD2_INCOMPAT_64BIT | INCOMPAT_REVOKE | INCOMPAT_ASYNC_COMMIT;
        if be32(header, 0) != JBD2_MAGIC
            || be32(header, 4) != SUPERBLOCK_V2
            || u64::from(be32(header, 0x0C)) != volume.block_size
            || first == 0
            || first >= end
            || end > blocks.len()
            || features & JBD2_INCOMPAT_CSUM_V3 == 0
            || features & !supported != 0
            || header[0x50] != 4
            || !zeroed_checksum(header, 0xFC, u32::MAX)
        {
            return Ok(None);
        }
        let mut uuid = [0; 16];
        uuid.copy_from_slice(&header[0x30..0x40]);
        Ok(Some(Self {
            volume,
            source,
            blocks,
            first,
            end,
            uuid,
            seed: crc32c(u32::MAX, &uuid),
            is_64bit: features & JBD2_INCOMPAT_64BIT != 0,
        }))
    }

    fn read(&self, index: usize) -> Result<Vec<u8>> {
        let block = self.blocks[index];
        if block == 0 {
            bail!("hole in the ext4 journal");
        }
        let data = self.volume.read_block(self.source, block)?;
        if data.len() as u64 != self.volume.block_size {
            bail!("short read of an ext4 journal block");
        }
        Ok(data)
    }

    fn advance(&self, index: usize) -> usize {
        if index + 1 == self.end {
            self.first
        } else {
            index + 1
        }
    }

    fn transaction(
        &self,
        start: usize,
        mut block: Vec<u8>,
    ) -> Result<Option<(usize, Transaction)>> {
        let sequence = be32(&block, 8);
        let mut transaction = Transaction {
            sequence,
            tags: HashMap::new(),
            revoked: HashSet::new(),
        };
        let mut index = start;
        loop {
            if be32(&block, 0) != JBD2_MAGIC || be32(&block, 8) != sequence {
                return Ok(None);
            }
            match be32(&block, 4) {
                JBD2_DESCRIPTOR_BLOCK => {
                    let end = block.len() - 4;
                    if !zeroed_checksum(&block, end, self.seed) {
                        return Ok(None);
                    }
                    let mut position = 12;
                    loop {
                        if position + 16 > end {
                            return Ok(None);
                        }
                        let number = u64::from(be32(&block, position))
                            | (u64::from(be32(&block, position + 8)) << 32);
                        let flags = be32(&block, position + 4);
                        let checksum = be32(&block, position + 12);
                        position += 16;
                        if flags & JBD2_FLAG_SAME_UUID == 0 {
                            if position + 16 > end || block[position..position + 16] != self.uuid {
                                return Ok(None);
                            }
                            position += 16;
                        }
                        if flags & !(FLAG_ESCAPE | JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG) != 0
                            || number >= self.volume.total_blocks
                            || (!self.is_64bit && number > u64::from(u32::MAX))
                        {
                            return Ok(None);
                        }
                        index = self.advance(index);
                        if index == start {
                            return Ok(None);
                        }
                        let tag = Tag {
                            index,
                            checksum,
                            escaped: flags & FLAG_ESCAPE != 0,
                        };
                        if transaction.tags.insert(number, tag).is_some() {
                            return Ok(None);
                        }
                        if flags & JBD2_FLAG_LAST_TAG != 0 {
                            break;
                        }
                    }
                }
                REVOKE_BLOCK => {
                    let count = be32(&block, 12) as usize;
                    let width = if self.is_64bit { 8 } else { 4 };
                    if !(16..=block.len() - 4).contains(&count)
                        || (count - 16) % width != 0
                        || !zeroed_checksum(&block, block.len() - 4, self.seed)
                    {
                        return Ok(None);
                    }
                    for entry in block[16..count].chunks_exact(width) {
                        let number = if width == 8 {
                            (u64::from(be32(entry, 0)) << 32) | u64::from(be32(entry, 4))
                        } else {
                            u64::from(be32(entry, 0))
                        };
                        transaction.revoked.insert(number);
                    }
                }
                COMMIT_BLOCK if zeroed_checksum(&block, 16, self.seed) => {
                    return Ok(Some((index, transaction)));
                }
                _ => return Ok(None),
            }
            index = self.advance(index);
            if index == start {
                return Ok(None);
            }
            block = self.read(index)?;
        }
    }

    fn checked_payload(&self, tag: &Tag, sequence_seed: u32) -> Result<Option<Vec<u8>>> {
        let mut data = self.read(tag.index)?;
        if crc32c(sequence_seed, &data) != tag.checksum {
            return Ok(None);
        }
        if tag.escaped {
            data[..4].copy_from_slice(&JBD2_MAGIC.to_be_bytes());
        }
        Ok(Some(data))
    }

    fn scan(&self, mut visit: impl FnMut(&Transaction) -> Result<()>) -> Result<()> {
        let mut index = self.first;
        while index < self.end {
            let block = self.read(index)?;
            let start = index;
            index += 1;
            if be32(&block, 0) != JBD2_MAGIC || be32(&block, 4) != JBD2_DESCRIPTOR_BLOCK {
                continue;
            }
            if let Some((commit, transaction)) = self.transaction(start, block)? {
                visit(&transaction)?;
                index = if commit < start { self.end } else { commit + 1 };
            }
        }
        Ok(())
    }

    fn valid_payloads(&self, transaction: &Transaction) -> Result<bool> {
        let seed = crc32c(self.seed, &transaction.sequence.to_be_bytes());
        for tag in transaction.tags.values() {
            if self.checked_payload(tag, seed)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

struct HistoricalName {
    first_sequence: u32,
    path: PathBuf,
    generation: u32,
    extent_inode: Option<(u32, Vec<u8>)>,
}

pub(super) type Candidate = (PathBuf, Option<Vec<u8>>);

pub(super) fn find(
    volume: &Volume,
    source: &Source,
    directories: &DirectoryBlocks,
    known_names: &BTreeMap<u32, PathBuf>,
) -> Result<Vec<Candidate>> {
    eprintln!("journal-debug: directory leaves {}", directories.0.len());
    if directories.0.is_empty() {
        return Ok(Vec::new());
    }
    let Some(journal) = Journal::open(volume, source)? else {
        eprintln!("journal-debug: journal header rejected");
        return Ok(Vec::new());
    };
    let mut names = BTreeMap::<u32, Option<HistoricalName>>::new();
    journal.scan(|transaction| {
        eprintln!(
            "journal-debug: committed transaction {} ({} tags)",
            transaction.sequence,
            transaction.tags.len()
        );
        for (ino, candidate) in names_in_transaction(&journal, transaction, directories)? {
            if known_names.contains_key(&ino) {
                continue;
            }
            match names.entry(ino) {
                Entry::Vacant(slot) => {
                    slot.insert(Some(candidate));
                }
                Entry::Occupied(mut slot) => {
                    if let Some(previous) = slot.get_mut() {
                        if previous.path != candidate.path {
                            // The retained history cannot identify a unique path.
                            slot.insert(None);
                        } else if older(candidate.first_sequence, previous.first_sequence) {
                            previous.first_sequence = candidate.first_sequence;
                        }
                    }
                }
            }
        }
        Ok(())
    })?;
    let mut names: BTreeMap<_, _> = names
        .into_iter()
        .filter_map(|(ino, name)| Some((ino, name?)))
        .collect();
    find_extent_history(&journal, &mut names)?;
    Ok(names
        .into_values()
        .map(|entry| (entry.path, entry.extent_inode.map(|(_, inode)| inode)))
        .collect())
}

fn older(sequence: u32, other: u32) -> bool {
    (sequence.wrapping_sub(other) as i32) < 0
}

fn find_extent_history(
    journal: &Journal<'_>,
    names: &mut BTreeMap<u32, HistoricalName>,
) -> Result<()> {
    let mut targets = HashMap::<u64, Vec<(u32, usize)>>::new();
    for &ino in names.keys() {
        if let Some((block, offset)) = journal.volume.inode_block(ino) {
            targets.entry(block).or_default().push((ino, offset));
        }
    }
    if targets.is_empty() {
        return Ok(());
    }
    journal.scan(|transaction| {
        if !transaction
            .tags
            .keys()
            .any(|block| targets.contains_key(block))
            || !journal.valid_payloads(transaction)?
        {
            return Ok(());
        }
        let seed = crc32c(journal.seed, &transaction.sequence.to_be_bytes());
        for (block, tag) in &transaction.tags {
            let Some(entries) = targets
                .get(block)
                .filter(|_| !transaction.revoked.contains(block))
            else {
                continue;
            };
            let Some(page) = journal.checked_payload(tag, seed)? else {
                continue;
            };
            for &(ino, offset) in entries {
                let Some(name) = names.get_mut(&ino) else {
                    continue;
                };
                let Some(inode) = page.get(offset..offset + journal.volume.inode_size as usize)
                else {
                    continue;
                };
                if older(transaction.sequence, name.first_sequence)
                    || name
                        .extent_inode
                        .as_ref()
                        .is_some_and(|(sequence, _)| !older(*sequence, transaction.sequence))
                    || !allocated_inode(inode, name.generation)
                    || !inode_has_blockmap(inode)
                    || super::reg_size(inode) == 0
                {
                    continue;
                }
                name.extent_inode = Some((transaction.sequence, inode.to_vec()));
            }
        }
        Ok(())
    })
}

fn names_in_transaction(
    journal: &Journal<'_>,
    transaction: &Transaction,
    directories: &DirectoryBlocks,
) -> Result<Vec<(u32, HistoricalName)>> {
    let directories_in_transaction: Vec<_> = transaction
        .tags
        .keys()
        .filter_map(|block| directories.0.get(block).map(|directory| (block, directory)))
        .filter(|(block, _)| !transaction.revoked.contains(*block))
        .collect();
    eprintln!(
        "journal-debug: matching directory blocks {}",
        directories_in_transaction.len()
    );
    if directories_in_transaction.is_empty() || !journal.valid_payloads(transaction)? {
        return Ok(Vec::new());
    }
    let sequence_seed = crc32c(journal.seed, &transaction.sequence.to_be_bytes());
    let mut names = Vec::new();
    for (number, directory) in directories_in_transaction {
        let Some(data) = journal.checked_payload(&transaction.tags[number], sequence_seed)? else {
            continue;
        };
        let Some(entries) =
            directory_leaf(&data, directory.checksum_seed).and_then(regular_entries)
        else {
            eprintln!("journal-debug: historical directory leaf rejected");
            continue;
        };
        for (ino, name) in entries {
            eprintln!("journal-debug: checking inode {ino}");
            if let Some(generation) = matching_generation(journal, transaction, sequence_seed, ino)?
            {
                names.push((
                    ino,
                    HistoricalName {
                        first_sequence: transaction.sequence,
                        path: directory.path.join(name),
                        generation,
                        extent_inode: None,
                    },
                ));
            }
        }
    }
    Ok(names)
}

fn matching_generation(
    journal: &Journal<'_>,
    transaction: &Transaction,
    sequence_seed: u32,
    ino: u32,
) -> Result<Option<u32>> {
    let volume = journal.volume;
    let Some((block, offset)) = volume.inode_block(ino) else {
        return Ok(None);
    };
    let Some(tag) = transaction
        .tags
        .get(&block)
        .filter(|_| !transaction.revoked.contains(&block))
    else {
        return Ok(None);
    };
    let Some(live) = volume.read_inode(journal.source, ino)? else {
        return Ok(None);
    };
    if inode_mode(&live) & MODE_FMT != MODE_REG
        || inode_links(&live) != 0
        || inode_dtime(&live) == 0
    {
        return Ok(None);
    }
    let Some(historical) = journal.checked_payload(tag, sequence_seed)? else {
        return Ok(None);
    };
    let Some(inode) = historical.get(offset..offset + volume.inode_size as usize) else {
        return Ok(None);
    };
    let generation = inode_generation(&live);
    Ok(allocated_inode(inode, generation).then_some(generation))
}

fn allocated_inode(inode: &[u8], generation: u32) -> bool {
    inode_generation(inode) == generation
        && inode_mode(inode) & MODE_FMT == MODE_REG
        && inode_links(inode) > 0
        && inode_dtime(inode) == 0
}

fn directory_leaf(data: &[u8], seed: u32) -> Option<&[u8]> {
    let end = data.len().checked_sub(12)?;
    let tail = &data[end..];
    let checksum = u32::from_le_bytes([tail[8], tail[9], tail[10], tail[11]]);
    (tail[..8] == [0, 0, 0, 0, 12, 0, 0, 0xDE] && crc32c(seed, &data[..end]) == checksum)
        .then_some(&data[..end])
}

fn regular_entries(mut data: &[u8]) -> Option<Vec<(u32, &str)>> {
    let mut entries = Vec::new();
    while !data.is_empty() {
        let header = data.get(..8)?;
        let ino = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let length = usize::from(u16::from_le_bytes([header[4], header[5]]));
        let name_len = usize::from(header[6]);
        let record = data.get(..length)?;
        if length % 4 != 0 || length < 8 + name_len {
            return None;
        }
        if ino != 0 && header[7] == 1 && name_len != 0 {
            if let Ok(name) = std::str::from_utf8(&record[8..8 + name_len]) {
                if sanitize_component(name) == name {
                    entries.push((ino, name));
                }
            }
        }
        data = &data[length..];
    }
    Some(entries)
}

fn zeroed_checksum(data: &[u8], offset: usize, seed: u32) -> bool {
    let crc = crc32c(crc32c(seed, &data[..offset]), &[0; 4]);
    crc32c(crc, &data[offset + 4..]) == be32(data, offset)
}

const fn crc32c_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0x82F6_3B78 & 0u32.wrapping_sub(crc & 1));
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

pub(super) fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = crc32c_table();
    for &byte in data {
        crc = TABLE[((crc as u8) ^ byte) as usize] ^ (crc >> 8);
    }
    crc
}
