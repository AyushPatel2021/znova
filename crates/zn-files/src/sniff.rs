//! The type of a file, from its content only (docs/decisions.md 7.8 "Type from the content"): our own
//! table of magic numbers and structure, never the client's declared type. Read from the spool file
//! once the body is in, at most `ZN_FILES_SNIFF_BYTES` from its start (a JPEG frame header behind
//! large metadata, an ID3 tag, a zip's later entries are walked by seeking, never held in memory).
//!
//! A type found, possibly without an image's size when its header lies past the cap, is
//! [`Kind::Known`]. Content that is none of the known types (HTML among them) is [`Kind::Unknown`],
//! served as `application/octet-stream` and refused by a field's `mime` list. A header still being
//! looked for when the cap was reached (or a zip whose entries cannot be walked from the front) is
//! [`Kind::Undecided`]: stored with the provisional type `application/octet-stream`, never refused
//! here, and left to the check job (build step 6).

use std::io;

/// What the content is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// One of the types of [`crate::types`].
    Known(&'static str),
    /// None of them.
    Unknown,
    /// The cap was reached before the content could be told.
    Undecided,
}

/// What the head of a file shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sniffed {
    pub kind: Kind,
    /// An image's width and height, when its header was found.
    pub image: Option<(u64, u64)>,
}

impl Sniffed {
    const fn known(t: &'static str) -> Self {
        Self {
            kind: Kind::Known(t),
            image: None,
        }
    }

    const fn of(kind: Kind) -> Self {
        Self { kind, image: None }
    }

    /// The type stored on the blob: the known type, else `application/octet-stream`.
    #[must_use]
    pub fn mime(&self) -> &'static str {
        match self.kind {
            Kind::Known(t) => t,
            Kind::Unknown | Kind::Undecided => OCTET_STREAM,
        }
    }
}

/// The type of anything not recognised.
pub const OCTET_STREAM: &str = "application/octet-stream";
pub const PNG: &str = "image/png";
pub const JPEG: &str = "image/jpeg";
pub const GIF: &str = "image/gif";
pub const WEBP: &str = "image/webp";
pub const SVG: &str = "image/svg+xml";
pub const PDF: &str = "application/pdf";
pub const ZIP: &str = "application/zip";
pub const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
pub const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
pub const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";
pub const ODT: &str = "application/vnd.oasis.opendocument.text";
pub const ODS: &str = "application/vnd.oasis.opendocument.spreadsheet";
pub const ODP: &str = "application/vnd.oasis.opendocument.presentation";
pub const MP4: &str = "video/mp4";
pub const QUICKTIME: &str = "video/quicktime";
pub const WEBM: &str = "video/webm";
pub const MP3: &str = "audio/mpeg";
pub const WAV: &str = "audio/wav";
pub const OGG: &str = "audio/ogg";
pub const JSON: &str = "application/json";
pub const XML: &str = "application/xml";
pub const TEXT: &str = "text/plain";

/// How much of the start the text rules read.
const TEXT_BYTES: u64 = 64 * 1024;

/// Bytes read at an offset: the spool file (`FileExt::read_at`), or a slice in tests.
pub trait ReadAt {
    /// The file's length.
    fn size(&self) -> u64;
    /// Fills `buf` from `offset` as far as the file goes; the count read.
    ///
    /// # Errors
    /// The I/O error of the read.
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
}

impl ReadAt for [u8] {
    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.len());
        let n = buf.len().min(self.len() - start);
        buf[..n].copy_from_slice(&self[start..start + n]);
        Ok(n)
    }
}

impl ReadAt for std::fs::File {
    fn size(&self) -> u64 {
        self.metadata().map_or(0, |m| m.len())
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            let n =
                std::os::unix::fs::FileExt::read_at(self, &mut buf[done..], offset + done as u64)?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(done)
    }
}

/// A read past what may be looked at.
enum Got {
    Bytes(Vec<u8>),
    /// Past `ZN_FILES_SNIFF_BYTES`: the header may be there, unread.
    Cap,
    /// Past the end of the file.
    End,
}

/// The head of a file, read only below `cap`.
struct Head<'a, R: ReadAt + ?Sized> {
    src: &'a R,
    size: u64,
    cap: u64,
}

