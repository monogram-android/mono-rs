use super::*;

#[test]
fn theme_format_is_platform_supplied_and_validated() {
    assert_eq!(theme_format("android").unwrap(), "android");
    assert_eq!(theme_format(" TDesktop ").unwrap(), "tdesktop");
    assert!(theme_format("").is_err());
    assert!(theme_format("../android").is_err());
    assert!(theme_format(&"a".repeat(33)).is_err());
}

#[test]
fn bool_result_rejects_false() {
    assert!(bool_result(Bool::BoolTrue(BoolTrueConstructor {}), "x").is_ok());
    assert!(bool_result(Bool::BoolFalse(BoolFalseConstructor {}), "x").is_err());
}

#[test]
fn current_proof_is_empty_without_password_and_required_with_one() {
    let mut pwd = mono_proto::latest::api::AccountPasswordConstructor {
        flags: 0,
        has_password: None,
        has_recovery: None,
        has_secure_values: None,
        current_algo: None,
        srp_b: None,
        srp_id: None,
        hint: None,
        email_unconfirmed_pattern: None,
        new_algo: Box::new(PasswordKdfAlgo::PasswordKdfAlgoUnknown(
            mono_proto::latest::api::PasswordKdfAlgoUnknownConstructor {},
        )),
        new_secure_algo: Box::new(
            mono_proto::latest::api::SecurePasswordKdfAlgo::SecurePasswordKdfAlgoUnknown(
                mono_proto::latest::api::SecurePasswordKdfAlgoUnknownConstructor {},
            ),
        ),
        secure_random: Vec::new(),
        pending_reset_date: None,
        login_email_pattern: None,
    };
    assert!(matches!(
        current_proof(&pwd, None).unwrap(),
        InputCheckPasswordSrp::InputCheckPasswordEmpty(_)
    ));
    pwd.has_password = Some(Box::new(True::True(TrueConstructor {})));
    assert!(current_proof(&pwd, None).is_err());
    assert!(current_proof(&pwd, Some("")).is_err());
}
