//! The one rule for matching typed text against file bytes. Filter and search
//! both use it, so the same text finds the same rows in either.

use crate::text;
use encoding_rs::{Encoding, UTF_8};

/// A text, or a regular expression, to look for in the file's encoding.
pub struct Matcher {
    enc: &'static Encoding,
    value: String,
    /// `value` is a regular expression. Its matches cannot be found by
    /// scanning raw bytes (anchors, quotes), so each cell is tested.
    regex: bool,
    /// Runs on raw bytes. Exact for UTF-8; for CP949 every true match passes
    /// but others can too, so a hit is confirmed on decoded text. None if no
    /// such test exists for the value.
    quick: Option<regex::bytes::Regex>,
    exact: Option<regex::Regex>,
}

impl Matcher {
    /// Matches bytes that contain `value`.
    pub fn new(enc: &'static Encoding, value: &str, match_case: bool) -> Result<Self, String> {
        Self::build(enc, value, match_case, "", "")
    }

    /// Matches bytes that are `value` and nothing else.
    pub fn whole(enc: &'static Encoding, value: &str, match_case: bool) -> Result<Self, String> {
        Self::build(enc, value, match_case, r"\A", r"\z")
    }

    fn build(enc: &'static Encoding, value: &str, match_case: bool, start: &str, end: &str) -> Result<Self, String> {
        let flags = if match_case { "" } else { "(?i)" };
        let literal = format!("{flags}{start}{}{end}", regex::escape(value));
        let value = value.to_string();
        Ok(if enc == UTF_8 {
            let re = regex::bytes::Regex::new(&literal).map_err(|_| "text is too long")?;
            Matcher { enc, value, regex: false, quick: Some(re), exact: None }
        } else {
            let re = regex::Regex::new(&literal).map_err(|_| "text is too long")?;
            Matcher { enc, quick: byte_test(enc, &value, match_case), value, regex: false, exact: Some(re) }
        })
    }

    /// Matches bytes in which the regular expression `pattern` finds a match.
    pub fn regex(enc: &'static Encoding, pattern: &str, match_case: bool) -> Result<Self, String> {
        let invalid = |e: regex::Error| format!("invalid regex: {e}");
        let value = pattern.to_string();
        Ok(if enc == UTF_8 {
            let re = regex::bytes::RegexBuilder::new(pattern).case_insensitive(!match_case).build().map_err(invalid)?;
            Matcher { enc, value, regex: true, quick: Some(re), exact: None }
        } else {
            let re = regex::RegexBuilder::new(pattern).case_insensitive(!match_case).build().map_err(invalid)?;
            Matcher { enc, value, regex: true, quick: None, exact: Some(re) }
        })
    }

    pub fn is_regex(&self) -> bool {
        self.regex
    }

    pub fn is_match(&self, bytes: &[u8]) -> bool {
        self.quick.as_ref().is_none_or(|q| q.is_match(bytes)) && self.confirm(bytes)
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    /// Start of the first possible match in `bytes`.
    pub fn candidate(&self, bytes: &[u8]) -> Option<usize> {
        match &self.quick {
            Some(q) => q.find(bytes).map(|m| m.start()),
            None => (!bytes.is_empty()).then_some(0),
        }
    }

    /// Whether `bytes`, which hold a candidate, really match.
    fn confirm(&self, bytes: &[u8]) -> bool {
        self.exact.as_ref().is_none_or(|re| re.is_match(&text::decode(self.enc, bytes)))
    }
}

/// A byte pattern that every cell containing `value` passes, to skip decoding
/// the rest. It can also pass others: a CP949 trail byte can equal an ASCII
/// letter. None if case is ignored and `value` has a non-ASCII letter with
/// case, whose other case has unrelated bytes, or if it has U+FFFD, which
/// stands for any invalid byte.
fn byte_test(enc: &'static Encoding, value: &str, match_case: bool) -> Option<regex::bytes::Regex> {
    let has_case = |c: char| !c.to_lowercase().eq([c]) || !c.to_uppercase().eq([c]);
    if value.contains('\u{fffd}') || !match_case && value.chars().any(|c| !c.is_ascii() && has_case(c)) {
        return None;
    }
    let bytes: String = text::encode(enc, value).iter().map(|b| format!("\\x{b:02x}")).collect();
    let flags = if match_case { "(?-u)" } else { "(?i-u)" };
    regex::bytes::Regex::new(&format!("{flags}{bytes}")).ok()
}
