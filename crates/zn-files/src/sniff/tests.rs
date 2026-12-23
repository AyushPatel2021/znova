//! A fixture per type, built here byte by byte, and the cap's edges.

use super::*;

const CAP: u64 = 1 << 20;

fn of(bytes: &[u8]) -> Sniffed {
    sniff(bytes, CAP).unwrap_or_else(|e| panic!("{e}"))
}

fn kind(bytes: &[u8]) -> Kind {
    of(bytes).kind
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    b.extend(w.to_be_bytes());
    b.extend(h.to_be_bytes());
    b.extend([8, 6, 0, 0, 0]);
    b
}

/// A JPEG with `pad` bytes of an application segment before its frame header.
fn jpeg(w: u16, h: u16, pad: usize) -> Vec<u8> {
    let mut b = vec![0xFF, 0xD8];
    let mut left = pad;
    while left > 0 {
        let n = left.min(65_000);
        b.extend([0xFF, 0xE1]);
        b.extend(u16::try_from(n + 2).unwrap_or(0).to_be_bytes());
        b.extend(vec![0; n]);
        left -= n;
    }
    // A standalone marker and fill bytes, as a real file may hold.
    b.extend([0xFF, 0xD0, 0xFF, 0xFF, 0xC0, 0x00, 0x11, 0x08]);
    b.extend(h.to_be_bytes());
    b.extend(w.to_be_bytes());
    b.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9]);
    b
}

fn zip_entry(name: &str, data: &[u8], flags: u16) -> Vec<u8> {
    let mut b = b"PK\x03\x04".to_vec();
    b.extend(20_u16.to_le_bytes());
    b.extend(flags.to_le_bytes());
    b.extend(0_u16.to_le_bytes());
    b.extend([0; 8]);
    let size = u32::try_from(data.len()).unwrap_or(0);
    let written = if flags & 8 == 0 { size } else { 0 };
    b.extend(written.to_le_bytes());
    b.extend(written.to_le_bytes());
    b.extend(u16::try_from(name.len()).unwrap_or(0).to_le_bytes());
    b.extend(0_u16.to_le_bytes());
    b.extend(name.as_bytes());
    b.extend(data);
    b
}

fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = Vec::new();
    for (name, data) in entries {
        b.extend(zip_entry(name, data, 0));
    }
    b.extend(b"PK\x01\x02");
    b.extend([0; 42]);
    b
}

#[test]
fn images_with_their_sizes() {
    assert_eq!(
        of(&png(640, 480)),
        Sniffed {
            kind: Kind::Known(PNG),
            image: Some((640, 480))
        }
    );
    assert_eq!(of(&jpeg(800, 600, 0)).image, Some((800, 600)));
    assert_eq!(of(&jpeg(800, 600, 0)).kind, Kind::Known(JPEG));
    let mut gif = b"GIF89a".to_vec();
    gif.extend(300_u16.to_le_bytes());
    gif.extend(200_u16.to_le_bytes());
    gif.extend([0, 0, 0]);
    assert_eq!(of(&gif).image, Some((300, 200)));
    assert_eq!(of(&b"GIF87a\x01\x00\x02\x00"[..]).image, Some((1, 2)));
    assert_eq!(of(&gif).kind, Kind::Known(GIF));
}

