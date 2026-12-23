//! The served type of an upload (docs/decisions.md 7.8 "Type from the content"): the sniffed type, or
//! the subtype the name's extension picks within the sniffed family (`.csv` for text). An extension
//! naming a known type of another family (`invoice.pdf` that is a zip) is `415 ZN-F234`. The served
//! type is kept on the upload's `zn_file` row only; the blob keeps the sniffed type, so another
//! user's `.txt` with the same bytes is never served as CSV.

use crate::error::FilesError;
use crate::sniff::{self, Kind, Sniffed};

/// The families an extension may move within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Image,
    Pdf,
    Archive,
    Video,
    Audio,
    Text,
}

/// The types text content may be served as, chosen by the extension, besides plain text.
const TEXT_SUBTYPES: [&str; 3] = ["text/csv", "text/tab-separated-values", "text/markdown"];

/// Known extensions: their type and family.
const EXTENSIONS: [(&str, &str, Family); 29] = [
    ("png", sniff::PNG, Family::Image),
    ("jpg", sniff::JPEG, Family::Image),
    ("jpeg", sniff::JPEG, Family::Image),
    ("jpe", sniff::JPEG, Family::Image),
    ("gif", sniff::GIF, Family::Image),
    ("webp", sniff::WEBP, Family::Image),
    ("svg", sniff::SVG, Family::Image),
    ("pdf", sniff::PDF, Family::Pdf),
    ("zip", sniff::ZIP, Family::Archive),
    ("docx", sniff::DOCX, Family::Archive),
    ("xlsx", sniff::XLSX, Family::Archive),
    ("pptx", sniff::PPTX, Family::Archive),
    ("odt", sniff::ODT, Family::Archive),
    ("ods", sniff::ODS, Family::Archive),
    ("odp", sniff::ODP, Family::Archive),
    ("mp4", sniff::MP4, Family::Video),
    ("m4v", sniff::MP4, Family::Video),
    ("mov", sniff::QUICKTIME, Family::Video),
    ("webm", sniff::WEBM, Family::Video),
    ("mp3", sniff::MP3, Family::Audio),
    ("wav", sniff::WAV, Family::Audio),
    ("ogg", sniff::OGG, Family::Audio),
    ("oga", sniff::OGG, Family::Audio),
    ("json", sniff::JSON, Family::Text),
    ("xml", sniff::XML, Family::Text),
    ("txt", sniff::TEXT, Family::Text),
    ("csv", "text/csv", Family::Text),
    ("tsv", "text/tab-separated-values", Family::Text),
    ("md", "text/markdown", Family::Text),
];

fn family(mime: &str) -> Option<Family> {
    EXTENSIONS
        .iter()
        .find(|(_, t, _)| *t == mime)
        .map(|(_, _, f)| *f)
}

/// The type an upload named `extension` with content `sniffed` is served as.
///
/// # Errors
/// `ZN-F234` when the extension names a known type of another family than the content's.
pub fn served(sniffed: &Sniffed, extension: Option<&str>) -> Result<&'static str, FilesError> {
    let found = sniffed.mime();
    let Kind::Known(t) = sniffed.kind else {
        // Unknown content has no family to keep; undecided content is the check job's to judge.
        return Ok(found);
    };
    let Some((ext, ext_type, ext_family)) = extension
        .and_then(|e| EXTENSIONS.iter().find(|(x, _, _)| *x == e))
        .copied()
    else {
        return Ok(t);
    };
    if family(t) != Some(ext_family) {
        return Err(FilesError::Extension {
            extension: ext.to_owned(),
            found: t.to_owned(),
        });
    }
    if t == sniff::TEXT && TEXT_SUBTYPES.contains(&ext_type) {
        return Ok(ext_type);
    }
    Ok(t)
}

/// The field's `mime` list holds `served` (an empty list accepts every type). Undecided content is
/// let through: the check job rejects it when what it finds is not in the list.
///
/// # Errors
/// `ZN-F232` naming the type found.
pub fn allowed(sniffed: &Sniffed, served: &str, mime: &[String]) -> Result<(), FilesError> {
    if mime.is_empty() || sniffed.kind == Kind::Undecided || mime.iter().any(|m| m == served) {
        return Ok(());
    }
    Err(FilesError::TypeNotAllowed {
        found: served.to_owned(),
    })
}

