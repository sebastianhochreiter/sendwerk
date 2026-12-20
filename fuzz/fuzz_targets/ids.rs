#![no_main]
use libfuzzer_sys::fuzz_target;
use sendwerk_core::{FileId, TransferId};

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else { return };
    if let Ok(id) = input.parse::<TransferId>() {
        assert_eq!(id.to_string().parse::<TransferId>().unwrap(), id);
    }
    if let Ok(id) = input.parse::<FileId>() {
        assert_eq!(id.to_string().parse::<FileId>().unwrap(), id);
    }
});
