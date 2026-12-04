use crate::MtprotoError;
use crate::access::{with_client_mut, with_read_lane};
use crate::registry::get_client;
use mono_proto::latest::api::{
    AvailableReaction, Bool, Config, HelpGetConfigRequest, MessagesAvailableReactions,
    MessagesGetAvailableReactionsRequest, MessagesSetDefaultReactionRequest, Reaction,
    ReactionEmojiConstructor, Vector,
};
use mono_proto_runtime::api_invoke::invoke_api;
use mono_proto_runtime::rpc::with_rpc_timeout_secs;
use mono_proto_runtime::scheduler;
use mono_proto_storage::client_session::ChannelRecovery;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const SERVER_TIME_RPC_SECONDS: u64 = 2;

/// Read the account preference, preserving custom emoji identity when present.
pub fn get_default_reaction(handle: u64) -> Result<Option<crate::ReactionChoiceDto>, MtprotoError> {
    with_read_lane(handle, |state| {
        if state.user_id.is_none() || state.session_dead {
            return Err(MtprotoError::Message("account unavailable".into()));
        }
        let Config::Config(config) = with_rpc_timeout_secs(5, || {
            invoke_api(&mut state.snapshot, state.api_id, HelpGetConfigRequest {})
        })?;
        Ok(match config.reactions_default.as_deref() {
            Some(Reaction::ReactionEmoji(value)) => Some(crate::ReactionChoiceDto {
                emoticon: value.emoticon.clone(),
                document_id: 0,
            }),
            Some(Reaction::ReactionCustomEmoji(value)) => Some(crate::ReactionChoiceDto {
                emoticon: String::new(),
                document_id: value.document_id,
            }),
            _ => None,
        })
    })
}

/// Standard reactions available to every account.
pub fn get_standard_reactions(handle: u64) -> Result<Vec<String>, MtprotoError> {
    with_read_lane(handle, |state| {
        let response: MessagesAvailableReactions = with_rpc_timeout_secs(5, || {
            invoke_api(
                &mut state.snapshot,
                state.api_id,
                MessagesGetAvailableReactionsRequest { hash: 0 },
            )
        })?;
        let MessagesAvailableReactions::MessagesAvailableReactions(catalog) = response else {
            return Err(MtprotoError::Message("reaction catalog unavailable".into()));
        };
        let Vector::Vector(reactions) = *catalog.reactions;
        Ok(reactions
            .field_1
            .into_iter()
            .filter_map(|entry| {
                let AvailableReaction::AvailableReaction(entry) = *entry;
                (entry.inactive.is_none() && entry.premium.is_none() && !entry.reaction.is_empty())
                    .then_some(entry.reaction)
            })
            .collect())
    })
}

pub fn set_default_emoji_reaction(handle: u64, emoticon: &str) -> Result<bool, MtprotoError> {
    with_client_mut(handle, |state| {
        if state.user_id.is_none() || state.session_dead || emoticon.is_empty() {
            return Err(MtprotoError::Message("default reaction unavailable".into()));
        }
        let result: Bool = with_rpc_timeout_secs(5, || {
            invoke_api(
                &mut state.snapshot,
                state.api_id,
                MessagesSetDefaultReactionRequest {
                    reaction: Box::new(Reaction::ReactionEmoji(ReactionEmojiConstructor {
                        emoticon: emoticon.to_owned(),
                    })),
                },
            )
        })?;
        Ok(matches!(result, Bool::BoolTrue(_)))
    })
}

/// The authenticated server second sampled during a monotonic request interval.
/// A caller must still bind the sample to its current account ownership.
#[derive(Clone, Copy, Debug)]
pub struct ServerTimeSample {
    pub server_second: i64,
    pub requested_at: Instant,
    pub received_at: Instant,
}

/// Fetch the current server second without changing any chat state.
pub fn get_server_time_sample(handle: u64) -> Result<ServerTimeSample, MtprotoError> {
    with_read_lane(handle, |state| {
        if state.user_id.is_none() || state.session_dead {
            return Err(MtprotoError::Message("account unavailable".into()));
        }
        let requested_at = Instant::now();
        let Config::Config(config) = with_rpc_timeout_secs(SERVER_TIME_RPC_SECONDS, || {
            invoke_api(&mut state.snapshot, state.api_id, HelpGetConfigRequest {})
        })?;
        let received_at = Instant::now();
        if config.date <= 0
            || config.expires <= config.date
            || config.this_dc != state.snapshot.dc_id
            || received_at.duration_since(requested_at)
                > Duration::from_secs(SERVER_TIME_RPC_SECONDS)
        {
            return Err(MtprotoError::Message(
                "server time sample unavailable".into(),
            ));
        }
        Ok(ServerTimeSample {
            server_second: i64::from(config.date),
            requested_at,
            received_at,
        })
    })
}

pub fn schedule_transfer_config(handle: u64) {
    let Ok(client) = get_client(handle) else {
        return;
    };
    if client.data.lock().user_id.is_none() {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let due = client.policy.config_due.load(Ordering::Acquire);
    if due > now
        || client
            .policy
            .config_due
            .compare_exchange(due, now + 3600, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return;
    }
    let weak = Arc::downgrade(&client);
    let spawned = std::thread::Builder::new()
        .name("mtproto-transfer-config".into())
        .spawn(move || {
            let result = scheduler::with_class(scheduler::RequestClass::BackgroundRead, || {
                with_client_mut(handle, |state| {
                    mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
                        mono_proto_messages::extras_rpc::animated_emoji_max(
                            &mut state.snapshot,
                            state.api_id,
                        )
                    })
                })
            });
            if result.is_err()
                && let Some(client) = weak.upgrade()
            {
                client.policy.config_due.store(now + 60, Ordering::Release);
            }
        });
    if spawned.is_err() {
        client.policy.config_due.store(now + 60, Ordering::Release);
    }
}

/// Offscreen previews leave gaps durable; only the open chat and exceptions recover them.
pub fn update_lazy_sync_config(handle: u64, lazy: bool, exceptions: Vec<i64>) {
    let Ok(client) = get_client(handle) else {
        return;
    };
    let mut d = client.data.lock();
    if lazy && !d.lazy_channel_updates {
        let pending: Vec<_> = d
            .channel_recovery
            .iter()
            .filter(|entry| {
                !entry.watching
                    && entry.chat_id != d.last_history_chat_id
                    && !exceptions.contains(&entry.chat_id)
            })
            .map(|entry| entry.chat_id)
            .collect();
        d.lazy_channel_recovery.extend(pending);
    }
    d.lazy_channel_updates = lazy;
    d.lazy_sync_exceptions = exceptions.into_iter().collect();
    if lazy {
        return;
    }
    let pending = std::mem::take(&mut d.lazy_channel_recovery);
    for chat_id in pending {
        if d.channel_recovery
            .iter()
            .any(|entry| entry.chat_id == chat_id)
        {
            continue;
        }
        d.channel_recovery.push_back(ChannelRecovery {
            chat_id,
            due_at: 0,
            watching: false,
        });
    }
}
