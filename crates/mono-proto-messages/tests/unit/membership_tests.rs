use super::*;

#[test]
fn absent_membership_does_not_grant_access() {
    let result = membership_granted(-123, &[]);
    assert!(!result.joined);
    assert!(!result.can_send_plain);
    assert!(!result.can_send_photos);
    assert!(!result.can_send_polls);
}

#[test]
fn block_mutation_requires_server_confirmation() {
    use mono_proto::latest::api::{BoolFalseConstructor, BoolTrueConstructor};
    assert!(confirm_block_result(Bool::BoolTrue(BoolTrueConstructor {})).is_ok());
    assert!(confirm_block_result(Bool::BoolFalse(BoolFalseConstructor {})).is_err());
}