impl<R: ReadAt + ?Sized> Head<'_, R> {
    fn at(&self, offset: u64, n: usize) -> io::Result<Got> {
        let end = offset.saturating_add(n as u64);
        if end > self.cap.min(self.size) {
            return Ok(if end > self.size { Got::End } else { Got::Cap });
        }
        let mut buf = vec![0; n];
        let read = self.src.read_at(&mut buf, offset)?;
        Ok(if read < n { Got::End } else { Got::Bytes(buf) })
    }
}

fn u16_le(b: &[u8]) -> u64 {
    u64::from(u16::from_le_bytes([b[0], b[1]]))
}

fn u16_be(b: &[u8]) -> u64 {
    u64::from(u16::from_be_bytes([b[0], b[1]]))
}

fn u24_le(b: &[u8]) -> u64 {
    u64::from(b[0]) | u64::from(b[1]) << 8 | u64::from(b[2]) << 16
}

fn u32_le(b: &[u8]) -> u64 {
    u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// What the first bytes of `src` (at most `cap` of them are read) show.
///
/// # Errors
/// The I/O error of a read.
pub fn sniff(src: &(impl ReadAt + ?Sized), cap: u64) -> io::Result<Sniffed> {
    let size = src.size();
    let head = Head { src, size, cap };
    let first_len = usize::try_from(TEXT_BYTES.min(cap).min(size)).unwrap_or(0);
    let mut first = vec![0; first_len];
    let read = src.read_at(&mut first, 0)?;
    first.truncate(read);
    let b = first.as_slice();
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        let image = (b.len() >= 24 && &b[12..16] == b"IHDR").then(|| {
            let w = u64::from(u32::from_be_bytes([b[16], b[17], b[18], b[19]]));
            let h = u64::from(u32::from_be_bytes([b[20], b[21], b[22], b[23]]));
            (w, h)
        });
        return Ok(Sniffed {
            kind: Kind::Known(PNG),
            image,
        });
    }
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok(Sniffed {
            kind: Kind::Known(JPEG),
            image: jpeg_size(&head)?,
        });
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        let image = (b.len() >= 10).then(|| (u16_le(&b[6..8]), u16_le(&b[8..10])));
        return Ok(Sniffed {
            kind: Kind::Known(GIF),
            image,
        });
    }
    if b.len() >= 12 && b.starts_with(b"RIFF") {
        match &b[8..12] {
            b"WEBP" => {
                return Ok(Sniffed {
                    kind: Kind::Known(WEBP),
                    image: webp_size(b),
                });
            }
            b"WAVE" => return Ok(Sniffed::known(WAV)),
            _ => return Ok(Sniffed::of(Kind::Unknown)),
        }
    }
    if b[..b.len().min(1024)].windows(5).any(|w| w == b"%PDF-") {
        return Ok(Sniffed::known(PDF));
    }
    if b.starts_with(b"PK\x03\x04") {
        return Ok(Sniffed::of(zip(&head)?));
    }
    if b.len() >= 12 && &b[4..8] == b"ftyp" {
        return Ok(Sniffed::of(ftyp(&b[8..12])));
    }
    if b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let webm = b[..b.len().min(4096)]
            .windows(7)
            .any(|w| w == [0x42, 0x82, 0x84, b'w', b'e', b'b', b'm']);
        return Ok(Sniffed::of(if webm {
            Kind::Known(WEBM)
        } else {
            Kind::Unknown
        }));
    }
    if b.starts_with(b"OggS") {
        return Ok(Sniffed::known(OGG));
    }
    if b.starts_with(b"ID3") {
        return Ok(Sniffed::of(id3(&head, b)?));
    }
    if b.len() >= 3 && frame_sync(&b[..3]) {
        return Ok(Sniffed::known(MP3));
    }
    Ok(Sniffed::of(text(b, first_len as u64 >= size)))
}

/// A JPEG's size from its first frame header (`SOFn`), walking the segments by their lengths.
fn jpeg_size<R: ReadAt + ?Sized>(head: &Head<'_, R>) -> io::Result<Option<(u64, u64)>> {
    let mut at = 2_u64;
    loop {
        let Got::Bytes(m) = head.at(at, 2)? else {
            return Ok(None);
        };
        if m[0] != 0xFF {
            return Ok(None);
        }
        let marker = m[1];
        // Fill bytes before a marker.
        if marker == 0xFF {
            at += 1;
            continue;
        }
        // Markers that stand alone, then the end of the image or the scan: no frame header first.
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            at += 2;
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            return Ok(None);
        }
        let Got::Bytes(len) = head.at(at + 2, 2)? else {
            return Ok(None);
        };
        let len = u16_be(&len);
        if len < 2 {
            return Ok(None);
        }
        let frame = (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker);
        if frame {
            let Got::Bytes(f) = head.at(at + 4, 5)? else {
                return Ok(None);
            };
            return Ok(Some((u16_be(&f[3..5]), u16_be(&f[1..3]))));
        }
        at += 2 + len;
    }
}

