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

/// Journal wire form stays the legacy `Ignored` encoding for
/// `OutgoingMessageId`, so a journal written by this build still decodes in an
/// older binary (and a legacy batch replays as the typed event here).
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
    },
    FolderChanged {
        id: i32,
        folder: Option<crate::dto::FolderDto>,
    },
    FolderOrderChanged {
        order: Vec<i32>,
    },
}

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
    ($value:expr, $from:ident, $to:ident) => {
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
            $from::Ignored { kind } => $to::Ignored { kind },
            $from::FolderChanged { id, folder } => $to::FolderChanged { id, folder },
            $from::FolderOrderChanged { order } => $to::FolderOrderChanged { order },
        }
    };
}

impl From<UpdateEventWire> for UpdateEventDto {
    fn from(value: UpdateEventWire) -> Self {
        if let UpdateEventWire::Ignored { kind } = &value
            && let Some(event) = parse_legacy_message_id(kind)
        {
            return event;
        }
        convert_event!(value, UpdateEventWire, UpdateEventDto)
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
            };
        }
        convert_event!(value, UpdateEventDto, UpdateEventWire)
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
