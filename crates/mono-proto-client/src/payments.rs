//! Non-crypto Telegram payments (`payments.getPaymentForm`, `sendPaymentForm`,
//! `getPaymentReceipt`, `validateRequestedInfo`, `getStarsStatus`).
//! Card credentials are never stored or logged here.

use mono_proto::latest::api::{
    DataJson, DataJsonConstructor, InputInvoice, InputInvoiceMessageConstructor,
    InputPaymentCredentials, InputPeer, InputPeerSelfConstructor, LabeledPrice,
    PaymentRequestedInfo, PaymentsGetPaymentFormRequest, PaymentsGetPaymentReceiptRequest,
    PaymentsGetStarsStatusRequest, PaymentsPaymentForm, PaymentsPaymentReceipt,
    PaymentsPaymentResult, PaymentsSendPaymentFormRequest, PaymentsStarsStatus,
    PaymentsValidateRequestedInfoRequest, StarsAmount, True, TrueConstructor,
};
use mono_proto_messages::peers::{input_peer_from_cached, require_usable_peer, vector_boxed_items};
use mono_proto_runtime::api_invoke;
use mono_proto_types::MtprotoError;

use crate::access::with_client_mut;
use crate::media_download::with_peer_refresh;
use crate::session::call_with_migrate;

pub const STARS_CURRENCY: &str = "XTR";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvoiceSummaryDto {
    pub form_id: i64,
    pub bot_id: i64,
    pub title: String,
    pub description: String,
    pub currency: String,
    pub total_amount: i64,
    pub provider_name: Option<String>,
    pub provider_url: Option<String>,
    pub requires_shipping: bool,
    pub is_stars: bool,
}

impl InvoiceSummaryDto {
    pub fn is_stars_currency(currency: &str) -> bool {
        currency.eq_ignore_ascii_case(STARS_CURRENCY)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentReceiptDto {
    pub date: i32,
    pub bot_id: i64,
    pub title: String,
    pub description: String,
    pub currency: String,
    pub total_amount: i64,
    pub is_stars: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaymentOutcomeDto {
    Completed,
    VerificationNeeded { url: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StarsBalanceDto {
    pub amount: i64,
    pub nanos: i32,
}

pub fn build_get_payment_form(
    invoice: InputInvoice,
    theme_params_json: Option<String>,
) -> PaymentsGetPaymentFormRequest {
    let flags = if theme_params_json.is_some() {
        1 << 0
    } else {
        0
    };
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

fn sum_prices(prices: &mono_proto::latest::api::Vector<Box<LabeledPrice>>) -> i64 {
    vector_boxed_items(prices)
        .map(|price| match price {
            LabeledPrice::LabeledPrice(p) => p.amount,
        })
        .sum()
}

pub fn map_payment_form(form: PaymentsPaymentForm) -> InvoiceSummaryDto {
    match form {
        PaymentsPaymentForm::PaymentsPaymentForm(f) => {
            let (total_amount, currency, requires_shipping) = match f.invoice.as_ref() {
                mono_proto::latest::api::Invoice::Invoice(inv) => (
                    sum_prices(&inv.prices),
                    inv.currency.clone(),
                    inv.shipping_address_requested.is_some(),
                ),
            };
            InvoiceSummaryDto {
                form_id: f.form_id,
                bot_id: f.bot_id,
                title: f.title,
                description: f.description,
                is_stars: InvoiceSummaryDto::is_stars_currency(&currency),
                currency,
                total_amount,
                provider_name: f.native_provider,
                provider_url: Some(f.url),
                requires_shipping,
            }
        }
        PaymentsPaymentForm::PaymentsPaymentFormStars(f) => {
            let total_amount = match f.invoice.as_ref() {
                mono_proto::latest::api::Invoice::Invoice(inv) => sum_prices(&inv.prices),
            };
            InvoiceSummaryDto {
                form_id: f.form_id,
                bot_id: f.bot_id,
                title: f.title,
                description: f.description,
                currency: STARS_CURRENCY.to_owned(),
                total_amount,
                provider_name: Some("Telegram Stars".to_owned()),
                provider_url: None,
                requires_shipping: false,
                is_stars: true,
            }
        }
        PaymentsPaymentForm::PaymentsPaymentFormStarGift(f) => InvoiceSummaryDto {
            form_id: f.form_id,
            bot_id: 0,
            title: "Star Gift".to_owned(),
            description: String::new(),
            currency: STARS_CURRENCY.to_owned(),
            total_amount: match f.invoice.as_ref() {
                mono_proto::latest::api::Invoice::Invoice(inv) => sum_prices(&inv.prices),
            },
            provider_name: Some("Telegram Stars".to_owned()),
            provider_url: None,
            requires_shipping: false,
            is_stars: true,
        },
    }
}

pub fn map_payment_receipt(receipt: PaymentsPaymentReceipt) -> PaymentReceiptDto {
    match receipt {
        PaymentsPaymentReceipt::PaymentsPaymentReceipt(r) => PaymentReceiptDto {
            date: r.date,
            bot_id: r.bot_id,
            title: r.title,
            description: r.description,
            is_stars: InvoiceSummaryDto::is_stars_currency(&r.currency),
            currency: r.currency,
            total_amount: r.total_amount,
        },
        PaymentsPaymentReceipt::PaymentsPaymentReceiptStars(r) => PaymentReceiptDto {
            date: r.date,
            bot_id: r.bot_id,
            title: r.title,
            description: r.description,
            currency: r.currency,
            total_amount: r.total_amount,
            is_stars: true,
        },
    }
}

pub fn map_stars_status(status: PaymentsStarsStatus) -> StarsBalanceDto {
    let PaymentsStarsStatus::PaymentsStarsStatus(status) = status;
    match *status.balance {
        StarsAmount::StarsAmount(a) => StarsBalanceDto {
            amount: a.amount,
            nanos: a.nanos,
        },
        StarsAmount::StarsTonAmount(a) => StarsBalanceDto {
            amount: a.amount,
            nanos: 0,
        },
    }
}

pub fn get_payment_form_for_message(
    handle: u64,
    peer_id: i64,
    msg_id: i32,
    theme_params_json: Option<String>,
) -> Result<InvoiceSummaryDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, peer_id, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, peer_id)?);
                let invoice = InputInvoice::InputInvoiceMessage(InputInvoiceMessageConstructor {
                    peer: Box::new(peer),
                    msg_id,
                });
                let req = build_get_payment_form(invoice, theme_params_json.clone());
                let resp: PaymentsPaymentForm =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(map_payment_form(resp))
            })
        })
    })
}

