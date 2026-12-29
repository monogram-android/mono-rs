//! Authenticated client operations that accept generated requests and return full
//! responses.
//! This preserves optional fields, not-modified responses, cursor values and opaque
//! payloads without introducing a second copy of the TL schema. In a request with
//! `flags`, set the generated flag constant alongside its corresponding optional field.

use mono_proto::codec::{Boxed, BoxedDecode, RpcMethod};
use mono_proto::latest::api::{self, Updates};
use mono_proto_messages::dialogs::cache_from_users_chats;
use mono_proto_types::MtprotoError;
use mono_proto_types::peers::vector_boxed_items;

use crate::{access::with_client_mut, session::call_with_migrate, state::ClientState};

// Tie each function's response to the generated method signature at compile time.
// The generated RpcMethod response is boxed; the runtime decodes the same wire
// type directly into the unboxed enum.
fn call<Req, Res>(
    handle: u64,
    request: Req,
    apply: impl FnOnce(&mut ClientState, &Res) -> Result<(), MtprotoError>,
) -> Result<Res, MtprotoError>
where
    Req: Boxed + Clone + RpcMethod<Response = Box<Res>>,
    Res: BoxedDecode + mono_proto::codec::TlDecode,
{
    with_client_mut(handle, |state| {
        let response = call_with_migrate(state, |state| {
            mono_proto_runtime::api_invoke::invoke_api(
                &mut state.snapshot,
                state.api_id,
                request.clone(),
            )
        })?;
        // Apply local side effects after the migration/retry loop. A response
        // projection must never cause a state-changing RPC to be run again.
        apply(state, &response)?;
        Ok(response)
    })
}

fn ignore<T>(_: &mut ClientState, _: &T) -> Result<(), MtprotoError> {
    Ok(())
}

fn enqueue(state: &mut ClientState, updates: &Updates) -> Result<(), MtprotoError> {
    crate::management::cache_response_peers(state, updates);
    if crate::management::enqueue_response(state.snapshot.dc_id, updates).is_err() {
        // The RPC succeeded. Do not invite the caller to retry a mutation just
        // because the transport could not queue its result for update delivery.
        // Force the next drain through the existing difference recovery path.
        let dc_id = state.snapshot.dc_id;
        mono_proto_runtime::rpc::set_update_catch_up(dc_id, None);
        if let Some(mux) = mono_proto_runtime::rpc::current_session_mux()
            && mux.dc_id() == dc_id
        {
            mux.set_updates_caught_up_at(None);
        }
    }
    Ok(())
}

macro_rules! rpc {
    ($name:ident, $request:ident => $response:ident) => {
        rpc!($name, $request => $response, super::ignore);
    };
    ($name:ident, $request:ident => $response:ident, $apply:path) => {
        #[doc = concat!("Invoke [`", stringify!($request), "`](api::", stringify!($request), ") on the active client.")]
        pub fn $name(handle: u64, request: api::$request) -> Result<api::$response, MtprotoError> {
            super::call(handle, request, $apply)
        }
    };
}

fn cache_peers(
    state: &mut ClientState,
    users: &api::Vector<Box<api::User>>,
    chats: &api::Vector<Box<api::Chat>>,
) {
    cache_from_users_chats(
        &mut state.peers,
        &mut state.media,
        vector_boxed_items(users).cloned(),
        vector_boxed_items(chats).cloned(),
    );
}

/// Channel news, the chronological feed, and personalized recommendations.
pub mod feed {
    use super::{ClientState, MtprotoError, api, cache_peers, enqueue};

