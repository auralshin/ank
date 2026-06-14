//! Tests for the string-serialized numeric wrappers.
//!
//! These exist to stop large integers losing precision when they cross into
//! JSON. A JSON number is an IEEE-754 double in practice, so anything above
//! 2^53 is silently rounded — which is exactly the range e18 amounts live in.
//! The tests below pin that the wrappers actually prevent it.

use ank_common::num_str::{I128S, U128S, U64S};

const WAD: u128 = 1_000_000_000_000_000_000;

// ------------------------------------------------------------- the core claim

#[test]
fn large_values_serialize_as_strings_not_numbers() {
    let v = U128S(1_000 * WAD);
    let json = serde_json::to_string(&v).unwrap();
    assert_eq!(json, "\"1000000000000000000000\"");
    assert!(
        json.starts_with('"'),
        "must be a JSON string, or a JS consumer rounds it"
    );
}

#[test]
fn a_value_beyond_f64_precision_survives_a_round_trip() {
    // 2^53 + 1 is the first integer a double cannot represent exactly.
    let exact: u64 = (1u64 << 53) + 1;
    let json = serde_json::to_string(&U64S(exact)).unwrap();
    let back: U64S = serde_json::from_str(&json).unwrap();
    assert_eq!(back.0, exact);

    // Demonstrate the failure this avoids: the same value through an f64.
    let via_double = exact as f64 as u64;
    assert_ne!(via_double, exact, "f64 should have lost the low bit");
}

#[test]
fn the_full_u128_range_round_trips() {
    for v in [0u128, 1, WAD, u128::MAX / 2, u128::MAX] {
        let json = serde_json::to_string(&U128S(v)).unwrap();
        let back: U128S = serde_json::from_str(&json).unwrap();
        assert_eq!(back.0, v, "u128 {v} did not survive");
    }
}

#[test]
fn signed_values_keep_their_sign() {
    for v in [0i128, -1, 1, i128::MIN, i128::MAX, -(WAD as i128)] {
        let json = serde_json::to_string(&I128S(v)).unwrap();
        let back: I128S = serde_json::from_str(&json).unwrap();
        assert_eq!(back.0, v, "i128 {v} did not survive");
    }
    assert_eq!(serde_json::to_string(&I128S(-5)).unwrap(), "\"-5\"");
}

#[test]
fn the_u64_range_round_trips() {
    for v in [0u64, 1, u64::MAX] {
        let back: U64S = serde_json::from_str(&serde_json::to_string(&U64S(v)).unwrap()).unwrap();
        assert_eq!(back.0, v);
    }
}

// --------------------------------------------------------------- conversions

#[test]
fn conversions_go_both_ways() {
    assert_eq!(u64::from(U64S::from(42u64)), 42);
    assert_eq!(u128::from(U128S::from(WAD)), WAD);
    assert_eq!(i128::from(I128S::from(-7i128)), -7);
}

// ------------------------------------------------------------- deserialization

#[test]
fn a_quoted_integer_deserializes() {
    let v: U128S = serde_json::from_str("\"123456789012345678901234567890\"").unwrap();
    assert_eq!(v.0, 123_456_789_012_345_678_901_234_567_890u128);
}

#[test]
fn a_non_numeric_string_is_rejected() {
    assert!(serde_json::from_str::<U128S>("\"not-a-number\"").is_err());
    assert!(serde_json::from_str::<U128S>("\"\"").is_err());
    assert!(serde_json::from_str::<U128S>("\"1.5\"").is_err());
}

#[test]
fn a_negative_value_is_rejected_by_the_unsigned_wrappers() {
    assert!(serde_json::from_str::<U128S>("\"-1\"").is_err());
    assert!(serde_json::from_str::<U64S>("\"-1\"").is_err());
    assert!(serde_json::from_str::<I128S>("\"-1\"").is_ok());
}

#[test]
fn overflow_is_rejected_rather_than_wrapping() {
    // u128::MAX + 1, which must not silently wrap to 0.
    let too_big = "\"340282366920938463463374607431768211456\"";
    assert!(serde_json::from_str::<U128S>(too_big).is_err());
}

// ----------------------------------------------------------------- structures

#[test]
fn the_wrappers_work_inside_a_struct() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Snapshot {
        ts: U64S,
        deposit_e18: U128S,
        pnl_e18: I128S,
    }

    let s = Snapshot {
        ts: U64S(1_704_067_200),
        deposit_e18: U128S(30_000 * WAD),
        pnl_e18: I128S(-(2_500 * WAD as i128)),
    };
    let json = serde_json::to_string(&s).unwrap();
    assert!(json.contains("\"30000000000000000000000\""));
    assert!(json.contains("\"-2500000000000000000000\""));
    assert_eq!(serde_json::from_str::<Snapshot>(&json).unwrap(), s);
}
