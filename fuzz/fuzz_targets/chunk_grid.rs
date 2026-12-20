#![no_main]
use libfuzzer_sys::fuzz_target;
use sendwerk_core::ChunkGrid;

fuzz_target!(|data: [u8; 24]| {
    let n = |start: usize| u64::from_le_bytes(data[start..start + 8].try_into().unwrap());
    let (size, total, index) = (n(0), n(8), n(16));
    let Ok(grid) = ChunkGrid::new(size, total) else {
        assert_eq!(size, 0);
        return;
    };
    let count = grid.chunk_count();
    assert_eq!(count as u128, (total as u128).div_ceil(size as u128));
    for i in [index, 0, count.saturating_sub(1), count] {
        if i >= count {
            assert!(grid.offset(i).is_err());
            assert!(grid.chunk_len(i).is_err());
        } else {
            let offset = grid.offset(i).unwrap();
            let len = grid.chunk_len(i).unwrap();
            assert!(offset < total && len > 0 && len <= size);
            assert!(len <= total - offset);
            assert_eq!(offset as u128, i as u128 * size as u128);
        }
    }
});
