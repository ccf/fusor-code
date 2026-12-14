use super::*;

// Captured with the original serde implementation and each of Fusor's format strings.
#[test]
fn golden_timestamp_formats() {
    #[rustfmt::skip]
    let cases = [
        ("1970-01-01T00:00:00Z", r#""1970-01-01T00:00:00Z""#, "1970-01-01T00:00:00Z",
         "19700101t000000z", "1970-01-01", "00:00:00", 0),
        ("1969-12-31T23:59:59.999999999Z", r#""1969-12-31T23:59:59.999999999Z""#, "1969-12-31T23:59:59Z",
         "19691231t235959z", "1969-12-31", "23:59:59", -1),
        ("1999-12-31T23:59:59.5Z", r#""1999-12-31T23:59:59.500Z""#, "1999-12-31T23:59:59Z",
         "19991231t235959z", "1999-12-31", "23:59:59", 946684799500),
        ("2000-01-01T00:00:00.123Z", r#""2000-01-01T00:00:00.123Z""#, "2000-01-01T00:00:00Z",
         "20000101t000000z", "2000-01-01", "00:00:00", 946684800123),
        ("2000-02-29T08:09:10.123456Z", r#""2000-02-29T08:09:10.123456Z""#, "2000-02-29T08:09:10Z",
         "20000229t080910z", "2000-02-29", "08:09:10", 951811750123),
        ("2024-02-29T21:22:23.123456789Z", r#""2024-02-29T21:22:23.123456789Z""#, "2024-02-29T21:22:23Z",
         "20240229t212223z", "2024-02-29", "21:22:23", 1709241743123),
        ("2026-11-09T12:00:00.000001Z", r#""2026-11-09T12:00:00.000001Z""#, "2026-11-09T12:00:00Z",
         "20261109t120000z", "2026-11-09", "12:00:00", 1794225600000),
        ("2026-11-09T01:02:03.010Z", r#""2026-11-09T01:02:03.010Z""#, "2026-11-09T01:02:03Z",
         "20261109t010203z", "2026-11-09", "01:02:03", 1794186123010),
        ("2026-12-31T23:59:59.100100Z", r#""2026-12-31T23:59:59.100100Z""#, "2026-12-31T23:59:59Z",
         "20261231t235959z", "2026-12-31", "23:59:59", 1798761599100),
        ("2027-01-01T00:00:00.000000001Z", r#""2027-01-01T00:00:00.000000001Z""#, "2027-01-01T00:00:00Z",
         "20270101t000000z", "2027-01-01", "00:00:00", 1798761600000),
        ("2027-01-01T00:00:00.12345670Z", r#""2027-01-01T00:00:00.123456700Z""#, "2027-01-01T00:00:00Z",
         "20270101t000000z", "2027-01-01", "00:00:00", 1798761600123),
        ("2038-01-19T03:14:08Z", r#""2038-01-19T03:14:08Z""#, "2038-01-19T03:14:08Z",
         "20380119t031408z", "2038-01-19", "03:14:08", 2147483648000),
        ("9999-12-31T23:59:59.999Z", r#""9999-12-31T23:59:59.999Z""#, "9999-12-31T23:59:59Z",
         "99991231t235959z", "9999-12-31", "23:59:59", 253402300799999),
        ("+012345-01-01T00:00:00Z", r#""+12345-01-01T00:00:00Z""#, "+12345-01-01T00:00:00Z",
         "+123450101t000000z", "+12345-01-01", "00:00:00", 327403382400000),
        ("-0001-12-30T06:30:59Z", r#""-0001-12-30T06:30:59Z""#, "-0001-12-30T06:30:59Z",
         "-00011230t063059z", "-0001-12-30", "06:30:59", -62167368541000),
        ("2016-12-31T23:59:60.25Z", r#""2016-12-31T23:59:60.250Z""#, "2016-12-31T23:59:60Z",
         "20161231t235960z", "2016-12-31", "23:59:60", 1483228800250),
    ];
    for (input, json, seconds, stamp, date, clock, millis) in cases {
        let t: Timestamp = input.parse().unwrap();
        assert_eq!(serde_json::to_string(&t).unwrap(), json);
        assert_eq!(serde_json::from_str::<Timestamp>(json).unwrap(), t);
        assert_eq!(t.rfc3339_seconds(), seconds);
        assert_eq!(t.eval_stamp(), stamp);
        assert_eq!(t.utc_date().to_string(), date);
        assert_eq!(parse_date(date).unwrap(), t.utc_date());
        assert_eq!(t.clock_at(Some(UtcOffset::UTC)), clock);
        assert_eq!(t.timestamp_millis(), millis);
    }
}

