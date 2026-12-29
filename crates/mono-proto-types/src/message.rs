#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ChatDto {
    pub id: i64,
    pub title: String,
    pub is_channel: bool,
    pub is_group: bool,
    pub is_forum: bool,
    /// True if the current user is not a participant of this dialog.
    pub left: bool,
    pub unread_count: i32,
    pub last_message_preview: Option<String>,
    pub last_message_date: Option<i64>,
    pub archived: bool,
    pub muted: bool,
    pub is_contact: bool,
    pub is_bot: bool,
    pub is_verified: bool,
    #[serde(default)]
    pub is_scam: bool,
    #[serde(default)]
    pub is_fake: bool,
    pub photo_cache_key: Option<String>,
    #[serde(default)]
    pub photo_known: bool,
    pub pinned: bool,
    pub read_inbox_max_id: i32,
    pub read_outbox_max_id: i32,
    pub peer_status: Option<String>,
    pub peer_status_at: Option<i64>,
    pub last_media_thumb_cache_key: Option<String>,
    pub last_message_id: i32,
    pub can_view: bool,
    #[serde(default)]
    pub write_access_known: bool,
    pub can_send_plain: bool,
    pub can_send_photos: bool,
    #[serde(default)]
    pub can_send_polls: bool,
    pub can_forward: bool,
    pub can_delete_others: bool,
    /// Custom emoji / collectible document for the peer name.
    pub emoji_status_document_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji_status_until: Option<i64>,
    /// Whether the last dialog message was outgoing.
    pub last_message_outgoing: bool,
    /// Whether the dialog carries its own mute setting instead of inheriting the type default.
    pub mute_override: bool,
    /// Exact dialog mute deadline, including explicit zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute_until: Option<i32>,
    /// `dialog.unread_mark`: the user manually marked the dialog unread.
    pub unread_mark: bool,
    /// `dialog.unread_mentions_count`.
    pub unread_mentions_count: i32,
    /// `dialog.unread_reactions_count`.
    pub unread_reactions_count: i32,
    /// Creator or `manage_topics` admin right.
    pub can_manage_topics: bool,
    /// `chatFull`/`channelFull.translations_disabled`: the peer opted out of
    /// text translation (<https://core.telegram.org/api/translation>).
    #[serde(default)]
    pub translations_disabled: bool,
    /// `channel.autotranslation`: the channel asks clients to auto-translate.
    #[serde(default)]
    pub autotranslation: bool,
    #[serde(default)]
    pub draft_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_draft: Option<crate::events::CloudDraft>,
    #[serde(default)]
    pub last_message_sender_name: Option<String>,
    /// Response-local evidence for the exact dialog top message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_cache: Option<DialogPreviewCache>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DialogPreviewCache {
    Omit,
    Text {
        edit_date: Option<i64>,
    },
    Media {
        label: String,
        edit_date: Option<i64>,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExactPhotoCandidate {
    pub photo_id: i64,
    pub thumb_size: String,
    pub file_size: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReplyTargetDto {
    /// Encoded in the same namespace as `MessageDto::chat_id`.
    pub peer_id: i64,
    /// Direct message ID, not a topic root or an alternate message namespace.
    pub message_id: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyQuoteSource {
    /// Quote content carried by Telegram's reply header, not necessarily manually selected.
    Explicit,
    /// Quote content copied from a resolved parent in the mapped page.
    Derived,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct MessageDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo_candidate: Option<ExactPhotoCandidate>,
    pub chat_id: i64,
    pub id: i32,
    pub sender_id: Option<i64>,
    pub text: Option<String>,
    pub date: i64,
    pub edit_date: Option<i64>,
    /// Server revision for an edit whose badge Telegram suppresses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_edit_date: Option<i64>,
    pub outgoing: bool,
    pub media_kind: Option<String>,
    pub media_cache_key: Option<String>,
    pub thumb_cache_key: Option<String>,
    pub media_duration: Option<i32>,
    pub media_width: Option<i32>,
    pub media_height: Option<i32>,
    pub reply_quote: Option<String>,
    /// Compact JSON list of `{kind,offset,length,url?}` entities for `reply_quote`.
    pub reply_quote_entities_json: Option<String>,
    /// UTF-16 position of the explicitly quoted text in its source message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_quote_offset: Option<i32>,
    /// `None` means there is no quote or its provenance is unknown (legacy DTO).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_quote_source: Option<ReplyQuoteSource>,
    /// A target peer established by the wire reply header and message context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_target: Option<ReplyTargetDto>,
    /// Compact JSON list of `{kind,offset,length,url?}` message entities.
    pub entities_json: Option<String>,
    /// Set when the wire message identifies whether its text is a rich-page projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_rich: Option<bool>,
    pub noforwards: bool,
    /// Legacy local lookup ID. New mappings set it only for a proven same-peer parent.
    pub reply_to_msg_id: Option<i32>,
    pub reply_to_top_id: Option<i32>,
    pub fwd_from: Option<String>,
    pub fwd_from_id: Option<i64>,
    pub fwd_date: Option<i64>,
    pub via_bot: Option<String>,
    pub sender_name: Option<String>,
    pub sender_emoji_status_document_id: Option<i64>,
    pub grouped_id: Option<i64>,
    pub file_name: Option<String>,
    pub file_size: Option<i64>, // album / document meta
    pub supports_streaming: bool,
    pub reactions_json: Option<String>,
    pub replies_count: i32,
    pub discussion_peer_id: Option<i64>,
    /// Compact JSON for reply/inline keyboards. Never log.
    pub reply_markup_json: Option<String>,
    pub forum_topic: bool,
    /// Avatar already indexed at `(sender_id, 0)` when its key starts with `avatar:`.
    #[serde(default)]
    pub sender_photo_cache_key: Option<String>,
    /// `None` means the cached record predates media privacy metadata.
    #[serde(default)]
    pub media_preview_restricted: Option<bool>,
    /// Media spoiler flag from `messageMediaPhoto`/`messageMediaDocument`.
    /// `None` means the cached record predates spoiler metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_spoiler: Option<bool>,
    /// Self-destruct timer in seconds; `i32::MAX` is view-once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_ttl_seconds: Option<i32>,
    /// Snapshot eligibility for ordinary photo saving; not transfer authorization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo_save_eligible: Option<bool>,
    /// Only explicit true authorizes history body caching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_to_retain: Option<bool>,
    /// `message.summary_from_language`: set by the server when the message is
    /// summarizable (<https://core.telegram.org/api/ai>).
    #[serde(default)]
    pub summary_from_language: Option<String>,
    #[serde(default)]
    pub from_rank: Option<String>,
    #[serde(default)]
    pub reply_sender_name: Option<String>,
    #[serde(default)]
    pub reply_media_kind: Option<String>,
}

impl MessageDto {
    pub fn edit_revision(&self) -> Option<i64> {
        self.hidden_edit_date.or(self.edit_date)
    }
}
