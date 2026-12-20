//! Guard the two ways decoding a JSON object as a Value can silently change
//! unrelated settings: collapsing duplicate keys and rounding numbers.

use std::collections::HashSet;
use std::io;

use serde::de::IgnoredAny;
use serde_json::{Deserializer, Map, Number, Value};

fn invalid() -> io::Error {
    io::Error::other("expected a valid JSON object")
}

pub(super) fn object(bytes: &[u8]) -> io::Result<Map<String, Value>> {
    let parsed = serde_json::from_slice(bytes);
    // An out-of-range number is valid JSON. Even if Value can't hold it, let
    // the token check below give the same precise error as for a rounded one.
    if parsed.is_err() && serde_json::from_slice::<IgnoredAny>(bytes).is_err() {
        return Err(invalid());
    }
    check_tokens(bytes)?;
    match parsed {
        Ok(Value::Object(doc)) => Ok(doc),
        _ => Err(invalid()),
    }
}

/// The JSON reader handles escapes and token boundaries, including strings
/// containing punctuation. Keep a separate set of decoded keys for each object.
fn check_tokens(mut input: &[u8]) -> io::Result<()> {
    let mut objects = Vec::new();
    while let Some((&first, rest)) = input.split_first() {
        match first {
            b'{' => objects.push(HashSet::new()),
            b'}' => {
                objects.pop();
            }
            b'"' => {
                let mut text = Deserializer::from_slice(input).into_iter::<String>();
                let Some(Ok(name)) = text.next() else {
                    return Err(invalid());
                };
                input = input[text.byte_offset()..].trim_ascii_start();
                if input.starts_with(b":")
                    && let Some(keys) = objects.last_mut()
                    && let Some(duplicate) = keys.replace(name)
                {
                    return Err(io::Error::other(format!(
                        "duplicate JSON key '{duplicate}'"
                    )));
                }
                continue;
            }
            b'-' | b'0'..=b'9' => {
                // IgnoredAny skips a number without first converting it to f64.
                let mut token = Deserializer::from_slice(input).into_iter::<IgnoredAny>();
                if !matches!(token.next(), Some(Ok(_))) {
                    return Err(invalid());
                }
                let (raw, next) = input.split_at(token.byte_offset());
                let raw = std::str::from_utf8(raw).map_err(|_| invalid())?;
                if !round_trips(raw) {
                    return Err(io::Error::other(format!(
                        "JSON number {raw} cannot be written back exactly"
                    )));
                }
                input = next;
                continue;
            }
            _ => {}
        }
        input = rest;
    }
    Ok(())
}

fn round_trips(raw: &str) -> bool {
    let Ok(number) = raw.parse::<Number>() else {
        return false;
    };
    if number.is_i64() || number.is_u64() {
        return true;
    }
    let written = number.to_string();
    raw == written || decimal(raw) == decimal(&written)
}

/// Compare exact decimal values without reducing either to floating point.
/// 0.03140 and 314e-4 both have digits 314 and decimal point position -1.
fn decimal(raw: &str) -> Option<(bool, String, i64)> {
    let negative = raw.starts_with('-');
    let unsigned = raw.trim_start_matches('-');
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = [whole, fraction].concat();
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some((negative, String::new(), 0));
    }
    // The settings size limit bounds the length adjustment. An exponent
    // outside i32 cannot match the output of a finite nonzero f64 here.
    let point =
        i64::from(exponent.parse::<i32>().ok()?) + digits.len() as i64 - fraction.len() as i64;
    Some((negative, digits.trim_end_matches('0').to_owned(), point))
}