    rpc!(get_feed, FeedGetFeedRequest => FeedFeedMessages, cache_feed);
    rpc!(read_feed, FeedReadFeedRequest => Updates, enqueue);
    rpc!(get_for_you, FeedGetForYouRequest => FeedForYouFeed, cache_for_you);
    rpc!(get_interest_categories, FeedGetInterestCategoriesRequest => FeedInterestCategories);
    rpc!(set_interest_categories, FeedSetInterestCategoriesRequest => Bool);
    rpc!(like_post, FeedLikePostRequest => Bool);
    rpc!(dislike_post, FeedDislikePostRequest => Bool);
    rpc!(get_sponsored_messages, FeedGetSponsoredMessagesRequest => MessagesSponsoredMessages, cache_sponsored);
    rpc!(get_settings, FeedGetSettingsRequest => FeedSettings);
    rpc!(set_selected_tab, FeedSetSelectedTabRequest => FeedSettings);
    rpc!(set_expanded_view, FeedSetExpandedViewRequest => FeedSettings);
    rpc!(set_for_you_settings, FeedSetForYouSettingsRequest => FeedSettings);
    rpc!(translate_posts, FeedTranslatePostsRequest => MessagesTranslatedText);
    rpc!(get_hidden_channels, FeedGetHiddenChannelsRequest => FeedHiddenChannels, cache_hidden);
    rpc!(set_channel_hidden, FeedSetChannelHiddenRequest => Bool);
    rpc!(report_events, MessagesReportFeedEventsRequest => Bool);
    rpc!(edit_channel_news, ChannelsEditChannelNewsRequest => Updates, enqueue);
    rpc!(join_channel, ChannelsJoinChannelRequest => MessagesChatInviteJoinResult, apply_join);

    fn cache_feed(
        state: &mut ClientState,
        result: &api::FeedFeedMessages,
    ) -> Result<(), MtprotoError> {
        if let api::FeedFeedMessages::FeedFeedMessages(page) = result {
            cache_peers(state, &page.users, &page.chats);
        }
        Ok(())
    }

    fn cache_for_you(
        state: &mut ClientState,
        result: &api::FeedForYouFeed,
    ) -> Result<(), MtprotoError> {
        let api::FeedForYouFeed::FeedForYouFeed(page) = result;
        cache_peers(state, &page.users, &page.chats);
        Ok(())
    }

    fn cache_hidden(
        state: &mut ClientState,
        result: &api::FeedHiddenChannels,
    ) -> Result<(), MtprotoError> {
        let api::FeedHiddenChannels::FeedHiddenChannels(page) = result;
        cache_peers(state, &page.users, &page.chats);
        Ok(())
    }

    fn cache_sponsored(
        state: &mut ClientState,
        result: &api::MessagesSponsoredMessages,
    ) -> Result<(), MtprotoError> {
        if let api::MessagesSponsoredMessages::MessagesSponsoredMessages(page) = result {
            cache_peers(state, &page.users, &page.chats);
        }
        Ok(())
    }

    fn apply_join(
        state: &mut ClientState,
        result: &api::MessagesChatInviteJoinResult,
    ) -> Result<(), MtprotoError> {
        if let api::MessagesChatInviteJoinResult::MessagesChatInviteJoinResultOk(joined) = result {
            enqueue(state, &joined.updates)?;
        }
        Ok(())
    }
}

/// Bot profile widgets, bot settings and invitations.
pub mod bots {
    use super::{MtprotoError, api};

    rpc!(set_settings, BotsSetBotSettingsRequest => User);
    rpc!(get_profile_widget_query_answer, BotsGetProfileWidgetQueryAnswerRequest => MessagesBotWidgetQueryAnswer);
    rpc!(edit_profile_widget_data, BotsEditProfileWidgetDataRequest => Bool);
    rpc!(edit_profile_widget_chat_data, BotsEditProfileWidgetChatDataRequest => Bool);
    rpc!(get_profile_widget_public_data, BotsGetProfileWidgetPublicDataRequest => MessagesWidgetPublicData);
    rpc!(invite_users, MessagesInviteUsersToBotRequest => Bool);
}

/// Per-chat AI Compose style. An absent style clears the override.
pub mod ai_compose {
    use super::{MtprotoError, api};

    rpc!(set_chat_style, AicomposeSetChatStyleRequest => Bool);
    rpc!(get_all_drafts, MessagesGetAllDraftsRequest => Updates, cache_draft_peers);

    fn cache_draft_peers(
        state: &mut super::ClientState,
        updates: &api::Updates,
    ) -> Result<(), MtprotoError> {
        crate::management::cache_response_peers(state, updates);
        Ok(())
    }
}

/// Account diagnostics and spam controls. No diagnostics are collected or sent
/// automatically; clients choose what to report.
pub mod account {
    use super::{MtprotoError, api, enqueue};

