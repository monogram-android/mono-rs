// Keep persisted TL payloads bound to the schema that first encoded them.
use mono_proto::layer_238::api as journal_api;

use crate::message_types::{ChatDto, MessageDto};

/// In-memory origin evidence. Reordering or replay must not synthesize it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdatePacketOrigin {
    AuthenticatedUnsolicited {
        authenticated_at: std::time::Instant,
        /// Earliest userspace observation of bytes of this frame.
        first_observed_at: Option<std::time::Instant>,
    },
    RpcResponse,
    Retransmitted,
    Unspecified,
}

pub struct UpdatePacket {
    pub body: Vec<u8>,
    pub origin: UpdatePacketOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CloudDraft {
    pub chat_id: i64,
    pub thread_id: i32,
    pub text: String,
    pub entities_json: Option<String>,
    pub reply_to_message_id: i32,
    pub date: i32,
    pub no_webpage: bool,
    pub has_unsupported_content: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rich_message: Option<Box<CloudRichDraft>>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CloudRichDraft {
    /// API layer that encoded this boxed Telegram RichMessage document.
    pub layer: u32,
    pub tl: Vec<u8>,
}

impl CloudRichDraft {
    pub fn decode(&self) -> Result<mono_proto::latest::api::RichMessage, crate::MtprotoError> {
        use mono_proto::codec::{Decoder, Encoder, Limits, TlDecode, TlEncode};
        use mono_proto::latest::api::RichMessage;

        // A payload from an older layer is accepted only when the current
        // schema reproduces its complete encoding byte-for-byte.
        if self.layer == 0 || self.layer > mono_proto::LATEST_API_LAYER {
            return Err(crate::MtprotoError::Message(
                "unsupported rich draft layer".into(),
            ));
        }
        let codec_error = |error: mono_proto::codec::Error| {
            crate::MtprotoError::Message(format!("invalid rich draft: {error}"))
        };
        let mut decoder = Decoder::new(&self.tl, Limits::default()).map_err(codec_error)?;
        let document = RichMessage::decode(&mut decoder).map_err(codec_error)?;
        decoder.finish().map_err(codec_error)?;
        let mut encoder = Encoder::new();
        document.encode(&mut encoder).map_err(codec_error)?;
        if encoder.into_bytes() != self.tl {
            return Err(crate::MtprotoError::Message(
                "rich draft encoding changed".into(),
            ));
        }
        Ok(document)
    }
}

impl CloudDraft {
    pub fn is_text_composer_compatible(&self) -> bool {
        !self.has_unsupported_content && self.rich_message.is_none()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ScheduledMessageDto {
    pub message: MessageDto,
    #[serde(default = "unsupported_by_default")]
    pub has_unsupported_content: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum OutgoingMessageResult {
    Sent { message: MessageDto },
    Scheduled { message: ScheduledMessageDto },
}

/// Incremental metadata delivered alongside ordinary updates. Generated payloads
/// preserve fields not projected into application DTOs, such as topic drafts
/// and widget data.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum ProtocolMetadataDto {
    ForumTopics {
        /// The channel requested by `getChannelDifference`, if any. In a global
        /// difference, a full topic has its own peer but a deletion has only an ID.
        channel_chat_id: Option<i64>,
        #[serde(with = "journal_tl")]
        topics: Box<journal_api::Vector<Box<journal_api::ForumTopic>>>,
    },
    /// A recovery hint, not a message delivery or an authoritative cursor.
    ChannelTooLong {
        chat_id: i64,
        #[serde(with = "journal_tl")]
        hint: Box<journal_api::UpdateChannelTooLongConstructor>,
    },
    /// Feed, bot-profile-widget and SIM binding updates with no PTS/QTS delta.
    Unsequenced {
        #[serde(with = "journal_tl")]
        update: Box<journal_api::Update>,
    },
}

mod journal_tl {
    use mono_proto::codec::{Decoder, Encoder, Limits, TlDecode, TlEncode};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<T: TlEncode, S: Serializer>(
        value: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut encoder = Encoder::new();
        value
            .encode(&mut encoder)
            .map_err(serde::ser::Error::custom)?;
        encoder.into_bytes().serialize(serializer)
    }

    pub(super) fn deserialize<'de, T: TlDecode, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<T, D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        let mut decoder =
            Decoder::new(&bytes, Limits::default()).map_err(serde::de::Error::custom)?;
        let value = T::decode(&mut decoder).map_err(serde::de::Error::custom)?;
        decoder.finish().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}

/// Newer metadata events use a backward-readable `Ignored` wire envelope so
/// older binaries can still open an update journal containing them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(from = "UpdateEventWire", into = "UpdateEventWire")]
pub enum UpdateEventDto {
    PollChanged {
        poll_id: i64,
    },
    ChatsChanged,
    /// Telegram discarded the previous update window for this channel.
    ChannelHistoryLost {
        chat_id: i64,
    },
    MessagePinsChanged {
        chat_id: i64,
    },
    DialogPinsChanged {
        folder_id: i32,
    },
    FoldersChanged,
    DraftChanged {
        draft: CloudDraft,
    },
    OutgoingMessageAcknowledged {
        random_id: i64,
        result: OutgoingMessageResult,
    },
    /// `updateMessageID`: the server assigned `message_id` to the pending
    /// send identified by `random_id`. Durable; replayed until acknowledged.
    OutgoingMessageId {
        random_id: i64,
        message_id: i32,
    },
    ScheduledMessageChanged {
        message: ScheduledMessageDto,
    },
    ScheduledMessagesDeleted {
        chat_id: i64,
        message_ids: Vec<i32>,
        sent_message_ids: Option<Vec<i32>>,
    },
    NewMessage {
        message: MessageDto,
    },
    MessageContentInvalidated {
        chat_id: i64,
        message_id: i32,
    },
    MessageEdited {
        message: MessageDto,
    },
    MessagesDeleted {
        chat_id: Option<i64>,
        message_ids: Vec<i32>,
    },
    PeerTyping {
        chat_id: i64,
        user_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<i32>,
        typing: bool,
        action: String,
    },
    PeerStatus {
        user_id: i64,
        status: Option<String>,
        status_at: Option<i64>,
    },
    PeerEmojiStatus {
        user_id: i64,
        document_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
    },
    PeerDisplayNameChanged {
        user_id: i64,
        /// Present only with full non-contact evidence from the same response.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    ReadInbox {
        chat_id: i64,
        max_id: i32,
        still_unread: i32,
    },
    ReadOutbox {
        chat_id: i64,
        max_id: i32,
    },
    SavedGifsChanged,
    MessageReactions {
        chat_id: i64,
        message_id: i32,
        reactions_json: String,
    },
    DiscussionInbox {
        channel_id: i64,
        top_message_id: i32,
        read_max_id: i32,
    },
    /// Dialog rows from a lazy `messages.getPeerDialogs` batch. Not a full chat refresh.
    DialogsPatched {
        chats: Vec<ChatDto>,
    },
    /// Edge-triggered catch-up signal. True while difference or channel recovery is in flight.
    SyncState {
        is_syncing: bool,
    },
    ProtocolMetadata {
        update: Box<ProtocolMetadataDto>,
    },
    Ignored {
        kind: String,
    },
    FolderChanged {
        id: i32,
        folder: Option<crate::dto::FolderDto>,
    },
    FolderOrderChanged {
        order: Vec<i32>,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
enum UpdateEventWire {
    PollChanged {
        poll_id: i64,
    },
    ChatsChanged,
    ChannelHistoryLost {
        chat_id: i64,
    },
    MessagePinsChanged {
        chat_id: i64,
    },
    DialogPinsChanged {
        folder_id: i32,
    },
    FoldersChanged,
    DraftChanged {
        draft: CloudDraft,
    },
    OutgoingMessageAcknowledged {
        random_id: i64,
        result: OutgoingMessageResult,
    },
    OutgoingMessageId {
        random_id: i64,
        message_id: i32,
    },
    ScheduledMessageChanged {
        message: ScheduledMessageDto,
    },
    ScheduledMessagesDeleted {
        chat_id: i64,
        message_ids: Vec<i32>,
        sent_message_ids: Option<Vec<i32>>,
    },
    NewMessage {
        message: MessageDto,
    },
    MessageContentInvalidated {
        chat_id: i64,
        message_id: i32,
    },
    MessageEdited {
        message: MessageDto,
    },
    MessagesDeleted {
        chat_id: Option<i64>,
        message_ids: Vec<i32>,
    },
    PeerTyping {
        chat_id: i64,
        user_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<i32>,
        typing: bool,
        action: String,
    },
    PeerStatus {
        user_id: i64,
        status: Option<String>,
        status_at: Option<i64>,
    },
    PeerEmojiStatus {
        user_id: i64,
        document_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
    },
    PeerDisplayNameChanged {
        user_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    ReadInbox {
        chat_id: i64,
        max_id: i32,
        still_unread: i32,
    },
    ReadOutbox {
        chat_id: i64,
        max_id: i32,
    },
    SavedGifsChanged,
    MessageReactions {
        chat_id: i64,
        message_id: i32,
        reactions_json: String,
    },
    DiscussionInbox {
        channel_id: i64,
        top_message_id: i32,
        read_max_id: i32,
    },
    DialogsPatched {
        chats: Vec<ChatDto>,
    },
    SyncState {
        is_syncing: bool,
    },
    Ignored {
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol_metadata: Option<Box<ProtocolMetadataDto>>,
    },
    FolderChanged {
        id: i32,
        folder: Option<crate::dto::FolderDto>,
    },
    FolderOrderChanged {
        order: Vec<i32>,
    },
}

const PROTOCOL_METADATA_KIND: &str = "protocol_metadata";

fn parse_legacy_message_id(kind: &str) -> Option<UpdateEventDto> {
    let mut parts = kind.strip_prefix("UpdateMessageId:")?.split(':');
    let random_id = parts.next()?.parse::<i64>().ok()?;
    let message_id = parts.next()?.parse::<i32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(UpdateEventDto::OutgoingMessageId {
        random_id,
        message_id,
    })
}

macro_rules! convert_event {
    ($value:expr, $from:ident, $to:ident, $($extra:tt)*) => {
        match $value {
            $from::PollChanged { poll_id } => $to::PollChanged { poll_id },
            $from::ChatsChanged => $to::ChatsChanged,
            $from::ChannelHistoryLost { chat_id } => $to::ChannelHistoryLost { chat_id },
            $from::MessagePinsChanged { chat_id } => $to::MessagePinsChanged { chat_id },
            $from::DialogPinsChanged { folder_id } => $to::DialogPinsChanged { folder_id },
            $from::FoldersChanged => $to::FoldersChanged,
            $from::DraftChanged { draft } => $to::DraftChanged { draft },
            $from::OutgoingMessageAcknowledged { random_id, result } => {
                $to::OutgoingMessageAcknowledged { random_id, result }
            }
            $from::OutgoingMessageId {
                random_id,
                message_id,
            } => $to::OutgoingMessageId {
                random_id,
                message_id,
            },
            $from::ScheduledMessageChanged { message } => $to::ScheduledMessageChanged { message },
            $from::ScheduledMessagesDeleted {
                chat_id,
                message_ids,
                sent_message_ids,
            } => $to::ScheduledMessagesDeleted {
                chat_id,
                message_ids,
                sent_message_ids,
            },
            $from::NewMessage { message } => $to::NewMessage { message },
            $from::MessageContentInvalidated {
                chat_id,
                message_id,
            } => $to::MessageContentInvalidated {
                chat_id,
                message_id,
            },
            $from::MessageEdited { message } => $to::MessageEdited { message },
            $from::MessagesDeleted {
                chat_id,
                message_ids,
            } => $to::MessagesDeleted {
                chat_id,
                message_ids,
            },
            $from::PeerTyping {
                chat_id,
                user_id,
                thread_id,
                typing,
                action,
            } => $to::PeerTyping {
                chat_id,
                user_id,
                thread_id,
                typing,
                action,
            },
            $from::PeerStatus {
                user_id,
                status,
                status_at,
            } => $to::PeerStatus {
                user_id,
                status,
                status_at,
            },
            $from::PeerEmojiStatus {
                user_id,
                document_id,
                until,
            } => $to::PeerEmojiStatus {
                user_id,
                document_id,
                until,
            },
            $from::PeerDisplayNameChanged { user_id, title } => {
                $to::PeerDisplayNameChanged { user_id, title }
            }
            $from::ReadInbox {
                chat_id,
                max_id,
                still_unread,
            } => $to::ReadInbox {
                chat_id,
                max_id,
                still_unread,
            },
            $from::ReadOutbox { chat_id, max_id } => $to::ReadOutbox { chat_id, max_id },
            $from::SavedGifsChanged => $to::SavedGifsChanged,
            $from::MessageReactions {
                chat_id,
                message_id,
                reactions_json,
            } => $to::MessageReactions {
                chat_id,
                message_id,
                reactions_json,
            },
            $from::DiscussionInbox {
                channel_id,
                top_message_id,
                read_max_id,
            } => $to::DiscussionInbox {
                channel_id,
                top_message_id,
                read_max_id,
            },
            $from::DialogsPatched { chats } => $to::DialogsPatched { chats },
            $from::SyncState { is_syncing } => $to::SyncState { is_syncing },
            $($extra)*
            $from::FolderChanged { id, folder } => $to::FolderChanged { id, folder },
            $from::FolderOrderChanged { order } => $to::FolderOrderChanged { order },
        }
    };
}

impl From<UpdateEventWire> for UpdateEventDto {
    fn from(value: UpdateEventWire) -> Self {
        convert_event!(value, UpdateEventWire, UpdateEventDto,
            UpdateEventWire::Ignored { kind, protocol_metadata } => match protocol_metadata {
                Some(update) if kind == PROTOCOL_METADATA_KIND => Self::ProtocolMetadata { update },
                _ => parse_legacy_message_id(&kind).unwrap_or(Self::Ignored { kind }),
            },
        )
    }
}

impl From<UpdateEventDto> for UpdateEventWire {
    fn from(value: UpdateEventDto) -> Self {
        if let UpdateEventDto::OutgoingMessageId {
            random_id,
            message_id,
        } = value
        {
            return UpdateEventWire::Ignored {
                kind: format!("UpdateMessageId:{random_id}:{message_id}"),
                protocol_metadata: None,
            };
        }
        convert_event!(value, UpdateEventDto, UpdateEventWire,
            UpdateEventDto::ProtocolMetadata { update } => Self::Ignored {
                kind: PROTOCOL_METADATA_KIND.into(),
                protocol_metadata: Some(update),
            },
            UpdateEventDto::Ignored { kind } => Self::Ignored { kind, protocol_metadata: None },
        )
    }
}

/// Durable metadata update carried in `UpdateEventDto::Ignored`.
pub const STICKER_CATALOG_CHANGED: &str = "sticker_catalog_changed";

fn unsupported_by_default() -> bool {
    true
}

#[cfg(test)]
#[path = "../tests/unit/events_tests.rs"]
mod tests;
