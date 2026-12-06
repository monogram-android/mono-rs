use super::*;
use mono_proto::latest::api::{
    HelpAppConfigConstructor, JsonNumberConstructor, JsonObjectConstructor,
    JsonObjectValueConstructor, JsonStringConstructor, VectorConstructor,
};

#[test]
fn policy_reads_rollout_and_valid_limits_independently() {
    let config = |mode: Option<&str>| {
        let mut fields = vec![
            (
                "rich_message_max_blocks",
                JsonValue::JsonNumber(JsonNumberConstructor { value: 80.0 }),
            ),
            (
                "rich_message_max_media",
                JsonValue::JsonNumber(JsonNumberConstructor { value: 0.0 }),
            ),
            (
                "rich_message_max_depth",
                JsonValue::JsonNumber(JsonNumberConstructor { value: 1.5 }),
            ),
        ];
        if let Some(mode) = mode {
            fields.push((
                "rich_message_posting",
                JsonValue::JsonString(JsonStringConstructor { value: mode.into() }),
            ));
        }
        let entries: Vec<_> = fields
            .into_iter()
            .map(|(key, value)| {
                Box::new(JsonObjectValue::JsonObjectValue(
                    JsonObjectValueConstructor {
                        key: key.into(),
                        value: Box::new(value),
                    },
                ))
            })
            .collect();
        HelpAppConfig::HelpAppConfig(HelpAppConfigConstructor {
            hash: 1,
            config: Box::new(JsonValue::JsonObject(JsonObjectConstructor {
                value: Box::new(Vector::Vector(VectorConstructor {
                    field_0: entries.len() as u32,
                    field_1: entries,
                })),
            })),
        })
    };
    for (value, posting) in [
        (Some("enabled"), PostingMode::Enabled),
        (Some("premium"), PostingMode::Premium),
        (Some("disabled"), PostingMode::Disabled),
        (Some("future"), PostingMode::Disabled),
        (None, PostingMode::Premium),
    ] {
        let policy = policy_from_app_config(&config(value)).unwrap();
        assert_eq!(
            policy,
            RichMessagePolicy {
                posting,
                max_blocks: 80,
                max_media: 0,
                ..RichMessagePolicy::default()
            }
        );
    }
}
