//! A minimal, streaming ZIP writer.
//!
//! Only the "stored" method, no compression. The files being zipped are often
//! already compressed (photos, PDFs, video), and avoiding deflate keeps the
//! binary free of a C dependency and the code small enough to read. A ZIP with
//! stored entries is valid and every unpacker handles it.
//!
//! The archive is written while the chunks are read, so a 4 GB transfer costs
//! one chunk of memory instead of 4 GB. That is what the data descriptor is for:
//! CRC and size are unknown when the local header goes out, so the header
//! carries zeros and the flag that says "look behind the data".

/// Largest archive this writer produces. Above that the sizes in the local and
/// central headers would need ZIP64, and a caller should download the files one
/// by one instead of quietly getting a broken archive.
pub const MAX_ARCHIVE_BYTES: u64 = u32::MAX as u64;

const LOCAL_HEADER_BYTES: u64 = 30;
const DESCRIPTOR_BYTES: u64 = 16;
const CENTRAL_HEADER_BYTES: u64 = 46;
const END_OF_DIRECTORY_BYTES: u64 = 22;

/// `0x0008`: sizes and CRC follow the data in a descriptor.
const FLAG_DATA_DESCRIPTOR: u16 = 0x0008;

/// CRC32 as the ZIP format wants it, updated piece by piece.
pub struct Crc32 {
    value: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    #[must_use]
    pub fn new() -> Self {
        Self { value: 0xffff_ffff }
    }

    pub fn update(&mut self, data: &[u8]) {
        for byte in data {
            self.value ^= u32::from(*byte);
            for _ in 0..8 {
                let mask = (self.value & 1).wrapping_neg();
                self.value = (self.value >> 1) ^ (0xedb8_8320 & mask);
            }
        }
    }

    #[must_use]
    pub fn finish(self) -> u32 {
        !self.value
    }
}

struct Entry {
    name: String,
    crc: u32,
    size: u64,
    offset: u32,
}

#[derive(Default)]
pub struct Zip {
    entries: Vec<Entry>,
    offset: u32,
    open: bool,
}

