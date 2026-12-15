//! Fusor's UTC timestamps use zero, three, six or nine fractional digits.
//! Readers also accept the relaxed forms of older logs.

use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, AddAssign, RangeInclusive, Sub};
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use time::{Date, Month, SignedDuration, Time, UtcDateTime, UtcOffset};

#[cfg(test)]
mod tests;

// Keep the original limits for parsing, checked arithmetic and GC.
const YEARS: RangeInclusive<i32> = -262143..=262142;

/// Convert a wait or GC limit within the signed millisecond range.
pub fn from_std(d: Duration) -> Option<SignedDuration> {
    if d > Duration::from_millis(i64::MAX as u64) {
        return None;
    }
    SignedDuration::try_from(d).ok()
}

/// A UTC instant in session metadata, logs and journals.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timestamp {
    utc: UtcDateTime,
    // A legacy :60 is stored at :59 with the original fraction. Keep it
    // distinct from both :59 and the following minute, including when sorting.
    leap: bool,
}

impl Timestamp {
    pub fn now() -> Self {
        SystemTime::now().into()
    }

    pub fn utc_date(self) -> Date {
        self.utc.date()
    }

    /// Whole Unix milliseconds, rounding down even before the epoch.
    pub fn timestamp_millis(self) -> i64 {
        (self.utc.unix_timestamp() + i64::from(self.leap)) * 1000
            + i64::from(self.utc.millisecond())
    }

    pub fn checked_add(self, d: SignedDuration) -> Option<Self> {
        let mut utc = self.utc.checked_add(d)?;
        let mut leap = false;
        if self.leap {
            // Moving backwards out of :60 enters :59 first.
            match utc.unix_timestamp().cmp(&self.utc.unix_timestamp()) {
                Ordering::Less => utc = utc.checked_add(SignedDuration::SECOND)?,
                Ordering::Equal => leap = true,
                Ordering::Greater => {}
            }
        }
        YEARS.contains(&utc.year()).then_some(Self { utc, leap })
    }

    pub fn checked_sub(self, d: SignedDuration) -> Option<Self> {
        self.checked_add(d.checked_neg()?)
    }

    /// Eval summaries discard the entire fractional part.
    pub fn rfc3339_seconds(self) -> String {
        Rfc3339(self, false).to_string()
    }

    /// Compact UTC time used in eval run names.
    pub fn eval_stamp(self) -> String {
        let (year, month, day) = self.utc.to_calendar_date();
        let year = if (0..=9999).contains(&year) {
            format!("{year:04}")
        } else {
            format!("{year:+05}")
        };
        let (h, m, s) = self.utc.as_hms();
        format!(
            "{year}{:02}{day:02}t{h:02}{m:02}{:02}z",
            month as u8,
            s + u8::from(self.leap)
        )
    }

    /// Rate-limit waits use the local offset at the reset instant, including DST.
    pub fn local_clock(self) -> String {
        let offset = UtcOffset::local_offset_at(self.utc.into()).ok();
        self.clock_at(offset)
    }

    fn clock_at(self, offset: Option<UtcOffset>) -> String {
        let (time, suffix) = match offset.and_then(|o| self.utc.checked_to_offset(o)) {
            Some(local) => (local.time(), ""),
            None => (self.utc.time(), "Z"),
        };
        let (h, m, s) = time.as_hms();
        format!("{h:02}:{m:02}:{:02}{suffix}", s + u8::from(self.leap))
    }
}

impl From<SystemTime> for Timestamp {
    fn from(t: SystemTime) -> Self {
        let utc = UtcDateTime::from(t);
        assert!(YEARS.contains(&utc.year()), "timestamp out of range");
        Self { utc, leap: false }
    }
}

impl From<Timestamp> for SystemTime {
    fn from(t: Timestamp) -> Self {
        Self::from(t.utc) + Duration::from_secs(u64::from(t.leap))
    }
}

impl Ord for Timestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        let key = |t: &Self| (t.utc.unix_timestamp(), t.leap, t.utc.nanosecond());
        key(self).cmp(&key(other))
    }
}