#[test]
fn golden_legacy_timestamp_inputs() {
    #[rustfmt::skip]
    let cases = [
        ("2026-11-9t1:2:3.1z", "2026-11-09T01:02:03.100Z"),
        ("2026-11-09 01:02:03.123456789987654321 Z", "2026-11-09T01:02:03.123456789Z"),
        ("2026-11-9 01:02:03.0000010 UTC", "2026-11-09T01:02:03.000001Z"),
        (" 2026- 11-9T 1 :2: 3.0015uTC ", "2026-11-09T01:02:03.001500Z"),
        ("2026-01-01T00:30:00+01:00", "2025-12-31T23:30:00Z"),
        ("1999-12-31T23:00:00-0130", "2000-01-01T00:30:00Z"),
        ("2024-02-29T00:01:02−00:30", "2024-02-29T00:31:02Z"),
        ("2016-12-31T23:59:60.123456789+0000", "2016-12-31T23:59:60.123456789Z"),
        ("2017-01-01t00:59:60+01:00", "2016-12-31T23:59:60Z"),
        ("0000-1-1 0:0:0Z", "0000-01-01T00:00:00Z"),
        ("+262142-12-31T23:59:59Z", "+262142-12-31T23:59:59Z"),
        ("-262143-01-01T00:00:00Z", "-262143-01-01T00:00:00Z"),
        ("2026-10-1t1:2:3+02 30", "2026-09-30T22:32:03Z"),
        ("2026-11-01T03:04:05.00000000001Z", "2026-11-01T03:04:05Z"),
    ];
    for (input, canonical) in cases {
        let t: Timestamp = serde_json::from_value(serde_json::json!(input)).unwrap();
        assert_eq!(serde_json::to_value(t).unwrap(), canonical, "{input}");
    }
}

#[test]
fn malformed_times_do_not_become_valid_log_records() {
    for input in [
        "2023-02-29T00:00:00Z",
        "2024-02-29T24:00:00Z",
        "2024-02-29T00:00:61Z",
        "2024-02-29T00:00:00.Z",
        "2024-02-29T00:00:00",
        "2024-02-29T00:00:00Zx",
        "2024-02-29T00:00:00+01",
        "2024-02-29T00:00:00+01:60",
        "2024-02-29T00:00:00+24:00",
        "12345-01-01T00:00:00Z",
        "+262143-01-01T00:00:00Z",
        "-262144-12-31T23:59:59Z",
    ] {
        assert!(input.parse::<Timestamp>().is_err(), "{input}");
    }
}

#[test]
fn checked_arithmetic_keeps_the_original_range() {
    use std::time::Duration;

    let max: Timestamp = "+262142-12-31T23:59:59.999999999Z".parse().unwrap();
    let min: Timestamp = "-262143-01-01T00:00:00Z".parse().unwrap();
    let tick = SignedDuration::nanoseconds(1);
    assert_eq!(max.checked_add(tick), None);
    assert_eq!(min.checked_sub(tick), None);
    let limit = Duration::from_millis(i64::MAX as u64);
    assert_eq!(
        from_std(limit),
        Some(SignedDuration::milliseconds(i64::MAX))
    );
    assert_eq!(from_std(limit + Duration::from_nanos(1)), None);
    assert_eq!(from_std(Duration::MAX), None);
}

#[test]
fn leap_second_order_and_arithmetic() {
    let before: Timestamp = "2016-12-31T23:59:59.999Z".parse().unwrap();
    let leap: Timestamp = "2016-12-31T23:59:60.250Z".parse().unwrap();
    let after: Timestamp = "2017-01-01T00:00:00Z".parse().unwrap();
    assert!(before < leap && leap < after);
    assert_eq!(leap - before, SignedDuration::milliseconds(251));
    assert_eq!(leap - SignedDuration::milliseconds(251), before);
    assert_eq!(leap + SignedDuration::milliseconds(750), after);
    assert_eq!(after - leap, SignedDuration::milliseconds(-250));
}

#[test]
fn unavailable_local_offset_labels_utc() {
    let t: Timestamp = "2024-03-10T01:59:59.999-05:00".parse().unwrap();
    assert_eq!(t.clock_at(None), "06:59:59Z");
}

#[test]
fn difference_between_two_leap_seconds_counts_the_later_one() {
    let earlier: Timestamp = "2016-12-31T23:58:60Z".parse().unwrap();
    let later: Timestamp = "2016-12-31T23:59:60Z".parse().unwrap();
    assert_eq!(later - earlier, SignedDuration::seconds(61));
    assert_eq!(earlier - later, SignedDuration::seconds(-61));
}
