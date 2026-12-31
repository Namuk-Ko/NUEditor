//! Encoding detection and conversion. Supports UTF-8 (with or without BOM)
//! and CP949/EUC-KR. UTF-16 is rejected because newline scanning works on
//! single bytes.

use encoding_rs::{Encoding, EUC_KR, UTF_16BE, UTF_16LE, UTF_8};
use rayon::prelude::*;

const SAMPLE: usize = 1 << 20;

/// The encodings a file can be read in, when the user chooses.
#[derive(Clone, Copy, PartialEq, Debug, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    Utf8,
    Cp949,
}

/// Returns the encoding, chosen or else detected, and the BOM length to skip.
pub fn encoding_of(data: &[u8], choice: Option<Choice>) -> Result<(&'static Encoding, usize), String> {
    let mark = Encoding::for_bom(data);
    if mark.is_some_and(|(enc, _)| enc == UTF_16LE || enc == UTF_16BE) {
        return Err("UTF-16 files are not supported yet".into());
    }
    match (choice, mark) {
        (Some(Choice::Cp949), _) => Ok((EUC_KR, 0)),
        (_, Some(found)) => Ok(found),
        (Some(Choice::Utf8), None) => Ok((UTF_8, 0)),
        (None, None) => Ok((detect(data), 0)),
    }
}

fn detect(data: &[u8]) -> &'static Encoding {
    // Plain ASCII says nothing about the encoding, so sample from the first
    // part that has other characters.
    let start = data.par_chunks(SAMPLE).position_first(|c| !c.is_ascii()).unwrap_or(0) * SAMPLE;
    let sample = &data[start..data.len().min(start + SAMPLE)];
    match std::str::from_utf8(sample) {
        Ok(_) => UTF_8,
        // error_len() == None means the sample just cut a valid char in half.
        Err(e) if e.error_len().is_none() => UTF_8,
        Err(_) if mostly_utf8(sample) => UTF_8,
        Err(_) => EUC_KR,
    }
}

/// Whether this is UTF-8 with a few broken characters. Short CP949 text can
/// look like that too, but then it reads as CP949 without errors.
fn mostly_utf8(bytes: &[u8]) -> bool {
    let (mut valid, mut broken) = (0, 0);
    for chunk in bytes.utf8_chunks() {
        valid += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        broken += usize::from(!chunk.invalid().is_empty());
    }
    valid > 2 * broken && EUC_KR.decode_without_bom_handling(bytes).1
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
        let (enc, bom) = encoding_of("이름,나이\n".as_bytes(), None).unwrap();
        assert_eq!((enc, bom), (UTF_8, 0));
    }

    #[test]
    fn utf8_bom_is_skipped() {
        let (enc, bom) = encoding_of(b"\xEF\xBB\xBFa,b", None).unwrap();
        assert_eq!((enc, bom), (UTF_8, 3));
    }

    #[test]
    fn a_chosen_encoding_is_not_judged() {
        let korean = encode(EUC_KR, "이름");
        assert_eq!(encoding_of(&korean, Some(Choice::Utf8)).unwrap(), (UTF_8, 0));
        assert_eq!(encoding_of("이름".as_bytes(), Some(Choice::Cp949)).unwrap(), (EUC_KR, 0));
        assert_eq!(encoding_of(b"\xEF\xBB\xBFa", Some(Choice::Utf8)).unwrap(), (UTF_8, 3));
        assert_eq!(encoding_of(b"\xEF\xBB\xBFa", Some(Choice::Cp949)).unwrap(), (EUC_KR, 0));
        assert!(encoding_of(b"\xFF\xFEa\x00", Some(Choice::Cp949)).is_err());
    }

    #[test]
    fn encoding_is_judged_after_a_long_ascii_start() {
        let mut bytes = vec![b'a'; SAMPLE + 10];
        bytes.extend(encode(EUC_KR, "이름"));
        assert_eq!(detect(&bytes), EUC_KR);
        bytes.truncate(SAMPLE + 10);
        assert_eq!(detect(&bytes), UTF_8);
        bytes.extend("이름".as_bytes());
        assert_eq!(detect(&bytes), UTF_8);
    }

    #[test]
    fn cp949_detected_and_round_trips() {
        let bytes = encode(EUC_KR, "이름,나이");
        let enc = detect(&bytes);
        assert_eq!(enc, EUC_KR);
        assert_eq!(decode(enc, &bytes), "이름,나이");
    }

    #[test]
    fn a_few_broken_characters_do_not_make_utf8_cp949() {
        let mut bytes = "번호,이름\n1,가나다\n2,라마바\n".as_bytes().to_vec();
        bytes.remove(20);
        assert!(std::str::from_utf8(&bytes).is_err());
        assert_eq!(detect(&bytes), UTF_8);
        // Every CP949 syllable, and symbols, some of which look like UTF-8.
        let all: String = ('가'..='힣').chain("㎡①②③αβγ─│┌┐±×÷°′″℃".chars()).collect();
        let short = all.chars().collect::<Vec<_>>();
        for text in short.chunks(3) {
            let bytes = encode(EUC_KR, &format!("a,{}\n", text.iter().collect::<String>()));
            // A few of them are flawless UTF-8 as well.
            if std::str::from_utf8(&bytes).is_err() {
                assert_eq!(detect(&bytes), EUC_KR, "{text:?}");
            }
        }
    }

    #[test]
    fn utf16_rejected() {
        assert!(encoding_of(b"\xFF\xFEa\x00", None).is_err());
    }
}