impl PartialOrd for Timestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Add<SignedDuration> for Timestamp {
    type Output = Self;
    fn add(self, d: SignedDuration) -> Self {
        self.checked_add(d).expect("timestamp overflow")
    }
}

impl AddAssign<SignedDuration> for Timestamp {
    fn add_assign(&mut self, d: SignedDuration) {
        *self = *self + d;
    }
}

impl Sub<SignedDuration> for Timestamp {
    type Output = Self;
    fn sub(self, d: SignedDuration) -> Self {
        self.checked_sub(d).expect("timestamp overflow")
    }
}

impl Sub for Timestamp {
    type Output = SignedDuration;
    fn sub(self, rhs: Self) -> SignedDuration {
        // Legacy differences count days and times of day separately. Only
        // count an endpoint's leap second within its own time of day.
        let elapsed = self.utc - rhs.utc;
        let end = (self.utc.as_hms(), self.leap);
        let start = (rhs.utc.as_hms(), rhs.leap);
        if self.leap && end > start {
            elapsed + SignedDuration::SECOND
        } else if rhs.leap && end < start {
            elapsed - SignedDuration::SECOND
        } else {
            elapsed
        }
    }
}

struct Rfc3339(Timestamp, bool);

impl fmt::Display for Rfc3339 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(t, fractions) = *self;
        let (h, m, s, ns) = t.utc.as_hms_nano();
        write!(
            f,
            "{}T{h:02}:{m:02}:{:02}",
            t.utc.date(),
            s + u8::from(t.leap)
        )?;
        if fractions && ns != 0 {
            if ns.is_multiple_of(1_000_000) {
                write!(f, ".{:03}", ns / 1_000_000)?;
            } else if ns.is_multiple_of(1_000) {
                write!(f, ".{:06}", ns / 1_000)?;
            } else {
                write!(f, ".{ns:09}")?;
            }
        }
        f.write_str("Z")
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&Rfc3339(*self, true))
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_str(Parsed(
            "an RFC 3339 formatted date and time string",
            Self::from_str,
        ))
    }
}

/// Price files use the same date syntax as the timestamp's date part.
pub fn deserialize_date<'de, D: Deserializer<'de>>(d: D) -> Result<Date, D::Error> {
    d.deserialize_str(Parsed("a formatted date string", parse_date))
}

struct Parsed<T>(&'static str, fn(&str) -> Result<T, &'static str>);

impl<T> de::Visitor<'_> for Parsed<T> {
    type Value = T;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
    fn visit_str<E: de::Error>(self, value: &str) -> Result<T, E> {
        self.1(value).map_err(E::custom)
    }
}

const INVALID: &str = "input contains invalid characters";
const RANGE: &str = "input is out of range";
const SHORT: &str = "premature end of input";
const TRAILING: &str = "trailing input";

fn digits<'a>(s: &mut &'a str, max: usize) -> Result<&'a str, &'static str> {
    let n = s.bytes().take(max).take_while(u8::is_ascii_digit).count();
    if n == 0 {
        return Err(if s.is_empty() { SHORT } else { INVALID });
    }
    let (head, tail) = s.split_at(n);
    *s = tail;
    Ok(head)
}

// The original reader checked each numeric field as it was read, then
// validated the calendar date after consuming the input. Keep that order
// because these errors are printed for corrupt log and journal records.
fn field(s: &mut &str, separator: char, range: RangeInclusive<u8>) -> Result<u8, &'static str> {
    *s = s.trim_start();
    *s = s
        .strip_prefix(separator)
        .ok_or(if s.is_empty() { SHORT } else { INVALID })?
        .trim_start();
    let value = digits(s, 2)?.parse().map_err(|_| RANGE)?;
    range.contains(&value).then_some(value).ok_or(RANGE)
}