#[test]
fn webp_sizes_from_each_chunk_kind() {
    let riff = |chunk: &[u8], body: &[u8]| {
        let mut b = b"RIFF\x00\x00\x00\x00WEBP".to_vec();
        b.extend(chunk);
        b.extend([0; 4]);
        b.extend(body);
        b
    };
    let lossy = riff(
        b"VP8 ",
        &[0, 0, 0, 0x9D, 0x01, 0x2A, 0x80, 0x02, 0xE0, 0x01],
    );
    assert_eq!(of(&lossy).image, Some((640, 480)));
    // 14 bits each, minus one: 100 by 50.
    let bits: u32 = 0x63 | (0x31 << 14);
    let mut lossless = vec![0x2F];
    lossless.extend(bits.to_le_bytes());
    assert_eq!(of(&riff(b"VP8L", &lossless)).image, Some((100, 50)));
    let extended = riff(b"VP8X", &[0, 0, 0, 0, 0xFF, 0x0F, 0, 0x0F, 0, 0]);
    assert_eq!(of(&extended).image, Some((4096, 16)));
    assert_eq!(of(&extended).kind, Kind::Known(WEBP));
    assert_eq!(of(&riff(b"ALPH", &[])).image, None);
    assert_eq!(of(&riff(b"VP8 ", &[0; 10])).image, None);
    assert_eq!(kind(b"RIFF\x00\x00\x00\x00WAVEfmt "), Kind::Known(WAV));
    assert_eq!(kind(b"RIFF\x00\x00\x00\x00AVI LIST"), Kind::Unknown);
}

#[test]
fn a_jpeg_frame_header_behind_large_metadata_is_found_below_the_cap_only() {
    let deep = jpeg(1000, 2000, 200_000);
    assert_eq!(of(&deep).image, Some((1000, 2000)));
    // Past the cap the type is still known, the size is left to the check job.
    let capped = sniff(deep.as_slice(), 65_536).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        capped,
        Sniffed {
            kind: Kind::Known(JPEG),
            image: None
        }
    );
    // A scan before any frame header, and a truncated file: known, no size.
    assert_eq!(of(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2]).image, None);
    assert_eq!(of(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 40, 1]).image, None);
    assert_eq!(of(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 1]).image, None);
    assert_eq!(of(&[0xFF, 0xD8, 0xFF, 0xD9]).image, None);
    assert_eq!(of(&[0xFF, 0xD8, 0x00, 0x00]).kind, Kind::Unknown);
    assert_eq!(of(&[0xFF, 0xD8, 0xFF, 0x00, 0x01]).image, None);
}

#[test]
fn documents_and_the_zip_family() {
    assert_eq!(kind(b"%PDF-1.7\n"), Kind::Known(PDF));
    let mut junk = vec![b' '; 900];
    junk.extend(b"%PDF-1.4");
    assert_eq!(kind(&junk), Kind::Known(PDF));
    for (part, t) in [
        ("word/document.xml", DOCX),
        ("xl/workbook.xml", XLSX),
        ("ppt/slides/1.xml", PPTX),
    ] {
        let z = zip(&[
            ("[Content_Types].xml", b"<x/>"),
            ("_rels/.rels", b"r"),
            (part, b"d"),
        ]);
        assert_eq!(kind(&z), Kind::Known(t), "{part}");
    }
    for t in [ODT, ODS, ODP] {
        let z = zip(&[("mimetype", t.as_bytes()), ("content.xml", b"x")]);
        assert_eq!(kind(&z), Kind::Known(t));
    }
    // A mimetype entry that is not first, or names something else, is a plain zip.
    let z = zip(&[("a.txt", b"x"), ("mimetype", ODT.as_bytes())]);
    assert_eq!(kind(&z), Kind::Known(ZIP));
    let z = zip(&[("mimetype", b"application/epub+zip")]);
    assert_eq!(kind(&z), Kind::Known(ZIP));
    // Content types without a known part folder.
    assert_eq!(
        kind(&zip(&[("[Content_Types].xml", b"x")])),
        Kind::Known(ZIP)
    );
    // A part folder without content types is a zip.
    assert_eq!(kind(&zip(&[("word/document.xml", b"x")])), Kind::Known(ZIP));
    // Sizes after the data: the walk cannot go on, the check job decides.
    let mut streamed = zip_entry("[Content_Types].xml", b"<x/>", 8);
    streamed.extend(b"PK\x07\x08");
    assert_eq!(kind(&streamed), Kind::Undecided);
    // Entries past the cap, a truncated entry, a foreign record.
    let big = zip(&[
        ("a.bin", &vec![0; 70_000]),
        ("[Content_Types].xml", b"x"),
        ("xl/x", b"x"),
    ]);
    assert_eq!(kind(&big), Kind::Known(XLSX));
    let capped = sniff(big.as_slice(), 65_536).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(capped.kind, Kind::Undecided);
    assert_eq!(kind(&zip_entry("a", b"x", 0)), Kind::Undecided);
    let mut foreign = zip_entry("a", b"x", 0);
    foreign.extend(b"XXXXjunkjunkjunkjunkjunkjunkjunkjunk");
    assert_eq!(kind(&foreign), Kind::Undecided);
    assert_eq!(kind(b"PK\x03\x04\x14\x00"), Kind::Undecided);
}

