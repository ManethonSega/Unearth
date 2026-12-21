//! Content search for ext4 text whose historical block map did not survive.

use std::path::Component;
use std::str::FromStr;

use super::*;

const MAX_VOLUME: u64 = 512 * 1024 * 1024;
const MAX_REFERENCES: usize = 16;
const MAX_BASENAME: usize = 128;
const FIRST_MENTION_LIMIT: usize = 256;

/// The independently known relative path, byte length, and SHA-256 of a file.
#[derive(Clone, Debug)]
pub struct CorrelationReference {
    path: PathBuf,
    size: usize,
    digest: [u8; 32],
}

impl FromStr for CorrelationReference {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let mut fields = value.rsplitn(3, ':');
        let (Some(hex), Some(size), Some(path)) = (fields.next(), fields.next(), fields.next())
        else {
            bail!("use PATH:SIZE:SHA256 for a correlation reference");
        };
        let path = PathBuf::from(path);
        let name = crate::recover::file_name_of(&path).as_bytes();
        if !path.components().all(|c| matches!(c, Component::Normal(_)))
            || !(5..=MAX_BASENAME).contains(&name.len())
            || !name.ends_with(b".txt")
            || !name.iter().copied().all(filename_byte)
        {
            bail!("correlation reference needs a relative path with a supported .txt basename");
        }
        let size = size.parse::<usize>()?;
        if size == 0 || size > 65536 {
            bail!("correlation reference size must be between 1 and 65536 bytes");
        }
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("correlation reference SHA-256 must contain exactly 64 hexadecimal digits");
        }
        let mut digest = [0; 32];
        for (i, byte) in digest.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?;
        }
        Ok(Self { path, size, digest })
    }
}

impl CorrelationReference {
    pub fn validate(references: &[Self]) -> Result<()> {
        if references.len() > MAX_REFERENCES {
            bail!("at most {MAX_REFERENCES} correlation references are supported");
        }
        let mut seen = HashSet::new();
        for reference in references {
            if !seen.insert(&reference.path) {
                bail!(
                    "duplicate correlation reference for {}",
                    reference.path.display()
                );
            }
        }
        Ok(())
    }

    fn matches(&self, block: &[u8]) -> bool {
        let data = &block[..self.size];
        let name = crate::recover::file_name_of(&self.path).as_bytes();
        repeated_basename(data, name) && crate::hash::digest(data) == self.digest
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    None,
    Unique(u64),
    Ambiguous,
}

impl Volume {
    pub(super) fn correlate_missing_text(
        &self,
        src: &Source,
        out_dir: &Path,
        opts: &RecoverOptions,
        missing: Vec<PathBuf>,
        references: &[CorrelationReference],
        stats: &mut RecoverStats,
    ) -> Result<()> {
        let mut matches: Vec<_> = references
            .iter()
            .filter(|reference| {
                reference.size as u64 <= self.block_size
                    && missing
                        .iter()
                        .filter(|path| **path == reference.path)
                        .take(2)
                        .count()
                        == 1
            })
            .map(|reference| (reference, Match::None))
            .collect();
        if !matches.is_empty()
            && self.clean
            && !self.bigalloc
            && self.size() <= MAX_VOLUME
            && opts.time_ok(None)
        {
            self.scan_correlated(src, &mut matches)?;
        }
        let mut data = Vec::new();
        for path in missing {
            if !opts.name_ok(crate::recover::file_name_of(&path)) {
                continue;
            }
            let Some(&(reference, Match::Unique(block))) =
                matches.iter().find(|(reference, _)| reference.path == path)
            else {
                stats.record_skipped(path, 0);
                continue;
            };
            let size = reference.size as u64;
            if !opts.size_ok(size) {
                continue;
            }
            if !self.candidate_blocks_are_free(src, &[block]) {
                stats.record_skipped(path, size);
                continue;
            }
            self.read_block_into(src, block, &mut data)?;
            let Some(payload) = data.get(..reference.size) else {
                stats.record_skipped(path, size);
                continue;
            };
            if crate::hash::digest(payload) != reference.digest {
                stats.record_skipped(path, size);
                continue;
            }
            if opts.dry_run {
                stats.record_correlated(path, size, None);
                continue;
            }
            let target = unique_path(out_dir, &path);
            let parent = target
                .parent()
                .ok_or_else(|| anyhow::anyhow!("missing output directory"))?;
            fs::create_dir_all(parent)?;
            let mut out = HashingWriter::new(tempfile::NamedTempFile::new_in(parent)?);
            out.write_all(payload)?;
            let (path, digest) =
                crate::recover::publish_file(out, size, out_dir, &target, (None, None))?;
            stats.record_correlated(path, size, Some(digest));
        }
        Ok(())
    }

    fn scan_correlated(
        &self,
        src: &Source,
        matches: &mut [(&CorrelationReference, Match)],
    ) -> Result<()> {
        const CHUNK: usize = 1024 * 1024;
        let block_size = self.block_size as usize;
        let mut buffer = vec![0; CHUNK];
        let mut matched = Vec::with_capacity(matches.len());
        for (start, length) in self.free_extents_inner(src, true)? {
            let end = start
                .checked_add(length)
                .ok_or_else(|| anyhow::anyhow!("free extent overflow"))?;
            let mut pos = start;
            while pos < end {
                let size = (end - pos).min(CHUNK as u64) as usize;
                if src.read_at(pos, &mut buffer[..size])? != size {
                    bail!("short read during missing-text correlation");
                }
                for (i, block) in buffer[..size].chunks_exact(block_size).enumerate() {
                    // A supported basename always has a dot in its first mention.
                    let prefix = block.len().min(FIRST_MENTION_LIMIT + MAX_BASENAME);
                    if !block[..prefix].contains(&b'.') {
                        continue;
                    }
                    matched.clear();
                    for (candidate, (reference, _)) in matches.iter().enumerate() {
                        if reference.matches(block) {
                            matched.push(candidate);
                        }
                    }
                    let physical = (pos - self.offset) / self.block_size + i as u64;
                    for &candidate in &matched {
                        let state = &mut matches[candidate].1;
                        *state = if matched.len() == 1 && *state == Match::None {
                            Match::Unique(physical)
                        } else {
                            Match::Ambiguous
                        };
                    }
                    if !matched.is_empty()
                        && matches.iter().all(|(_, hit)| *hit == Match::Ambiguous)
                    {
                        return Ok(());
                    }
                }
                pos += size as u64;
            }
        }
        Ok(())
    }
}

fn filename_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"._-".contains(&byte)
}

fn repeated_basename(data: &[u8], name: &[u8]) -> bool {
    let mut offset = 0;
    let mut seen = false;
    for token in data.split(|&byte| !filename_byte(byte)) {
        if token == name {
            if seen {
                return true;
            }
            seen = true;
        }
        offset += token.len() + 1;
        if !seen && offset >= FIRST_MENTION_LIMIT {
            break;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_exact_token_matches_only() {
        let name = b"orchid.txt";
        assert!(repeated_basename(b"File orchid.txt\nEnd orchid.txt", name));
        assert!(!repeated_basename(b"old-orchid.txt\n orchid.txt.old", name));
        assert!(!repeated_basename(b"A single orchid.txt mention", name));
        let mut late = vec![b' '; FIRST_MENTION_LIMIT];
        late.extend_from_slice(b"orchid.txt orchid.txt");
        assert!(!repeated_basename(&late, name));
    }
}
