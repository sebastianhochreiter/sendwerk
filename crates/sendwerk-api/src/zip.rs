//! A minimal ZIP writer.
//!
//! Only the "stored" method, no compression. The files being zipped are often
//! already compressed (photos, PDFs, video), and avoiding deflate keeps the
//! binary free of a C dependency and the code small enough to read. A ZIP with
//! stored entries is valid and every unpacker handles it.

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

struct Entry {
    name: String,
    data: Vec<u8>,
}

#[derive(Default)]
pub struct Zip {
    entries: Vec<Entry>,
}

impl Zip {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: &str, data: Vec<u8>) {
        self.entries.push(Entry {
            name: sanitise(name),
            data,
        });
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Writes the archive. Offsets are tracked while writing so the central
    /// directory can point at the local headers.
    pub fn finish(self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();

        for entry in &self.entries {
            let offset = out.len() as u32;
            let crc = crc32(&entry.data);
            let size = entry.data.len() as u32;
            let name = entry.name.as_bytes();

            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes()); // time
            out.extend_from_slice(&0u16.to_le_bytes()); // date
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(&entry.data);

            directory.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            directory.extend_from_slice(&20u16.to_le_bytes());
            directory.extend_from_slice(&20u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&crc.to_le_bytes());
            directory.extend_from_slice(&size.to_le_bytes());
            directory.extend_from_slice(&size.to_le_bytes());
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u32.to_le_bytes());
            directory.extend_from_slice(&offset.to_le_bytes());
            directory.extend_from_slice(name);
        }

        let directory_offset = out.len() as u32;
        let directory_size = directory.len() as u32;
        out.extend_from_slice(&directory);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(self.entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&directory_size.to_le_bytes());
        out.extend_from_slice(&directory_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
}

/// Keeps the archive from containing paths or surprises. Only the file name is
/// used, and characters that unpackers treat specially are replaced.
fn sanitise(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '\0'..='\u{1f}' => '_',
            _ => c,
        })
        .collect();
    if cleaned.is_empty() {
        "datei".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_of_a_known_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn an_archive_has_a_signature_and_a_directory() {
        let mut zip = Zip::new();
        zip.add("a.txt", b"hello".to_vec());
        zip.add("b.txt", b"world".to_vec());
        let bytes = zip.finish();

        assert_eq!(&bytes[0..4], &0x0403_4b50u32.to_le_bytes());
        assert_eq!(&bytes[bytes.len() - 22..bytes.len() - 18], &0x0605_4b50u32.to_le_bytes());
        assert!(bytes.windows(5).any(|w| w == b"a.txt"));
    }

    #[test]
    fn paths_are_stripped_from_names() {
        let mut zip = Zip::new();
        zip.add("../../etc/passwd", b"x".to_vec());
        let bytes = zip.finish();
        assert!(bytes.windows(6).any(|w| w == b"passwd"));
        assert!(!bytes.windows(3).any(|w| w == b"../"));
    }
}