#[test]
fn audio_and_video() {
    let ftyp = |brand: &[u8; 4]| {
        let mut b = vec![0, 0, 0, 0x18];
        b.extend(b"ftyp");
        b.extend(brand);
        b.extend([0; 8]);
        b
    };
    assert_eq!(kind(&ftyp(b"isom")), Kind::Known(MP4));
    assert_eq!(kind(&ftyp(b"mp42")), Kind::Known(MP4));
    assert_eq!(kind(&ftyp(b"qt  ")), Kind::Known(QUICKTIME));
    assert_eq!(kind(&ftyp(b"heic")), Kind::Unknown);
    let mut webm = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F];
    webm.extend([0x42, 0x82, 0x84]);
    webm.extend(b"webm");
    assert_eq!(kind(&webm), Kind::Known(WEBM));
    let mut mkv = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x82, 0x88];
    mkv.extend(b"matroska");
    assert_eq!(kind(&mkv), Kind::Unknown);
    assert_eq!(kind(b"OggS\x00\x02"), Kind::Known(OGG));
    assert_eq!(kind(&[0xFF, 0xFB, 0x90, 0x64]), Kind::Known(MP3));
    // A reserved version, layer, bit rate or sample rate is not a frame.
    for bad in [
        [0xFF, 0xEB, 0x90],
        [0xFF, 0xF9, 0x90],
        [0xFF, 0xFB, 0xF0],
        [0xFF, 0xFB, 0x9C],
        // Layers I and II.
        [0xFF, 0xFF, 0x90],
        [0xFF, 0xFD, 0x90],
    ] {
        assert_eq!(kind(&bad), Kind::Unknown, "{bad:?}");
    }
}

#[test]
fn mp3_behind_an_id3_tag_is_found_below_the_cap_only() {
    let tagged = |size: u32, footer: bool, then: &[u8]| {
        let mut b = b"ID3\x04\x00".to_vec();
        b.push(if footer { 0x10 } else { 0 });
        // Syncsafe: seven bits a byte.
        b.extend(
            [
                (size >> 21) & 0x7F,
                (size >> 14) & 0x7F,
                (size >> 7) & 0x7F,
                size & 0x7F,
            ]
            .map(|x| u8::try_from(x).unwrap_or(0)),
        );
        b.extend(vec![
            0;
            usize::try_from(size).unwrap_or(0)
                + if footer { 10 } else { 0 }
        ]);
        b.extend(then);
        b
    };
    let frame = [0xFF, 0xFB, 0x90, 0x64];
    assert_eq!(kind(&tagged(300, false, &frame)), Kind::Known(MP3));
    assert_eq!(kind(&tagged(300, true, &frame)), Kind::Known(MP3));
    assert_eq!(kind(&tagged(300, false, b"nope")), Kind::Unknown);
    assert_eq!(kind(&tagged(300, false, b"")), Kind::Unknown);
    let deep = tagged(100_000, false, &frame);
    assert_eq!(kind(&deep), Kind::Known(MP3));
    let capped = sniff(deep.as_slice(), 65_536).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(capped.kind, Kind::Undecided);
    // A size byte with its top bit set is not syncsafe.
    assert_eq!(kind(b"ID3\x04\x00\x00\x80\x00\x00\x00"), Kind::Unknown);
    assert_eq!(kind(b"ID3\x04"), Kind::Unknown);
}

