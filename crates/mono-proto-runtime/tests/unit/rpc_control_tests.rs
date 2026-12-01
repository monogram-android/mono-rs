use super::*;

fn frame(payload: &[u8]) -> Vec<u8> {
    PaddedIntermediate::default()
        .encode_with_padding(payload, &[])
        .unwrap()
}

#[test]
fn quick_ack_preserves_buffered_authenticated_frame_and_missing_key_is_not_revocation() {
    let ack = [vec![0xff; 4], 7_u32.to_le_bytes().to_vec()].concat();
    let payload = vec![0xab; 32];
    let mut input = FramedInput::default();
    let started = std::time::Instant::now();
    input.record_read(&[frame(&ack), frame(&payload)].concat(), started);
    let received = try_decode_complete(&mut PaddedIntermediate::default(), &mut input)
        .unwrap()
        .unwrap();
    assert_eq!(
        (received.payload, received.first_observed_at),
        (payload, Some(started))
    );
    assert!(input.is_empty());
    let mut missing = FramedInput::default();
    missing.record_read(&frame(&(-404_i32).to_le_bytes()), started);
    let error = try_decode_complete(&mut PaddedIntermediate::default(), &mut missing).unwrap_err();
    assert_eq!(error.to_string(), "MTProto transport error -404");
    assert_ne!(
        crate::rpc::supervisor::failure_class(&error),
        crate::rpc::supervisor::FailureClass::Authorization
    );
}

#[test]
fn quick_ack_flood_is_bounded() {
    let ack = [vec![0xff; 4], 7_u32.to_le_bytes().to_vec()].concat();
    let mut input = FramedInput::default();
    input.record_read(&frame(&ack).repeat(256), std::time::Instant::now());
    let error = try_decode_complete(&mut PaddedIntermediate::default(), &mut input).unwrap_err();
    assert!(error.to_string().contains("control frame limit"));
    assert!(input.is_empty());
}

#[test]
fn fragmented_frame_and_buffered_sibling_keep_their_own_first_read() {
    use std::time::{Duration, Instant};
    let early = Instant::now();
    let later = early + Duration::from_millis(80);
    let first = frame(&[0xaa; 32]);
    let second = frame(&[0xbb; 32]);
    let mut input = FramedInput::default();
    let mut framing = PaddedIntermediate::default();
    input.record_read(&first[..12], early);
    assert!(
        try_decode_complete(&mut framing, &mut input)
            .unwrap()
            .is_none()
    );
    input.record_read(&[&first[12..], second.as_slice()].concat(), later);
    let a = try_decode_complete(&mut framing, &mut input)
        .unwrap()
        .unwrap();
    let b = try_decode_complete(&mut framing, &mut input)
        .unwrap()
        .unwrap();
    assert_eq!(a.first_observed_at, Some(early));
    assert_eq!(b.first_observed_at, Some(later));
    assert!(input.is_empty());
}