/// An image's size within `ZN_FILES_IMAGE_SIDE` and `ZN_FILES_IMAGE_PIXELS` (both inclusive); an
/// image whose header was not found is the check job's.
///
/// # Errors
/// `ZN-F238` naming the setting it passes.
pub fn image_fits(sniffed: &Sniffed, side: u64, pixels: u64) -> Result<(), FilesError> {
    let Some((w, h)) = sniffed.image else {
        return Ok(());
    };
    if w.max(h) > side {
        return Err(FilesError::Image {
            setting: "ZN_FILES_IMAGE_SIDE",
        });
    }
    if u128::from(w) * u128::from(h) > u128::from(pixels) {
        return Err(FilesError::Image {
            setting: "ZN_FILES_IMAGE_PIXELS",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(t: &'static str) -> Sniffed {
        Sniffed {
            kind: Kind::Known(t),
            image: None,
        }
    }

    fn served_as(t: &'static str, ext: Option<&str>) -> Result<&'static str, String> {
        served(&known(t), ext).map_err(|e| e.to_string())
    }

    #[test]
    fn an_extension_picks_a_text_subtype_and_nothing_else() {
        assert_eq!(served_as(sniff::TEXT, Some("csv")), Ok("text/csv"));
        assert_eq!(
            served_as(sniff::TEXT, Some("tsv")),
            Ok("text/tab-separated-values")
        );
        assert_eq!(served_as(sniff::TEXT, Some("md")), Ok("text/markdown"));
        assert_eq!(served_as(sniff::TEXT, Some("txt")), Ok(sniff::TEXT));
        assert_eq!(served_as(sniff::TEXT, Some("json")), Ok(sniff::TEXT));
        assert_eq!(served_as(sniff::JSON, Some("csv")), Ok(sniff::JSON));
        // Same family, another concrete type: the content's type stands.
        assert_eq!(served_as(sniff::PNG, Some("jpg")), Ok(sniff::PNG));
        assert_eq!(served_as(sniff::ZIP, Some("docx")), Ok(sniff::ZIP));
        // No extension, or one we do not know.
        assert_eq!(served_as(sniff::PDF, None), Ok(sniff::PDF));
        assert_eq!(served_as(sniff::PDF, Some("bin")), Ok(sniff::PDF));
    }

    #[test]
    fn an_extension_of_another_family_is_refused() {
        for (t, ext) in [
            (sniff::ZIP, "pdf"),
            (sniff::PDF, "png"),
            (sniff::TEXT, "exe.pdf"),
            (sniff::SVG, "txt"),
            (sniff::MP3, "mp4"),
            (sniff::JPEG, "csv"),
            (sniff::DOCX, "pdf"),
        ] {
            let got = served(&known(t), Some(ext.rsplit('.').next().unwrap_or(ext)));
            assert!(
                matches!(got, Err(FilesError::Extension { .. })),
                "{t} .{ext}: {got:?}"
            );
        }
        let e = served_as(sniff::ZIP, Some("pdf")).err().unwrap_or_default();
        assert!(
            e.starts_with("ZN-F234") && e.contains(".pdf") && e.contains(sniff::ZIP),
            "{e}"
        );
    }

    #[test]
    fn unknown_and_undecided_content_keep_the_octet_stream() {
        for kind in [Kind::Unknown, Kind::Undecided] {
            let s = Sniffed { kind, image: None };
            assert_eq!(served(&s, Some("pdf")).ok(), Some(sniff::OCTET_STREAM));
        }
    }

    #[test]
    fn the_field_list_decides_except_for_undecided_content() {
        let list = vec!["image/png".to_owned(), "image/jpeg".to_owned()];
        assert!(allowed(&known(sniff::PNG), sniff::PNG, &list).is_ok());
        assert!(allowed(&known(sniff::GIF), sniff::GIF, &[]).is_ok());
        let refused = allowed(&known(sniff::GIF), sniff::GIF, &list);
        assert!(
            matches!(refused, Err(FilesError::TypeNotAllowed { found }) if found == sniff::GIF)
        );
        let unknown = Sniffed {
            kind: Kind::Unknown,
            image: None,
        };
        assert!(allowed(&unknown, sniff::OCTET_STREAM, &list).is_err());
        let undecided = Sniffed {
            kind: Kind::Undecided,
            image: None,
        };
        assert!(allowed(&undecided, sniff::OCTET_STREAM, &list).is_ok());
        // The served subtype is what the list is held against.
        let csv = vec!["text/csv".to_owned()];
        assert!(allowed(&known(sniff::TEXT), "text/csv", &csv).is_ok());
        assert!(allowed(&known(sniff::TEXT), sniff::TEXT, &csv).is_err());
    }

    #[test]
    fn image_limits_hold_at_their_edges() {
        let img = |w, h| Sniffed {
            kind: Kind::Known(sniff::PNG),
            image: Some((w, h)),
        };
        assert!(image_fits(&img(100, 100), 100, 10_000).is_ok());
        assert!(matches!(
            image_fits(&img(101, 1), 100, 10_000),
            Err(FilesError::Image {
                setting: "ZN_FILES_IMAGE_SIDE"
            })
        ));
        assert!(matches!(
            image_fits(&img(1, 101), 100, 10_000),
            Err(FilesError::Image {
                setting: "ZN_FILES_IMAGE_SIDE"
            })
        ));
        assert!(matches!(
            image_fits(&img(100, 100), 100, 9_999),
            Err(FilesError::Image {
                setting: "ZN_FILES_IMAGE_PIXELS"
            })
        ));
        // A huge declared size never overflows.
        assert!(image_fits(&img(u64::MAX, u64::MAX), u64::MAX, u64::MAX).is_err());
        assert!(image_fits(&known(sniff::PNG), 1, 1).is_ok());
    }
}
