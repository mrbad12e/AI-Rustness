//! Tests for the vector math. Pure functions, no database.

use crate::vector;

#[test]
fn encode_and_decode_round_trip() {
    let values = vec![0.5_f32, -1.25, 0.0, 3.0];
    let bytes = vector::encode(&values).expect("encodable");
    assert_eq!(bytes.len(), values.len() * 4);
    assert_eq!(vector::decode(&bytes, values.len()), Some(values));
}

#[test]
fn encode_refuses_an_empty_or_oversized_vector() {
    // An empty vector has no direction, so it can never produce a meaningful
    // similarity; storing it would only make every query score it 0.0.
    assert_eq!(vector::encode(&[]), None);
    // A hostile or broken provider must not be able to ask for a multi-gigabyte
    // allocation through the dimension count.
    assert_eq!(vector::encode(&vec![0.1; vector::MAX_DIMS + 1]), None);
    assert!(vector::encode(&vec![0.1; vector::MAX_DIMS]).is_some());
}

#[test]
fn encode_refuses_a_non_finite_component() {
    // One NaN poisons every later cosine into NaN, and a NaN comparison sorts as
    // "not a match" while being impossible to diagnose after the fact.
    assert_eq!(vector::encode(&[0.0, f32::NAN]), None);
    assert_eq!(vector::encode(&[f32::INFINITY]), None);
}

#[test]
fn a_truncated_blob_is_refused_rather_than_shortened() {
    let values = vec![1.0_f32, 2.0, 3.0];
    let bytes = vector::encode(&values).unwrap();
    // A cosine over the wrong prefix is a plausible score for the wrong text,
    // which is worse than no score at all.
    assert_eq!(vector::decode(&bytes[..bytes.len() - 1], 3), None);
    assert_eq!(vector::decode(&bytes, 2), None);
    assert_eq!(vector::decode(&bytes, 0), None);
}

#[test]
fn a_stored_nan_is_treated_as_corruption() {
    // A hand-edited blob can hold anything; decoding it to NaN would poison a
    // whole comparison pass.
    let mut bytes = vector::encode(&[1.0_f32, 1.0]).unwrap();
    bytes[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(vector::decode(&bytes, 2), None);
}

#[test]
fn cosine_ranks_by_direction_not_magnitude() {
    // The vectors are deliberately not normalised: a self-hosted endpoint whose
    // output is unnormalised would be ranked by length if this assumed unit
    // vectors, which is a silently wrong order.
    let query = vec![1.0_f32, 0.0];
    let near = vec![10.0_f32, 0.0];
    let far = vec![1.0_f32, 1.0];
    let near_score = vector::cosine(&query, &near).unwrap();
    let far_score = vector::cosine(&query, &far).unwrap();
    assert!((near_score - 1.0).abs() < 1e-6, "{near_score}");
    assert!(far_score < near_score, "{far_score} vs {near_score}");
}

#[test]
fn cosine_of_opposite_vectors_is_negative_one() {
    let score = vector::cosine(&[1.0, 0.0], &[-1.0, 0.0]).unwrap();
    assert!((score + 1.0).abs() < 1e-6, "{score}");
}

#[test]
fn cosine_of_a_mismatched_length_or_empty_is_not_a_score() {
    assert_eq!(vector::cosine(&[1.0, 0.0], &[1.0]), None);
    assert_eq!(vector::cosine(&[], &[]), None);
    // A zero vector has no direction, so it is not evidence either way.
    assert_eq!(vector::cosine(&[1.0, 0.0], &[0.0, 0.0]), Some(0.0));
}

#[test]
fn cosine_accumulates_in_f64() {
    // 1024 near-identical components: summing in f32 loses enough precision to
    // move the score, and this is exactly the case a ranking is decided on.
    let values: Vec<f32> = (0..1024).map(|i| 1.0 + i as f32 * 1e-4).collect();
    let score = vector::cosine(&values, &values).unwrap();
    // Identical vectors must be exactly 1.0 — anything less means the norm
    // computation drifted.
    assert_eq!(score, 1.0, "{score}");
}
