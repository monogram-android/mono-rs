//! Non-crypto Telegram payments (`payments.getPaymentForm`, `sendPaymentForm`,
//! `getPaymentReceipt`, `validateRequestedInfo`) and Telegram Stars invoices.
//! Card credentials are never stored or logged here.

use mono_proto::latest::api::{
    DataJson, DataJsonConstructor, InputInvoice, InputPaymentCredentials, InputPeer,
    PaymentRequestedInfo, PaymentsGetPaymentFormRequest, PaymentsGetPaymentReceiptRequest,
    PaymentsSendPaymentFormRequest, PaymentsValidateRequestedInfoRequest, True, TrueConstructor,
};

pub const STARS_CURRENCY: &str = "XTR";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvoiceSummaryDto {
    pub title: String,
    pub description: String,
    pub currency: String,
    pub total_amount: i64,
    pub provider_name: Option<String>,
    pub requires_shipping: bool,
    pub is_stars: bool,
}

impl InvoiceSummaryDto {
    pub fn is_stars_currency(currency: &str) -> bool {
        currency.eq_ignore_ascii_case(STARS_CURRENCY)
    }
}

pub fn build_get_payment_form(
    invoice: InputInvoice,
    theme_params_json: Option<String>,
) -> PaymentsGetPaymentFormRequest {
    let flags = if theme_params_json.is_some() { 1 << 0 } else { 0 };
    PaymentsGetPaymentFormRequest {
        flags,
        invoice: Box::new(invoice),
        theme_params: theme_params_json
            .map(|data| Box::new(DataJson::DataJson(DataJsonConstructor { data }))),
    }
}

pub fn build_get_payment_receipt(peer: InputPeer, msg_id: i32) -> PaymentsGetPaymentReceiptRequest {
    PaymentsGetPaymentReceiptRequest {
        peer: Box::new(peer),
        msg_id,
    }
}

pub fn build_validate_requested_info(
    invoice: InputInvoice,
    info: PaymentRequestedInfo,
    save: bool,
) -> PaymentsValidateRequestedInfoRequest {
    let flags = if save { 1 << 0 } else { 0 };
    PaymentsValidateRequestedInfoRequest {
        flags,
        save: save.then(|| Box::new(True::True(TrueConstructor {}))),
        invoice: Box::new(invoice),
        info: Box::new(info),
    }
}

pub fn build_send_payment_form(
    form_id: i64,
    invoice: InputInvoice,
    requested_info_id: Option<String>,
    shipping_option_id: Option<String>,
    credentials: InputPaymentCredentials,
    tip_amount: Option<i64>,
) -> PaymentsSendPaymentFormRequest {
    let mut flags = 0;
    if requested_info_id.is_some() {
        flags |= PaymentsSendPaymentFormRequest::REQUESTED_INFO_ID_FLAG;
    }
    if shipping_option_id.is_some() {
        flags |= PaymentsSendPaymentFormRequest::SHIPPING_OPTION_ID_FLAG;
    }
    if tip_amount.is_some() {
        flags |= PaymentsSendPaymentFormRequest::TIP_AMOUNT_FLAG;
    }
    PaymentsSendPaymentFormRequest {
        flags,
        form_id,
        invoice: Box::new(invoice),
        requested_info_id,
        shipping_option_id,
        credentials: Box::new(credentials),
        tip_amount,
    }
}

#[cfg(test)]
mod tests {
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
}
