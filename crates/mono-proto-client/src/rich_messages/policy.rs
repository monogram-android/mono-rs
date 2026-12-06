use mono_proto::latest::api::{
    HelpAppConfig, HelpGetAppConfigRequest, JsonObjectValue, JsonValue, Vector,
};
use mono_proto_runtime::{api_invoke::invoke_api, rpc::with_rpc_timeout_secs};

use crate::{
    MtprotoError,
    access::{ensure_ready, with_read_lane},
};

/// Server rollout for the rich editor. Premium formatting and peer permissions
/// are checked separately when posting a document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PostingMode {
    Disabled,
    #[default]
    Premium,
    Enabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RichMessagePolicy {
    pub posting: PostingMode,
    pub max_text_length: u32,
    pub max_blocks: u32,
    pub max_depth: u32,
    pub max_media: u32,
    pub max_table_columns: u32,
}

impl Default for RichMessagePolicy {
    fn default() -> Self {
        // Telegram Desktop's RichMessageLimits when keys are absent.
        Self {
            posting: PostingMode::Premium,
            max_text_length: 32_768,
            max_blocks: 500,
            max_depth: 16,
            max_media: 50,
            max_table_columns: 20,
        }
    }
}

/// Fetch the current account's editor rollout and document limits. Call on
/// demand, outside startup. A network failure must not turn into eligibility.
pub fn get_policy(handle: u64) -> Result<RichMessagePolicy, MtprotoError> {
    with_read_lane(handle, |state| {
        ensure_ready(state)?;
        let config: HelpAppConfig = with_rpc_timeout_secs(5, || {
            invoke_api(
                &mut state.snapshot,
                state.api_id,
                HelpGetAppConfigRequest { hash: 0 },
            )
        })?;
        policy_from_app_config(&config)
            .ok_or_else(|| MtprotoError::Message("rich message policy unavailable".into()))
    })
}

fn policy_from_app_config(config: &HelpAppConfig) -> Option<RichMessagePolicy> {
    let HelpAppConfig::HelpAppConfig(config) = config else {
        return None;
    };
    let JsonValue::JsonObject(object) = config.config.as_ref() else {
        return None;
    };
    let Vector::Vector(entries) = object.value.as_ref();
    let mut policy = RichMessagePolicy::default();
    for entry in &entries.field_1 {
        let JsonObjectValue::JsonObjectValue(entry) = entry.as_ref();
        match (entry.key.as_str(), entry.value.as_ref()) {
            ("rich_message_posting", JsonValue::JsonString(value)) => {
                policy.posting = match value.value.as_str() {
                    "enabled" => PostingMode::Enabled,
                    "premium" => PostingMode::Premium,
                    _ => PostingMode::Disabled,
                };
            }
            (key, JsonValue::JsonNumber(number))
                if (0.0..=f64::from(i32::MAX)).contains(&number.value)
                    && number.value.fract() == 0.0 =>
            {
                let limit = number.value as u32;
                match key {
                    "rich_message_length_limit" => policy.max_text_length = limit,
                    "rich_message_max_blocks" => policy.max_blocks = limit,
                    "rich_message_max_depth" => policy.max_depth = limit,
                    "rich_message_max_media" => policy.max_media = limit,
                    "rich_message_max_table_cols" => policy.max_table_columns = limit,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Some(policy)
}

#[cfg(test)]
#[path = "../../tests/unit/rich_message_policy.rs"]
mod tests;