/// A WebP's canvas from its first chunk (`VP8 `, `VP8L` or `VP8X`).
fn webp_size(b: &[u8]) -> Option<(u64, u64)> {
    let chunk = b.get(12..16)?;
    match chunk {
        b"VP8 " => {
            let f = b.get(23..30)?;
            (f[..3] == [0x9D, 0x01, 0x2A])
                .then(|| (u16_le(&f[3..5]) & 0x3FFF, u16_le(&f[5..7]) & 0x3FFF))
        }
        b"VP8L" => {
            let f = b.get(20..25)?;
            (f[0] == 0x2F).then(|| {
                let bits = u32_le(&f[1..5]);
                ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
            })
        }
        b"VP8X" => {
            let f = b.get(24..30)?;
            Some((u24_le(&f[..3]) + 1, u24_le(&f[3..6]) + 1))
        }
        _ => None,
    }
}

/// The zip family told apart by its entries: the `mimetype` entry of the open document formats,
/// `[Content_Types].xml` and the part folders of the office open formats, else a zip.
fn zip<R: ReadAt + ?Sized>(head: &Head<'_, R>) -> io::Result<Kind> {
    let mut at = 0_u64;
    let mut ooxml = false;
    let mut part: Option<&'static str> = None;
    for index in 0_u32.. {
        let h = match head.at(at, 30)? {
            Got::Bytes(h) => h,
            Got::Cap | Got::End => return Ok(Kind::Undecided),
        };
        if h[..4] == *b"PK\x01\x02" || h[..4] == *b"PK\x05\x06" {
            break;
        }
        if h[..4] != *b"PK\x03\x04" {
            return Ok(Kind::Undecided);
        }
        let flags = u16_le(&h[6..8]);
        let method = u16_le(&h[8..10]);
        let size = u32_le(&h[18..22]);
        let name_len = u16_le(&h[26..28]);
        let extra_len = u16_le(&h[28..30]);
        let Got::Bytes(name) = head.at(at + 30, usize::try_from(name_len).unwrap_or(0))? else {
            return Ok(Kind::Undecided);
        };
        let data = at + 30 + name_len + extra_len;
        if index == 0
            && name == b"mimetype"
            && method == 0
            && size <= 128
            && let Got::Bytes(t) = head.at(data, usize::try_from(size).unwrap_or(0))?
        {
            for odf in [ODT, ODS, ODP] {
                if t == odf.as_bytes() {
                    return Ok(Kind::Known(odf));
                }
            }
        }
        if name == b"[Content_Types].xml" {
            ooxml = true;
        }
        part = part.or(if name.starts_with(b"word/") {
            Some(DOCX)
        } else if name.starts_with(b"xl/") {
            Some(XLSX)
        } else if name.starts_with(b"ppt/") {
            Some(PPTX)
        } else {
            None
        });
        if let (true, Some(t)) = (ooxml, part) {
            return Ok(Kind::Known(t));
        }
        // A size written after the data, or a zip64 size: the next entry cannot be found from here.
        if (flags & 0x08 != 0 && size == 0) || size == 0xFFFF_FFFF {
            return Ok(Kind::Undecided);
        }
        at = data + size;
    }
    Ok(Kind::Known(ZIP))
}

/// MP4 and `QuickTime` by the major brand of `ftyp`; other brands (HEIF images among them) are not
/// told apart here.
fn ftyp(brand: &[u8]) -> Kind {
    const MP4_BRANDS: [&[u8; 4]; 13] = [
        b"isom", b"iso2", b"iso4", b"iso5", b"iso6", b"mp41", b"mp42", b"avc1", b"M4V ", b"dash",
        b"mmp4", b"f4v ", b"MSNV",
    ];
    if brand == b"qt  " {
        Kind::Known(QUICKTIME)
    } else if MP4_BRANDS.iter().any(|b| b.as_slice() == brand) {
        Kind::Known(MP4)
    } else {
        Kind::Unknown
    }
}

