use super::*;

#[test]
fn sticker_send_requires_persisted_random_id() {
    let result = send_sticker_with_random_id(0, 1, (2, 3), 4, 0, 0, 0);
    assert!(
        matches!(result, Err(MtprotoError::Message(message)) if message == "sticker send requires a persisted random id")
    );
}
