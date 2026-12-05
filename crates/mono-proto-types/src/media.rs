use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MediaLocation {
    Photo {
        id: i64,
        access_hash: i64,
        file_reference: Vec<u8>,
        thumb_size: String,
        dc_id: i32,
    },
    Document {
        id: i64,
        access_hash: i64,
        file_reference: Vec<u8>,
        thumb_size: String,
        dc_id: i32,
        mime_type: String,
    },
    PeerPhoto {
        peer_kind: crate::peers::PeerKind,
        peer_id: i64,
        access_hash: i64,
        photo_id: i64,
        big: bool,
        dc_id: i32,
    },
    Inline {
        bytes: Vec<u8>,
        extension: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MediaRefreshSource {
    InlineBot {
        chat_id: i64,
        bot_id: i64,
        query: String,
        offset: String,
    },
    SavedGifs,
    CustomEmoji,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvatarVideoPreview {
    pub file_size: i64,
    pub start_ms: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaRef {
    #[serde(default)]
    pub file_size: Option<i64>,
    pub kind: String,
    pub cache_key: String,
    pub location: MediaLocation,
    #[serde(default)]
    pub thumb_cache_key: Option<String>,
    #[serde(default)]
    pub thumb_location: Option<MediaLocation>,
    #[serde(default)]
    pub display_cache_key: Option<String>,
    #[serde(default)]
    pub display_location: Option<MediaLocation>,
    #[serde(default)]
    pub sticker_set_id: Option<i64>,
    #[serde(default)]
    pub sticker_set_access_hash: Option<i64>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub refresh_source: Option<MediaRefreshSource>,
    #[serde(default)]
    pub webpage_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_start_ms: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_video_preview: Option<AvatarVideoPreview>,
}