/// An MPEG audio frame header: the sync bits, a valid version, layer, bit rate and sample rate.
/// An MPEG audio layer III frame header: the sync bits, a version that is not reserved, layer III
/// (layers I and II are rare, and `FF FE` would take every UTF-16 text with a byte order mark), a
/// bit rate that is not free or bad, a sample rate that is not reserved.
fn frame_sync(b: &[u8]) -> bool {
    b[0] == 0xFF
        && b[1] & 0xE0 == 0xE0
        && (b[1] >> 3) & 0x03 != 1
        && (b[1] >> 1) & 0x03 == 1
        && b[2] >> 4 != 0x0F
        && (b[2] >> 2) & 0x03 != 3
}

/// MP3 behind an ID3 tag: the frame header after the tag's size (syncsafe), and its footer.
fn id3<R: ReadAt + ?Sized>(head: &Head<'_, R>, b: &[u8]) -> io::Result<Kind> {
    if b.len() < 10 || b[6..10].iter().any(|x| x & 0x80 != 0) {
        return Ok(Kind::Unknown);
    }
    let size = b[6..10]
        .iter()
        .fold(0_u64, |acc, x| acc << 7 | u64::from(*x));
    let footer = if b[5] & 0x10 != 0 { 10 } else { 0 };
    Ok(match head.at(10 + size + footer, 3)? {
        Got::Bytes(f) if frame_sync(&f) => Kind::Known(MP3),
        Got::Bytes(_) | Got::End => Kind::Unknown,
        Got::Cap => Kind::Undecided,
    })
}

/// The tags whose start makes a document HTML (the HTML sniffing patterns of the WHATWG MIME
/// sniffing standard), compared in lowercase.
const HTML_TAGS: [&str; 15] = [
    "html", "head", "body", "script", "iframe", "h1", "div", "font", "table", "a", "style",
    "title", "b", "br", "p",
];

/// Text: valid UTF-8 with no NUL in the first 64 KiB (`whole`: that is the whole file), then JSON,
/// XML, SVG or HTML (unknown) by its first markup, else plain text.
fn text(b: &[u8], whole: bool) -> Kind {
    let valid = match std::str::from_utf8(b) {
        Ok(s) => s,
        // A character cut at the end of the bytes read, when the file goes on.
        Err(e) if !whole && e.error_len().is_none() => {
            std::str::from_utf8(&b[..e.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return Kind::Unknown,
    };
    if valid.contains('\0') {
        return Kind::Unknown;
    }
    let t = valid.strip_prefix('\u{feff}').unwrap_or(valid);
    let t = t.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
    if t.starts_with('{') || t.starts_with('[') {
        return Kind::Known(JSON);
    }
    if t.starts_with('<') {
        return markup(t);
    }
    Kind::Known(TEXT)
}

/// A document that starts with markup: past the prolog (declarations, comments, a doctype), its
/// first element decides: `svg` is SVG, an HTML tag is HTML (unknown), anything else XML.
fn markup(mut t: &str) -> Kind {
    loop {
        t = t.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
        let skipped = if t.starts_with("<?") {
            t.find("?>").map(|i| i + 2)
        } else if t.starts_with("<!--") {
            t.find("-->").map(|i| i + 3)
        } else if t.len() >= 9 && t[..9].eq_ignore_ascii_case("<!doctype") {
            let doctype = t[9..].trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
            if doctype.len() >= 4 && doctype[..4].eq_ignore_ascii_case("html") {
                return Kind::Unknown;
            }
            t.find('>').map(|i| i + 1)
        } else {
            break;
        };
        match skipped {
            Some(n) => t = &t[n..],
            // A prolog that does not end in what was read.
            None => return Kind::Unknown,
        }
    }
    let Some(rest) = t.strip_prefix('<') else {
        return Kind::Unknown;
    };
    let name: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '>' && *c != '/')
        .collect::<String>()
        .to_ascii_lowercase();
    if name.is_empty() {
        return Kind::Unknown;
    }
    if name == "svg" || name.ends_with(":svg") {
        Kind::Known(SVG)
    } else if HTML_TAGS.contains(&name.as_str()) {
        Kind::Unknown
    } else {
        Kind::Known(XML)
    }
}

#[cfg(test)]
mod tests;