pub fn get_payment_receipt(
    handle: u64,
    peer_id: i64,
    msg_id: i32,
) -> Result<PaymentReceiptDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, peer_id, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, peer_id)?);
                let req = build_get_payment_receipt(peer, msg_id);
                let resp: PaymentsPaymentReceipt =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(map_payment_receipt(resp))
            })
        })
    })
}

pub fn send_payment_form_for_message(
    handle: u64,
    peer_id: i64,
    msg_id: i32,
    form_id: i64,
    requested_info_id: Option<String>,
    shipping_option_id: Option<String>,
    credentials: InputPaymentCredentials,
    tip_amount: Option<i64>,
) -> Result<PaymentOutcomeDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, peer_id, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, peer_id)?);
                let invoice = InputInvoice::InputInvoiceMessage(InputInvoiceMessageConstructor {
                    peer: Box::new(peer),
                    msg_id,
                });
                let req = build_send_payment_form(
                    form_id,
                    invoice,
                    requested_info_id.clone(),
                    shipping_option_id.clone(),
                    credentials.clone(),
                    tip_amount,
                );
                let resp: PaymentsPaymentResult =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(match resp {
                    PaymentsPaymentResult::PaymentsPaymentResult(_) => PaymentOutcomeDto::Completed,
                    PaymentsPaymentResult::PaymentsPaymentVerificationNeeded(v) => {
                        PaymentOutcomeDto::VerificationNeeded { url: v.url }
                    }
                })
            })
        })
    })
}

pub fn get_stars_balance(handle: u64) -> Result<StarsBalanceDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let req = PaymentsGetStarsStatusRequest {
                flags: 0,
                ton: None,
                peer: Box::new(InputPeer::InputPeerSelf(InputPeerSelfConstructor {})),
            };
            let resp: PaymentsStarsStatus =
                api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
            Ok(map_stars_status(resp))
        })
    })
}

#[cfg(test)]
#[path = "../tests/unit/payments_tests.rs"]
mod tests;