#[test]
fn text_json_xml_svg_and_html() {
    assert_eq!(kind(b""), Kind::Known(TEXT));
    assert_eq!(kind(b"name,amount\nA,1\n"), Kind::Known(TEXT));
    assert_eq!(kind("caf\u{e9}\n".as_bytes()), Kind::Known(TEXT));
    assert_eq!(kind(b"  {\"a\": 1}"), Kind::Known(JSON));
    assert_eq!(kind(b"\xef\xbb\xbf[1, 2]"), Kind::Known(JSON));
    assert_eq!(kind(b"<?xml version=\"1.0\"?><root/>"), Kind::Known(XML));
    assert_eq!(kind(b"<root><a/></root>"), Kind::Known(XML));
    assert_eq!(
        kind(b"<?xml version=\"1.0\"?>\n<!-- made by hand -->\n<!DOCTYPE svg>\n<svg xmlns=\"x\"/>"),
        Kind::Known(SVG)
    );
    assert_eq!(kind(b"<svg:svg xmlns:svg=\"x\"/>"), Kind::Known(SVG));
    for html in [
        &b"<!DOCTYPE html><p>x"[..],
        b"<!doctype HTML>",
        b"  <html>",
        b"<HEAD>",
        b"<script>alert(1)</script>",
        b"<iframe src=x>",
        b"<a href=x>",
        b"<!-- unterminated",
        b"<?xml unterminated",
        b"<>",
        b"< svg>",
    ] {
        assert_eq!(
            kind(html),
            Kind::Unknown,
            "{}",
            String::from_utf8_lossy(html)
        );
    }
    // A NUL, invalid UTF-8 and UTF-16 are not text.
    assert_eq!(kind(b"a\0b"), Kind::Unknown);
    assert_eq!(kind(b"\xc3\x28"), Kind::Unknown);
    assert_eq!(kind(b"\xff\xfea\x00b\x00"), Kind::Unknown);
    // A character cut where the read stops, in a longer file, is still text; at the file's end not.
    let mut long = vec![b'a'; 65_535];
    long.extend("\u{e9}".as_bytes());
    assert_eq!(kind(&long), Kind::Known(TEXT));
    assert_eq!(kind(b"abc\xc3"), Kind::Unknown);
}

#[test]
fn the_cap_bounds_every_read() {
    // A head that answers past its cap would be a bug: a counting reader proves none happens.
    struct Counting<'a>(&'a [u8], std::cell::Cell<u64>);
    impl ReadAt for Counting<'_> {
        fn size(&self) -> u64 {
            self.0.size()
        }
        fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
            self.1.set(self.1.get().max(offset + buf.len() as u64));
            self.0.read_at(buf, offset)
        }
    }
    let deep = jpeg(10, 10, 300_000);
    let src = Counting(&deep, std::cell::Cell::new(0));
    let s = sniff(&src, 8192).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(s.image, None);
    assert!(src.1.get() <= 8192, "read up to {}", src.1.get());
    assert_eq!(Sniffed::of(Kind::Undecided).mime(), OCTET_STREAM);
    assert_eq!(Sniffed::of(Kind::Unknown).mime(), OCTET_STREAM);
    assert_eq!(Sniffed::known(PDF).mime(), PDF);
}

#[test]
fn the_spool_file_reads_like_a_slice() {
    let dir = std::env::temp_dir().join(format!("zn-files-sniff-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let path = dir.join("f");
    std::fs::write(&path, png(3, 4)).unwrap_or_else(|e| panic!("{e}"));
    let file = std::fs::File::open(&path).unwrap_or_else(|e| panic!("{e}"));
    let s = sniff(&file, CAP).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(s.image, Some((3, 4)));
    let mut buf = [0; 8];
    assert_eq!(ReadAt::read_at(&file, &mut buf, 26).ok(), Some(3));
    std::fs::remove_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
}
