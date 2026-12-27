use super::*;
use mono_proto::latest::api::{
    InputInvoiceMessageConstructor, InputPaymentCredentialsSavedConstructor,
    InputPeerEmptyConstructor, PaymentRequestedInfoConstructor,
};

#[test]
fn builds_payment_request_flags_and_detects_stars() {
    assert!(InvoiceSummaryDto::is_stars_currency("XTR"));
    assert!(!InvoiceSummaryDto::is_stars_currency("USD"));

    let invoice = InputInvoice::InputInvoiceMessage(InputInvoiceMessageConstructor {
        peer: Box::new(InputPeer::InputPeerEmpty(InputPeerEmptyConstructor {})),
        msg_id: 55,
    });
    let form = build_get_payment_form(invoice.clone(), Some("{}".into()));
    assert_eq!(form.flags, 1);

    let validate = build_validate_requested_info(
        invoice.clone(),
        PaymentRequestedInfo::PaymentRequestedInfo(PaymentRequestedInfoConstructor {
            flags: 0,
            name: None,
            phone: None,
            email: None,
            shipping_address: None,
        }),
        true,
    );
    assert_eq!(validate.flags, 1);

    let send = build_send_payment_form(
        99,
        invoice,
        Some("req-1".into()),
        Some("ship-2".into()),
        InputPaymentCredentials::InputPaymentCredentialsSaved(
            InputPaymentCredentialsSavedConstructor {
                id: "saved-token".into(),
                tmp_password: Vec::new(),
            },
        ),
        Some(100),
    );
    let expected = PaymentsSendPaymentFormRequest::REQUESTED_INFO_ID_FLAG
        | PaymentsSendPaymentFormRequest::SHIPPING_OPTION_ID_FLAG
        | PaymentsSendPaymentFormRequest::TIP_AMOUNT_FLAG;
    assert_eq!(send.flags, expected);
}
