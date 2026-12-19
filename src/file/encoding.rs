use encoding_rs::{EUC_KR, UTF_16LE, UTF_8};
use std::borrow::Cow;
use std::io::{self, ErrorKind};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Encoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    EucKr,
    Cp949,
}

impl Encoding {
    pub const CHOICES: [Self; 6] = [
        Self::Utf8,
        Self::Utf8Bom,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::EucKr,
        Self::Cp949,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::EucKr => "EUC-KR",
            Self::Cp949 => "CP949",
        }
    }

    pub fn decode(bytes: &[u8]) -> io::Result<(Self, String)> {
        let encoding = if let Some((codec, _)) = encoding_rs::Encoding::for_bom(bytes) {
            if codec == UTF_8 {
                Self::Utf8Bom
            } else if codec == UTF_16LE {
                Self::Utf16Le
            } else {
                Self::Utf16Be
            }
        } else if let Ok(text) = std::str::from_utf8(bytes) {
            return Ok((Self::Utf8, text.to_owned()));
        } else if is_euc_kr(bytes) {
            Self::EucKr
        } else {
            Self::Cp949
        };
        let text = encoding.decode_as(bytes)?;
        Ok((encoding, text))
    }

    pub(super) fn decode_as(self, bytes: &[u8]) -> io::Result<String> {
        let invalid = || {
            io::Error::new(
                ErrorKind::InvalidData,
                format!("Cannot decode file as {}", self.name()),
            )
        };
        let (codec, bom): (_, &[u8]) = match self {
            Self::Utf8 => (UTF_8, b""),
            Self::Utf8Bom => (UTF_8, b"\xef\xbb\xbf"),
            Self::Utf16Le => (UTF_16LE, b"\xff\xfe"),
            Self::Utf16Be => (encoding_rs::UTF_16BE, b"\xfe\xff"),
            Self::EucKr | Self::Cp949 => (EUC_KR, b""),
        };
        if bom.is_empty() && encoding_rs::Encoding::for_bom(bytes).is_some() {
            return Err(invalid());
        }
        let text = codec
            .decode_without_bom_handling_and_without_replacement(
                bytes.strip_prefix(bom).ok_or_else(invalid)?,
            )
            .ok_or_else(invalid)?;
        // Preserve the exact bytes used for the on-disk change check.
        if codec == EUC_KR {
            let (encoded, _, errors) = EUC_KR.encode(&text);
            if errors || encoded != bytes || self == Self::EucKr && !is_euc_kr(bytes) {
                return Err(invalid());
            }
        }
        Ok(text.into_owned())
    }

    pub fn encode(self, text: &str) -> io::Result<Cow<'_, [u8]>> {
        match self {
            Self::Utf8 => Ok(Cow::Borrowed(text.as_bytes())),
            Self::Utf8Bom => Ok(Cow::Owned([b"\xef\xbb\xbf", text.as_bytes()].concat())),
            Self::Utf16Le | Self::Utf16Be => {
                let order = if self == Self::Utf16Le {
                    u16::to_le_bytes
                } else {
                    u16::to_be_bytes
                };
                let bytes = std::iter::once(0xfeff)
                    .chain(text.encode_utf16())
                    .flat_map(order);
                Ok(Cow::Owned(bytes.collect()))
            }
            Self::EucKr | Self::Cp949 => {
                let (bytes, _, errors) = EUC_KR.encode(text);
                if errors
                    || (self == Self::EucKr && !is_euc_kr(&bytes))
                    || EUC_KR
                        .decode_without_bom_handling_and_without_replacement(&bytes)
                        .as_deref()
                        != Some(text)
                {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!(
                            "Cannot encode all characters as {}. Use UTF-8.",
                            self.name()
                        ),
                    ));
                }
                Ok(bytes)
            }
        }
    }
}

// encoding_rs maps EUC_KR to the CP949 superset. Only the KS X 1001 rows
// and columns are valid in EUC-KR, and a CP949 trail can even be ASCII.
fn is_euc_kr(bytes: &[u8]) -> bool {
    let mut bytes = bytes.iter().copied();
    while let Some(lead) = bytes.next() {
        if !lead.is_ascii()
            && (!(0xa1..=0xfe).contains(&lead) || !matches!(bytes.next(), Some(0xa1..=0xfe)))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::Encoding;

    fn round_trip(kind: Encoding, text: &str, bytes: &[u8]) {
        let (detected, decoded) = Encoding::decode(bytes).unwrap();
        assert_eq!(detected, kind);
        assert_eq!(decoded, text);
        assert_eq!(detected.encode(&decoded).unwrap(), bytes);
    }

    #[test]
    fn unicode_preserves_bom_byte_order_surrogate_pairs_and_line_endings() {
        round_trip(Encoding::Utf8, "", b"");
        round_trip(Encoding::Utf8, "한글", "한글".as_bytes());
        round_trip(
            Encoding::Utf8Bom,
            "\u{feff}abc",
            b"\xef\xbb\xbf\xef\xbb\xbfabc",
        );
        round_trip(
            Encoding::Utf16Le,
            "가😀\r\n",
            b"\xff\xfe\x00\xac\x3d\xd8\x00\xde\r\0\n\0",
        );
        round_trip(
            Encoding::Utf16Be,
            "가😀\r\n",
            b"\xfe\xff\xac\x00\xd8\x3d\xde\x00\0\r\0\n",
        );
    }

    #[test]
    fn korean_extensions_require_cp949_and_all_conversions_are_lossless() {
        round_trip(Encoding::EucKr, "A한글\r\n", b"A\xc7\xd1\xb1\xdb\r\n");
        round_trip(Encoding::Cp949, "갂", b"\x81\x41");
        round_trip(Encoding::Cp949, "힣", b"\xc6\x52");
        assert!(Encoding::EucKr.encode("힣").is_err());
        for kind in [Encoding::EucKr, Encoding::Cp949] {
            assert!(kind.encode("가😀").is_err());
            assert_eq!(kind.encode("한글").unwrap().as_ref(), b"\xc7\xd1\xb1\xdb");
        }
    }

    #[test]
    fn malformed_bom_text_and_incomplete_legacy_characters_are_rejected() {
        for bytes in [
            b"\xef\xbb\xbf\xb0\xa1".as_slice(),
            b"\xff\xfe\x01",
            b"\xfe\xff\xd8\x00",
            b"\xff",
            b"\xb1",
        ] {
            assert!(Encoding::decode(bytes).is_err(), "{bytes:?}");
        }
    }
}
