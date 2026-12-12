//! Chunk arithmetic.
//!
//! A file is split into fixed size chunks. The client uploads them in any
//! order and the server needs to be able to answer three questions without
//! keeping the whole file in memory: how many chunks are there, at which byte
//! does chunk `i` start, and how many bytes does it hold.

/// Default chunk size used by the FileSender client, 5 MiB.
pub const DEFAULT_CHUNK_SIZE: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChunkError {
    #[error("chunk size must be greater than zero")]
    ZeroChunkSize,
    #[error("chunk index {index} is outside a grid of {chunks} chunks")]
    IndexOutOfRange { index: u64, chunks: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkGrid {
    chunk_size: u64,
    total_size: u64,
}

impl ChunkGrid {
    pub fn new(chunk_size: u64, total_size: u64) -> Result<Self, ChunkError> {
        if chunk_size == 0 {
            return Err(ChunkError::ZeroChunkSize);
        }
        Ok(Self {
            chunk_size,
            total_size,
        })
    }

    /// A grid from stored values. Falls back to the default chunk size when the
    /// stored value is zero, so a corrupt row cannot make a transfer unreadable.
    #[must_use]
    pub fn with_chunk_size(chunk_size: u64, total_size: u64) -> Self {
        Self {
            chunk_size: if chunk_size == 0 {
                DEFAULT_CHUNK_SIZE
            } else {
                chunk_size
            },
            total_size,
        }
    }

    /// A grid with the default chunk size.
    pub fn with_default_chunk_size(total_size: u64) -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            total_size,
        }
    }

    #[must_use]
    pub fn chunk_size(&self) -> u64 {
        self.chunk_size
    }

    #[must_use]
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    /// Number of chunks. An empty file has no chunks to upload.
    #[must_use]
    pub fn chunk_count(&self) -> u64 {
        if self.total_size == 0 {
            0
        } else {
            self.total_size.div_ceil(self.chunk_size)
        }
    }

    /// Byte offset of a chunk inside the file.
    pub fn offset(&self, index: u64) -> Result<u64, ChunkError> {
        if index >= self.chunk_count() {
            return Err(ChunkError::IndexOutOfRange {
                index,
                chunks: self.chunk_count(),
            });
        }
        Ok(index * self.chunk_size)
    }

    /// Number of bytes in a chunk. The last chunk is usually shorter.
    pub fn chunk_len(&self, index: u64) -> Result<u64, ChunkError> {
        let offset = self.offset(index)?;
        Ok((self.total_size - offset).min(self.chunk_size))
    }

    /// Every index in the grid, in order.
    pub fn indices(&self) -> impl Iterator<Item = u64> + '_ {
        0..self.chunk_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_grid_matches_the_client() {
        let grid = ChunkGrid::with_default_chunk_size(11 * 1024 * 1024);
        assert_eq!(grid.chunk_size(), 5_242_880);
        assert_eq!(grid.chunk_count(), 3);
    }

    #[test]
    fn last_chunk_carries_the_remainder() {
        let grid = ChunkGrid::new(1_000, 2_500).expect("valid grid");
        assert_eq!(grid.chunk_count(), 3);
        assert_eq!(grid.chunk_len(0).expect("chunk 0"), 1_000);
        assert_eq!(grid.chunk_len(1).expect("chunk 1"), 1_000);
        assert_eq!(grid.chunk_len(2).expect("chunk 2"), 500);
        assert_eq!(grid.offset(2).expect("offset 2"), 2_000);
    }

    #[test]
    fn an_exact_multiple_has_no_short_tail() {
        let grid = ChunkGrid::new(1_000, 3_000).expect("valid grid");
        assert_eq!(grid.chunk_count(), 3);
        assert_eq!(grid.chunk_len(2).expect("chunk 2"), 1_000);
    }

    #[test]
    fn an_empty_file_has_no_chunks() {
        let grid = ChunkGrid::with_default_chunk_size(0);
        assert_eq!(grid.chunk_count(), 0);
        assert!(grid.offset(0).is_err());
    }

    #[test]
    fn a_zero_chunk_size_is_rejected() {
        assert_eq!(ChunkGrid::new(0, 10), Err(ChunkError::ZeroChunkSize));
    }

    #[test]
    fn one_byte_past_the_end_is_rejected() {
        let grid = ChunkGrid::new(1_000, 1_000).expect("valid grid");
        assert!(matches!(
            grid.chunk_len(1),
            Err(ChunkError::IndexOutOfRange {
                index: 1,
                chunks: 1
            })
        ));
    }

    #[test]
    fn a_single_byte_file_is_one_chunk() {
        let grid = ChunkGrid::new(1_000, 1).expect("valid grid");
        assert_eq!(grid.chunk_count(), 1);
        assert_eq!(grid.chunk_len(0).expect("chunk 0"), 1);
    }

    #[test]
    fn indices_cover_the_grid() {
        let grid = ChunkGrid::new(10, 35).expect("valid grid");
        assert_eq!(grid.indices().collect::<Vec<_>>(), vec![0, 1, 2, 3]);
    }
}