fn date_prefix(s: &mut &str) -> Result<(i32, Month, u8), &'static str> {
    *s = s.trim_start();
    let start = *s;
    let width = if let Some(rest) = s.strip_prefix(['-', '+']) {
        *s = rest;
        usize::MAX
    } else {
        4
    };
    digits(s, width)?;
    let year = start[..start.len() - s.len()].parse().map_err(|_| RANGE)?;
    let month = field(s, '-', 1..=12)?.try_into().map_err(|_| RANGE)?;
    let day = field(s, '-', 1..=31)?;
    Ok((year, month, day))
}

fn calendar_date((y, m, d): (i32, Month, u8)) -> Result<Date, &'static str> {
    if !YEARS.contains(&y) {
        return Err(RANGE);
    }
    Date::from_calendar_date(y, m, d).map_err(|_| RANGE)
}

/// Parse a price date, accepting signed years, spaces and unpadded components.
pub fn parse_date(mut s: &str) -> Result<Date, &'static str> {
    let date = date_prefix(&mut s)?;
    if !s.trim_start().is_empty() {
        return Err(TRAILING);
    }
    calendar_date(date)
}

fn offset(s: &str) -> Result<SignedDuration, &'static str> {
    fn pair(s: &mut &str) -> Result<i64, &'static str> {
        let [a, b, ..] = *s.as_bytes() else {
            return Err(SHORT);
        };
        if !a.is_ascii_digit() || !b.is_ascii_digit() {
            return Err(INVALID);
        }
        *s = &s[2..];
        Ok(i64::from((a - b'0') * 10 + b - b'0'))
    }
    let s = s.trim_start();
    if let Some(rest) = s.strip_prefix(['z', 'Z']).or_else(|| {
        s.get(..3)
            .filter(|zone| zone.eq_ignore_ascii_case("UTC"))
            .map(|_| &s[3..])
    }) {
        return if rest.trim_start().is_empty() {
            Ok(SignedDuration::ZERO)
        } else {
            Err(TRAILING)
        };
    }
    let sign = if s.starts_with('+') { 1 } else { -1 };
    let mut s =
        s.strip_prefix(['+', '-', '−'])
            .ok_or(if s.is_empty() { SHORT } else { INVALID })?;
    let hours = pair(&mut s)?;
    s = s.trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    let minutes = pair(&mut s)?;
    if minutes >= 60 {
        return Err(RANGE);
    }
    if !s.trim_start().is_empty() {
        return Err(TRAILING);
    }
    if hours >= 24 {
        return Err(RANGE);
    }
    Ok(SignedDuration::minutes(sign * (60 * hours + minutes)))
}

impl FromStr for Timestamp {
    type Err = &'static str;
    fn from_str(mut s: &str) -> Result<Self, Self::Err> {
        let date = date_prefix(&mut s)?;
        let sep = s.chars().next().ok_or(SHORT)?;
        if !matches!(sep, 'T' | 't' | ' ') {
            return Err(INVALID);
        }
        s = s[1..].trim_start();
        let h = digits(&mut s, 2)?.parse().map_err(|_| RANGE)?;
        if h > 23 {
            return Err(RANGE);
        }
        let m = field(&mut s, ':', 0..=59)?;
        let sec = field(&mut s, ':', 0..=60)?;
        let mut ns = 0;
        if let Some(rest) = s.strip_prefix('.') {
            s = rest;
            // Extra fractional digits were consumed without rounding.
            let fraction = digits(&mut s, usize::MAX)?;
            let kept = &fraction[..fraction.len().min(9)];
            ns = kept.parse::<u32>().map_err(|_| INVALID)? * 10_u32.pow(9 - kept.len() as u32);
        }
        let leap = sec == 60;
        let time = Time::from_hms_nano(h, m, sec - u8::from(leap), ns).map_err(|_| RANGE)?;
        let delta = offset(s)?;
        let utc = UtcDateTime::new(calendar_date(date)?, time)
            .checked_sub(delta)
            .ok_or(RANGE)?;
        YEARS
            .contains(&utc.year())
            .then_some(Self { utc, leap })
            .ok_or("no possible date and time matching input")
    }
}
