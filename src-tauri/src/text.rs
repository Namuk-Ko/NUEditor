//! Encoding detection and conversion. Supports UTF-8 (with or without BOM)
//! and CP949/EUC-KR. UTF-16 is rejected because newline scanning works on
//! single bytes.

use encoding_rs::{Encoding, EUC_KR, UTF_16BE, UTF_16LE, UTF_8};

const SAMPLE: usize = 1 << 20;

/// Returns the encoding and the BOM length to skip.
pub fn detect(data: &[u8]) -> Result<(&'static Encoding, usize), String> {
    if let Some((enc, bom)) = Encoding::for_bom(data) {
        if enc == UTF_16LE || enc == UTF_16BE {
            return Err("UTF-16 files are not supported yet".into());
        }
        return Ok((enc, bom));
    }
    let sample = &data[..data.len().min(SAMPLE)];
    let enc = match std::str::from_utf8(sample) {
        Ok(_) => UTF_8,
        // error_len() == None means the sample just cut a valid char in half.
        Err(e) if e.error_len().is_none() => UTF_8,
        Err(_) => EUC_KR,
    };
    Ok((enc, 0))
}

pub fn decode(enc: &'static Encoding, bytes: &[u8]) -> String {
    enc.decode_without_bom_handling(bytes).0.into_owned()
}

/// Encodes a search query into the file's byte representation.
pub fn encode(enc: &'static Encoding, text: &str) -> Vec<u8> {
    enc.encode(text).0.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_utf8() {
        let (enc, bom) = detect("이름,나이\n".as_bytes()).unwrap();
        assert_eq!((enc, bom), (UTF_8, 0));
    }

    #[test]
    fn utf8_bom_is_skipped() {
        let (enc, bom) = detect(b"\xEF\xBB\xBFa,b").unwrap();
        assert_eq!((enc, bom), (UTF_8, 3));
    }

    #[test]
    fn cp949_detected_and_round_trips() {
        let bytes = encode(EUC_KR, "이름,나이");
        let (enc, _) = detect(&bytes).unwrap();
        assert_eq!(enc, EUC_KR);
        assert_eq!(decode(enc, &bytes), "이름,나이");
    }

    #[test]
    fn utf16_rejected() {
        assert!(detect(b"\xFF\xFEa\x00").is_err());
    }
}