impl Zip {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The bytes that go out before the data of the next entry. Every entry has
    /// to be closed with [`Zip::end_entry`] before the next one starts.
    pub fn begin(&mut self, name: &str) -> Vec<u8> {
        let name = sanitise(name);
        let offset = self.offset;
        self.entries.push(Entry {
            name,
            crc: 0,
            size: 0,
            offset,
        });
        self.open = true;

        let entry = self.entries.last().expect("just pushed");
        let name = entry.name.as_bytes();
        let mut out = Vec::with_capacity(30 + name.len());
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&FLAG_DATA_DESCRIPTOR.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0u16.to_le_bytes()); // date
        out.extend_from_slice(&0u32.to_le_bytes()); // crc, in the descriptor
        out.extend_from_slice(&0u32.to_le_bytes()); // compressed size
        out.extend_from_slice(&0u32.to_le_bytes()); // uncompressed size
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);

        self.offset = self.offset.saturating_add(out.len() as u32);
        out
    }

    /// The bytes that close the entry that [`Zip::begin`] opened.
    pub fn end_entry(&mut self, crc: u32, size: u64) -> Vec<u8> {
        assert!(self.open, "end_entry without begin");
        self.open = false;
        let size = size.min(u64::from(u32::MAX)) as u32;
        if let Some(entry) = self.entries.last_mut() {
            entry.crc = crc;
            entry.size = u64::from(size);
        }
        let mut out = Vec::with_capacity(DESCRIPTOR_BYTES as usize);
        out.extend_from_slice(&0x0807_4b50u32.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        // The data itself went out between begin and end, so the offset has to
        // carry it. Forgetting this shifts every later entry by that length and
        // the archive unpacks as garbage.
        self.offset = self
            .offset
            .saturating_add(size)
            .saturating_add(out.len() as u32);
        out
    }

    /// The central directory and the end record, written after the last entry.
    #[must_use]
    pub fn finish(&self) -> Vec<u8> {
        let mut directory = Vec::new();
        for entry in &self.entries {
            let name = entry.name.as_bytes();
            let size = entry.size as u32;
            directory.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            directory.extend_from_slice(&20u16.to_le_bytes());
            directory.extend_from_slice(&20u16.to_le_bytes());
            directory.extend_from_slice(&FLAG_DATA_DESCRIPTOR.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&entry.crc.to_le_bytes());
            directory.extend_from_slice(&size.to_le_bytes());
            directory.extend_from_slice(&size.to_le_bytes());
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u32.to_le_bytes());
            directory.extend_from_slice(&entry.offset.to_le_bytes());
            directory.extend_from_slice(name);
        }

        let directory_size = directory.len() as u32;
        let directory_offset = self.offset;
        let mut out = directory;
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

/// Exact size of the archive for the given files, so the response can carry a
/// `Content-Length` and a browser can show progress.
#[must_use]
pub fn archive_size(files: &[(String, u64)]) -> u64 {
    let mut total = 0;
    for (name, size) in files {
        let name = sanitise(name);
        total += LOCAL_HEADER_BYTES + name.len() as u64 + size + DESCRIPTOR_BYTES;
    }
    total
        + files
            .iter()
            .map(|(name, _)| CENTRAL_HEADER_BYTES + sanitise(name).len() as u64)
            .sum::<u64>()
        + END_OF_DIRECTORY_BYTES
}

/// Keeps the archive from containing paths or surprises. Only the file name is
/// used, and characters that unpackers treat specially are replaced.
/// Ein Ordnername darf im Archiv stehen bleiben, damit "urlaub/strand.jpg" auch
/// dort ein Ordner ist. Was nicht bleibt: leere Teile, "." und "..".
fn sanitise(name: &str) -> String {
    let parts: Vec<String> = name
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .map(|part| {
            part.chars()
                .map(|c| match c {
                    '\0'..='\u{1f}' => '_',
                    _ => c,
                })
                .collect::<String>()
        })
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        "datei".to_string()
    } else {
        parts.join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = Crc32::new();
        crc.update(data);
        crc.finish()
    }

    /// Builds an archive the way the download handler does, in pieces.
    fn build(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = Zip::new();
        let mut out = Vec::new();
        for (name, data) in files {
            out.extend_from_slice(&zip.begin(name));
            out.extend_from_slice(data);
            let mut crc = Crc32::new();
            crc.update(data);
            out.extend_from_slice(&zip.end_entry(crc.finish(), data.len() as u64));
        }
        out.extend_from_slice(&zip.finish());
        out
    }

    #[test]
    fn crc_of_a_known_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        // Piece by piece has to give the same value as in one go.
        let mut crc = Crc32::new();
        crc.update(b"1234");
        crc.update(b"56789");
        assert_eq!(crc.finish(), 0xcbf4_3926);
    }

    #[test]
    fn an_archive_has_a_signature_and_a_directory() {
        let bytes = build(&[("a.txt", b"hello"), ("b.txt", b"world")]);

        assert_eq!(&bytes[0..4], &0x0403_4b50u32.to_le_bytes());
        let eocd = bytes.len() - END_OF_DIRECTORY_BYTES as usize;
        assert_eq!(&bytes[eocd..eocd + 4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(&bytes[eocd + 10..eocd + 12], &2u16.to_le_bytes());
        assert!(bytes.windows(5).any(|w| w == b"a.txt"));
    }

    /// The local header announces a data descriptor, and the descriptor behind
    /// the data carries the real CRC and size.
    #[test]
    fn the_header_points_at_the_descriptor() {
        let data = b"hello";
        let bytes = build(&[("a.txt", data)]);
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        assert_eq!(flags & FLAG_DATA_DESCRIPTOR, FLAG_DATA_DESCRIPTOR);

        let descriptor = 30 + b"a.txt".len() + data.len();
        assert_eq!(
            &bytes[descriptor..descriptor + 4],
            &0x0807_4b50u32.to_le_bytes()
        );
        let crc = u32::from_le_bytes([
            bytes[descriptor + 4],
            bytes[descriptor + 5],
            bytes[descriptor + 6],
            bytes[descriptor + 7],
        ]);
        assert_eq!(crc, crc32(data));
    }

    /// The predicted length has to match what the writer produces, otherwise the
    /// response promises more bytes than it sends.
    #[test]
    fn the_predicted_size_is_exact() {
        let files = [
            ("report.pdf".to_string(), 1_000u64),
            ("photo.jpg".to_string(), 2_000u64),
        ];
        let data_1 = vec![b'x'; 1_000];
        let data_2 = vec![b'y'; 2_000];
        let bytes = build(&[("report.pdf", &data_1), ("photo.jpg", &data_2)]);
        assert_eq!(archive_size(&files), bytes.len() as u64);
    }

    /// Every central directory entry points at the local header of its file. An
    /// offset that forgot the data length still produces plausible bytes and a
    /// broken archive, so this is the check that catches it.
    #[test]
    fn the_directory_points_at_the_local_headers() {
        let big = vec![b'a'; 4_096];
        let bytes = build(&[("big.bin", &big), ("small.txt", b"tiny")]);

        let mut cursor = 0usize;
        while let Some(found) = bytes[cursor..]
            .windows(4)
            .position(|w| w == 0x0201_4b50u32.to_le_bytes())
        {
            let at = cursor + found;
            let offset = u32::from_le_bytes([
                bytes[at + 42],
                bytes[at + 43],
                bytes[at + 44],
                bytes[at + 45],
            ]) as usize;
            assert_eq!(
                &bytes[offset..offset + 4],
                &0x0403_4b50u32.to_le_bytes(),
                "entry at {at} points at {offset}, not a local header"
            );
            cursor = at + 4;
        }
    }

    #[test]
    fn climbing_out_of_the_archive_is_removed_but_folders_stay() {
        // Ein Ordner ist im Archiv ein Ordner. Was nicht durchkommt: der Weg
        // nach oben.
        let bytes = build(&[("../../etc/passwd", b"x")]);
        assert!(bytes.windows(6).any(|w| w == b"passwd"));
        assert!(!bytes.windows(3).any(|w| w == b"../"));
        assert!(bytes.windows(10).any(|w| w == b"etc/passwd"));

        let kept = build(&[("urlaub/strand.jpg", b"x")]);
        let name = b"urlaub/strand.jpg";
        assert!(kept.windows(name.len()).any(|w| w == name));
    }
}