    rpc!(report_sim_bind_diagnostics, AccountReportSimBindDiagnosticsRequest => Updates, enqueue);
    rpc!(report_not_spam, MessagesReportNotSpamRequest => Bool);
    rpc!(report_read_metrics, MessagesReportReadMetricsRequest => Bool);
    rpc!(get_notify_settings, AccountGetNotifySettingsRequest => PeerNotifySettings);
    rpc!(update_notify_settings, AccountUpdateNotifySettingsRequest => Bool);
}

/// Telegram on-chain gift and wallet operations. Payloads returned by these
/// methods are not signed or broadcast here. The caller must separately verify
/// transaction details and obtain approval in its wallet flow. These calls are
/// explicit actions; none is triggered by an update or a background task.
pub mod wallet {
    use super::{MtprotoError, api, enqueue};

    rpc!(get_star_gifts, PaymentsGetStarGiftsRequest => PaymentsStarGifts);
    rpc!(get_unique_star_gift, PaymentsGetUniqueStarGiftRequest => PaymentsUniqueStarGift);
    rpc!(get_transactions, WalletGetTransactionsRequest => WalletTransactions);
    rpc!(get_resale_star_gifts, PaymentsGetResaleStarGiftsRequest => PaymentsResaleStarGifts);
    rpc!(get_resale_star_gifts_merged, PaymentsGetResaleStarGiftsMergedRequest => PaymentsResaleStarGifts);
    rpc!(buy_star_gift_onchain, PaymentsBuyStarGiftOnchainRequest => PaymentsStarGiftOnchainSalePayload);
    rpc!(update_star_gift_onchain_price, PaymentsUpdateStarGiftOnchainPriceRequest => PaymentsStarGiftOnchainSalePayload);
    rpc!(cancel_star_gift_onchain_sale, PaymentsCancelStarGiftOnchainSaleRequest => PaymentsStarGiftOnchainSalePayload);
    rpc!(send_star_gift_onchain_offer, PaymentsSendStarGiftOnchainOfferRequest => PaymentsStarGiftOnchainOfferTx);
    rpc!(accept_star_gift_onchain_offer, PaymentsAcceptStarGiftOnchainOfferRequest => PaymentsStarGiftOnchainOfferTx);
    rpc!(decline_star_gift_onchain_offer, PaymentsDeclineStarGiftOnchainOfferRequest => Updates, enqueue);
    rpc!(cancel_star_gift_onchain_offer, PaymentsCancelStarGiftOnchainOfferRequest => PaymentsStarGiftOnchainOfferTx);
    rpc!(withdraw_stars_revenue_to_wallet, PaymentsWithdrawStarsRevenueToWalletRequest => Bool);
    rpc!(get_staking_info, WalletGetStakingInfoRequest => WalletStakingInfo);
    rpc!(stake, WalletStakeRequest => WalletStakingPrepared);
    rpc!(unstake, WalletUnstakeRequest => WalletStakingPrepared);
}

/// Full metadata reads for new TL fields not exposed by legacy DTOs. For example,
/// dialog spam and forum topics, draft AI style, peer settings, and bot widgets.
pub mod metadata {
    use super::{MtprotoError, api};

    rpc!(get_dialogs, MessagesGetDialogsRequest => MessagesDialogs);
    rpc!(get_peer_dialogs, MessagesGetPeerDialogsRequest => MessagesPeerDialogs);
    rpc!(get_peer_settings, MessagesGetPeerSettingsRequest => MessagesPeerSettings);
    rpc!(get_full_user, UsersGetFullUserRequest => UsersUserFull);
    rpc!(get_full_channel, ChannelsGetFullChannelRequest => MessagesChatFull);
    rpc!(get_full_chat, MessagesGetFullChatRequest => MessagesChatFull);
    rpc!(get_forum_topics, MessagesGetForumTopicsRequest => MessagesForumTopics);
    rpc!(get_web_page, MessagesGetWebPageRequest => MessagesWebPage);
}

#[cfg(test)]
#[path = "../tests/unit/feature_rpc_tests.rs"]
mod tests;
